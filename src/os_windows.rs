//! OS layer, Windows x64: the same `os_*` functions as os_linux.rs, through kernel32.dll imports only.
//! Contract (both targets): fd 0/1/2 are stdin/stdout/stderr, any other fd is a file HANDLE from os_open_*
//! (real handles are small positive multiples of 4, so never 0-2 or negative); results are a count/fd or a
//! negative Linux errno, so fs.rs prints the same messages everywhere. GetLastError is translated:
//! ERROR_FILE_NOT_FOUND(2)/ERROR_PATH_NOT_FOUND(3) -> -2, ERROR_ACCESS_DENIED(5) -> -13,
//! ERROR_FILENAME_EXCED_RANGE(206) -> -36, ERROR_INVALID_NAME(123) -> -22,
//! opening a directory -> -21, invalid UTF-8 in a path -> -22, any other code -> -(1000 + code) (`error <n>`).
//! `cpath` is a NUL-terminated UTF-8 buffer, converted to UTF-16 for the `...W` calls.
//! BOOL/DWORD results leave rax's upper 32 bits undefined: every one is masked before use.
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::fs::result;
use crate::runtime::{bin, bytes, call, cmp, data, k, load, rt_slot, str_new, TLS_IS_MAIN, TLS_OS_GUARANTEE, TLS_OS_SCRATCH, TLS_PAGE, TLS_SELF};
use crate::sys::fraction;
use crate::x86::Cond;

const K32: &str = "kernel32.dll";
/// Largest count handed to ReadFile/WriteFile (their counts are DWORDs).
const MAX_IO: i64 = 1 << 30;

fn imp(f: &mut FnBuilder, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallImport(Some(r), K32, sym, args));
    r
}

/// Low 32 bits of `v`: a BOOL/DWORD result.
pub(crate) fn dword(f: &mut FnBuilder, v: V) -> V {
    let m = k(f, 0xffff_ffff);
    bin(f, BinOp::And, v, m)
}

/// `if a cond b { return r }`, continuing in a fresh block otherwise.
fn ret_if(f: &mut FnBuilder, c: Cond, a: V, b: V, r: V) {
    let (yes, no) = (f.block(), f.block());
    let t = cmp(f, c, a, b);
    f.push(Branch(t, yes, no));
    f.switch_to(yes);
    f.push(Ret(Some(r)));
    f.switch_to(no);
}

fn min(f: &mut FnBuilder, a: V, lim: i64) -> V {
    let (l, r, big, done) = (k(f, lim), f.vreg(), f.block(), f.block());
    f.push(Copy(r, a));
    let over = cmp(f, Cond::G, a, l);
    f.push(Branch(over, big, done));
    f.switch_to(big);
    f.push(Copy(r, l));
    f.push(Jump(done));
    f.switch_to(done);
    r
}

/// os_win_error() -> GetLastError as a negative errno (see the contract above).
fn os_win_error() -> Func {
    let mut f = FnBuilder::new("os_win_error", 0);
    let raw = imp(&mut f, "GetLastError", vec![]);
    let e = dword(&mut f, raw);
    for (code, errno) in [(2, 2), (3, 2), (5, 13), (206, 36), (123, 22)] {
        let (c, r) = (k(&mut f, code), k(&mut f, -errno));
        ret_if(&mut f, Cond::E, e, c, r);
    }
    let base = k(&mut f, -1000);
    let r = bin(&mut f, BinOp::Sub, base, e);
    f.push(Ret(Some(r)));
    f.finish()
}

/// os_win_handle(fd) -> GetStdHandle(-10 - fd) for fd 0-2, else fd itself.
fn os_win_handle() -> Func {
    let mut f = FnBuilder::new("os_win_handle", 1);
    let (fd, three) = (f.param(0), k(&mut f, 3));
    ret_if(&mut f, Cond::Ge, fd, three, fd);
    let m10 = k(&mut f, -10);
    let which = bin(&mut f, BinOp::Sub, m10, fd);
    let h = imp(&mut f, "GetStdHandle", vec![which]);
    f.push(Ret(Some(h)));
    f.finish()
}

