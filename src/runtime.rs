//! Runtime helpers, built as IR functions and appended to the user's module.
use crate::ir::{BinOp, FCond, FOp, FnBuilder, Func, Inst::*, Module, V};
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

fn data(f: &mut FnBuilder, sym: &str) -> V {
    let v = f.vreg();
    f.push(AddrData(v, sym.into()));
    v
}

fn load(f: &mut FnBuilder, base: V, off: i32) -> V {
    let v = f.vreg();
    f.push(Load(v, base, off));
    v
}

fn cmp(f: &mut FnBuilder, c: Cond, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(Cmp(c, v, a, b));
    v
}

fn call(f: &mut FnBuilder, name: &str, args: Vec<V>) -> V {
    let v = f.vreg();
    f.push(Call(Some(v), name.into(), args));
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

/// rt_fmt_int(n) -> start: decimal `n` (any i64) in `numbuf`, ending at numbuf+32.
fn rt_fmt_int() -> Func {
    let mut f = FnBuilder::new("rt_fmt_int", 1);
    let n = f.param(0);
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
    let pos = num_end(&mut f);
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
    f.push(Ret(Some(pos)));
    f.finish()
}

/// numbuf+32: one past the last digit rt_fmt_int writes.
fn num_end(f: &mut FnBuilder) -> V {
    let (buf, thirty2) = (data(f, "numbuf"), k(f, 32));
    bin(f, BinOp::Add, buf, thirty2)
}

/// rt_write_int(fd, n, nl): decimal `n` to `fd`, plus a newline when `nl` is 1.
fn rt_write_int() -> Func {
    let mut f = FnBuilder::new("rt_write_int", 3);
    let (fd, n, nl) = (f.param(0), f.param(1), f.param(2));
    let pos = call(&mut f, "rt_fmt_int", vec![n]);
    let (end0, nlch) = (num_end(&mut f), k(&mut f, 10));
    f.push(Store8(end0, 0, nlch));
    let end = bin(&mut f, BinOp::Add, end0, nl);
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

// ---- heap ----
// Blocks: [b] = block size (a multiple of 16), user memory p = b + 8. Sizes <= SMALL_MAX come from
// per-size free lists (`free_lists` + size/2, linked through [b]) refilled from 64 KiB chunks;
// bigger blocks are their own mmap, rounded to pages.
const SMALL_MAX: i64 = 4096;
const CHUNK: i64 = 65536;
/// Written into the rc of a freed object: no live count (> 0) or immortal mark (-1) can equal it.
const FREED: i64 = i64::MIN;

fn mmap(f: &mut FnBuilder, len: V) -> V {
    let (nr, z, prot, flags, fd, r) = (k(f, 9), k(f, 0), k(f, 3), k(f, 0x22), k(f, -1), f.vreg());
    f.push(Syscall(r, vec![nr, z, len, prot, flags, fd, z]));
    // Failure is -errno; real addresses are positive in user space.
    let (oom, ok, neg) = (f.block(), f.block(), cmp(f, Cond::L, r, z));
    f.push(Branch(neg, oom, ok));
    f.switch_to(oom);
    f.push(Call(None, "rt_oom".into(), vec![]));
    f.push(Jump(oom)); // rt_oom never returns
    f.switch_to(ok);
    r
}

/// `panic: out of memory` on stderr, exit 101 (no source location, like stack overflow).
fn rt_oom() -> Func {
    let mut f = FnBuilder::new("rt_oom", 0);
    let (fd, p) = (k(&mut f, 2), data(&mut f, "msg_oom"));
    f.push(Call(None, "rt_write".into(), vec![fd, p]));
    exit_group(&mut f, 101);
    f.push(Ret(None));
    f.finish()
}

fn rt_mem_alloc(leak_check: bool) -> Func {
    let mut f = FnBuilder::new("rt_mem_alloc", 1);
    let n = f.param(0);
    count_live(&mut f, leak_check, 1); // every block, objects and list buffers alike
    let (big, small, reuse, zero_loop, fresh, refill, bump) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let (c23, m16, max, eight) = (k(&mut f, 23), k(&mut f, -16), k(&mut f, SMALL_MAX), k(&mut f, 8));
    let t0 = bin(&mut f, BinOp::Add, n, c23);
    let size = bin(&mut f, BinOp::And, t0, m16); // n + 8 rounded up to 16
    let is_big = cmp(&mut f, Cond::G, size, max);
    f.push(Branch(is_big, big, small));

    f.switch_to(big);
    let (pg, mpg) = (k(&mut f, 4095 + 8), k(&mut f, -4096));
    let t = bin(&mut f, BinOp::Add, n, pg);
    let len = bin(&mut f, BinOp::And, t, mpg);
    let b = mmap(&mut f, len);
    f.push(Store(b, 0, len));
    let p = bin(&mut f, BinOp::Add, b, eight);
    f.push(Ret(Some(p)));

    f.switch_to(small);
    let (lists, one) = (data(&mut f, "free_lists"), k(&mut f, 1));
    let off = bin(&mut f, BinOp::Shr, size, one);
    let slot = bin(&mut f, BinOp::Add, lists, off);
    let head = load(&mut f, slot, 0);
    f.push(Branch(head, reuse, fresh));

    // Reused memory is dirty: zero it (size - 8 >= 8 bytes, a multiple of 8).
    f.switch_to(reuse);
    let next = load(&mut f, head, 0);
    f.push(Store(slot, 0, next));
    f.push(Store(head, 0, size));
    let (p, q, z) = (bin(&mut f, BinOp::Add, head, eight), f.vreg(), k(&mut f, 0));
    let end = bin(&mut f, BinOp::Add, head, size);
    f.push(Copy(q, p));
    f.push(Jump(zero_loop));
    f.switch_to(zero_loop);
    f.push(Store(q, 0, z));
    f.push(Bin(BinOp::Add, q, q, eight));
    let more = cmp(&mut f, Cond::L, q, end);
    let done = f.block();
    f.push(Branch(more, zero_loop, done));
    f.switch_to(done);
    f.push(Ret(Some(p)));

    // Fresh chunk memory is still zero from mmap.
    f.switch_to(fresh);
    let (cp, ce) = (data(&mut f, "chunk_ptr"), data(&mut f, "chunk_end"));
    let cur = load(&mut f, cp, 0);
    let lim = load(&mut f, ce, 0);
    let nxt = bin(&mut f, BinOp::Add, cur, size);
    let full = cmp(&mut f, Cond::G, nxt, lim);
    f.push(Branch(full, refill, bump));
    f.switch_to(refill);
    let ck = k(&mut f, CHUNK);
    let c = mmap(&mut f, ck);
    let cend = bin(&mut f, BinOp::Add, c, ck);
    f.push(Store(cp, 0, c));
    f.push(Store(ce, 0, cend));
    f.push(Jump(bump));
    f.switch_to(bump);
    let b = load(&mut f, cp, 0);
    let nb = bin(&mut f, BinOp::Add, b, size);
    f.push(Store(cp, 0, nb));
    f.push(Store(b, 0, size));
    let p = bin(&mut f, BinOp::Add, b, eight);
    f.push(Ret(Some(p)));
    f.finish()
}

fn rt_mem_free(leak_check: bool) -> Func {
    let mut f = FnBuilder::new("rt_mem_free", 1);
    count_live(&mut f, leak_check, -1);
    let (big, small) = (f.block(), f.block());
    let (eight, max, one) = (k(&mut f, 8), k(&mut f, SMALL_MAX), k(&mut f, 1));
    let p = f.param(0);
    let b = bin(&mut f, BinOp::Sub, p, eight);
    let size = load(&mut f, b, 0);
    let is_big = cmp(&mut f, Cond::G, size, max);
    f.push(Branch(is_big, big, small));
    f.switch_to(big);
    let (nr, r) = (k(&mut f, 11), f.vreg());
    f.push(Syscall(r, vec![nr, b, size]));
    f.push(Ret(None));
    f.switch_to(small);
    let lists = data(&mut f, "free_lists");
    let off = bin(&mut f, BinOp::Shr, size, one);
    let slot = bin(&mut f, BinOp::Add, lists, off);
    let head = load(&mut f, slot, 0);
    f.push(Store(b, 0, head));
    f.push(Store(slot, 0, b));
    f.push(Ret(None));
    f.finish()
}

/// `live_objects += d` when leak checking; counts live allocator blocks (objects and list buffers).
fn count_live(f: &mut FnBuilder, leak_check: bool, d: i64) {
    if leak_check {
        let (lo, dv) = (data(f, "live_objects"), k(f, d));
        let n = load(f, lo, 0);
        let n2 = bin(f, BinOp::Add, n, dv);
        f.push(Store(lo, 0, n2));
    }
}

fn rt_alloc() -> Func {
    let mut f = FnBuilder::new("rt_alloc", 2);
    let size = f.param(0);
    let p = call(&mut f, "rt_mem_alloc", vec![size]);
    let one = k(&mut f, 1);
    f.push(Store(p, 0, one));
    f.push(Store(p, 8, f.param(1)));
    f.push(Ret(Some(p)));
    f.finish()
}

/// Shared head of rt_inc/rt_dec: returns to `ret` when p is 0 or immortal, panics on a freed object;
/// otherwise leaves the builder in a fresh block and returns p's rc.
fn rc_guard(f: &mut FnBuilder, p: V, ret: crate::ir::BlockId) -> V {
    let (live, chk, uaf, ok) = (f.block(), f.block(), f.block(), f.block());
    f.push(Branch(p, live, ret));
    f.switch_to(live);
    let rc = load(f, p, 0);
    let freed = k(f, FREED); // checked first: the poison is negative too
    let is_freed = cmp(f, Cond::E, rc, freed);
    f.push(Branch(is_freed, uaf, chk));
    f.switch_to(chk);
    let zero = k(f, 0);
    let imm = cmp(f, Cond::L, rc, zero);
    f.push(Branch(imm, ret, ok));
    f.switch_to(uaf);
    let (msg, line) = (data(f, "msg_uaf"), k(f, 0));
    f.push(Call(None, "rt_panic".into(), vec![msg, line]));
    f.push(Jump(uaf)); // rt_panic never returns
    f.switch_to(ok);
    rc
}

fn rt_inc() -> Func {
    let mut f = FnBuilder::new("rt_inc", 1);
    let (p, ret) = (f.param(0), f.block());
    let rc = rc_guard(&mut f, p, ret);
    let one = k(&mut f, 1);
    let rc1 = bin(&mut f, BinOp::Add, rc, one);
    f.push(Store(p, 0, rc1));
    f.push(Jump(ret));
    f.switch_to(ret);
    f.push(Ret(None));
    f.finish()
}

/// Iterative release: dead objects are pushed on `pending` (linked through their rc field) and only
/// the outermost rt_dec drains it, so drop functions that dec children never recurse.
fn rt_dec() -> Func {
    let mut f = FnBuilder::new("rt_dec", 1);
    let (p, ret) = (f.param(0), f.block());
    let (dead, start, head, body, drop, free, done) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let rc = rc_guard(&mut f, p, ret);
    let one = k(&mut f, 1);
    let rc1 = bin(&mut f, BinOp::Sub, rc, one);
    f.push(Store(p, 0, rc1));
    f.push(Branch(rc1, ret, dead));

    f.switch_to(dead);
    let (pend, freeing) = (data(&mut f, "pending"), data(&mut f, "freeing"));
    let old = load(&mut f, pend, 0);
    f.push(Store(p, 0, old));
    f.push(Store(pend, 0, p));
    let busy = load(&mut f, freeing, 0);
    f.push(Branch(busy, ret, start));

    f.switch_to(start);
    f.push(Store(freeing, 0, one));
    f.push(Jump(head));
    f.switch_to(head);
    let q = load(&mut f, pend, 0);
    f.push(Branch(q, body, done));
    f.switch_to(body);
    let rest = load(&mut f, q, 0);
    f.push(Store(pend, 0, rest));
    let freed = k(&mut f, FREED);
    f.push(Store(q, 0, freed));
    let d = load(&mut f, q, 8);
    f.push(Branch(d, drop, free));
    f.switch_to(drop);
    f.push(CallInd(None, d, vec![q])); // decs children: may push more onto pending
    f.push(Jump(free));
    f.switch_to(free);
    f.push(Call(None, "rt_mem_free".into(), vec![q]));
    f.push(Jump(head));
    f.switch_to(done);
    let zero = k(&mut f, 0);
    f.push(Store(freeing, 0, zero));
    f.push(Jump(ret));
    f.switch_to(ret);
    f.push(Ret(None));
    f.finish()
}

// ---- strings: header, [16] len, [24..] bytes ----

/// rt_memcpy(dst, src, n): copy n bytes.
fn rt_memcpy() -> Func {
    let mut f = FnBuilder::new("rt_memcpy", 3);
    let (dst, src, n) = (f.param(0), f.param(1), f.param(2));
    let (head, body, done) = (f.block(), f.block(), f.block());
    let (i, one) = (k(&mut f, 0), k(&mut f, 1));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, n);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let (s, d, c) = (bin(&mut f, BinOp::Add, src, i), bin(&mut f, BinOp::Add, dst, i), f.vreg());
    f.push(Load8(c, s, 0));
    f.push(Store8(d, 0, c));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// New string object of length n (bytes uninitialised for the caller to fill).
fn str_new(f: &mut FnBuilder, n: V) -> V {
    let (hdr, drop) = (k(f, 24), k(f, 0));
    let size = bin(f, BinOp::Add, n, hdr);
    let s = call(f, "rt_alloc", vec![size, drop]);
    f.push(Store(s, 16, n));
    s
}

fn bytes(f: &mut FnBuilder, s: V) -> V {
    let c24 = k(f, 24);
    bin(f, BinOp::Add, s, c24)
}

fn rt_str_concat() -> Func {
    let mut f = FnBuilder::new("rt_str_concat", 2);
    let (a, b) = (f.param(0), f.param(1));
    let (la, lb) = (load(&mut f, a, 16), load(&mut f, b, 16));
    let n = bin(&mut f, BinOp::Add, la, lb);
    let s = str_new(&mut f, n);
    let (d, sa, sb) = (bytes(&mut f, s), bytes(&mut f, a), bytes(&mut f, b));
    f.push(Call(None, "rt_memcpy".into(), vec![d, sa, la]));
    let d2 = bin(&mut f, BinOp::Add, d, la);
    f.push(Call(None, "rt_memcpy".into(), vec![d2, sb, lb]));
    f.push(Ret(Some(s)));
    f.finish()
}

fn rt_str_eq() -> Func {
    let mut f = FnBuilder::new("rt_str_eq", 2);
    let (a, b) = (f.param(0), f.param(1));
    let (cmp_len, head, body, step, yes, no) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let same = cmp(&mut f, Cond::E, a, b);
    f.push(Branch(same, yes, cmp_len));
    f.switch_to(cmp_len);
    let (la, lb) = (load(&mut f, a, 16), load(&mut f, b, 16));
    let eq_len = cmp(&mut f, Cond::E, la, lb);
    let (i, one) = (k(&mut f, 0), k(&mut f, 1));
    f.push(Branch(eq_len, head, no));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, la);
    f.push(Branch(more, body, yes));
    f.switch_to(body);
    let (pa, pb, x, y) = (bin(&mut f, BinOp::Add, a, i), bin(&mut f, BinOp::Add, b, i), f.vreg(), f.vreg());
    f.push(Load8(x, pa, 24));
    f.push(Load8(y, pb, 24));
    let eq = cmp(&mut f, Cond::E, x, y);
    f.push(Branch(eq, step, no));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    for (blk, r) in [(yes, 1), (no, 0)] {
        f.switch_to(blk);
        let v = k(&mut f, r);
        f.push(Ret(Some(v)));
    }
    f.finish()
}

fn rt_str_len() -> Func {
    let mut f = FnBuilder::new("rt_str_len", 1);
    let s = f.param(0);
    let n = load(&mut f, s, 16);
    f.push(Ret(Some(n)));
    f.finish()
}

fn rt_int_to_str() -> Func {
    let mut f = FnBuilder::new("rt_int_to_str", 1);
    let n = f.param(0);
    let pos = call(&mut f, "rt_fmt_int", vec![n]);
    let end = num_end(&mut f);
    let n = bin(&mut f, BinOp::Sub, end, pos);
    let s = str_new(&mut f, n);
    let d = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![d, pos, n]));
    f.push(Ret(Some(s)));
    f.finish()
}

