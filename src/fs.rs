//! `fs` and `io` std modules: the checker signatures and the runtime (IR) behind them.
//! shortcut: file contents are not UTF-8 validated, add validation if strings gain character-level operations.
use crate::codegen::Target;
use crate::ir::{BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, bytes, call, cmp, data, k, load, lp, str_new};
use crate::types::Type;
use crate::x86::Cond;

/// Every name `signature` knows, for typo suggestions.
pub const FNS: &[&str] = &["fs.read", "fs.write", "fs.exists", "fs.append", "fs.delete", "fs.list", "fs.make_dir", "fs.is_dir", "fs.rename", "io.read_line", "io.write"];

/// Parameter and result types of std function `name` (`fs.read`, ...), if it is one.
pub fn signature(name: &str) -> Option<(Vec<Type>, Type)> {
    let opt = |t| Type::Option(Box::new(t));
    Some(match name {
        "fs.read" => (vec![Type::Str], Type::Result(Box::new(Type::Str))),
        "fs.write" | "fs.append" | "fs.rename" => (vec![Type::Str, Type::Str], Type::Result(Box::new(Type::Void))),
        "fs.delete" | "fs.make_dir" => (vec![Type::Str], Type::Result(Box::new(Type::Void))),
        "fs.list" => (vec![Type::Str], Type::Result(Box::new(Type::List(Box::new(Type::Str))))),
        "fs.exists" | "fs.is_dir" => (vec![Type::Str], Type::Bool),
        "io.read_line" => (vec![], opt(Type::Str)),
        "io.write" => (vec![Type::Str], Type::Void),
        _ => return None,
    })
}

const IO_BUF: i64 = 4096;

fn close(f: &mut FnBuilder, fd: V) {
    call(f, "os_close", vec![fd]);
}

/// New result object `tag` holding owned `payload`.
pub(crate) fn result(f: &mut FnBuilder, tag: i64, payload: V) -> V {
    let (size, drop, t) = (k(f, 32), f.vreg(), k(f, tag));
    f.push(AddrFunc(drop, "rt_drop_payload".into()));
    let o = call(f, "rt_alloc", vec![size, drop]);
    f.push(Store(o, 16, t));
    f.push(Store(o, 24, payload));
    o
}

/// New `err` result with the message `msg` (a str, moves in).
pub(crate) fn err_result(f: &mut FnBuilder, msg: V) -> V {
    let (size, drop) = (k(f, 24), f.vreg());
    f.push(AddrFunc(drop, "rt_error_drop".into()));
    let err = call(f, "rt_alloc", vec![size, drop]);
    f.push(Store(err, 16, msg));
    result(f, 1, err)
}