/// os_write(fd, buf, n) -> n, or -errno: WriteFile until everything is written.
fn os_write(threaded: bool) -> Func {
    let mut f = FnBuilder::new("os_write", 3);
    let (fd, buf, n) = (f.param(0), f.param(1), f.param(2));
    let h = call(&mut f, "os_win_handle", vec![fd]);
    let (done, zero, head) = (f.vreg(), k(&mut f, 0), f.block());
    f.push(Copy(done, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let left = bin(&mut f, BinOp::Sub, n, done);
    ret_if(&mut f, Cond::Le, left, zero, done);
    let (chunk, at, cnt) = (
        min(&mut f, left, MAX_IO),
        bin(&mut f, BinOp::Add, buf, done),
        rt_slot(&mut f, threaded, "os_win_count", TLS_OS_SCRATCH),
    );
    let r = imp(&mut f, "WriteFile", vec![h, at, chunk, cnt, zero]);
    let ok = dword(&mut f, r);
    let (failed, wrote) = (f.block(), f.block());
    f.push(Branch(ok, wrote, failed));
    f.switch_to(failed);
    let e = call(&mut f, "os_win_error", vec![]);
    f.push(Ret(Some(e)));
    f.switch_to(wrote);
    let w = load(&mut f, cnt, 0);
    let w = dword(&mut f, w);
    // no progress: report what got through, or EIO (-5, `error 5`) if nothing did, so callers do not spin
    let (stuck, moved) = (f.block(), f.block());
    f.push(Branch(w, moved, stuck));
    f.switch_to(stuck);
    ret_if(&mut f, Cond::G, done, zero, done);
    let eio = k(&mut f, -5);
    f.push(Ret(Some(eio)));
    f.switch_to(moved);
    f.push(Bin(BinOp::Add, done, done, w));
    f.push(Jump(head));
    f.finish()
}

/// UTF-16 units asked of each ReadConsoleW call.
const CONSOLE_UNITS: i64 = 1024;
/// Room for converted console input: each UTF-16 unit (a held surrogate included) is at most 3 UTF-8 bytes.
const CARRY: i64 = 3 * (CONSOLE_UNITS + 1);

/// os_read(fd, buf, n) -> bytes read (0 = end of input), or -errno. A closed pipe is end of input.
/// Console stdin is read as UTF-16 with ReadConsoleW and converted to UTF-8 into `os_win_carry`, which later calls
/// drain: ReadFile on a console returns non-ASCII input as NUL on Windows 10 even with code page 65001.
fn os_read(threaded: bool) -> Func {
    let mut f = FnBuilder::new("os_read", 3);
    let (fd, buf, n) = (f.param(0), f.param(1), f.param(2));
    let h = call(&mut f, "os_win_handle", vec![fd]);
    let (zero, cnt) = (k(&mut f, 0), rt_slot(&mut f, threaded, "os_win_count", TLS_OS_SCRATCH));
    let (head, console, file) = (f.block(), f.block(), f.block());
    f.push(Branch(fd, file, head));

    f.switch_to(head);
    let got = call(&mut f, "os_win_carry_take", vec![buf, n]);
    ret_if(&mut f, Cond::G, got, zero, got);
    let is_console = imp(&mut f, "GetConsoleMode", vec![h, cnt]); // fails for pipes and files; the mode itself is unused
    let is_console = dword(&mut f, is_console);
    f.push(Branch(is_console, console, file));

    // a high surrogate held back by the last read goes first, so the pair converts whole
    f.switch_to(console);
    let (wbuf, pend_a, off, one) = (data(&mut f, "os_win_wbuf"), data(&mut f, "os_win_pending"), f.vreg(), k(&mut f, 1));
    let pend = load(&mut f, pend_a, 0);
    f.push(Copy(off, zero));
    let (held, read) = (f.block(), f.block());
    f.push(Branch(pend, held, read));
    f.switch_to(held);
    store16(&mut f, wbuf, 0, pend);
    f.push(Store(pend_a, 0, zero));
    let two = k(&mut f, 2);
    f.push(Copy(off, two));
    f.push(Jump(read));
    f.switch_to(read);
    let (at, units) = (bin(&mut f, BinOp::Add, wbuf, off), k(&mut f, CONSOLE_UNITS));
    let r = imp(&mut f, "ReadConsoleW", vec![h, at, units, cnt, zero]);
    let r = dword(&mut f, r);
    let (read_bad, read_ok) = (f.block(), f.block());
    f.push(Branch(r, read_ok, read_bad));
    f.switch_to(read_bad);
    let e = call(&mut f, "os_win_error", vec![]);
    f.push(Ret(Some(e)));
    f.switch_to(read_ok);
    let c = load(&mut f, cnt, 0);
    let c = dword(&mut f, c);
    ret_if(&mut f, Cond::E, c, zero, zero);
    let before = bin(&mut f, BinOp::Shr, off, one);
    let total = bin(&mut f, BinOp::Add, c, before);
    let u = call(&mut f, "os_win_console_units", vec![total]);
    ret_if(&mut f, Cond::L, u, zero, zero); // Ctrl+Z
    let convert = f.block();
    f.push(Branch(u, convert, head)); // only a high surrogate came: read on
    f.switch_to(convert);
    let (utf8, carry, size) = (k(&mut f, 65001), data(&mut f, "os_win_carry"), k(&mut f, CARRY));
    let b = imp(&mut f, "WideCharToMultiByte", vec![utf8, zero, wbuf, u, carry, size, zero, zero]);
    let b = dword(&mut f, b);
    let (conv_bad, conv_ok) = (f.block(), f.block());
    f.push(Branch(b, conv_ok, conv_bad));
    f.switch_to(conv_bad);
    let e = call(&mut f, "os_win_error", vec![]);
    f.push(Ret(Some(e)));
    f.switch_to(conv_ok);
    let (pos_a, end_a) = (data(&mut f, "os_win_carry_pos"), data(&mut f, "os_win_carry_end"));
    f.push(Store(pos_a, 0, zero));
    f.push(Store(end_a, 0, b));
    f.push(Jump(head));

    f.switch_to(file);
    let chunk = min(&mut f, n, MAX_IO);
    let r = imp(&mut f, "ReadFile", vec![h, buf, chunk, cnt, zero]);
    let ok = dword(&mut f, r);
    let (failed, got) = (f.block(), f.block());
    f.push(Branch(ok, got, failed));
    f.switch_to(failed);
    let e = call(&mut f, "os_win_error", vec![]);
    let broken_pipe = k(&mut f, -(1000 + 109)); // ERROR_BROKEN_PIPE
    ret_if(&mut f, Cond::E, e, broken_pipe, zero);
    f.push(Ret(Some(e)));
    f.switch_to(got);
    let c = load(&mut f, cnt, 0);
    let c = dword(&mut f, c);
    f.push(Ret(Some(c)));
    f.finish()
}

/// os_win_console_units(total) -> how many of the `total` UTF-16 units in `os_win_wbuf` to convert, or -1 for
/// end of input (Ctrl+Z alone, or Ctrl+Z then CR LF: a console line starting with ^Z). A trailing high surrogate is
/// not counted but kept in `os_win_pending` for the next read. Target-independent IR.
fn os_win_console_units() -> Func {
    let mut f = FnBuilder::new("os_win_console_units", 1);
    let (total, w, zero, one) = (f.param(0), data(&mut f, "os_win_wbuf"), k(&mut f, 0), k(&mut f, 1));
    let (ctrl_z, crlf, keep, eof) = (f.block(), f.block(), f.block(), k(&mut f, -1));
    let (first, sub) = (load16(&mut f, w, 0), k(&mut f, 0x1a));
    let z = cmp(&mut f, Cond::E, first, sub);
    f.push(Branch(z, ctrl_z, keep));
    f.switch_to(ctrl_z);
    ret_if(&mut f, Cond::E, total, one, eof);
    let three = k(&mut f, 3);
    let is3 = cmp(&mut f, Cond::E, total, three);
    f.push(Branch(is3, crlf, keep));
    f.switch_to(crlf);
    let (cr, lf, c13, c10) = (load16(&mut f, w, 2), load16(&mut f, w, 4), k(&mut f, 13), k(&mut f, 10));
    let (a, b) = (cmp(&mut f, Cond::E, cr, c13), cmp(&mut f, Cond::E, lf, c10));
    let both = bin(&mut f, BinOp::And, a, b);
    ret_if(&mut f, Cond::Ne, both, zero, eof);
    f.push(Jump(keep));

    f.switch_to(keep);
    let i = bin(&mut f, BinOp::Sub, total, one);
    let at = bin(&mut f, BinOp::Shl, i, one);
    let at = bin(&mut f, BinOp::Add, w, at);
    let last = load16(&mut f, at, 0);
    let (lo, hi) = (k(&mut f, 0xd800), k(&mut f, 0xdc00));
    let (ge, lt) = (cmp(&mut f, Cond::Ge, last, lo), cmp(&mut f, Cond::L, last, hi));
    let high = bin(&mut f, BinOp::And, ge, lt);
    let (hold, all) = (f.block(), f.block());
    f.push(Branch(high, hold, all));
    f.switch_to(hold);
    let pend_a = data(&mut f, "os_win_pending");
    f.push(Store(pend_a, 0, last));
    f.push(Ret(Some(i)));
    f.switch_to(all);
    f.push(Ret(Some(total)));
    f.finish()
}

/// os_win_carry_take(buf, n) -> bytes moved to `buf` (at most n) from the unread part of `os_win_carry`, 0 when
/// empty. Target-independent IR.
fn os_win_carry_take() -> Func {
    let mut f = FnBuilder::new("os_win_carry_take", 2);
    let (buf, n, zero) = (f.param(0), f.param(1), k(&mut f, 0));
    let (pos_a, end_a, carry) = (data(&mut f, "os_win_carry_pos"), data(&mut f, "os_win_carry_end"), data(&mut f, "os_win_carry"));
    let (pos, end) = (load(&mut f, pos_a, 0), load(&mut f, end_a, 0));
    let avail = bin(&mut f, BinOp::Sub, end, pos);
    ret_if(&mut f, Cond::Le, avail, zero, zero);
    let (take, less, go) = (f.vreg(), f.block(), f.block());
    f.push(Copy(take, avail));
    let short = cmp(&mut f, Cond::L, n, avail);
    f.push(Branch(short, less, go));
    f.switch_to(less);
    f.push(Copy(take, n));
    f.push(Jump(go));
    f.switch_to(go);
    let src = bin(&mut f, BinOp::Add, carry, pos);
    f.push(Call(None, "rt_memcpy".into(), vec![buf, src, take]));
    let next = bin(&mut f, BinOp::Add, pos, take);
    f.push(Store(pos_a, 0, next));
    f.push(Ret(Some(take)));
    f.finish()
}

/// The console-input helpers and their buffers (also used by the Linux unit test).
pub fn add_console_input(m: &mut Module) {
    m.funcs.extend([os_win_console_units(), os_win_carry_take()]);
    for (n, size) in [("os_win_wbuf", 2 * (CONSOLE_UNITS + 1)), ("os_win_carry", CARRY), ("os_win_carry_pos", 8), ("os_win_carry_end", 8), ("os_win_pending", 8)] {
        m.data.push((n.into(), size as u64));
    }
}

fn os_exit() -> Func {
    let mut f = FnBuilder::new("os_exit", 1);
    let c = f.param(0);
    f.push(CallImport(None, K32, "ExitProcess", vec![c]));
    f.push(Ret(None));
    f.finish()
}

/// os_alloc(size) -> zeroed memory, or 0 (VirtualAlloc returns NULL on failure).
fn os_alloc() -> Func {
    let mut f = FnBuilder::new("os_alloc", 1);
    let (size, zero, commit_reserve, rw) = (f.param(0), k(&mut f, 0), k(&mut f, 0x3000), k(&mut f, 4));
    let p = imp(&mut f, "VirtualAlloc", vec![zero, size, commit_reserve, rw]);
    f.push(Ret(Some(p)));
    f.finish()
}

/// os_free(ptr, size): the whole VirtualAlloc region (MEM_RELEASE takes size 0).
fn os_free() -> Func {
    let mut f = FnBuilder::new("os_free", 2);
    let (p, zero, release) = (f.param(0), k(&mut f, 0), k(&mut f, 0x8000));
    f.push(CallImport(None, K32, "VirtualFree", vec![p, zero, release]));
    f.push(Ret(Some(zero)));
    f.finish()
}

/// (`cpath` as UTF-16, 0): the start of `os_open`, which returns -errno for invalid UTF-8 and for a
/// directory: CreateFileW on one fails with ERROR_ACCESS_DENIED, Linux says EISDIR.
fn file_path(f: &mut FnBuilder) -> (V, V) {
    let path = f.param(0);
    let p = call(f, "rt_utf8_to_utf16", vec![path]);
    let (zero, einval) = (k(f, 0), k(f, -22));
    ret_if(f, Cond::E, p, zero, einval);
    let a = imp(f, "GetFileAttributesW", vec![p]);
    let a = dword(f, a);
    let (dir_bit, none) = (k(f, 0x10), k(f, 0xffff_ffff));
    let isdir = bin(f, BinOp::And, a, dir_bit);
    let (exists, dir, file) = (f.block(), f.block(), f.block());
    let found = cmp(f, Cond::Ne, a, none);
    f.push(Branch(found, exists, file));
    f.switch_to(exists);
    f.push(Branch(isdir, dir, file));
    f.switch_to(dir);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let eisdir = k(f, -21);
    f.push(Ret(Some(eisdir)));
    f.switch_to(file);
    (p, zero)
}

/// Return 0 if the BOOL `r` is true, else GetLastError as a negative errno; frees `bufs` first.
fn ret_bool(f: &mut FnBuilder, r: V, bufs: &[V], codes: &[(i64, i64)]) {
    let (r, zero) = (dword(f, r), k(f, 0));
    let (bad, ok) = (f.block(), f.block());
    f.push(Branch(r, ok, bad));
    f.switch_to(bad);
    let e = call(f, "os_win_error", vec![]); // before rt_mem_free, which may call VirtualFree
    for &b in bufs { f.push(Call(None, "rt_mem_free".into(), vec![b])); }
    for &(code, errno) in codes {
        let (c, r) = (k(f, code), k(f, errno));
        ret_if(f, Cond::E, e, c, r);
    }
    f.push(Ret(Some(e)));
    f.switch_to(ok);
    for &b in bufs { f.push(Call(None, "rt_mem_free".into(), vec![b])); }
    f.push(Ret(Some(zero)));
}

/// param `i`, a cpath, as UTF-16; returns -22 for invalid UTF-8 (and frees `bufs`).
fn wide(f: &mut FnBuilder, i: u32, bufs: &[V]) -> V {
    let path = f.param(i);
    let (p, bad, ok) = (call(f, "rt_utf8_to_utf16", vec![path]), f.block(), f.block());
    f.push(Branch(p, ok, bad));
    f.switch_to(bad);
    for &b in bufs { f.push(Call(None, "rt_mem_free".into(), vec![b])); }
    let einval = k(f, -22);
    f.push(Ret(Some(einval)));
    f.switch_to(ok);
    p
}

/// os_delete(cpath) -> 0 or -errno; for a folder -39 (ENOTEMPTY) if something is in it, -21 (EISDIR) if it is in use, like `.`.
fn os_delete() -> Func {
    let mut f = FnBuilder::new("os_delete", 1);
    let (path, folder, file) = (f.param(0), f.block(), f.block());
    let is_dir = call(&mut f, "os_is_dir", vec![path]);
    let p = wide(&mut f, 0, &[]);
    f.push(Branch(is_dir, folder, file));
    f.switch_to(folder);
    let r = imp(&mut f, "RemoveDirectoryW", vec![p]);
    ret_bool(&mut f, r, &[p], &[(-1145, -39), (-1032, -21)]); // ERROR_DIR_NOT_EMPTY, ERROR_SHARING_VIOLATION
    f.switch_to(file);
    let r = imp(&mut f, "DeleteFileW", vec![p]);
    ret_bool(&mut f, r, &[p], &[]);
    f.finish()
}

/// os_make_dir(cpath) -> 0 or -errno.
fn os_make_dir() -> Func {
    let mut f = FnBuilder::new("os_make_dir", 1);
    let (p, zero) = (wide(&mut f, 0, &[]), k(&mut f, 0));
    let r = imp(&mut f, "CreateDirectoryW", vec![p, zero]);
    ret_bool(&mut f, r, &[p], &[]);
    f.finish()
}

/// os_rename(from, to) -> 0 or -errno.
fn os_rename() -> Func {
    let mut f = FnBuilder::new("os_rename", 2);
    let from = wide(&mut f, 0, &[]);
    let (to, how) = (wide(&mut f, 1, &[from]), k(&mut f, 3)); // MOVEFILE_REPLACE_EXISTING | MOVEFILE_COPY_ALLOWED
    let r = imp(&mut f, "MoveFileExW", vec![from, to, how]);
    ret_bool(&mut f, r, &[from, to], &[]);
    f.finish()
}

fn os_is_dir() -> Func {
    let mut f = FnBuilder::new("os_is_dir", 1);
    let path = f.param(0);
    let p = call(&mut f, "rt_utf8_to_utf16", vec![path]);
    let zero = k(&mut f, 0);
    ret_if(&mut f, Cond::E, p, zero, zero);
    let a = imp(&mut f, "GetFileAttributesW", vec![p]);
    let a = dword(&mut f, a);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let (none, dir_bit) = (k(&mut f, 0xffff_ffff), k(&mut f, 0x10));
    ret_if(&mut f, Cond::E, a, none, zero);
    let d = bin(&mut f, BinOp::And, a, dir_bit);
    let r = cmp(&mut f, Cond::Ne, d, zero);
    f.push(Ret(Some(r)));
    f.finish()
}

/// `name`(cpath) -> HANDLE or -errno: CreateFileW(path16, access, share all, NULL, disposition, FILE_ATTRIBUTE_NORMAL, NULL).
fn os_open(name: &str, access: i64, disposition: i64) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let (p, zero) = file_path(&mut f);
    // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE: files other processes hold open still open, as on Linux
    let (acc, share, disp, normal) = (k(&mut f, access), k(&mut f, 7), k(&mut f, disposition), k(&mut f, 0x80));
    let h = imp(&mut f, "CreateFileW", vec![p, acc, share, zero, disp, normal, zero]);
    let (bad, ok, invalid) = (f.block(), f.block(), k(&mut f, -1));
    let failed = cmp(&mut f, Cond::E, h, invalid);
    f.push(Branch(failed, bad, ok));
    f.switch_to(bad);
    let e = call(&mut f, "os_win_error", vec![]); // before rt_mem_free, which may call VirtualFree
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Ret(Some(e)));
    f.switch_to(ok);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Ret(Some(h)));
    f.finish()
}