fn kf(f: &mut FnBuilder, x: f64) -> V { k(f, x.to_bits() as i64) }

fn fbin(f: &mut FnBuilder, op: FOp, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(FBin(op, v, a, b));
    v
}

fn fcmp(f: &mut FnBuilder, c: FCond, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(FCmp(c, v, a, b));
    v
}

/// Append one byte to the float buffer at write pointer `w` (a mutable vreg).
fn put(f: &mut FnBuilder, w: V, ch: u8) {
    let (c, one) = (k(f, ch as i64), k(f, 1));
    f.push(Store8(w, 0, c));
    f.push(Bin(BinOp::Add, w, w, one));
}

/// rt_put_digits(w, src, n) -> w + n: copy n bytes.
fn rt_put_digits() -> Func {
    let mut f = FnBuilder::new("rt_put_digits", 3);
    let (w, src, n) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "rt_memcpy".into(), vec![w, src, n]));
    let r = bin(&mut f, BinOp::Add, w, n);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_put_zeros(w, n) -> w + n: n '0' bytes.
fn rt_put_zeros() -> Func {
    let mut f = FnBuilder::new("rt_put_zeros", 2);
    let (w, n) = (f.param(0), f.param(1));
    let (head, body, done) = (f.block(), f.block(), f.block());
    let i = k(&mut f, 0);
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, n);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let (c, one) = (k(&mut f, 48), k(&mut f, 1));
    let p = bin(&mut f, BinOp::Add, w, i);
    f.push(Store8(p, 0, c));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    let r = bin(&mut f, BinOp::Add, w, n);
    f.push(Ret(Some(r)));
    f.finish()
}