/// rt_fs_cpath(path) -> new NUL-terminated copy (rt_mem_alloc block, caller frees), or -22 (EINVAL) if the path
/// holds a NUL, or -36 (ENAMETOOLONG) if it is 4096 bytes or longer: Linux's PATH_MAX, checked here so both targets agree.
fn rt_fs_cpath() -> Func {
    let mut f = FnBuilder::new("rt_fs_cpath", 1);
    let s = f.param(0);
    let (len, zero, one) = (load(&mut f, s, 16), k(&mut f, 0), k(&mut f, 1));
    let src = bytes(&mut f, s);
    let (head, body, step, bad, ok) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let i = f.vreg();
    f.push(Copy(i, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, len);
    f.push(Branch(more, body, ok));
    f.switch_to(body);
    let (a, c) = (bin(&mut f, BinOp::Add, src, i), f.vreg());
    f.push(Load8(c, a, 0));
    f.push(Branch(c, step, bad));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(bad);
    let einval = k(&mut f, -22);
    f.push(Ret(Some(einval)));
    f.switch_to(ok);
    let (fits, long, max) = (f.block(), f.block(), k(&mut f, 4096));
    let too_long = cmp(&mut f, Cond::Ge, len, max);
    f.push(Branch(too_long, long, fits));
    f.switch_to(long);
    let enametoolong = k(&mut f, -36);
    f.push(Ret(Some(enametoolong)));
    f.switch_to(fits);
    let n1 = bin(&mut f, BinOp::Add, len, one);
    let buf = call(&mut f, "rt_mem_alloc", vec![n1]);
    f.push(Call(None, "rt_memcpy".into(), vec![buf, src, len]));
    let end = bin(&mut f, BinOp::Add, buf, len);
    f.push(Store8(end, 0, zero));
    f.push(Ret(Some(buf)));
    f.finish()
}

/// rt_fs_fail(path, errno) -> new `err` result with message `<path>: <what happened>`.
fn rt_fs_fail() -> Func {
    let mut f = FnBuilder::new("rt_fs_fail", 2);
    let (path, e) = (f.param(0), f.param(1));
    let msg = f.vreg();
    let known = [(2, "fs_msg_noent"), (13, "fs_msg_acces"), (21, "fs_msg_isdir"), (22, "fs_msg_invalid"), (36, "fs_msg_long")];
    let (other, done) = (f.block(), f.block());
    for (no, sym) in known {
        let (hit, next, c) = (f.block(), f.block(), k(&mut f, no));
        let is = cmp(&mut f, Cond::E, e, c);
        f.push(Branch(is, hit, next));
        f.switch_to(hit);
        let suffix = data(&mut f, sym);
        let m = call(&mut f, "rt_str_concat", vec![path, suffix]);
        f.push(Copy(msg, m));
        f.push(Jump(done));
        f.switch_to(next);
    }
    f.push(Jump(other));
    f.switch_to(other);
    let (pre, num) = (data(&mut f, "fs_msg_err"), call(&mut f, "rt_int_to_str", vec![e]));
    let (m1, m) = (call(&mut f, "rt_str_concat", vec![path, pre]), f.vreg());
    f.push(Call(Some(m), "rt_str_concat".into(), vec![m1, num]));
    f.push(Call(None, "rt_dec".into(), vec![m1]));
    f.push(Call(None, "rt_dec".into(), vec![num]));
    f.push(Copy(msg, m));
    f.push(Jump(done));
    f.switch_to(done);
    let r = err_result(&mut f, msg);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_fs_read(path) -> `str!`: reads to EOF in doubling chunks; a UTF-8 byte order mark is dropped.
fn rt_fs_read() -> Func {
    let mut f = FnBuilder::new("rt_fs_read", 1);
    let path = f.param(0);
    let (open_ok, open_bad, head, grow, rd, fail, eof) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let p = call(&mut f, "rt_fs_cpath", vec![path]);
    let (has_path, no_path, zero) = (f.block(), f.block(), k(&mut f, 0));
    let bad_path = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad_path, no_path, has_path));
    f.switch_to(no_path);
    let e = bin(&mut f, BinOp::Sub, zero, p);
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));
    f.switch_to(has_path);
    let fd = call(&mut f, "os_open_read", vec![p]);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let neg = cmp(&mut f, Cond::L, fd, zero);
    f.push(Branch(neg, open_bad, open_ok));
    f.switch_to(open_bad);
    let e = bin(&mut f, BinOp::Sub, zero, fd);
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));

    f.switch_to(open_ok);
    let (cap, len, init) = (f.vreg(), f.vreg(), k(&mut f, 4096));
    f.push(Copy(cap, init));
    f.push(Copy(len, zero));
    let buf = f.vreg();
    let b0 = call(&mut f, "rt_mem_alloc", vec![init]);
    f.push(Copy(buf, b0));
    f.push(Jump(head));

    f.switch_to(head);
    let full = cmp(&mut f, Cond::E, len, cap);
    f.push(Branch(full, grow, rd));
    f.switch_to(grow);
    let (one, nb) = (k(&mut f, 1), f.vreg());
    let cap2 = bin(&mut f, BinOp::Shl, cap, one);
    f.push(Call(Some(nb), "rt_mem_alloc".into(), vec![cap2]));
    f.push(Call(None, "rt_memcpy".into(), vec![nb, buf, len]));
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Copy(buf, nb));
    f.push(Copy(cap, cap2));
    f.push(Jump(rd));
    f.switch_to(rd);
    let (at, room) = (bin(&mut f, BinOp::Add, buf, len), bin(&mut f, BinOp::Sub, cap, len));
    let n = call(&mut f, "os_read", vec![fd, at, room]);
    let (eintr, chk, more) = (k(&mut f, -4), f.block(), f.block());
    let retry = cmp(&mut f, Cond::E, n, eintr);
    f.push(Branch(retry, head, chk));
    f.switch_to(chk);
    let bad = cmp(&mut f, Cond::L, n, zero);
    let (is_eof, notbad) = (f.block(), f.block());
    f.push(Branch(bad, fail, notbad));
    f.switch_to(notbad);
    let z = cmp(&mut f, Cond::E, n, zero);
    f.push(Branch(z, is_eof, more));
    f.switch_to(more);
    f.push(Bin(BinOp::Add, len, len, n));
    f.push(Jump(head));

    f.switch_to(fail);
    close(&mut f, fd);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    let e = bin(&mut f, BinOp::Sub, zero, n);
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));

    f.switch_to(is_eof);
    f.push(Jump(eof));
    f.switch_to(eof);
    close(&mut f, fd);
    // without a byte order mark (EF BB BF); the buffer has 4096 bytes or more, zeroed
    let (first, mask, bom) = (f.vreg(), k(&mut f, 0xFF_FFFF), k(&mut f, 0xBF_BBEF));
    f.push(Load32(first, buf, 0));
    let first = bin(&mut f, BinOp::And, first, mask);
    let (skip, three) = (cmp(&mut f, Cond::E, first, bom), k(&mut f, 3));
    let skip = bin(&mut f, BinOp::Mul, skip, three);
    let (len, from) = (bin(&mut f, BinOp::Sub, len, skip), bin(&mut f, BinOp::Add, buf, skip));
    let s = str_new(&mut f, len);
    let d = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![d, from, len]));
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    let r = result(&mut f, 0, s);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_fs_write(path, text) -> `!`: create/truncate (0644), write everything. rt_fs_append is the same with another `open`.
fn rt_fs_write(name: &str, open: &str) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (path, text) = (f.param(0), f.param(1));
    let (open_ok, open_bad, head, wr, fail, done) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let p = call(&mut f, "rt_fs_cpath", vec![path]);
    let (has_path, no_path, zero) = (f.block(), f.block(), k(&mut f, 0));
    let bad_path = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad_path, no_path, has_path));
    f.switch_to(no_path);
    let e = bin(&mut f, BinOp::Sub, zero, p);
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));
    f.switch_to(has_path);
    let fd = call(&mut f, open, vec![p]);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let neg = cmp(&mut f, Cond::L, fd, zero);
    f.push(Branch(neg, open_bad, open_ok));
    f.switch_to(open_bad);
    let e = bin(&mut f, BinOp::Sub, zero, fd);
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));

    f.switch_to(open_ok);
    let (len, off, src) = (load(&mut f, text, 16), f.vreg(), bytes(&mut f, text));
    f.push(Copy(off, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, off, len);
    f.push(Branch(more, wr, done));
    f.switch_to(wr);
    let (at, left) = (bin(&mut f, BinOp::Add, src, off), bin(&mut f, BinOp::Sub, len, off));
    let n = call(&mut f, "os_write", vec![fd, at, left]);
    let (eintr, chk, adv) = (k(&mut f, -4), f.block(), f.block());
    let retry = cmp(&mut f, Cond::E, n, eintr);
    f.push(Branch(retry, head, chk));
    f.switch_to(chk);
    let bad = cmp(&mut f, Cond::L, n, zero);
    f.push(Branch(bad, fail, adv));
    f.switch_to(adv);
    f.push(Bin(BinOp::Add, off, off, n));
    f.push(Jump(head));

    f.switch_to(fail);
    close(&mut f, fd);
    let e = bin(&mut f, BinOp::Sub, zero, n);
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));

    f.switch_to(done);
    close(&mut f, fd);
    let ok = data(&mut f, "res_ok_void");
    f.push(Ret(Some(ok)));
    f.finish()
}