fn os_close() -> Func {
    let mut f = FnBuilder::new("os_close", 1);
    let (h, zero) = (f.param(0), k(&mut f, 0));
    f.push(CallImport(None, K32, "CloseHandle", vec![h]));
    f.push(Ret(Some(zero)));
    f.finish()
}

/// os_exists(cpath) -> GetFileAttributesW(path16) != INVALID_FILE_ATTRIBUTES; false for invalid UTF-8.
fn os_exists() -> Func {
    let mut f = FnBuilder::new("os_exists", 1);
    let path = f.param(0);
    let p = call(&mut f, "rt_utf8_to_utf16", vec![path]);
    let zero = k(&mut f, 0);
    ret_if(&mut f, Cond::E, p, zero, zero);
    let a = imp(&mut f, "GetFileAttributesW", vec![p]);
    let a = dword(&mut f, a);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let none = k(&mut f, 0xffff_ffff);
    let r = cmp(&mut f, Cond::Ne, a, none);
    f.push(Ret(Some(r)));
    f.finish()
}

/// Vectored exception handler (called by Windows, Microsoft x64) with EXCEPTION_POINTERS*: stack overflow
/// (0xC00000FD) or access violation (0xC0000005) -> `panic: stack overflow`, exit code 101; anything else is
/// passed on (EXCEPTION_CONTINUE_SEARCH = 0). In a `gui` program an access violation counts only in our own code (the
/// image is below 4 GiB): this handler comes first, and Windows, or what file dialogs load, handles some of its own.
/// shortcut: every access violation is reported as stack overflow, as on Linux; tell them apart if compiler bugs start hiding behind it.
fn overflow_handler(gui: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new("os_overflow_handler", 1);
    let ptrs = f.param(0);
    let rec = load(&mut f, ptrs, 0); // ExceptionPointers->ExceptionRecord
    let code = load(&mut f, rec, 0); // ExceptionRecord->ExceptionCode, a DWORD
    let code = dword(&mut f, code);
    let (fatal, pass) = (f.block(), f.block());
    for c in [0xC000_00FD, 0xC000_0005] {
        let (next, c) = (f.block(), k(&mut f, c));
        let hit = cmp(&mut f, Cond::E, code, c);
        f.push(Branch(hit, fatal, next));
        f.switch_to(next);
    }
    f.push(Jump(pass));
    f.switch_to(fatal);
    if gui {
        let (at, c32, c, ours) = (load(&mut f, rec, 16), k(&mut f, 32), k(&mut f, 0xC000_0005), f.block()); // ExceptionAddress
        let high = bin(&mut f, BinOp::Shr, at, c32);
        let zero = k(&mut f, 0);
        let high = cmp(&mut f, Cond::Ne, high, zero);
        let access = cmp(&mut f, Cond::E, code, c);
        let handled = bin(&mut f, BinOp::And, high, access);
        f.push(Branch(handled, pass, ours));
        f.switch_to(ours);
    }
    if threaded {
        f.push(Call(None, "rt_panic_enter".into(), vec![]));
    }
    let (fd, msg, me, c) = (k(&mut f, 2), data(&mut f, "msg_stack_overflow"), k(&mut f, -1), k(&mut f, 101));
    f.push(Call(None, "rt_write".into(), vec![fd, msg]));
    // TerminateProcess(GetCurrentProcess(), 101): unlike ExitProcess it runs no DLL detach code on the exhausted stack
    f.push(CallImport(None, K32, "TerminateProcess", vec![me, c]));
    f.push(Trap); // never returns
    f.switch_to(pass);
    let zero = k(&mut f, 0);
    f.push(Ret(Some(zero)));
    let mut f = f.finish();
    f.abi = Abi::Win64;
    f
}