/// `pow10 + 8 * kk`, loaded: 10^kk as a float (kk in 0..=22, all exactly representable).
fn pow10(f: &mut FnBuilder, kk: V) -> V {
    let (t, three) = (data(f, "pow10"), k(f, 3));
    let off = bin(f, BinOp::Shl, kk, three);
    let p = bin(f, BinOp::Add, t, off);
    load(f, p, 0)
}

/// rt_float_to_str(bits) -> str: `nan`, `inf`, `-inf`, else 15 significant digits with trailing zeros
/// trimmed: plain (`0.3`, `2.0`, `123456.789`) or `<d.ddd>e<exp>` when the exponent is >= 15 or < -5.
/// shortcut: scaling by powers of ten rounds once or twice, so the 15th digit can be off by one for
/// extreme magnitudes; switch to exact big-integer scaling if that ever matters.
fn rt_float_to_str() -> Func {
    let mut f = FnBuilder::new("rt_float_to_str", 1);
    let bits = f.param(0);
    let buf = data(&mut f, "fltbuf");
    let w = f.vreg();
    f.push(Copy(w, buf));
    let (fin, not_nan, finite, general) = (f.block(), f.block(), f.block(), f.block());
    let (absm, sh, inf_bits) = (k(&mut f, i64::MAX), k(&mut f, 63), k(&mut f, 0x7FF0_0000_0000_0000));
    let (abs, sign) = (bin(&mut f, BinOp::And, bits, absm), bin(&mut f, BinOp::Shr, bits, sh));
    let is_nan = cmp(&mut f, Cond::G, abs, inf_bits);
    let nan = f.block();
    f.push(Branch(is_nan, nan, not_nan));
    f.switch_to(nan);
    for ch in *b"nan" { put(&mut f, w, ch); }
    f.push(Jump(fin));
    f.switch_to(not_nan);
    let (neg, done_sign) = (f.block(), f.block());
    f.push(Branch(sign, neg, done_sign));
    f.switch_to(neg);
    put(&mut f, w, b'-');
    f.push(Jump(done_sign));
    f.switch_to(done_sign);
    let is_inf = cmp(&mut f, Cond::E, abs, inf_bits);
    let inf = f.block();
    f.push(Branch(is_inf, inf, finite));
    f.switch_to(inf);
    for ch in *b"inf" { put(&mut f, w, ch); }
    f.push(Jump(fin));
    f.switch_to(finite);
    let zero = k(&mut f, 0);
    let is_zero = cmp(&mut f, Cond::E, abs, zero);
    let zblk = f.block();
    f.push(Branch(is_zero, zblk, general));
    f.switch_to(zblk);
    for ch in *b"0.0" { put(&mut f, w, ch); }
    f.push(Jump(fin));

    // Scale x = |value| into [1e14, 1e15) by x * 10^-e, in steps of 1e22 then one exact power.
    f.switch_to(general);
    let x = f.vreg();
    f.push(Copy(x, abs));
    let e = k(&mut f, 0);
    let (hi, up, scaled) = (f.block(), f.block(), f.block());
    let (c15, c14) = (kf(&mut f, 1e15), kf(&mut f, 1e14));
    let (p22, one, c22) = (kf(&mut f, 1e22), k(&mut f, 1), k(&mut f, 22));
    let ge = fcmp(&mut f, FCond::Ge, x, c15);
    let lo_chk = f.block();
    f.push(Branch(ge, hi, lo_chk));
    // too big: divide
    f.switch_to(hi);
    let (big_h, big_b, srch, srch_b, srch_done) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let c37 = kf(&mut f, 1e37);
    let kk = k(&mut f, 0);
    f.push(Jump(big_h));
    f.switch_to(big_h);
    let g = fcmp(&mut f, FCond::Ge, x, c37);
    f.push(Branch(g, big_b, srch));
    f.switch_to(big_b);
    let q = fbin(&mut f, FOp::Div, x, p22);
    f.push(Copy(x, q));
    f.push(Bin(BinOp::Add, e, e, c22));
    f.push(Jump(big_h));
    f.switch_to(srch);
    let p = pow10(&mut f, kk);
    let lim = fbin(&mut f, FOp::Mul, c15, p);
    let g = fcmp(&mut f, FCond::Ge, x, lim);
    f.push(Branch(g, srch_b, srch_done));
    f.switch_to(srch_b);
    f.push(Bin(BinOp::Add, kk, kk, one));
    f.push(Jump(srch));
    f.switch_to(srch_done);
    let p = pow10(&mut f, kk);
    let q = fbin(&mut f, FOp::Div, x, p);
    f.push(Copy(x, q));
    f.push(Bin(BinOp::Add, e, e, kk));
    f.push(Jump(scaled));
    // too small: multiply
    f.switch_to(lo_chk);
    let lt = fcmp(&mut f, FCond::Lt, x, c14);
    f.push(Branch(lt, up, scaled));
    f.switch_to(up);
    let (sm_h, sm_b, usrch, usrch_b, usrch_done) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let c8 = kf(&mut f, 1e-8);
    let uk = k(&mut f, 0);
    f.push(Jump(sm_h));
    f.switch_to(sm_h);
    let l = fcmp(&mut f, FCond::Lt, x, c8);
    f.push(Branch(l, sm_b, usrch));
    f.switch_to(sm_b);
    let q = fbin(&mut f, FOp::Mul, x, p22);
    f.push(Copy(x, q));
    f.push(Bin(BinOp::Sub, e, e, c22));
    f.push(Jump(sm_h));
    f.switch_to(usrch);
    let p = pow10(&mut f, uk);
    let t = fbin(&mut f, FOp::Mul, x, p);
    let l = fcmp(&mut f, FCond::Lt, t, c14);
    f.push(Branch(l, usrch_b, usrch_done));
    f.switch_to(usrch_b);
    f.push(Bin(BinOp::Add, uk, uk, one));
    f.push(Jump(usrch));
    f.switch_to(usrch_done);
    let p = pow10(&mut f, uk);
    let q = fbin(&mut f, FOp::Mul, x, p);
    f.push(Copy(x, q));
    f.push(Bin(BinOp::Sub, e, e, uk));
    f.push(Jump(scaled));

    // m = round(x); a carry to 1e15 becomes 1e14 with e + 1; then trim trailing zeros.
    f.switch_to(scaled);
    let (never, carry, strip, strip_b, sdone) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let half = kf(&mut f, 0.5);
    let y = fbin(&mut f, FOp::Add, x, half);
    let m = f.vreg();
    f.push(FToInt(m, y, never));
    let lim = k(&mut f, 1_000_000_000_000_000);
    let over = cmp(&mut f, Cond::Ge, m, lim);
    f.push(Branch(over, carry, strip));
    f.switch_to(never);
    f.push(Jump(never));
    f.switch_to(carry);
    let d14 = k(&mut f, 100_000_000_000_000);
    f.push(Copy(m, d14));
    f.push(Bin(BinOp::Add, e, e, one));
    f.push(Jump(strip));
    f.switch_to(strip);
    let (ten, z) = (k(&mut f, 10), k(&mut f, 0));
    let r = f.vreg();
    f.push(Rem(r, m, ten));
    let rz = cmp(&mut f, Cond::E, r, z);
    f.push(Branch(rz, strip_b, sdone));
    f.switch_to(strip_b);
    f.push(Div(m, m, ten));
    f.push(Bin(BinOp::Add, e, e, one));
    f.push(Jump(strip));

    // digits at [pos, pos+nd); ex = exponent of the leading digit.
    f.switch_to(sdone);
    let pos = call(&mut f, "rt_fmt_int", vec![m]);
    let end = num_end(&mut f);
    let nd = bin(&mut f, BinOp::Sub, end, pos);
    let t = bin(&mut f, BinOp::Add, e, nd);
    let ex = bin(&mut f, BinOp::Sub, t, one);
    let (c14i, m5) = (k(&mut f, 14), k(&mut f, -5));
    let (a1, a2) = (cmp(&mut f, Cond::G, ex, c14i), cmp(&mut f, Cond::L, ex, m5));
    let sci_c = bin(&mut f, BinOp::Or, a1, a2);
    let (sci, plain) = (f.block(), f.block());
    f.push(Branch(sci_c, sci, plain));

    f.switch_to(sci);
    let (frac, expo) = (f.block(), f.block());
    let d0 = f.vreg();
    f.push(Load8(d0, pos, 0));
    f.push(Store8(w, 0, d0));
    f.push(Bin(BinOp::Add, w, w, one));
    let multi = cmp(&mut f, Cond::G, nd, one);
    f.push(Branch(multi, frac, expo));
    f.switch_to(frac);
    put(&mut f, w, b'.');
    let (p1, n1) = (bin(&mut f, BinOp::Add, pos, one), bin(&mut f, BinOp::Sub, nd, one));
    let w2 = call(&mut f, "rt_put_digits", vec![w, p1, n1]);
    f.push(Copy(w, w2));
    f.push(Jump(expo));
    f.switch_to(expo);
    put(&mut f, w, b'e');
    let ps = call(&mut f, "rt_fmt_int", vec![ex]); // reuses numbuf: the digits were copied out above
    let pe = num_end(&mut f);
    let ln = bin(&mut f, BinOp::Sub, pe, ps);
    let w2 = call(&mut f, "rt_put_digits", vec![w, ps, ln]);
    f.push(Copy(w, w2));
    f.push(Jump(fin));

    f.switch_to(plain);
    let (below, atleast) = (f.block(), f.block());
    let z = k(&mut f, 0);
    let isneg = cmp(&mut f, Cond::L, ex, z);
    f.push(Branch(isneg, below, atleast));
    f.switch_to(below); // 0.000ddd
    put(&mut f, w, b'0');
    put(&mut f, w, b'.');
    let nz = k(&mut f, 0);
    let t = bin(&mut f, BinOp::Sub, nz, ex);
    let nzeros = bin(&mut f, BinOp::Sub, t, one);
    let w2 = call(&mut f, "rt_put_zeros", vec![w, nzeros]);
    let w3 = call(&mut f, "rt_put_digits", vec![w2, pos, nd]);
    f.push(Copy(w, w3));
    f.push(Jump(fin));
    f.switch_to(atleast); // ddd.ddd, ddd000.0
    let ip = bin(&mut f, BinOp::Add, ex, one);
    let ipd = f.vreg();
    f.push(Copy(ipd, ip));
    let (short, join, rest, none) = (f.block(), f.block(), f.block(), f.block());
    let sh = cmp(&mut f, Cond::L, nd, ip);
    f.push(Branch(sh, short, join));
    f.switch_to(short);
    f.push(Copy(ipd, nd));
    f.push(Jump(join));
    f.switch_to(join);
    let w2 = call(&mut f, "rt_put_digits", vec![w, pos, ipd]);
    let padn = bin(&mut f, BinOp::Sub, ip, ipd);
    let w3 = call(&mut f, "rt_put_zeros", vec![w2, padn]);
    f.push(Copy(w, w3));
    put(&mut f, w, b'.');
    let more = cmp(&mut f, Cond::G, nd, ip);
    f.push(Branch(more, rest, none));
    f.switch_to(rest);
    let (src, cnt) = (bin(&mut f, BinOp::Add, pos, ip), bin(&mut f, BinOp::Sub, nd, ip));
    let w2 = call(&mut f, "rt_put_digits", vec![w, src, cnt]);
    f.push(Copy(w, w2));
    f.push(Jump(fin));
    f.switch_to(none);
    put(&mut f, w, b'0');
    f.push(Jump(fin));

    f.switch_to(fin);
    let buf = data(&mut f, "fltbuf");
    let len = bin(&mut f, BinOp::Sub, w, buf);
    let s = str_new(&mut f, len);
    let d = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![d, buf, len]));
    f.push(Ret(Some(s)));
    f.finish()
}