/// rt_fs_exists(path) -> bool, by os_exists (Linux: access(path, F_OK); Windows: GetFileAttributesW); false for a bad path.
/// rt_fs_is_dir is the same with os_is_dir.
fn rt_fs_exists(name: &str, os: &str) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let a = f.param(0);
    let p = call(&mut f, "rt_fs_cpath", vec![a]);
    let (zero, has, no) = (k(&mut f, 0), f.block(), f.block());
    let bad_path = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad_path, no, has));
    f.switch_to(no);
    f.push(Ret(Some(zero)));
    f.switch_to(has);
    let r = call(&mut f, os, vec![p]);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_fs_delete(path) -> `!`: removes a file or an empty folder.
fn rt_fs_delete() -> Func {
    let mut f = FnBuilder::new("rt_fs_delete", 1);
    let (path, zero) = (f.param(0), k(&mut f, 0));
    let (del, fail, done, r) = (f.block(), f.block(), f.block(), f.vreg());
    let p = call(&mut f, "rt_fs_cpath", vec![path]);
    f.push(Copy(r, p));
    let bad_path = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad_path, fail, del));
    f.switch_to(del);
    f.push(Call(Some(r), "os_delete".into(), vec![p]));
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let bad = cmp(&mut f, Cond::L, r, zero);
    f.push(Branch(bad, fail, done));
    f.switch_to(fail);
    let e = bin(&mut f, BinOp::Sub, zero, r);
    let failed = call(&mut f, "rt_fs_fail_dir", vec![path, e]);
    f.push(Ret(Some(failed)));
    f.switch_to(done);
    let ok = data(&mut f, "res_ok_void");
    f.push(Ret(Some(ok)));
    f.finish()
}