/// os_init(): UTF-8 console input and output, 64 KiB of stack kept for the overflow handler, the handler itself;
/// when `threaded`, allocate a TLS slot and initialize main's ThreadState first.
fn os_init(threaded: bool) -> Func {
    let mut f = FnBuilder::new("os_init", 0);
    if threaded {
        let raw_key = imp(&mut f, "TlsAlloc", vec![]);
        let key = dword(&mut f, raw_key);
        let (bad_k, ok_k, m1) = (f.block(), f.block(), k(&mut f, 0xffff_ffff));
        let is_bad = cmp(&mut f, Cond::E, key, m1);
        f.push(Branch(is_bad, bad_k, ok_k));
        f.switch_to(bad_k);
        let c101 = k(&mut f, 101);
        f.push(CallImport(None, K32, "ExitProcess", vec![c101]));
        f.push(Trap);
        f.switch_to(ok_k);
        let ka = data(&mut f, "os_tls_key");
        f.push(Store(ka, 0, key));
        let pg = k(&mut f, TLS_PAGE);
        let tls = call(&mut f, "os_alloc", vec![pg]);
        let (bad_t, ok_t, zero) = (f.block(), f.block(), k(&mut f, 0));
        let no_t = cmp(&mut f, Cond::E, tls, zero);
        f.push(Branch(no_t, bad_t, ok_t));
        f.switch_to(bad_t);
        f.push(CallImport(None, K32, "ExitProcess", vec![c101]));
        f.push(Trap);
        f.switch_to(ok_t);
        f.push(Store(tls, TLS_SELF, tls));
        let one = k(&mut f, 1);
        f.push(Store(tls, TLS_IS_MAIN, one));
        f.push(CallImport(None, K32, "TlsSetValue", vec![key, tls]));
    }
    let utf8 = k(&mut f, 65001);
    f.push(CallImport(None, K32, "SetConsoleOutputCP", vec![utf8]));
    f.push(CallImport(None, K32, "SetConsoleCP", vec![utf8]));
    let g = rt_slot(&mut f, threaded, "os_win_guarantee", TLS_OS_GUARANTEE);
    let size = k(&mut f, 65536);
    f.push(Store(g, 0, size)); // a ULONG in/out parameter
    f.push(CallImport(None, K32, "SetThreadStackGuarantee", vec![g]));
    let (first, h) = (k(&mut f, 1), f.vreg());
    f.push(AddrFunc(h, "os_overflow_handler".into()));
    f.push(CallImport(None, K32, "AddVectoredExceptionHandler", vec![first, h]));
    f.push(Ret(None));
    f.finish()
}

