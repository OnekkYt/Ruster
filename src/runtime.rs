//! Runtime helpers, built as IR functions and appended to the user's module.
use crate::ir::{BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::x86::Cond;

/// Length-prefixed rodata blob: 8-byte little-endian length, then the bytes.
pub fn lp(s: &[u8]) -> Vec<u8> {
    let mut v = (s.len() as u64).to_le_bytes().to_vec();
    v.extend(s);
    v
}

fn k(f: &mut FnBuilder, n: i64) -> V {
    let v = f.vreg();
    f.push(Const(v, n));
    v
}

fn bin(f: &mut FnBuilder, op: BinOp, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(Bin(op, v, a, b));
    v
}

fn exit_group(f: &mut FnBuilder, code: i64) {
    let (nr, c, r) = (k(f, 231), k(f, code), f.vreg());
    f.push(Syscall(r, vec![nr, c]));
}

/// rt_write(fd, p): write the length-prefixed string at `p` to `fd`.
fn rt_write() -> Func {
    let mut f = FnBuilder::new("rt_write", 2);
    let (fd, p) = (f.param(0), f.param(1));
    let (eight, nr, r) = (k(&mut f, 8), k(&mut f, 1), f.vreg());
    let data = bin(&mut f, BinOp::Add, p, eight);
    let n = f.vreg();
    f.push(Load(n, p, 0));
    f.push(Syscall(r, vec![nr, fd, data, n]));
    f.push(Ret(None));
    f.finish()
}

/// rt_write_int(fd, n, nl): decimal `n` (any i64) to `fd`, plus a newline when `nl` is 1.
fn rt_write_int() -> Func {
    let mut f = FnBuilder::new("rt_write_int", 3);
    let (fd, n, nl) = (f.param(0), f.param(1), f.param(2));
    let (zero, one, ten) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 10));
    let (join, flip, head, after, minus, out) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let (neg, m) = (f.vreg(), f.vreg());
    f.push(Cmp(Cond::L, neg, n, zero));
    f.push(Copy(m, n));
    f.push(Branch(neg, join, flip));
    // Digits are taken from a non-positive value so i64::MIN needs no special case.
    f.switch_to(flip);
    f.push(Bin(BinOp::Sub, m, zero, m));
    f.push(Jump(join));
    f.switch_to(join);
    let (buf, thirty2, nlch, end0) = (f.vreg(), k(&mut f, 32), k(&mut f, 10), f.vreg());
    f.push(AddrData(buf, "numbuf".into()));
    f.push(Bin(BinOp::Add, end0, buf, thirty2));
    f.push(Store8(end0, 0, nlch));
    let (end, pos) = (bin(&mut f, BinOp::Add, end0, nl), f.vreg());
    f.push(Copy(pos, end0));
    f.push(Jump(head));
    f.switch_to(head);
    let (r, d, c) = (f.vreg(), f.vreg(), f.vreg());
    let c48 = k(&mut f, 48);
    f.push(Rem(r, m, ten));
    f.push(Bin(BinOp::Sub, d, zero, r));
    f.push(Bin(BinOp::Add, d, d, c48));
    f.push(Bin(BinOp::Sub, pos, pos, one));
    f.push(Store8(pos, 0, d));
    f.push(Div(m, m, ten));
    f.push(Cmp(Cond::Ne, c, m, zero));
    f.push(Branch(c, head, after));
    f.switch_to(after);
    f.push(Branch(neg, minus, out));
    f.switch_to(minus);
    let c45 = k(&mut f, 45);
    f.push(Bin(BinOp::Sub, pos, pos, one));
    f.push(Store8(pos, 0, c45));
    f.push(Jump(out));
    f.switch_to(out);
    let (len, nr, res) = (bin(&mut f, BinOp::Sub, end, pos), k(&mut f, 1), f.vreg());
    f.push(Syscall(res, vec![nr, fd, pos, len]));
    f.push(Ret(None));
    f.finish()
}

fn rt_print_int() -> Func {
    let mut f = FnBuilder::new("rt_print_int", 1);
    let (fd, nl) = (k(&mut f, 1), k(&mut f, 1));
    f.push(Call(None, "rt_write_int".into(), vec![fd, f.param(0), nl]));
    f.push(Ret(None));
    f.finish()
}

fn rt_print_bool() -> Func {
    let mut f = FnBuilder::new("rt_print_bool", 1);
    let (t, e) = (f.block(), f.block());
    f.push(Branch(f.param(0), t, e));
    for (b, sym) in [(t, "str_true"), (e, "str_false")] {
        f.switch_to(b);
        let (fd, p) = (k(&mut f, 1), f.vreg());
        f.push(AddrData(p, sym.into()));
        f.push(Call(None, "rt_write".into(), vec![fd, p]));
        f.push(Ret(None));
    }
    f.finish()
}

/// rt_panic(msg, line): `panic at <file>:<line>: <msg>\n` on stderr, exit 101.
fn rt_panic() -> Func {
    let mut f = FnBuilder::new("rt_panic", 2);
    let (msg, line) = (f.param(0), f.param(1));
    let (fd, zero) = (k(&mut f, 2), k(&mut f, 0));
    let write = |f: &mut FnBuilder, p: V| f.push(Call(None, "rt_write".into(), vec![fd, p]));
    let sym = |f: &mut FnBuilder, n: &str| { let p = f.vreg(); f.push(AddrData(p, n.into())); p };
    for n in ["panic_pre", "file_name", "str_colon"] {
        let p = sym(&mut f, n);
        write(&mut f, p);
    }
    f.push(Call(None, "rt_write_int".into(), vec![fd, line, zero]));
    let p = sym(&mut f, "str_colon_sp");
    write(&mut f, p);
    write(&mut f, msg);
    let p = sym(&mut f, "str_nl");
    write(&mut f, p);
    exit_group(&mut f, 101);
    f.push(Ret(None));
    f.finish()
}

pub fn add_runtime(m: &mut Module, _leak_check: bool) {
    let mut s = FnBuilder::new("_start", 0);
    s.push(Call(None, "u_main".into(), vec![]));
    exit_group(&mut s, 0);
    s.push(Ret(None)); // unreachable: exit_group never returns
    m.funcs.extend([s.finish(), rt_write(), rt_write_int(), rt_print_int(), rt_print_bool(), rt_panic()]);
    for (n, b) in [
        ("panic_pre", &b"panic at "[..]),
        ("str_colon", b":"),
        ("str_colon_sp", b": "),
        ("str_nl", b"\n"),
        ("str_true", b"true\n"),
        ("str_false", b"false\n"),
    ] {
        m.rodata.push((n.into(), lp(b)));
    }
    m.data.push(("numbuf".into(), 40));
}