/// rt_fs_fail_dir(path, errno): rt_fs_fail with the messages that only folders need.
fn rt_fs_fail_dir() -> Func {
    let mut f = FnBuilder::new("rt_fs_fail_dir", 2);
    let (path, e) = (f.param(0), f.param(1));
    for (no, sym) in [(20, "fs_msg_no_folder"), (39, "fs_msg_not_empty"), (18, "fs_msg_other_disk")] {
        let (hit, next, c) = (f.block(), f.block(), k(&mut f, no));
        let is = cmp(&mut f, Cond::E, e, c);
        f.push(Branch(is, hit, next));
        f.switch_to(hit);
        let suffix = data(&mut f, sym);
        let msg = call(&mut f, "rt_str_concat", vec![path, suffix]);
        let (size, drop) = (k(&mut f, 24), f.vreg());
        f.push(AddrFunc(drop, "rt_error_drop".into()));
        let err = call(&mut f, "rt_alloc", vec![size, drop]);
        f.push(Store(err, 16, msg));
        let r = result(&mut f, 1, err);
        f.push(Ret(Some(r)));
        f.switch_to(next);
    }
    let r = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_fs_make_dir(path) -> `!`: makes the folder and those missing before it. It looks for the longest part of the path
/// that is a folder and goes on from there, so drives (`C:`) and `\\server\share` need no rules of their own.
fn rt_fs_make_dir(windows: bool) -> Func {
    let mut f = FnBuilder::new("rt_fs_make_dir", 1);
    let (path, zero, one, r) = (f.param(0), k(&mut f, 0), k(&mut f, 1), f.vreg());
    let (fail, start, done) = (f.block(), f.block(), f.block());
    let p = call(&mut f, "rt_fs_cpath", vec![path]);
    f.push(Copy(r, p));
    let bad = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad, fail, start));
    f.switch_to(fail);
    let e = bin(&mut f, BinOp::Sub, zero, r);
    let failed = call(&mut f, "rt_fs_fail_dir", vec![path, e]);
    f.push(Ret(Some(failed)));

    // Two walks over the places where a part ends (at a separator or the end, not after a separator). `back` goes from
    // the end to the first folder; `forth` from there to the end, making each part.
    f.switch_to(start);
    let (len, i) = (load(&mut f, path, 16), f.vreg());
    let is_sep = |f: &mut FnBuilder, c: V| {
        let (slash, other) = (k(f, b'/' as i64), k(f, if windows { b'\\' } else { b'/' } as i64));
        let (a, b) = (cmp(f, Cond::E, c, slash), cmp(f, Cond::E, c, other));
        bin(f, BinOp::Or, a, b)
    };
    // To block `yes` with the byte at i in `c` if a part ends at i > 0, else to `no`.
    let ends = |f: &mut FnBuilder, c: V, yes, no| {
        let (at, prev) = (bin(f, BinOp::Add, p, i), f.vreg());
        f.push(Load8(c, at, 0));
        f.push(Load8(prev, at, -1));
        let (here, last, before) = (is_sep(f, c), cmp(f, Cond::E, i, len), is_sep(f, prev));
        let end = bin(f, BinOp::Or, here, last);
        let ok = cmp(f, Cond::G, end, before);
        f.push(Branch(ok, yes, no));
    };
    let put = |f: &mut FnBuilder, c: V| {
        let at = bin(f, BinOp::Add, p, i);
        f.push(Store8(at, 0, c));
    };
    let (back, look, test, found, up, forth, next, at_end, make, missing, taken) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let c = f.vreg();
    f.push(Copy(i, len));
    let whole = call(&mut f, "os_is_dir", vec![p]);
    f.push(Branch(whole, done, back));
    f.switch_to(back);
    f.push(Branch(i, look, forth));
    f.switch_to(look);
    ends(&mut f, c, test, up);
    f.switch_to(test);
    put(&mut f, zero);
    let dir = call(&mut f, "os_is_dir", vec![p]);
    put(&mut f, c);
    f.push(Branch(dir, found, up));
    f.switch_to(up);
    f.push(Bin(BinOp::Sub, i, i, one));
    f.push(Jump(back));
    f.switch_to(found);
    f.push(Jump(forth));
    f.switch_to(forth);
    let more = cmp(&mut f, Cond::L, i, len);
    f.push(Branch(more, next, at_end));
    f.switch_to(next);
    f.push(Bin(BinOp::Add, i, i, one));
    ends(&mut f, c, make, forth);
    f.switch_to(make);
    put(&mut f, zero);
    f.push(Call(Some(r), "os_make_dir".into(), vec![p]));
    let bad = cmp(&mut f, Cond::L, r, zero);
    let (failed, ok) = (f.block(), f.block());
    f.push(Branch(bad, failed, ok));
    f.switch_to(failed); // `x/..`, or another program was faster
    let dir = call(&mut f, "os_is_dir", vec![p]);
    f.push(Branch(dir, ok, taken));
    f.switch_to(ok);
    put(&mut f, c);
    f.push(Jump(forth));
    f.switch_to(taken); // by a file: both systems report that in their own way
    let there = call(&mut f, "os_exists", vec![p]);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let enotdir = f.block();
    f.push(Branch(there, enotdir, fail));
    f.switch_to(enotdir);
    f.push(Const(r, -20));
    f.push(Jump(fail));
    f.switch_to(at_end);
    f.push(Branch(len, done, missing));
    f.switch_to(missing); // the empty path
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Const(r, -2));
    f.push(Jump(fail));
    f.switch_to(done);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let ok = data(&mut f, "res_ok_void");
    f.push(Ret(Some(ok)));
    f.finish()
}