/// rt_utf8_to_utf16(cpath) -> new NUL-terminated UTF-16LE copy (rt_mem_alloc block, caller frees), or 0 when
/// cpath is not valid UTF-8 (stray or missing continuation bytes, overlong forms, surrogates, past U+10FFFF).
/// Target-independent IR: each input byte yields at most one UTF-16 unit, so 2 * (len + 1) bytes suffice.
pub fn rt_utf8_to_utf16() -> Func {
    let mut f = FnBuilder::new("rt_utf8_to_utf16", 1);
    let s = f.param(0);
    let (zero, one, two) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 2));
    let (n, len_head, len_step, conv) = (f.vreg(), f.block(), f.block(), f.block());
    f.push(Copy(n, zero));
    f.push(Jump(len_head));
    f.switch_to(len_head);
    let (a, c) = (bin(&mut f, BinOp::Add, s, n), f.vreg());
    f.push(Load8(c, a, 0));
    f.push(Branch(c, len_step, conv));
    f.switch_to(len_step);
    f.push(Bin(BinOp::Add, n, n, one));
    f.push(Jump(len_head));

    f.switch_to(conv);
    let n1 = bin(&mut f, BinOp::Add, n, one);
    let size = bin(&mut f, BinOp::Mul, n1, two);
    let buf = call(&mut f, "rt_mem_alloc", vec![size]);
    let (i, o, cp, more, least) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
    f.push(Copy(i, zero));
    f.push(Copy(o, buf));
    let (head, lead, cont, cont_body, check, emit, pair, done, bad) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let (a, c) = (bin(&mut f, BinOp::Add, s, i), f.vreg());
    f.push(Load8(c, a, 0));
    f.push(Branch(c, lead, done));

    // lead byte: below `limit` it starts a sequence of `cont` more bytes, value bits `mask`, smallest value `lo`
    f.switch_to(lead);
    f.push(Bin(BinOp::Add, i, i, one));
    for (limit, seq) in [(0x80, Some((0x7f, 0, 0))), (0xc2, None), (0xe0, Some((0x1f, 1, 0x80))), (0xf0, Some((0x0f, 2, 0x800))), (0xf5, Some((0x07, 3, 0x10000)))] {
        let (hit, next, l) = (f.block(), f.block(), k(&mut f, limit));
        let below = cmp(&mut f, Cond::L, c, l);
        f.push(Branch(below, hit, next));
        f.switch_to(hit);
        match seq {
            None => f.push(Jump(bad)), // continuation byte, or C0/C1 (always overlong)
            Some((mask, count, lo)) => {
                let (m, cnt, l) = (k(&mut f, mask), k(&mut f, count), k(&mut f, lo));
                f.push(Bin(BinOp::And, cp, c, m));
                f.push(Copy(more, cnt));
                f.push(Copy(least, l));
                f.push(Jump(cont));
            }
        }
        f.switch_to(next);
    }
    f.push(Jump(bad));

    // continuation bytes are 10xxxxxx; the NUL terminator is not, so a cut-off sequence fails here
    f.switch_to(cont);
    f.push(Branch(more, cont_body, check));
    f.switch_to(cont_body);
    let (a, b) = (bin(&mut f, BinOp::Add, s, i), f.vreg());
    f.push(Load8(b, a, 0));
    let (top, tag, six, low6) = (k(&mut f, 0xc0), k(&mut f, 0x80), k(&mut f, 6), k(&mut f, 0x3f));
    let t = bin(&mut f, BinOp::And, b, top);
    let cont_ok = f.block();
    let is_cont = cmp(&mut f, Cond::E, t, tag);
    f.push(Branch(is_cont, cont_ok, bad));
    f.switch_to(cont_ok);
    let bits = bin(&mut f, BinOp::And, b, low6);
    f.push(Bin(BinOp::Shl, cp, cp, six));
    f.push(Bin(BinOp::Or, cp, cp, bits));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Bin(BinOp::Sub, more, more, one));
    f.push(Jump(cont));

    f.switch_to(check);
    let (ok1, ok2, ok3) = (f.block(), f.block(), f.block());
    let overlong = cmp(&mut f, Cond::L, cp, least);
    f.push(Branch(overlong, bad, ok1));
    f.switch_to(ok1);
    let (sur_lo, sur_hi, max) = (k(&mut f, 0xd800), k(&mut f, 0xe000), k(&mut f, 0x10ffff));
    let (ge, lt) = (cmp(&mut f, Cond::Ge, cp, sur_lo), cmp(&mut f, Cond::L, cp, sur_hi));
    let surrogate = bin(&mut f, BinOp::And, ge, lt);
    f.push(Branch(surrogate, bad, ok2));
    f.switch_to(ok2);
    let big = cmp(&mut f, Cond::G, cp, max);
    f.push(Branch(big, bad, ok3));
    f.switch_to(ok3);
    let plane1 = k(&mut f, 0x10000);
    let astral = cmp(&mut f, Cond::Ge, cp, plane1);
    f.push(Branch(astral, pair, emit));

    f.switch_to(emit);
    store16(&mut f, o, 0, cp);
    f.push(Bin(BinOp::Add, o, o, two));
    f.push(Jump(head));

    f.switch_to(pair);
    let (ten, hi_tag, lo_tag, low10) = (k(&mut f, 10), k(&mut f, 0xd800), k(&mut f, 0xdc00), k(&mut f, 0x3ff));
    let v = bin(&mut f, BinOp::Sub, cp, plane1);
    let h = bin(&mut f, BinOp::Shr, v, ten);
    let h = bin(&mut f, BinOp::Or, h, hi_tag);
    let l = bin(&mut f, BinOp::And, v, low10);
    let l = bin(&mut f, BinOp::Or, l, lo_tag);
    store16(&mut f, o, 0, h);
    store16(&mut f, o, 2, l);
    let four = k(&mut f, 4);
    f.push(Bin(BinOp::Add, o, o, four));
    f.push(Jump(head));

    f.switch_to(done);
    store16(&mut f, o, 0, zero);
    f.push(Ret(Some(buf)));
    f.switch_to(bad);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Ret(Some(zero)));
    f.finish()
}

