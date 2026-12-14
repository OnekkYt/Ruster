//! OS layer, Windows x64: the same `os_*` functions as os_linux.rs, through kernel32.dll imports only.
//! Contract (both targets): fd 0/1/2 are stdin/stdout/stderr, any other fd is a file HANDLE from os_open_*
//! (real handles are small positive multiples of 4, so never 0-2 or negative); results are a count/fd or a
//! negative Linux errno, so fs.rs prints the same messages everywhere. GetLastError is translated:
//! ERROR_FILE_NOT_FOUND(2)/ERROR_PATH_NOT_FOUND(3) -> -2, ERROR_ACCESS_DENIED(5) -> -13,
//! ERROR_FILENAME_EXCED_RANGE(206) -> -36, ERROR_INVALID_NAME(123) -> -22, ERROR_DIRECTORY(267) -> -21,
//! opening a directory -> -21, invalid UTF-8 in a path -> -22, any other code -> -(1000 + code) (`error <n>`).
//! `cpath` is a NUL-terminated UTF-8 buffer, converted to UTF-16 for the `...W` calls.
//! BOOL/DWORD results leave rax's upper 32 bits undefined: every one is masked before use.
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, data, k, load};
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
fn dword(f: &mut FnBuilder, v: V) -> V {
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
    for (code, errno) in [(2, 2), (3, 2), (5, 13), (206, 36), (123, 22), (267, 21)] {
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
fn os_write() -> Func {
    let mut f = FnBuilder::new("os_write", 3);
    let (fd, buf, n) = (f.param(0), f.param(1), f.param(2));
    let h = call(&mut f, "os_win_handle", vec![fd]);
    let (done, zero, head) = (f.vreg(), k(&mut f, 0), f.block());
    f.push(Copy(done, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let left = bin(&mut f, BinOp::Sub, n, done);
    ret_if(&mut f, Cond::Le, left, zero, done);
    let (chunk, at, cnt) = (min(&mut f, left, MAX_IO), bin(&mut f, BinOp::Add, buf, done), data(&mut f, "os_win_count"));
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
    ret_if(&mut f, Cond::E, w, zero, done); // no progress: report what got through rather than spin
    f.push(Bin(BinOp::Add, done, done, w));
    f.push(Jump(head));
    f.finish()
}

/// os_read(fd, buf, n) -> bytes read (0 = end of input), or -errno. A closed pipe is end of input.
fn os_read() -> Func {
    let mut f = FnBuilder::new("os_read", 3);
    let (fd, buf, n) = (f.param(0), f.param(1), f.param(2));
    let h = call(&mut f, "os_win_handle", vec![fd]);
    let (zero, chunk, cnt) = (k(&mut f, 0), min(&mut f, n, MAX_IO), data(&mut f, "os_win_count"));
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

/// `name`(cpath) -> HANDLE or -errno: CreateFileW(path16, access, share all, NULL, disposition, FILE_ATTRIBUTE_NORMAL, NULL).
/// CreateFileW on a directory fails with ERROR_ACCESS_DENIED, so directories are caught first, as Linux's EISDIR.
fn os_open(name: &str, access: i64, disposition: i64) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let path = f.param(0);
    let p = call(&mut f, "rt_utf8_to_utf16", vec![path]);
    let (zero, einval) = (k(&mut f, 0), k(&mut f, -22));
    ret_if(&mut f, Cond::E, p, zero, einval);
    let a = imp(&mut f, "GetFileAttributesW", vec![p]);
    let a = dword(&mut f, a);
    let (dir_bit, none) = (k(&mut f, 0x10), k(&mut f, 0xffff_ffff));
    let isdir = bin(&mut f, BinOp::And, a, dir_bit);
    let (exists, dir, create) = (f.block(), f.block(), f.block());
    let found = cmp(&mut f, Cond::Ne, a, none);
    f.push(Branch(found, exists, create));
    f.switch_to(exists);
    f.push(Branch(isdir, dir, create));
    f.switch_to(dir);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let eisdir = k(&mut f, -21);
    f.push(Ret(Some(eisdir)));
    f.switch_to(create);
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
/// passed on (EXCEPTION_CONTINUE_SEARCH = 0).
/// shortcut: every access violation is reported as stack overflow, as on Linux; tell them apart if compiler bugs start hiding behind it.
fn overflow_handler() -> Func {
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

/// os_init(): UTF-8 console input and output, 64 KiB of stack kept for the overflow handler, the handler itself.
fn os_init() -> Func {
    let mut f = FnBuilder::new("os_init", 0);
    let utf8 = k(&mut f, 65001);
    f.push(CallImport(None, K32, "SetConsoleOutputCP", vec![utf8]));
    f.push(CallImport(None, K32, "SetConsoleCP", vec![utf8]));
    let (g, size) = (data(&mut f, "os_win_guarantee"), k(&mut f, 65536));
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

/// [base + off] = low 16 bits of v, little-endian.
fn store16(f: &mut FnBuilder, base: V, off: i32, v: V) {
    let eight = k(f, 8);
    let hi = bin(f, BinOp::Shr, v, eight);
    f.push(Store8(base, off, v));
    f.push(Store8(base, off + 1, hi));
}

pub fn add_os_windows(m: &mut Module) {
    m.funcs.extend([
        os_write(),
        os_read(),
        os_exit(),
        os_alloc(),
        os_free(),
        os_open("os_open_read", 0x8000_0000, 3),   // GENERIC_READ, OPEN_EXISTING
        os_open("os_open_write", 0x4000_0000, 2),  // GENERIC_WRITE, CREATE_ALWAYS
        os_close(),
        os_exists(),
        os_init(),
        overflow_handler(),
        os_win_error(),
        os_win_handle(),
        rt_utf8_to_utf16(),
    ]);
    m.data.push(("os_win_count".into(), 8));
    m.data.push(("os_win_guarantee".into(), 8));
}