/// rt_fs_rename(from, to) -> `!`: a file at `to` is replaced; a folder there is an error, as is a file if `from` is a folder.
/// The message names the path that is wrong.
fn rt_fs_rename() -> Func {
    let mut f = FnBuilder::new("rt_fs_rename", 2);
    let (from, to, zero, r) = (f.param(0), f.param(1), k(&mut f, 0), f.vreg());
    let (blame, fail, second, go, both) = (f.vreg(), f.block(), f.block(), f.block(), f.block());
    f.push(Copy(blame, from));
    let p = call(&mut f, "rt_fs_cpath", vec![from]);
    f.push(Copy(r, p));
    let bad = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad, fail, second));
    f.switch_to(second);
    let q = call(&mut f, "rt_fs_cpath", vec![to]);
    f.push(Copy(r, q));
    let (bad, bad_to) = (cmp(&mut f, Cond::L, q, zero), f.block());
    f.push(Branch(bad, bad_to, go));
    f.switch_to(bad_to);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Copy(blame, to));
    f.push(Jump(fail));
    f.switch_to(go);
    // The systems differ here: Linux would replace an empty folder, Windows perhaps a file by a folder.
    let (to_dir, same) = (call(&mut f, "os_is_dir", vec![q]), call(&mut f, "rt_str_eq", vec![from, to]));
    let from_there = call(&mut f, "os_exists", vec![p]);
    let (refuse, over_file, mv, end) = (f.block(), f.block(), f.block(), f.block());
    let taken = cmp(&mut f, Cond::G, to_dir, same);
    let taken = bin(&mut f, BinOp::And, taken, from_there);
    f.push(Const(r, -21));
    f.push(Branch(taken, refuse, over_file));
    f.switch_to(over_file);
    let (from_dir, to_there) = (call(&mut f, "os_is_dir", vec![p]), call(&mut f, "os_exists", vec![q]));
    let clash = cmp(&mut f, Cond::G, to_there, to_dir);
    let clash = bin(&mut f, BinOp::And, clash, from_dir);
    f.push(Const(r, -20));
    f.push(Branch(clash, refuse, mv));
    f.switch_to(refuse);
    f.push(Copy(blame, to));
    f.push(Jump(both));
    f.switch_to(mv);
    f.push(Call(Some(r), "os_rename".into(), vec![p, q]));
    let bad = cmp(&mut f, Cond::L, r, zero);
    let why = f.block();
    f.push(Branch(bad, why, both));
    f.switch_to(why); // no folder to move it to has the errno of a missing `from`
    let (nowhere, enoent) = (f.block(), k(&mut f, -2));
    let c = cmp(&mut f, Cond::E, r, enoent);
    let c = bin(&mut f, BinOp::And, c, from_there);
    f.push(Branch(c, nowhere, both));
    f.switch_to(nowhere);
    f.push(Copy(blame, to));
    f.push(Jump(both));
    f.switch_to(both);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Call(None, "rt_mem_free".into(), vec![q]));
    let bad = cmp(&mut f, Cond::L, r, zero);
    f.push(Branch(bad, fail, end));
    f.switch_to(fail);
    let e = bin(&mut f, BinOp::Sub, zero, r);
    let failed = call(&mut f, "rt_fs_fail_dir", vec![blame, e]);
    f.push(Ret(Some(failed)));
    f.switch_to(end);
    let ok = data(&mut f, "res_ok_void");
    f.push(Ret(Some(ok)));
    f.finish()
}