/// [base + off], 16 bits little-endian.
fn load16(f: &mut FnBuilder, base: V, off: i32) -> V {
    let (lo, hi, eight) = (f.vreg(), f.vreg(), k(f, 8));
    f.push(Load8(lo, base, off));
    f.push(Load8(hi, base, off + 1));
    let hi = bin(f, BinOp::Shl, hi, eight);
    bin(f, BinOp::Or, lo, hi)
}

/// [base + off] = low 16 bits of v, little-endian.
fn store16(f: &mut FnBuilder, base: V, off: i32, v: V) {
    let eight = k(f, 8);
    let hi = bin(f, BinOp::Shr, v, eight);
    f.push(Store8(base, off, v));
    f.push(Store8(base, off + 1, hi));
}

fn os_exit_now() -> Func {
    let mut f = FnBuilder::new("os_exit_now", 1);
    let c = f.param(0);
    f.push(CallImport(None, K32, "ExitProcess", vec![c]));
    f.push(Ret(None));
    f.finish()
}

fn os_thread_id() -> Func {
    let mut f = FnBuilder::new("os_thread_id", 0);
    let raw = imp(&mut f, "GetCurrentThreadId", vec![]);
    let id = dword(&mut f, raw);
    f.push(Ret(Some(id)));
    f.finish()
}

fn os_sleep_forever() -> Func {
    let mut f = FnBuilder::new("os_sleep_forever", 0);
    let inf = k(&mut f, 0xffff_ffff);
    f.push(CallImport(None, K32, "Sleep", vec![inf]));
    f.push(Ret(None));
    f.finish()
}

fn os_tls_get() -> Func {
    let mut f = FnBuilder::new("os_tls_get", 0);
    let ka = data(&mut f, "os_tls_key");
    let key = load(&mut f, ka, 0);
    let r = imp(&mut f, "TlsGetValue", vec![key]);
    f.push(Ret(Some(r)));
    f.finish()
}

fn win_lock(name: &str, sym: &'static str) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let m = f.param(0);
    f.push(CallImport(None, K32, sym, vec![m]));
    f.push(Ret(None));
    f.finish()
}

fn os_cond_wait() -> Func {
    let mut f = FnBuilder::new("os_cond_wait", 2);
    let (cv, m, inf, zero) = (f.param(0), f.param(1), k(&mut f, 0xffff_ffff), k(&mut f, 0));
    f.push(CallImport(None, K32, "SleepConditionVariableSRW", vec![cv, m, inf, zero]));
    f.push(Ret(None));
    f.finish()
}

fn os_win_trampoline() -> Func {
    let mut f = FnBuilder::new("os_win_trampoline", 1);
    let sa = f.param(0);
    let (entry, arg, tls) = (load(&mut f, sa, 0), load(&mut f, sa, 8), load(&mut f, sa, 16));
    let ka = data(&mut f, "os_tls_key");
    let key = load(&mut f, ka, 0);
    f.push(CallImport(None, K32, "TlsSetValue", vec![key, tls]));
    f.push(Call(None, "rt_mem_free".into(), vec![sa]));
    let (off_g, size) = (k(&mut f, TLS_OS_GUARANTEE as i64), k(&mut f, 65536));
    let g = bin(&mut f, BinOp::Add, tls, off_g);
    f.push(Store(g, 0, size));
    f.push(CallImport(None, K32, "SetThreadStackGuarantee", vec![g]));
    f.push(CallInd(None, entry, vec![arg]));
    let zero = k(&mut f, 0);
    let key2 = load(&mut f, ka, 0);
    f.push(CallImport(None, K32, "TlsSetValue", vec![key2, zero]));
    f.push(Call(None, "rt_thread_finish".into(), vec![tls]));
    f.push(Ret(Some(zero)));
    let mut f = f.finish();
    f.abi = Abi::Win64;
    f
}

fn win_thread_spawn() -> Func {
    let mut f = FnBuilder::new("os_thread_spawn", 2);
    let (entry, arg) = (f.param(0), f.param(1));
    let tls = call(&mut f, "rt_tls_acquire", vec![]);
    let (sz24, zero) = (k(&mut f, 24), k(&mut f, 0));
    let sa = call(&mut f, "rt_mem_alloc", vec![sz24]);
    f.push(Store(sa, 0, entry));
    f.push(Store(sa, 8, arg));
    f.push(Store(sa, 16, tls));
    f.push(Call(None, "rt_thread_inc_active".into(), vec![]));
    let tramp = f.vreg();
    f.push(AddrFunc(tramp, "os_win_trampoline".into()));
    let h = imp(&mut f, "CreateThread", vec![zero, zero, tramp, sa, zero, zero]);
    let (bad, ok) = (f.block(), f.block());
    f.push(Branch(h, ok, bad));
    f.switch_to(bad);
    f.push(Call(None, "rt_thread_finish".into(), vec![tls]));
    f.push(Call(None, "rt_mem_free".into(), vec![sa]));
    f.push(Ret(Some(zero)));
    f.switch_to(ok);
    f.push(Ret(Some(h)));
    f.finish()
}

fn win_thread_join() -> Func {
    let mut f = FnBuilder::new("os_thread_join", 1);
    let (h, inf) = (f.param(0), k(&mut f, 0xffff_ffff));
    f.push(CallImport(None, K32, "WaitForSingleObject", vec![h, inf]));
    f.push(CallImport(None, K32, "CloseHandle", vec![h]));
    f.push(Ret(None));
    f.finish()
}

fn win_thread_detach() -> Func {
    let mut f = FnBuilder::new("os_thread_detach", 1);
    let h = f.param(0);
    f.push(CallImport(None, K32, "CloseHandle", vec![h]));
    f.push(Ret(None));
    f.finish()
}

fn win_reap_threads() -> Func {
    let mut f = FnBuilder::new("os_reap_threads", 1);
    f.push(Ret(None));
    f.finish()
}

/// The i64 that kernel32 function `sym` writes through its only parameter (a FILETIME or a LARGE_INTEGER).
/// Its BOOL result is not looked at: these calls cannot fail.
fn out64(f: &mut FnBuilder, sym: &'static str) -> V {
    let size = k(f, 8);
    let p = call(f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, K32, sym, vec![p]));
    let v = load(f, p, 0);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    v
}