/// rt_print_float(bits): the float and a newline to stdout.
fn rt_print_float() -> Func {
    let mut f = FnBuilder::new("rt_print_float", 1);
    let p0 = f.param(0);
    let s = call(&mut f, "rt_float_to_str", vec![p0]);
    f.push(Call(None, "rt_print_str".into(), vec![s]));
    f.push(Call(None, "rt_dec".into(), vec![s]));
    f.push(Ret(None));
    f.finish()
}

/// rt_print_str(s): the bytes and a newline to stdout. [s+16] is length-prefixed, as rt_write wants.
fn rt_print_str() -> Func {
    let mut f = FnBuilder::new("rt_print_str", 1);
    let (fd, c16) = (k(&mut f, 1), k(&mut f, 16));
    let s = f.param(0);
    let lp = bin(&mut f, BinOp::Add, s, c16);
    f.push(Call(None, "rt_write".into(), vec![fd, lp]));
    let nl = data(&mut f, "str_nl");
    f.push(Call(None, "rt_write".into(), vec![fd, nl]));
    f.push(Ret(None));
    f.finish()
}

// ---- lists: header, [16] len, [24] cap, [32] buf (rt_mem_alloc block, 8 bytes per element) ----

/// Branch to a new block that panics with rodata `msg` at `line` when `bad` is nonzero; continue in another.
fn panic_if(f: &mut FnBuilder, bad: V, msg: &str, line: V) {
    let (p, ok) = (f.block(), f.block());
    f.push(Branch(bad, p, ok));
    f.switch_to(p);
    let m = data(f, msg);
    f.push(Call(None, "rt_panic".into(), vec![m, line]));
    f.push(Jump(p)); // rt_panic never returns
    f.switch_to(ok);
}