/// rt_io_append(src, n): append n bytes to the line accumulator (`io_acc` block, `io_cap`, `io_len`).
fn rt_io_append() -> Func {
    let mut f = FnBuilder::new("rt_io_append", 2);
    let (src, n) = (f.param(0), f.param(1));
    let (acc_a, cap_a, len_a) = (data(&mut f, "io_acc"), data(&mut f, "io_cap"), data(&mut f, "io_len"));
    let (len, cap, acc) = (load(&mut f, len_a, 0), load(&mut f, cap_a, 0), load(&mut f, acc_a, 0));
    let need = bin(&mut f, BinOp::Add, len, n);
    let big = cmp(&mut f, Cond::G, need, cap);
    let (grow, free_old, swap, copy) = (f.block(), f.block(), f.block(), f.block());
    f.push(Branch(big, grow, copy));
    f.switch_to(grow);
    let (one, c64) = (k(&mut f, 1), k(&mut f, 64));
    let twice = bin(&mut f, BinOp::Shl, need, one);
    let small = cmp(&mut f, Cond::L, twice, c64);
    let newcap = f.vreg();
    f.push(Copy(newcap, twice));
    let (min, keep) = (f.block(), f.block());
    f.push(Branch(small, min, keep));
    f.switch_to(min);
    f.push(Copy(newcap, c64));
    f.push(Jump(keep));
    f.switch_to(keep);
    let nb = call(&mut f, "rt_mem_alloc", vec![newcap]);
    f.push(Call(None, "rt_memcpy".into(), vec![nb, acc, len]));
    f.push(Branch(acc, free_old, swap));
    f.switch_to(free_old);
    f.push(Call(None, "rt_mem_free".into(), vec![acc]));
    f.push(Jump(swap));
    f.switch_to(swap);
    f.push(Store(acc_a, 0, nb));
    f.push(Store(cap_a, 0, newcap));
    f.push(Jump(copy));
    f.switch_to(copy);
    let acc = load(&mut f, acc_a, 0);
    let dst = bin(&mut f, BinOp::Add, acc, len);
    f.push(Call(None, "rt_memcpy".into(), vec![dst, src, n]));
    f.push(Store(len_a, 0, need));
    f.push(Ret(None));
    f.finish()
}