/// rt_time_now(loc) -> seconds since 1970 as a float, from a FILETIME: units of 100 ns since 1601.
fn rt_time_now() -> Func {
    let mut f = FnBuilder::new("rt_time_now", 1);
    let (t, epoch, unit) = (out64(&mut f, "GetSystemTimePreciseAsFileTime"), k(&mut f, 116_444_736_000_000_000), k(&mut f, 10_000_000));
    let t = bin(&mut f, BinOp::Sub, t, epoch);
    let (sec, rest) = (f.vreg(), f.vreg());
    f.push(Div(sec, t, unit));
    f.push(Rem(rest, t, unit));
    let r = fraction(&mut f, sec, rest, 1e7);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_time_ticks(loc) -> milliseconds since the start of the PC. Whole seconds and the rest are converted apart:
/// count * 1000 overflows within weeks where the counter runs at the processor's speed.
fn rt_time_ticks() -> Func {
    let mut f = FnBuilder::new("rt_time_ticks", 1);
    let (count, per_sec) = (out64(&mut f, "QueryPerformanceCounter"), out64(&mut f, "QueryPerformanceFrequency"));
    let (sec, rest, ms, thousand) = (f.vreg(), f.vreg(), f.vreg(), k(&mut f, 1000));
    f.push(Div(sec, count, per_sec));
    f.push(Rem(rest, count, per_sec));
    let (whole, rest) = (bin(&mut f, BinOp::Mul, sec, thousand), bin(&mut f, BinOp::Mul, rest, thousand));
    f.push(Div(ms, rest, per_sec));
    let r = bin(&mut f, BinOp::Add, whole, ms);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_time_sleep(ms, loc): Sleep takes a DWORD and 0xffffffff means forever, so a long wait is several calls.
fn rt_time_sleep() -> Func {
    let mut f = FnBuilder::new("rt_time_sleep", 2);
    let (left, zero) = (f.param(0), k(&mut f, 0));
    let (head, wait, done) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::G, left, zero);
    f.push(Branch(more, wait, done));
    f.switch_to(wait);
    let ms = min(&mut f, left, 1 << 30);
    f.push(CallImport(None, K32, "Sleep", vec![ms]));
    f.push(Bin(BinOp::Sub, left, left, ms));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// os_random_seed() -> 64 bits from Windows' random generator, or the performance counter if that fails.
/// BCryptGenRandom(no handle, buffer, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG); kernel32 has no such function.
fn os_random_seed() -> Func {
    let mut f = FnBuilder::new("os_random_seed", 0);
    let (zero, eight, system) = (k(&mut f, 0), k(&mut f, 8), k(&mut f, 2));
    let p = call(&mut f, "rt_mem_alloc", vec![eight]);
    f.push(CallImport(None, K32, "QueryPerformanceCounter", vec![p]));
    f.push(CallImport(None, "bcrypt.dll", "BCryptGenRandom", vec![zero, p, eight, system]));
    let v = load(&mut f, p, 0);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Ret(Some(v)));
    f.finish()
}

/// os_win_str(w) -> new str from a NUL-terminated UTF-16 string.
fn os_win_str() -> Func {
    let mut f = FnBuilder::new("os_win_str", 1);
    let (w, utf8, zero, all, one) = (f.param(0), k(&mut f, 65001), k(&mut f, 0), k(&mut f, -1), k(&mut f, 1));
    let size = imp(&mut f, "WideCharToMultiByte", vec![utf8, zero, w, all, zero, zero, zero, zero]);
    let size = dword(&mut f, size); // the NUL included
    let s = str_new(&mut f, size);
    let dst = bytes(&mut f, s);
    f.push(CallImport(None, K32, "WideCharToMultiByte", vec![utf8, zero, w, all, dst, size, zero, zero]));
    let len = bin(&mut f, BinOp::Sub, size, one);
    f.push(Store(s, 16, len));
    f.push(Ret(Some(s)));
    f.finish()
}

/// rt_os_args(loc) -> list[str]: the command line split by Windows' own rules, without the program name.
fn rt_os_args() -> Func {
    let mut f = FnBuilder::new("rt_os_args", 1);
    let (zero, one, three, size) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 3), k(&mut f, 8));
    let list = call(&mut f, "rt_list_new", vec![zero, one]);
    let (line, count) = (imp(&mut f, "GetCommandLineW", vec![]), call(&mut f, "rt_mem_alloc", vec![size]));
    f.push(Store(count, 0, zero)); // stays 0 if the call fails
    let argv = f.vreg();
    f.push(CallImport(Some(argv), "shell32.dll", "CommandLineToArgvW", vec![line, count]));
    let (n, i) = (f.vreg(), f.vreg());
    f.push(Load32(n, count, 0)); // an int
    f.push(Call(None, "rt_mem_free".into(), vec![count]));
    f.push(Copy(i, one));
    let (head, body, done) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, n);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let off = bin(&mut f, BinOp::Shl, i, three);
    let at = bin(&mut f, BinOp::Add, argv, off);
    let w = load(&mut f, at, 0);
    let s = call(&mut f, "os_win_str", vec![w]);
    f.push(Call(None, "rt_list_push".into(), vec![list, s]));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(CallImport(None, K32, "LocalFree", vec![argv]));
    f.push(Ret(Some(list)));
    f.finish()
}

/// rt_os_env(name, loc) -> `str?`. Asked for the size first: 0 is "not set", an empty value has size 1 (its NUL).
fn rt_os_env() -> Func {
    let mut f = FnBuilder::new("rt_os_env", 2);
    let (name, zero, one, none) = (f.param(0), k(&mut f, 0), k(&mut f, 1), data(&mut f, "opt_none"));
    let p = call(&mut f, "rt_fs_cpath", vec![name]);
    ret_if(&mut f, Cond::L, p, zero, none); // a NUL in the name
    let w = call(&mut f, "rt_utf8_to_utf16", vec![p]);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    ret_if(&mut f, Cond::E, w, zero, none);
    let size = imp(&mut f, "GetEnvironmentVariableW", vec![w, zero, zero]);
    let size = dword(&mut f, size);
    let (set, unset) = (f.block(), f.block());
    f.push(Branch(size, set, unset));
    f.switch_to(unset);
    f.push(Call(None, "rt_mem_free".into(), vec![w]));
    f.push(Ret(Some(none)));
    f.switch_to(set);
    let units = bin(&mut f, BinOp::Shl, size, one);
    let value = call(&mut f, "rt_mem_alloc", vec![units]);
    store16(&mut f, value, 0, zero);
    f.push(CallImport(None, K32, "GetEnvironmentVariableW", vec![w, value, size]));
    f.push(Call(None, "rt_mem_free".into(), vec![w]));
    let s = call(&mut f, "os_win_str", vec![value]);
    f.push(Call(None, "rt_mem_free".into(), vec![value]));
    let r = result(&mut f, 1, s);
    f.push(Ret(Some(r)));
    f.finish()
}

/// The Win32 calls behind `time`, `random` and `os` (see sys.rs).
pub fn add_std_os(m: &mut Module) {
    m.funcs.extend([rt_time_now(), rt_time_ticks(), rt_time_sleep(), os_random_seed(), os_win_str(), rt_os_args(), rt_os_env()]);
}

/// Size of WIN32_FIND_DATAW and the place of its cFileName.
const FIND_DATA: i64 = 592;
const FIND_NAME: i64 = 44;