/// Address of element i of list l, panicking at `line` unless 0 <= i < len.
fn elem_addr(f: &mut FnBuilder, l: V, i: V, line: V) -> V {
    let (zero, len) = (k(f, 0), load(f, l, 16));
    let (neg, past) = (cmp(f, Cond::L, i, zero), cmp(f, Cond::Ge, i, len));
    let bad = bin(f, BinOp::Or, neg, past);
    panic_if(f, bad, "msg_bounds", line);
    let (buf, three) = (load(f, l, 32), k(f, 3));
    let off = bin(f, BinOp::Shl, i, three);
    bin(f, BinOp::Add, buf, off)
}

/// rt_list_new(cap, refs) -> list; `refs` picks the drop fn that decs the elements.
fn rt_list_new() -> Func {
    let mut f = FnBuilder::new("rt_list_new", 2);
    let (cap, refs) = (f.param(0), f.param(1));
    let (small, go, r, p) = (f.block(), f.block(), f.block(), f.block());
    let (c, d) = (f.vreg(), f.vreg());
    f.push(Copy(c, cap));
    let four = k(&mut f, 4);
    let lt = cmp(&mut f, Cond::L, c, four); // at least 4, so push can always just double
    f.push(Branch(lt, small, go));
    f.switch_to(small);
    f.push(Copy(c, four));
    f.push(Jump(go));
    f.switch_to(go);
    f.push(Branch(refs, r, p));
    for (b, n) in [(r, "rt_list_drop_refs"), (p, "rt_list_drop_plain")] {
        f.switch_to(b);
        f.push(AddrFunc(d, n.into()));
        let (size, three) = (k(&mut f, 40), k(&mut f, 3));
        let l = call(&mut f, "rt_alloc", vec![size, d]);
        let bytes = bin(&mut f, BinOp::Shl, c, three);
        let buf = call(&mut f, "rt_mem_alloc", vec![bytes]);
        let zero = k(&mut f, 0);
        f.push(Store(l, 16, zero));
        f.push(Store(l, 24, c));
        f.push(Store(l, 32, buf));
        f.push(Ret(Some(l)));
    }
    f.finish()
}