/// rt_io_read_line() -> `str?`: next stdin line without its `\n` / `\r\n`; none at EOF with nothing read.
/// Input is buffered in `io_buf` ([io_pos, io_end) unread); a line spanning refills is accumulated.
fn rt_io_read_line(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_io_read_line", 0);
    if threaded {
        let lk = data(&mut f, "io_stdin_lock");
        f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    }
    let (head, refill, chk, got, scan, sloop, sbody, step, found, nofound, eof, finish) = (
        f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(),
    );
    let (zero, one, nl) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 10));
    let (buf, pos_a, end_a, len_a) = (data(&mut f, "io_buf"), data(&mut f, "io_pos"), data(&mut f, "io_end"), data(&mut f, "io_len"));
    f.push(Jump(head));

    f.switch_to(head);
    let (pos, end) = (load(&mut f, pos_a, 0), load(&mut f, end_a, 0));
    let empty = cmp(&mut f, Cond::E, pos, end);
    f.push(Branch(empty, refill, scan));

    // read errors are treated as EOF
    f.switch_to(refill);
    let (fd, size) = (k(&mut f, 0), k(&mut f, IO_BUF));
    let n = call(&mut f, "os_read", vec![fd, buf, size]);
    let eintr = k(&mut f, -4);
    let retry = cmp(&mut f, Cond::E, n, eintr);
    f.push(Branch(retry, head, chk));
    f.switch_to(chk);
    let eofish = cmp(&mut f, Cond::Le, n, zero);
    f.push(Branch(eofish, eof, got));
    f.switch_to(got);
    f.push(Store(pos_a, 0, zero));
    f.push(Store(end_a, 0, n));
    f.push(Jump(head));

    f.switch_to(scan);
    let i = f.vreg();
    f.push(Copy(i, pos));
    f.push(Jump(sloop));
    f.switch_to(sloop);
    let more = cmp(&mut f, Cond::L, i, end);
    f.push(Branch(more, sbody, nofound));
    f.switch_to(sbody);
    let (a, c) = (bin(&mut f, BinOp::Add, buf, i), f.vreg());
    f.push(Load8(c, a, 0));
    let isnl = cmp(&mut f, Cond::E, c, nl);
    f.push(Branch(isnl, found, step));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(sloop));

    // no newline in the buffer: keep all of it and read more
    f.switch_to(nofound);
    let (src, chunk) = (bin(&mut f, BinOp::Add, buf, pos), bin(&mut f, BinOp::Sub, end, pos));
    f.push(Call(None, "rt_io_append".into(), vec![src, chunk]));
    f.push(Store(pos_a, 0, end));
    f.push(Jump(head));

    f.switch_to(found);
    let (src, chunk) = (bin(&mut f, BinOp::Add, buf, pos), bin(&mut f, BinOp::Sub, i, pos));
    f.push(Call(None, "rt_io_append".into(), vec![src, chunk]));
    let next = bin(&mut f, BinOp::Add, i, one);
    f.push(Store(pos_a, 0, next));
    f.push(Jump(finish));

    // EOF: a partial last line still counts
    f.switch_to(eof);
    let len = load(&mut f, len_a, 0);
    let (none, finish2) = (f.block(), f.block());
    f.push(Branch(len, finish2, none));
    f.switch_to(none);
    let r = data(&mut f, "opt_none");
    if threaded {
        let lk = data(&mut f, "io_stdin_lock");
        f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    }
    f.push(Ret(Some(r)));
    f.switch_to(finish2);
    f.push(Jump(finish));

    f.switch_to(finish);
    let (acc_a, cap_a) = (data(&mut f, "io_acc"), data(&mut f, "io_cap"));
    let (acc, len) = (load(&mut f, acc_a, 0), load(&mut f, len_a, 0));
    let (strip, mk, n) = (f.block(), f.block(), f.vreg());
    f.push(Copy(n, len));
    let has = cmp(&mut f, Cond::G, len, zero);
    let (peek, _) = (f.block(), 0);
    f.push(Branch(has, peek, mk));
    f.switch_to(peek);
    let (last_a, last) = (bin(&mut f, BinOp::Add, acc, len), f.vreg());
    f.push(Load8(last, last_a, -1));
    let cr = k(&mut f, 13);
    let iscr = cmp(&mut f, Cond::E, last, cr);
    f.push(Branch(iscr, strip, mk));
    f.switch_to(strip);
    f.push(Bin(BinOp::Sub, n, n, one));
    f.push(Jump(mk));
    f.switch_to(mk);
    let s = str_new(&mut f, n);
    let d = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![d, acc, n]));
    let (free, done) = (f.block(), f.block());
    f.push(Branch(acc, free, done));
    f.switch_to(free);
    f.push(Call(None, "rt_mem_free".into(), vec![acc]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Store(acc_a, 0, zero));
    f.push(Store(cap_a, 0, zero));
    f.push(Store(len_a, 0, zero));
    let r = result(&mut f, 1, s);
    if threaded {
        let lk = data(&mut f, "io_stdin_lock");
        f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    }
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_fs_add_name(list, name): the owned `name` moves into the list, unless it is `.` or `..`.
fn rt_fs_add_name() -> Func {
    let mut f = FnBuilder::new("rt_fs_add_name", 2);
    let (list, s) = (f.param(0), f.param(1));
    let (len, one, two, dot, two_dots) = (load(&mut f, s, 16), k(&mut f, 1), k(&mut f, 2), k(&mut f, 0x2E), k(&mut f, 0x2E2E));
    let (first, both, mask, low) = (f.vreg(), f.vreg(), k(&mut f, 0xFFFF), k(&mut f, 0xFF));
    f.push(Load32(both, s, 24)); // inside the block, whose size is a multiple of 16
    f.push(Bin(BinOp::And, first, both, low));
    f.push(Bin(BinOp::And, both, both, mask));
    let (l1, l2) = (cmp(&mut f, Cond::E, len, one), cmp(&mut f, Cond::E, len, two));
    let (d1, d2) = (cmp(&mut f, Cond::E, first, dot), cmp(&mut f, Cond::E, both, two_dots));
    let (a, b) = (bin(&mut f, BinOp::And, l1, d1), bin(&mut f, BinOp::And, l2, d2));
    let (skip, add, any) = (f.block(), f.block(), bin(&mut f, BinOp::Or, a, b));
    f.push(Branch(any, skip, add));
    f.switch_to(skip);
    f.push(Call(None, "rt_dec".into(), vec![s]));
    f.push(Ret(None));
    f.switch_to(add);
    f.push(Call(None, "rt_list_push".into(), vec![list, s]));
    f.push(Ret(None));
    f.finish()
}

/// rt_fs_list(path) -> `list[str]!`: the names in a folder, sorted.
fn rt_fs_list() -> Func {
    let mut f = FnBuilder::new("rt_fs_list", 1);
    let (path, zero, one) = (f.param(0), k(&mut f, 0), k(&mut f, 1));
    let (go, fail, not_dir, other, done, r) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.vreg());
    let (list, len) = (call(&mut f, "rt_list_new", vec![zero, one]), load(&mut f, path, 16));
    let p = call(&mut f, "rt_fs_cpath", vec![path]);
    f.push(Copy(r, p));
    let bad_path = cmp(&mut f, Cond::L, p, zero);
    f.push(Branch(bad_path, fail, go));
    f.switch_to(go);
    f.push(Call(Some(r), "os_list".into(), vec![p, len, list]));
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    let bad = cmp(&mut f, Cond::L, r, zero);
    f.push(Branch(bad, fail, done));
    f.switch_to(fail);
    f.push(Call(None, "rt_dec".into(), vec![list]));
    let enotdir = k(&mut f, -20);
    let is_file = cmp(&mut f, Cond::E, r, enotdir);
    f.push(Branch(is_file, not_dir, other));
    f.switch_to(other);
    let e = bin(&mut f, BinOp::Sub, zero, r);
    let failed = call(&mut f, "rt_fs_fail", vec![path, e]);
    f.push(Ret(Some(failed)));
    f.switch_to(not_dir);
    let suffix = data(&mut f, "fs_msg_notdir");
    let msg = call(&mut f, "rt_str_concat", vec![path, suffix]);
    let (size, drop) = (k(&mut f, 24), f.vreg());
    f.push(AddrFunc(drop, "rt_error_drop".into()));
    let err = call(&mut f, "rt_alloc", vec![size, drop]);
    f.push(Store(err, 16, msg));
    let failed = result(&mut f, 1, err);
    f.push(Ret(Some(failed)));
    f.switch_to(done);
    let before = f.vreg();
    f.push(AddrFunc(before, "rt_before_str".into()));
    f.push(Call(None, "rt_list_sort".into(), vec![list, before, zero]));
    let r = result(&mut f, 0, list);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_io_write(s): the bytes to stdout, without a line end.
fn rt_io_write(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_io_write", 1);
    let lock = |f: &mut FnBuilder, op: &str| if threaded {
        let lk = data(f, "io_stdout_lock");
        f.push(Call(None, op.into(), vec![lk]));
    };
    let (s, fd, c16) = (f.param(0), k(&mut f, 1), k(&mut f, 16));
    let text = bin(&mut f, BinOp::Add, s, c16);
    lock(&mut f, "os_mutex_lock");
    f.push(Call(None, "rt_write".into(), vec![fd, text]));
    lock(&mut f, "os_mutex_unlock");
    f.push(Ret(None));
    f.finish()
}

/// The rest of `fs` and `io`, added by `lower`: their texts come from `everyday::add_rodata`.
pub fn add_fs_more(m: &mut Module, target: Target, threaded: bool) {
    m.funcs.extend([
        rt_fs_delete(), rt_fs_fail_dir(), rt_fs_make_dir(target == Target::Windows), rt_fs_rename(), rt_fs_exists("rt_fs_is_dir", "os_is_dir"),
        rt_io_write(threaded),
    ]);
}

/// Added by `lower` like everyday.rs, whose sort it uses; its text comes from `everyday::add_rodata`.
pub fn add_fs_list(m: &mut Module, target: Target) {
    m.funcs.extend([rt_fs_list(), rt_fs_add_name()]);
    match target {
        Target::Linux => crate::os_linux::add_os_list(m),
        Target::Windows => crate::os_windows::add_os_list(m),
    }
}

/// An immortal str object, like a string literal.
pub(crate) fn str_object(t: &str) -> Vec<u8> {
    [(-1i64).to_le_bytes(), [0; 8]].concat().into_iter().chain(lp(t.as_bytes())).collect()
}

pub fn add_fs_runtime(m: &mut Module, threaded: bool) {
    m.funcs.extend([rt_fs_cpath(), rt_fs_fail(), rt_fs_read(), rt_fs_write("rt_fs_write", "os_open_write"), rt_fs_exists("rt_fs_exists", "os_exists"), rt_io_append(), rt_io_read_line(threaded)]);
    m.funcs.extend([rt_fs_write("rt_fs_append", "os_open_append")]);
    for (n, t) in [
        ("fs_msg_noent", ": file not found"),
        ("fs_msg_acces", ": permission denied"),
        ("fs_msg_isdir", ": is a directory"),
        ("fs_msg_invalid", ": invalid path"),
        ("fs_msg_long", ": path too long"),
        ("fs_msg_err", ": error "),
    ] {
        m.rodata.push((n.into(), str_object(t)));
    }
    for (n, sz) in [("io_buf", IO_BUF), ("io_pos", 8), ("io_end", 8), ("io_acc", 8), ("io_cap", 8), ("io_len", 8)] {
        m.data.push((n.into(), sz as u64));
    }
}