/// os_list(cpath, len, list) -> 0 or -errno: adds the names in the folder to the list; -20 (ENOTDIR) for a file.
fn os_list() -> Func {
    let mut f = FnBuilder::new("os_list", 3);
    let (path, len, list, zero, one, einval) = (f.param(0), f.param(1), f.param(2), k(&mut f, 0), k(&mut f, 1), k(&mut f, -22));
    let p = call(&mut f, "rt_utf8_to_utf16", vec![path]);
    ret_if(&mut f, Cond::E, p, zero, einval);
    let a = imp(&mut f, "GetFileAttributesW", vec![p]);
    let (a, missing) = (dword(&mut f, a), k(&mut f, 0xffff_ffff));
    let (gone, found, r) = (f.block(), f.block(), f.vreg());
    let no = cmp(&mut f, Cond::E, a, missing);
    f.push(Copy(r, zero));
    f.push(Branch(no, gone, found));
    f.switch_to(gone);
    f.push(Call(Some(r), "os_win_error".into(), vec![])); // before rt_mem_free, which may call VirtualFree
    f.push(Jump(found));
    f.switch_to(found);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    ret_if(&mut f, Cond::L, r, zero, r);
    let (dir_bit, enotdir) = (k(&mut f, 0x10), k(&mut f, -20));
    let dir = bin(&mut f, BinOp::And, a, dir_bit);
    ret_if(&mut f, Cond::E, dir, zero, enotdir);

    // `path\*`, but `path*` after a separator, and after `C:`, which is the current folder of that drive. The path is not empty.
    let extra = k(&mut f, 3);
    let size = bin(&mut f, BinOp::Add, len, extra);
    let pat = call(&mut f, "rt_mem_alloc", vec![size]); // zeroed
    f.push(Call(None, "rt_memcpy".into(), vec![pat, path, len]));
    let (end, last, sep) = (bin(&mut f, BinOp::Add, pat, len), f.vreg(), k(&mut f, b'\\' as i64));
    f.push(Load8(last, end, -1));
    let (add, star) = (f.block(), f.block());
    for ch in *b"\\/:" {
        let (next, ch) = (f.block(), k(&mut f, ch as i64));
        let is = cmp(&mut f, Cond::E, last, ch);
        f.push(Branch(is, star, next));
        f.switch_to(next);
    }
    f.push(Jump(add));
    f.switch_to(add);
    f.push(Store8(end, 0, sep));
    f.push(Bin(BinOp::Add, end, end, one));
    f.push(Jump(star));
    f.switch_to(star);
    let ch = k(&mut f, b'*' as i64);
    f.push(Store8(end, 0, ch));
    let p = call(&mut f, "rt_utf8_to_utf16", vec![pat]);
    f.push(Call(None, "rt_mem_free".into(), vec![pat]));

    let size = k(&mut f, FIND_DATA);
    let info = call(&mut f, "rt_mem_alloc", vec![size]);
    let (h, invalid) = (imp(&mut f, "FindFirstFileW", vec![p, info]), k(&mut f, -1));
    let (bad, entry, out) = (f.block(), f.block(), f.block());
    let failed = cmp(&mut f, Cond::E, h, invalid);
    f.push(Branch(failed, bad, entry));
    f.switch_to(bad);
    f.push(Call(Some(r), "os_win_error".into(), vec![]));
    f.push(Jump(out));
    f.switch_to(entry);
    let at = k(&mut f, FIND_NAME);
    let name = bin(&mut f, BinOp::Add, info, at);
    let s = call(&mut f, "os_win_str", vec![name]);
    f.push(Call(None, "rt_fs_add_name".into(), vec![list, s]));
    let next = imp(&mut f, "FindNextFileW", vec![h, info]);
    let next = dword(&mut f, next);
    let end = f.block();
    f.push(Branch(next, entry, end));
    f.switch_to(end);
    f.push(Call(Some(r), "os_win_error".into(), vec![])); // before FindClose
    f.push(CallImport(None, K32, "FindClose", vec![h]));
    f.push(Jump(out));
    f.switch_to(out);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Call(None, "rt_mem_free".into(), vec![info]));
    // The end: ERROR_NO_MORE_FILES, or ERROR_FILE_NOT_FOUND for the root of an empty drive, which has no `.`
    for code in [-1018, -2] {
        let code = k(&mut f, code);
        ret_if(&mut f, Cond::E, r, code, zero);
    }
    f.push(Ret(Some(r)));
    f.finish()
}

/// `os_list` and, unless a std module brought it, the string conversion it needs.
pub fn add_os_list(m: &mut Module) {
    m.funcs.push(os_list());
    if !m.funcs.iter().any(|f| f.name == "os_win_str") { m.funcs.push(os_win_str()); }
}

pub fn add_os_windows(m: &mut Module, gui: bool, threaded: bool) {
    m.funcs.extend([
        os_write(threaded),
        os_read(threaded),
        os_exit(),
        os_alloc(),
        os_free(),
        os_open("os_open_read", 0x8000_0000, 3),   // GENERIC_READ, OPEN_EXISTING
        os_open("os_open_write", 0x4000_0000, 2),  // GENERIC_WRITE, CREATE_ALWAYS
        os_open("os_open_append", 4, 4),           // FILE_APPEND_DATA alone: every write goes to the end; OPEN_ALWAYS
        os_delete(),
        os_make_dir(),
        os_rename(),
        os_is_dir(),
        os_close(),
        os_exists(),
        os_init(threaded),
        overflow_handler(gui, threaded),
        os_win_error(),
        os_win_handle(),
        rt_utf8_to_utf16(),
    ]);
    add_console_input(m);
    if threaded {
        m.funcs.extend([
            os_exit_now(),
            os_thread_id(),
            os_sleep_forever(),
            os_tls_get(),
            win_lock("os_mutex_lock", "AcquireSRWLockExclusive"),
            win_lock("os_mutex_unlock", "ReleaseSRWLockExclusive"),
            os_cond_wait(),
            win_lock("os_cond_signal", "WakeConditionVariable"),
            win_lock("os_cond_broadcast", "WakeAllConditionVariable"),
            os_win_trampoline(),
            win_thread_spawn(),
            win_thread_join(),
            win_thread_detach(),
            win_reap_threads(),
        ]);
        m.data.push(("os_tls_key".into(), 8));
    } else {
        m.data.push(("os_win_count".into(), 8));
        m.data.push(("os_win_guarantee".into(), 8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// WIN32_FIND_DATAW as declared in minwinbase.h.
    #[repr(C)]
    struct FindData { attributes: u32, created: [u32; 2], accessed: [u32; 2], written: [u32; 2], size_high: u32, size_low: u32,
        reserved0: u32, reserved1: u32, file_name: [u16; 260], alternate: [u16; 14] }

    #[test]
    fn find_data_layout() {
        assert_eq!((FIND_DATA as usize, FIND_NAME as usize), (size_of::<FindData>(), offset_of!(FindData, file_name)));
    }
}