/// Drop fn of a `some`, `ok` or `err` object whose payload (at `[24]`) is a ref; an `err` always has one.
fn rt_drop_payload() -> Func {
    let mut f = FnBuilder::new("rt_drop_payload", 1);
    let o = f.param(0);
    let v = load(&mut f, o, 24);
    f.push(Call(None, "rt_dec".into(), vec![v]));
    f.push(Ret(None));
    f.finish()
}

/// Drop fn of an `error` object: releases its message at `[16]`.
fn rt_error_drop() -> Func {
    let mut f = FnBuilder::new("rt_error_drop", 1);
    let o = f.param(0);
    let v = load(&mut f, o, 16);
    f.push(Call(None, "rt_dec".into(), vec![v]));
    f.push(Ret(None));
    f.finish()
}

fn rt_list_drop_plain() -> Func {
    let mut f = FnBuilder::new("rt_list_drop_plain", 1);
    let l = f.param(0);
    let buf = load(&mut f, l, 32);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Ret(None));
    f.finish()
}

/// Decs each element (rt_dec only queues them: this runs inside the free loop), then frees buf.
fn rt_list_drop_refs() -> Func {
    let mut f = FnBuilder::new("rt_list_drop_refs", 1);
    let l = f.param(0);
    let (head, body, done) = (f.block(), f.block(), f.block());
    let (len, buf, eight) = (load(&mut f, l, 16), load(&mut f, l, 32), k(&mut f, 8));
    let (p, three) = (f.vreg(), k(&mut f, 3));
    let n = bin(&mut f, BinOp::Shl, len, three);
    let end = bin(&mut f, BinOp::Add, buf, n);
    f.push(Copy(p, buf));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, p, end);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let e = load(&mut f, p, 0);
    f.push(Call(None, "rt_dec".into(), vec![e]));
    f.push(Bin(BinOp::Add, p, p, eight));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Ret(None));
    f.finish()
}

/// rt_list_get(l, i, line) -> elem, borrowed (not inc'd).
fn rt_list_get() -> Func {
    let mut f = FnBuilder::new("rt_list_get", 3);
    let (l, i, line) = (f.param(0), f.param(1), f.param(2));
    let a = elem_addr(&mut f, l, i, line);
    let v = load(&mut f, a, 0);
    f.push(Ret(Some(v)));
    f.finish()
}

/// rt_list_set(l, i, v, line) -> old elem: v moves in, the old element moves out to the caller.
fn rt_list_set() -> Func {
    let mut f = FnBuilder::new("rt_list_set", 4);
    let (l, i, line) = (f.param(0), f.param(1), f.param(3));
    let a = elem_addr(&mut f, l, i, line);
    let old = load(&mut f, a, 0);
    f.push(Store(a, 0, f.param(2)));
    f.push(Ret(Some(old)));
    f.finish()
}

/// rt_list_push(l, v): v moves in; a full buffer is doubled.
fn rt_list_push() -> Func {
    let mut f = FnBuilder::new("rt_list_push", 2);
    let (l, v) = (f.param(0), f.param(1));
    let (grow, put) = (f.block(), f.block());
    let (len, cap, three) = (load(&mut f, l, 16), load(&mut f, l, 24), k(&mut f, 3));
    let full = cmp(&mut f, Cond::E, len, cap);
    f.push(Branch(full, grow, put));
    f.switch_to(grow);
    let (old, one) = (load(&mut f, l, 32), k(&mut f, 1));
    let cap2 = bin(&mut f, BinOp::Shl, cap, one);
    let nbytes = bin(&mut f, BinOp::Shl, cap2, three);
    let buf = call(&mut f, "rt_mem_alloc", vec![nbytes]);
    let used = bin(&mut f, BinOp::Shl, len, three);
    f.push(Call(None, "rt_memcpy".into(), vec![buf, old, used]));
    f.push(Call(None, "rt_mem_free".into(), vec![old]));
    f.push(Store(l, 24, cap2));
    f.push(Store(l, 32, buf));
    f.push(Jump(put));
    f.switch_to(put);
    let (buf, one) = (load(&mut f, l, 32), k(&mut f, 1));
    let off = bin(&mut f, BinOp::Shl, len, three);
    let a = bin(&mut f, BinOp::Add, buf, off);
    f.push(Store(a, 0, v));
    let len1 = bin(&mut f, BinOp::Add, len, one);
    f.push(Store(l, 16, len1));
    f.push(Ret(None));
    f.finish()
}

/// rt_list_pop(l, line) -> last elem, owned by the caller.
fn rt_list_pop() -> Func {
    let mut f = FnBuilder::new("rt_list_pop", 2);
    let (l, line) = (f.param(0), f.param(1));
    let (len, zero, one) = (load(&mut f, l, 16), k(&mut f, 0), k(&mut f, 1));
    let empty = cmp(&mut f, Cond::E, len, zero);
    panic_if(&mut f, empty, "msg_pop_empty", line);
    let n = bin(&mut f, BinOp::Sub, len, one);
    f.push(Store(l, 16, n));
    let (buf, three) = (load(&mut f, l, 32), k(&mut f, 3));
    let off = bin(&mut f, BinOp::Shl, n, three);
    let a = bin(&mut f, BinOp::Add, buf, off);
    let v = load(&mut f, a, 0);
    f.push(Ret(Some(v)));
    f.finish()
}

fn rt_list_len() -> Func {
    let mut f = FnBuilder::new("rt_list_len", 1);
    let l = f.param(0);
    let n = load(&mut f, l, 16);
    f.push(Ret(Some(n)));
    f.finish()
}

/// Handler for SIGSEGV/SIGBUS (runs on the alternate stack): `panic: stack overflow`, exit 101.
/// shortcut: every SIGSEGV is reported as stack overflow; distinguish via si_addr vs stack bounds if compiler bugs start hiding behind it.
fn rt_overflow_handler() -> Func {
    let mut f = FnBuilder::new("rt_overflow_handler", 0);
    let (fd, p) = (k(&mut f, 2), data(&mut f, "msg_stack_overflow"));
    f.push(Call(None, "rt_write".into(), vec![fd, p]));
    exit_group(&mut f, 101);
    f.push(Ret(None));
    f.finish()
}

/// sigaction restorer: required by SA_RESTORER but never run, the handler exits.
fn rt_sigreturn_stub() -> Func {
    let mut f = FnBuilder::new("rt_sigreturn_stub", 0);
    let (nr, r) = (k(&mut f, 15), f.vreg());
    f.push(Syscall(r, vec![nr]));
    f.push(Ret(None));
    f.finish()
}

/// 64 KiB alternate stack plus SIGSEGV/SIGBUS handlers, so a blown stack can still report.
fn install_overflow_handler(s: &mut FnBuilder) {
    let len = k(s, 65536);
    let stack = mmap(s, len);
    let (ss, sa) = (data(s, "sigaltstack_buf"), data(s, "sigaction_buf"));
    let (zero, h, rs) = (k(s, 0), s.vreg(), s.vreg());
    s.push(AddrFunc(h, "rt_overflow_handler".into()));
    s.push(AddrFunc(rs, "rt_sigreturn_stub".into()));
    s.push(Store(ss, 0, stack));
    s.push(Store(ss, 8, zero));
    s.push(Store(ss, 16, len));
    let (nr, r) = (k(s, 131), s.vreg());
    s.push(Syscall(r, vec![nr, ss, zero]));
    let flags = k(s, 0x04000004 | 0x08000000);
    s.push(Store(sa, 0, h));
    s.push(Store(sa, 8, flags));
    s.push(Store(sa, 16, rs));
    s.push(Store(sa, 24, zero));
    let eight = k(s, 8);
    for sig in [11, 7] {
        let (nr, sg) = (k(s, 13), k(s, sig));
        s.push(Syscall(r, vec![nr, sg, sa, zero, eight]));
    }
}

pub fn add_runtime(m: &mut Module, leak_check: bool) {
    let mut s = FnBuilder::new("_start", 0);
    install_overflow_handler(&mut s);
    s.push(Call(None, "u_main".into(), vec![]));
    if leak_check {
        let (leak, ok) = (s.block(), s.block());
        let lo = data(&mut s, "live_objects");
        let n = load(&mut s, lo, 0);
        s.push(Branch(n, leak, ok));
        s.switch_to(leak);
        let (fd, zero, pre, post) = (k(&mut s, 2), k(&mut s, 0), data(&mut s, "leak_pre"), data(&mut s, "leak_post"));
        s.push(Call(None, "rt_write".into(), vec![fd, pre]));
        s.push(Call(None, "rt_write_int".into(), vec![fd, n, zero]));
        s.push(Call(None, "rt_write".into(), vec![fd, post]));
        exit_group(&mut s, 102);
        s.push(Ret(None));
        s.switch_to(ok);
    }
    exit_group(&mut s, 0);
    s.push(Ret(None)); // unreachable: exit_group never returns
    m.funcs.extend([
        s.finish(), rt_oom(), rt_overflow_handler(), rt_sigreturn_stub(), rt_write(), rt_fmt_int(), rt_write_int(), rt_print_int(), rt_print_bool(), rt_panic(),
        rt_mem_alloc(leak_check), rt_mem_free(leak_check), rt_alloc(), rt_inc(), rt_dec(),
        rt_memcpy(), rt_str_concat(), rt_str_eq(), rt_str_len(), rt_int_to_str(), rt_print_str(),
        rt_list_new(), rt_list_drop_plain(), rt_list_drop_refs(), rt_list_get(), rt_list_set(), rt_list_push(),
        rt_list_pop(), rt_list_len(), rt_drop_payload(), rt_error_drop(),
        rt_put_digits(), rt_put_zeros(), rt_float_to_str(), rt_print_float(),
    ]);
    // The one shared `none`: immortal (rc = -1, drop = 0), tag 0.
    m.rodata.push(("opt_none".into(), [(-1i64).to_le_bytes(), [0; 8], [0; 8]].concat()));
    // The one shared `ok` of every `-> !` function: immortal, tag 0, no payload.
    m.rodata.push(("res_ok_void".into(), [(-1i64).to_le_bytes(), [0; 8], [0; 8]].concat()));
    let table: Vec<u8> = (0..=22).flat_map(|i| format!("1e{i}").parse::<f64>().unwrap().to_le_bytes()).collect();
    m.rodata.push(("pow10".into(), table));
    for (n, b) in [
        ("panic_pre", &b"panic at "[..]),
        ("str_colon", b":"),
        ("str_colon_sp", b": "),
        ("str_nl", b"\n"),
        ("str_true", b"true\n"),
        ("str_false", b"false\n"),
        ("msg_stack_overflow", b"panic: stack overflow\n"),
        ("msg_oom", b"panic: out of memory\n"),
        ("msg_uaf", b"use after free (compiler bug)"),
        ("msg_bounds", b"index out of bounds"),
        ("msg_pop_empty", b"pop from empty list"),
        ("leak_pre", b"leak: "),
        ("leak_post", b" objects\n"),
    ] {
        m.rodata.push((n.into(), lp(b)));
    }
    m.data.push(("numbuf".into(), 40));
    m.data.push(("fltbuf".into(), 64));
    m.data.push(("sigaltstack_buf".into(), 24));
    m.data.push(("sigaction_buf".into(), 32));
    m.data.push(("free_lists".into(), 8 * (SMALL_MAX as u64 / 16 + 1)));
    for n in ["chunk_ptr", "chunk_end", "pending", "freeing", "live_objects"] {
        m.data.push((n.into(), 8));
    }
}
