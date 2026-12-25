//! Runtime of the everyday `str` and `list` methods: changing case, trimming, replacing, comparing, text to float, sorting.
use crate::ir::{BinOp, BlockId, FCond, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, bytes, call, cmp, count_loop, data, drop_addr, elem_addr, elem_at, fcmp, k, load, lp, panic_if, pow10, ret_int_opt, str_new};
use crate::x86::Cond;

/// Letters of U+0000..U+017F as `rt_str_upper` / `rt_str_lower` map them, one u32 each; a letter whose other form is
/// longer, outside this range or does not map back stays as it is.
fn case_table(upper: bool) -> Vec<u8> {
    let one = |mut cs: Box<dyn Iterator<Item = char>>| cs.next().filter(|c| cs.next().is_none() && *c < '\u{180}');
    let up = |c: char| one(Box::new(c.to_uppercase()));
    let low = |c: char| one(Box::new(c.to_lowercase()));
    ('\0'..'\u{180}')
        .map(|c| {
            let to = if upper { up(c).filter(|u| low(*u) == Some(c)) } else { low(c).filter(|l| up(*l) == Some(c)) };
            to.unwrap_or(c)
        })
        .flat_map(|c| (c as u32).to_le_bytes())
        .collect()
}

/// `name(s)` -> new str of the same length with every letter mapped through rodata `table`. Only the characters
/// U+00C0..U+017F are mapped besides ASCII: two bytes, the first 0xC3..=0xC5. All other bytes are copied.
fn str_case(name: &str, table: &str) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let s = f.param(0);
    let (n, table) = (load(&mut f, s, 16), data(&mut f, table));
    let r = str_new(&mut f, n);
    let mapped = |f: &mut FnBuilder, c: V| {
        let (two, m) = (k(f, 2), f.vreg());
        let off = bin(f, BinOp::Shl, c, two);
        let p = bin(f, BinOp::Add, table, off);
        f.push(Load32(m, p, 0));
        m
    };
    let (i, one, c, d, c80) = (k(&mut f, 0), k(&mut f, 1), f.vreg(), f.vreg(), k(&mut f, 0x80));
    let (head, body, lead, second, pair, single, ascii, step, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, n);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let (from, to) = (bin(&mut f, BinOp::Add, s, i), bin(&mut f, BinOp::Add, r, i));
    f.push(Load8(c, from, 24));
    f.push(Store8(to, 24, c));
    let (c3, c5) = (k(&mut f, 0xC3), k(&mut f, 0xC5));
    let (ge, le) = (cmp(&mut f, Cond::Ge, c, c3), cmp(&mut f, Cond::Le, c, c5));
    let is_lead = bin(&mut f, BinOp::And, ge, le);
    f.push(Branch(is_lead, lead, single));
    f.switch_to(lead);
    let next = bin(&mut f, BinOp::Add, i, one);
    let more = cmp(&mut f, Cond::L, next, n);
    f.push(Branch(more, second, step));
    f.switch_to(second);
    f.push(Load8(d, from, 25));
    let top = k(&mut f, 0xC0);
    let high = bin(&mut f, BinOp::And, d, top);
    let cont = cmp(&mut f, Cond::E, high, c80);
    f.push(Branch(cont, pair, step));
    f.switch_to(pair); // 110xxxyy 10yyyyyy
    let (low5, low6, six) = (k(&mut f, 0x1F), k(&mut f, 0x3F), k(&mut f, 6));
    let (hi, lo) = (bin(&mut f, BinOp::And, c, low5), bin(&mut f, BinOp::And, d, low6));
    let hi = bin(&mut f, BinOp::Shl, hi, six);
    let cp = bin(&mut f, BinOp::Or, hi, lo);
    let m = mapped(&mut f, cp);
    let (hi, lo) = (bin(&mut f, BinOp::Shr, m, six), bin(&mut f, BinOp::And, m, low6));
    let (b1, b2) = (bin(&mut f, BinOp::Or, hi, top), bin(&mut f, BinOp::Or, lo, c80));
    f.push(Store8(to, 24, b1));
    f.push(Store8(to, 25, b2));
    f.push(Copy(i, next));
    f.push(Jump(step));
    f.switch_to(single);
    let small = cmp(&mut f, Cond::L, c, c80);
    f.push(Branch(small, ascii, step));
    f.switch_to(ascii);
    let m = mapped(&mut f, c);
    f.push(Store8(to, 24, m));
    f.push(Jump(step));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_trim(s) -> new str without the spaces, tabs, line ends (and vertical tabs, form feeds) at both ends.
fn rt_str_trim() -> Func {
    let mut f = FnBuilder::new("rt_str_trim", 1);
    let s = f.param(0);
    let (a, b, zero, one) = (k(&mut f, 0), load(&mut f, s, 16), k(&mut f, 0), k(&mut f, 1));
    for front in [true, false] {
        let (head, look, skip, done) = (f.block(), f.block(), f.block(), f.block());
        f.push(Jump(head));
        f.switch_to(head);
        let more = cmp(&mut f, Cond::L, a, b);
        f.push(Branch(more, look, done));
        f.switch_to(look);
        let (p, c) = (bin(&mut f, BinOp::Add, s, if front { a } else { b }), f.vreg());
        f.push(Load8(c, p, if front { 24 } else { 23 }));
        let (space, tab, cr) = (k(&mut f, 32), k(&mut f, 9), k(&mut f, 13));
        let (ge, le) = (cmp(&mut f, Cond::Ge, c, tab), cmp(&mut f, Cond::Le, c, cr));
        let (ctl, sp) = (bin(&mut f, BinOp::And, ge, le), cmp(&mut f, Cond::E, c, space));
        let blank = bin(&mut f, BinOp::Or, ctl, sp);
        f.push(Branch(blank, skip, done));
        f.switch_to(skip);
        f.push(if front { Bin(BinOp::Add, a, a, one) } else { Bin(BinOp::Sub, b, b, one) });
        f.push(Jump(head));
        f.switch_to(done);
    }
    let r = call(&mut f, "rt_str_slice", vec![s, a, b, zero]);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_replace(s, old, new, line) -> new str; an empty `old` panics.
fn rt_str_replace() -> Func {
    let mut f = FnBuilder::new("rt_str_replace", 4);
    let (s, old, new, line) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (len, zero) = (load(&mut f, old, 16), k(&mut f, 0));
    let empty = cmp(&mut f, Cond::E, len, zero);
    panic_if(&mut f, empty, "msg_replace_empty", line);
    let parts = call(&mut f, "rt_str_split", vec![s, old, line]);
    let r = call(&mut f, "rt_list_join", vec![parts, new]);
    f.push(Call(None, "rt_dec".into(), vec![parts]));
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_has_at(s, t, i) -> whether t is in s at byte i, which may be out of bounds.
fn rt_str_has_at() -> Func {
    let mut f = FnBuilder::new("rt_str_has_at", 3);
    let (s, t, i) = (f.param(0), f.param(1), f.param(2));
    let (ls, lt, zero, one) = (load(&mut f, s, 16), load(&mut f, t, 16), k(&mut f, 0), k(&mut f, 1));
    let end = bin(&mut f, BinOp::Add, i, lt);
    let (low, high) = (cmp(&mut f, Cond::L, i, zero), cmp(&mut f, Cond::G, end, ls));
    let out = bin(&mut f, BinOp::Or, low, high);
    let (no, start) = (f.block(), f.block());
    f.push(Branch(out, no, start));
    f.switch_to(start);
    let at = bin(&mut f, BinOp::Add, s, i);
    count_loop(&mut f, lt, 1, |f, j| {
        let (p, q, x, y) = (bin(f, BinOp::Add, at, j), bin(f, BinOp::Add, t, j), f.vreg(), f.vreg());
        f.push(Load8(x, p, 24));
        f.push(Load8(y, q, 24));
        let (same, next) = (cmp(f, Cond::E, x, y), f.block());
        f.push(Branch(same, next, no));
        f.switch_to(next);
    });
    f.push(Ret(Some(one)));
    f.switch_to(no);
    f.push(Ret(Some(zero)));
    f.finish()
}

/// rt_str_cmp(a, b) -> negative, 0 or positive: by unsigned bytes, a str before a longer one that starts with it.
fn rt_str_cmp() -> Func {
    let mut f = FnBuilder::new("rt_str_cmp", 2);
    let (a, b, n, i) = (f.param(0), f.param(1), f.vreg(), k(&mut f, 0));
    let (la, lb) = (load(&mut f, a, 16), load(&mut f, b, 16));
    let (longer, start) = (f.block(), f.block());
    f.push(Copy(n, la));
    let c = cmp(&mut f, Cond::G, la, lb);
    f.push(Branch(c, longer, start));
    f.switch_to(longer);
    f.push(Copy(n, lb));
    f.push(Jump(start));
    f.switch_to(start);
    // Equal words are skipped 8 bytes at a time; the first byte that differs decides.
    for step in [8, 1] {
        let (head, body, next, done) = (f.block(), f.block(), f.block(), f.block());
        let (st, x, y) = (k(&mut f, step), f.vreg(), f.vreg());
        f.push(Jump(head));
        f.switch_to(head);
        let end = bin(&mut f, BinOp::Add, i, st);
        let more = cmp(&mut f, Cond::Le, end, n);
        f.push(Branch(more, body, done));
        f.switch_to(body);
        for (v, p) in [(x, a), (y, b)] {
            let p = bin(&mut f, BinOp::Add, p, i);
            f.push(if step == 8 { Load(v, p, 24) } else { Load8(v, p, 24) });
        }
        let same = cmp(&mut f, Cond::E, x, y);
        if step == 8 {
            f.push(Branch(same, next, done));
        } else {
            let differ = f.block();
            f.push(Branch(same, next, differ));
            f.switch_to(differ);
            let d = bin(&mut f, BinOp::Sub, x, y);
            f.push(Ret(Some(d)));
        }
        f.switch_to(next);
        f.push(Copy(i, end));
        f.push(Jump(head));
        f.switch_to(done);
    }
    let d = bin(&mut f, BinOp::Sub, la, lb);
    f.push(Ret(Some(d)));
    f.finish()
}

/// rt_str_byte(s, i) -> byte i of s, or -1 at its end.
fn rt_str_byte() -> Func {
    let mut f = FnBuilder::new("rt_str_byte", 2);
    let (s, i) = (f.param(0), f.param(1));
    let (n, c, inside, end) = (load(&mut f, s, 16), k(&mut f, -1), f.block(), f.block());
    let more = cmp(&mut f, Cond::L, i, n);
    f.push(Branch(more, inside, end));
    f.switch_to(inside);
    let p = bin(&mut f, BinOp::Add, s, i);
    f.push(Load8(c, p, 24));
    f.push(Jump(end));
    f.switch_to(end);
    f.push(Ret(Some(c)));
    f.finish()
}

/// Read digits of s from i on, running `each(f, digit)`; at least one, or go to `fail`. Leaves i after them and the byte
/// there in c.
fn digits(f: &mut FnBuilder, s: V, i: V, c: V, fail: BlockId, each: impl FnOnce(&mut FnBuilder, V)) {
    let (head, body, done, ok) = (f.block(), f.block(), f.block(), f.block());
    let (seen, zero, one, c0, c9) = (k(f, 0), k(f, 0), k(f, 1), k(f, 48), k(f, 9));
    f.push(Jump(head));
    f.switch_to(head);
    f.push(Call(Some(c), "rt_str_byte".into(), vec![s, i]));
    let d = bin(f, BinOp::Sub, c, c0);
    let (lo, hi) = (cmp(f, Cond::L, d, zero), cmp(f, Cond::G, d, c9));
    let other = bin(f, BinOp::Or, lo, hi);
    f.push(Branch(other, done, body));
    f.switch_to(body);
    each(f, d);
    f.push(Copy(seen, one));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Branch(seen, ok, fail));
    f.switch_to(ok);
}

/// `n = 10 * n + d` while n < 10^17, else `full = 1`.
fn add_digit(f: &mut FnBuilder, n: V, d: V, full: V) {
    let (fits, over, next, max, ten) = (f.block(), f.block(), f.block(), k(f, 100_000_000_000_000_000), k(f, 10));
    let room = cmp(f, Cond::L, n, max);
    f.push(Branch(room, fits, over));
    f.switch_to(fits);
    f.push(Bin(BinOp::Mul, n, n, ten));
    f.push(Bin(BinOp::Add, n, n, d));
    f.push(Jump(next));
    f.switch_to(over);
    f.push(Const(full, 1));
    f.push(Jump(next));
    f.switch_to(next);
}

/// rt_str_to_float(s) -> float?: an optional `-`, digits, optional `.` digits, optional e or E, sign and digits; the
/// nearest float (ties to even), none if that is infinite.
fn rt_str_to_float() -> Func {
    let mut f = FnBuilder::new("rt_str_to_float", 1);
    let s = f.param(0);
    let (zero, one, fail) = (k(&mut f, 0), k(&mut f, 1), f.block());
    let c = call(&mut f, "rt_str_byte", vec![s, zero]);
    let minus = k(&mut f, b'-' as i64);
    let (neg, i) = (cmp(&mut f, Cond::E, c, minus), f.vreg());
    f.push(Copy(i, neg));
    // The number is w * 10^e, if w has not run full; `point` counts the digits before the `.`.
    let (w, full, point, frac, e, e_full) = (k(&mut f, 0), k(&mut f, 0), k(&mut f, 0), k(&mut f, 0), k(&mut f, 0), k(&mut f, 0));
    digits(&mut f, s, i, c, fail, |f, d| {
        add_digit(f, w, d, full);
        f.push(Bin(BinOp::Add, point, point, one));
    });
    let (dot, exp, sign, end) = (f.block(), f.block(), f.block(), f.block());
    let ch = k(&mut f, b'.' as i64);
    let is_dot = cmp(&mut f, Cond::E, c, ch);
    f.push(Branch(is_dot, dot, exp));
    f.switch_to(dot);
    f.push(Bin(BinOp::Add, i, i, one));
    digits(&mut f, s, i, c, fail, |f, d| {
        add_digit(f, w, d, full);
        f.push(Bin(BinOp::Add, frac, frac, one));
    });
    f.push(Jump(exp));
    f.switch_to(exp);
    let (case, ch) = (k(&mut f, 32), k(&mut f, b'e' as i64));
    let low = bin(&mut f, BinOp::Or, c, case);
    let is_e = cmp(&mut f, Cond::E, low, ch);
    f.push(Branch(is_e, sign, end));
    f.switch_to(sign);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Call(Some(c), "rt_str_byte".into(), vec![s, i]));
    let plus = k(&mut f, b'+' as i64);
    let (down, up) = (cmp(&mut f, Cond::E, c, minus), cmp(&mut f, Cond::E, c, plus));
    let signed = bin(&mut f, BinOp::Or, down, up);
    f.push(Bin(BinOp::Add, i, i, signed));
    // An exponent that runs full is far beyond what the digits of any text could make up for.
    digits(&mut f, s, i, c, fail, |f, d| add_digit(f, e, d, e_full));
    let flip = f.block();
    f.push(Branch(down, flip, end));
    f.switch_to(flip);
    f.push(Bin(BinOp::Sub, e, zero, e));
    f.push(Jump(end));
    f.switch_to(end);
    let (all, m1) = (f.block(), k(&mut f, -1));
    let ended = cmp(&mut f, Cond::E, c, m1);
    f.push(Branch(ended, all, fail));

    f.switch_to(all);
    let (r, some, few, near, by, times, slow, finish) = (k(&mut f, 0), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(w, some, finish));
    f.switch_to(some);
    f.push(Bin(BinOp::Add, point, point, e));
    f.push(Bin(BinOp::Sub, e, e, frac));
    f.push(Branch(full, slow, few));
    // w and 10^|e| are exact floats: one rounding, so the result is the nearest float.
    f.switch_to(few);
    let (max, lo, hi) = (k(&mut f, 1 << 53), k(&mut f, -22), k(&mut f, 22));
    let (c1, c2, c3) = (cmp(&mut f, Cond::Le, w, max), cmp(&mut f, Cond::Ge, e, lo), cmp(&mut f, Cond::Le, e, hi));
    let c = bin(&mut f, BinOp::And, c1, c2);
    let quick = bin(&mut f, BinOp::And, c, c3);
    f.push(Branch(quick, near, slow));
    f.switch_to(near);
    let x = f.vreg();
    f.push(IntToF(x, w));
    let small = cmp(&mut f, Cond::L, e, zero);
    f.push(Branch(small, by, times));
    f.switch_to(by);
    let abs = bin(&mut f, BinOp::Sub, zero, e);
    let p = pow10(&mut f, abs);
    f.push(FBin(FOp::Div, r, x, p));
    f.push(Jump(finish));
    f.switch_to(times);
    let p = pow10(&mut f, e);
    f.push(FBin(FOp::Mul, r, x, p));
    f.push(Jump(finish));
    f.switch_to(slow);
    f.push(Call(Some(r), "rt_float_nearest".into(), vec![s, neg, point]));
    let large = cmp(&mut f, Cond::L, r, zero);
    f.push(Branch(large, fail, finish));

    f.switch_to(finish);
    let c63 = k(&mut f, 63);
    let sign = bin(&mut f, BinOp::Shl, neg, c63);
    let bits = bin(&mut f, BinOp::Or, r, sign);
    ret_int_opt(&mut f, bits, one);
    f.switch_to(fail);
    let none = data(&mut f, "opt_none");
    f.push(Ret(Some(none)));
    f.finish()
}

// Exact decimal numbers for rt_float_nearest: LIMBS words of 9 digits, the first WHOLE before the decimal point. The
// fraction holds the 1075 digits that a number halfway between two floats can have; the last word only says that
// something smaller follows.
const WHOLE: i64 = 35;
const LIMBS: i64 = WHOLE + 125 + 1;
const LIMB: i64 = 1_000_000_000;

/// Address of word i of the number at `n`.
fn limb(f: &mut FnBuilder, n: V, i: V) -> V {
    let three = k(f, 3);
    let off = bin(f, BinOp::Shl, i, three);
    bin(f, BinOp::Add, n, off)
}

/// rt_dec_double(n, s): n = n * 2^s, for s < 30.
fn rt_dec_double() -> Func {
    let mut f = FnBuilder::new("rt_dec_double", 2);
    let (n, s) = (f.param(0), f.param(1));
    let (limbs, last, base, carry) = (k(&mut f, LIMBS), k(&mut f, LIMBS - 1), k(&mut f, LIMB), k(&mut f, 0));
    count_loop(&mut f, limbs, 1, |f, i| {
        let i = bin(f, BinOp::Sub, last, i);
        let (p, r) = (limb(f, n, i), f.vreg());
        let v = load(f, p, 0);
        let v = bin(f, BinOp::Shl, v, s);
        let v = bin(f, BinOp::Add, v, carry);
        f.push(Rem(r, v, base));
        f.push(Store(p, 0, r));
        f.push(Div(carry, v, base));
    });
    f.push(Ret(None));
    f.finish()
}

/// rt_dec_halve(n, s): n = n / 2^s, for s < 30.
fn rt_dec_halve() -> Func {
    let mut f = FnBuilder::new("rt_dec_halve", 2);
    let (n, s) = (f.param(0), f.param(1));
    let (limbs, last, base, rem, one) = (k(&mut f, LIMBS), k(&mut f, LIMBS - 1), k(&mut f, LIMB), k(&mut f, 0), k(&mut f, 1));
    let pow = bin(&mut f, BinOp::Shl, one, s);
    let mask = bin(&mut f, BinOp::Sub, pow, one);
    count_loop(&mut f, limbs, 1, |f, i| {
        let p = limb(f, n, i);
        let (v, high) = (load(f, p, 0), bin(f, BinOp::Mul, rem, base));
        let v = bin(f, BinOp::Add, v, high);
        let q = bin(f, BinOp::Shr, v, s);
        f.push(Store(p, 0, q));
        f.push(Bin(BinOp::And, rem, v, mask));
    });
    let zero = k(&mut f, 0);
    let (p, lost) = (limb(&mut f, n, last), cmp(&mut f, Cond::Ne, rem, zero));
    let v = load(&mut f, p, 0);
    let v = bin(&mut f, BinOp::Or, v, lost);
    f.push(Store(p, 0, v));
    f.push(Ret(None));
    f.finish()
}

/// rt_dec_whole(n) -> the part of n before the decimal point, or i64::MAX if that may be 2^62 or more.
fn rt_dec_whole() -> Func {
    let mut f = FnBuilder::new("rt_dec_whole", 1);
    let n = f.param(0);
    let (whole, base, r, max, large) = (k(&mut f, WHOLE), k(&mut f, LIMB), k(&mut f, 0), k(&mut f, 9 * LIMB), f.block());
    count_loop(&mut f, whole, 1, |f, i| {
        let (over, ok) = (cmp(f, Cond::Ge, r, max), f.block());
        f.push(Branch(over, large, ok));
        f.switch_to(ok);
        let p = limb(f, n, i);
        let v = load(f, p, 0);
        f.push(Bin(BinOp::Mul, r, r, base));
        f.push(Bin(BinOp::Add, r, r, v));
    });
    f.push(Ret(Some(r)));
    f.switch_to(large);
    let m = k(&mut f, i64::MAX);
    f.push(Ret(Some(m)));
    f.finish()
}

/// rt_float_nearest(s, i, point) -> bits of the float nearest to the nonzero digits (and one `.`) of s from byte i on, of
/// which the first `point` (any int) stand before the decimal point; -1 if that is infinite.
/// The exact decimal value is doubled or halved until its whole part has the 53 bits of a float, then rounded.
/// shortcut: up to ~0.1 ms for numbers above 1e40 or below 1e-40; keep the range of nonzero words if that ever matters.
fn rt_float_nearest() -> Func {
    let mut f = FnBuilder::new("rt_float_nearest", 3);
    let (s, i, pos) = (f.param(0), f.param(1), f.param(2));
    let (zero, one, size) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 8 * LIMBS));
    let n = call(&mut f, "rt_mem_alloc", vec![size]); // zeroed
    let (scan, look, digit, place, tiny, put, skip, start, large) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(scan));
    f.switch_to(scan);
    let c = call(&mut f, "rt_str_byte", vec![s, i]);
    f.push(Bin(BinOp::Add, i, i, one));
    let ch = k(&mut f, b'.' as i64);
    let dot = cmp(&mut f, Cond::E, c, ch);
    f.push(Branch(dot, scan, look));
    f.switch_to(look);
    let (c0, c9) = (k(&mut f, 48), k(&mut f, 9));
    let d = bin(&mut f, BinOp::Sub, c, c0);
    let (lo, hi) = (cmp(&mut f, Cond::L, d, zero), cmp(&mut f, Cond::G, d, c9));
    let end = bin(&mut f, BinOp::Or, lo, hi);
    f.push(Branch(end, start, digit));
    f.switch_to(digit);
    f.push(Bin(BinOp::Sub, pos, pos, one)); // the digit counts 10^pos
    f.push(Branch(d, place, scan));
    f.switch_to(place);
    let (top, low) = (k(&mut f, 9 * WHOLE), k(&mut f, 9 * (LIMBS - 1 - WHOLE)));
    let huge = cmp(&mut f, Cond::Ge, pos, top);
    f.push(Branch(huge, large, tiny));
    f.switch_to(tiny);
    let at = bin(&mut f, BinOp::Add, pos, low);
    let below = cmp(&mut f, Cond::L, at, zero);
    f.push(Branch(below, skip, put));
    f.switch_to(skip);
    f.push(Store(n, 8 * (LIMBS as i32 - 1), one));
    f.push(Jump(scan));
    f.switch_to(put);
    let (q, r, unit, last) = (f.vreg(), f.vreg(), f.vreg(), k(&mut f, LIMBS - 2));
    f.push(Div(q, at, c9));
    f.push(Rem(r, at, c9));
    let ten_r = pow10(&mut f, r);
    f.push(FToInt(unit, ten_r, large)); // 1..=10^8
    let v = bin(&mut f, BinOp::Mul, d, unit);
    let word = bin(&mut f, BinOp::Sub, last, q);
    let p = limb(&mut f, n, word);
    let old = load(&mut f, p, 0);
    let v = bin(&mut f, BinOp::Add, old, v);
    f.push(Store(p, 0, v));
    f.push(Jump(scan));

    // value = n * 2^e
    f.switch_to(start);
    let e = k(&mut f, 0);
    let (head, halve, low, double, fit, round) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let m = call(&mut f, "rt_dec_whole", vec![n]);
    let c = k(&mut f, 1 << 53);
    let big = cmp(&mut f, Cond::Ge, m, c);
    f.push(Branch(big, halve, low));
    let pick = |f: &mut FnBuilder, by: V, m: V, c: Cond, steps: &[(i64, i64)]| { // by = the s of the last (s, limit) with `m c limit`
        for &(s, limit) in steps {
            let (yes, next, limit) = (f.block(), f.block(), k(f, limit));
            let hit = cmp(f, c, m, limit);
            f.push(Branch(hit, yes, next));
            f.switch_to(yes);
            f.push(Const(by, s));
            f.push(Jump(next));
            f.switch_to(next);
        }
    };
    f.switch_to(halve);
    let by = k(&mut f, 1);
    pick(&mut f, by, m, Cond::Ge, &[(4, 1 << 57), (9, 1 << 62)]);
    f.push(Call(None, "rt_dec_halve".into(), vec![n, by]));
    f.push(Bin(BinOp::Add, e, e, by));
    f.push(Jump(head));
    f.switch_to(low);
    let (c52, room, min) = (k(&mut f, 1 << 52), f.vreg(), k(&mut f, -1074));
    f.push(Bin(BinOp::Sub, room, e, min));
    let (small, left) = (cmp(&mut f, Cond::L, m, c52), cmp(&mut f, Cond::G, room, zero));
    let more = bin(&mut f, BinOp::And, small, left);
    f.push(Branch(more, double, round));
    f.switch_to(double);
    let by = k(&mut f, 1);
    pick(&mut f, by, m, Cond::L, &[(8, 1 << 45), (29, 1 << 24)]);
    let far = cmp(&mut f, Cond::G, by, room); // subnormal floats stop at 2^-1074
    let less = f.block();
    f.push(Branch(far, less, fit));
    f.switch_to(less);
    f.push(Copy(by, room));
    f.push(Jump(fit));
    f.switch_to(fit);
    f.push(Call(None, "rt_dec_double".into(), vec![n, by]));
    f.push(Bin(BinOp::Sub, e, e, by));
    f.push(Jump(head));

    f.switch_to(round);
    // The fraction against one half: its first word, then whether anything follows; a tie goes to the even neighbour.
    let (half, rest, words) = (k(&mut f, LIMB / 2), bin(&mut f, BinOp::And, m, one), k(&mut f, LIMBS - 1 - WHOLE));
    let first = load(&mut f, n, 8 * WHOLE as i32);
    count_loop(&mut f, words, 1, |f, i| {
        let p = limb(f, n, i);
        let v = load(f, p, 8 * (WHOLE as i32 + 1));
        f.push(Bin(BinOp::Or, rest, rest, v));
    });
    let (above, equal) = (cmp(&mut f, Cond::G, first, half), cmp(&mut f, Cond::E, first, half));
    let rest = cmp(&mut f, Cond::Ne, rest, zero);
    let tie_up = bin(&mut f, BinOp::And, equal, rest);
    let up = bin(&mut f, BinOp::Or, above, tie_up);
    f.push(Bin(BinOp::Add, m, m, up));
    let (emax, ok) = (k(&mut f, 971), f.block());
    let over = cmp(&mut f, Cond::G, e, emax);
    f.push(Branch(over, large, ok));
    f.switch_to(ok);
    // The leading bit of m adds 1 to the exponent field: right for subnormal floats (m < 2^52) and for m = 2^53 too.
    let (field, c52) = (bin(&mut f, BinOp::Sub, e, min), k(&mut f, 52));
    let field = bin(&mut f, BinOp::Shl, field, c52);
    let bits = bin(&mut f, BinOp::Add, field, m);
    let (inf, fine) = (k(&mut f, 0x7FF0_0000_0000_0000), f.block());
    let over = cmp(&mut f, Cond::Ge, bits, inf);
    f.push(Branch(over, large, fine));
    f.switch_to(fine);
    f.push(Call(None, "rt_mem_free".into(), vec![n]));
    f.push(Ret(Some(bits)));
    f.switch_to(large);
    f.push(Call(None, "rt_mem_free".into(), vec![n]));
    let m1 = k(&mut f, -1);
    f.push(Ret(Some(m1)));
    f.finish()
}

/// rt_str_repeat(s, n) -> new str: s n times, "" for n < 1.
fn rt_str_repeat() -> Func {
    let mut f = FnBuilder::new("rt_str_repeat", 2);
    let (s, n, zero, size) = (f.param(0), f.param(1), k(&mut f, 0), f.vreg());
    let len = load(&mut f, s, 16);
    let (none, some, large, go) = (f.block(), f.block(), f.block(), f.block());
    let (c, empty) = (cmp(&mut f, Cond::L, n, zero), cmp(&mut f, Cond::E, len, zero)); // "" must not loop n times
    let c = bin(&mut f, BinOp::Or, c, empty);
    f.push(Branch(c, none, some));
    f.switch_to(none);
    f.push(Copy(n, zero));
    f.push(Jump(some));
    f.switch_to(some);
    f.push(MulO(size, len, n, large));
    let max = k(&mut f, 1 << 60);
    let c = cmp(&mut f, Cond::G, size, max);
    f.push(Branch(c, large, go));
    f.switch_to(large);
    f.push(Call(None, "rt_oom".into(), vec![]));
    f.push(Jump(large)); // rt_oom never returns
    f.switch_to(go);
    let r = str_new(&mut f, size);
    let (from, to) = (bytes(&mut f, s), bytes(&mut f, r));
    count_loop(&mut f, n, 1, |f, _| {
        f.push(Call(None, "rt_memcpy".into(), vec![to, from, len]));
        f.push(Bin(BinOp::Add, to, to, len));
    });
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_count(s, t, line) -> how often t is in s, without overlaps; an empty t panics.
fn rt_str_count() -> Func {
    let mut f = FnBuilder::new("rt_str_count", 3);
    let (s, t, line) = (f.param(0), f.param(1), f.param(2));
    let (len, zero, one, n, at) = (load(&mut f, t, 16), k(&mut f, 0), k(&mut f, 1), k(&mut f, 0), k(&mut f, 0));
    let empty = cmp(&mut f, Cond::E, len, zero);
    panic_if(&mut f, empty, "msg_count_empty", line);
    let (head, hit, done) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let i = call(&mut f, "rt_str_find_from", vec![s, t, at]);
    let c = cmp(&mut f, Cond::Ge, i, zero);
    f.push(Branch(c, hit, done));
    f.switch_to(hit);
    f.push(Bin(BinOp::Add, n, n, one));
    f.push(Bin(BinOp::Add, at, i, len));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(Some(n)));
    f.finish()
}

/// rt_float_to_fixed(bits, n, line) -> str with n digits (0..=15) after the point: the exact value rounded, a tie to the
/// even neighbour; `nan` and `inf` as `rt_float_to_str` writes them.
fn rt_float_to_fixed() -> Func {
    let mut f = FnBuilder::new("rt_float_to_fixed", 3);
    let (bits, n, line) = (f.param(0), f.param(1), f.param(2));
    let (zero, one, nine, ten, c15) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 9), k(&mut f, 10), k(&mut f, 15));
    let (low, high) = (cmp(&mut f, Cond::L, n, zero), cmp(&mut f, Cond::G, n, c15));
    let bad = bin(&mut f, BinOp::Or, low, high);
    panic_if(&mut f, bad, "msg_digits", line);
    // value = m * 2^e
    let (c52, c63, field, frac) = (k(&mut f, 52), k(&mut f, 63), k(&mut f, 0x7ff), k(&mut f, (1 << 52) - 1));
    let sign = bin(&mut f, BinOp::Shr, bits, c63);
    let e = bin(&mut f, BinOp::Shr, bits, c52);
    f.push(Bin(BinOp::And, e, e, field));
    let m = bin(&mut f, BinOp::And, bits, frac);
    let (special, finite) = (f.block(), f.block());
    let is = cmp(&mut f, Cond::E, e, field);
    f.push(Branch(is, special, finite));
    f.switch_to(special);
    let s = call(&mut f, "rt_float_to_str", vec![bits]);
    f.push(Ret(Some(s)));
    f.switch_to(finite);
    let normal = cmp(&mut f, Cond::Ne, e, zero); // else the first bit is missing, and the exponent is that of field 1
    let first = bin(&mut f, BinOp::Shl, normal, c52);
    let (m, bias) = (bin(&mut f, BinOp::Or, m, first), k(&mut f, 1074));
    f.push(Bin(BinOp::Sub, e, e, normal));
    f.push(Bin(BinOp::Sub, e, e, bias));
    // An exact decimal number, and behind it room for the text, written from its end: 1 + 309 + 1 + 15 bytes at most.
    let size = k(&mut f, 8 * LIMBS + 328);
    let (d, base, r, q) = (call(&mut f, "rt_mem_alloc", vec![size]), k(&mut f, LIMB), f.vreg(), f.vreg()); // zeroed
    f.push(Rem(r, m, base));
    f.push(Div(q, m, base));
    f.push(Store(d, 8 * (WHOLE as i32 - 1), r));
    f.push(Store(d, 8 * (WHOLE as i32 - 2), q));
    let most = k(&mut f, 29);
    for (step, up) in [("rt_dec_double", true), ("rt_dec_halve", false)] {
        let (head, body, cut, go, done, s) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.vreg());
        f.push(Jump(head));
        f.switch_to(head);
        let (a, b) = if up { (e, zero) } else { (zero, e) };
        f.push(Bin(BinOp::Sub, s, a, b));
        let more = cmp(&mut f, Cond::G, s, zero);
        f.push(Branch(more, body, done));
        f.switch_to(body);
        let far = cmp(&mut f, Cond::G, s, most);
        f.push(Branch(far, cut, go));
        f.switch_to(cut);
        f.push(Copy(s, most));
        f.push(Jump(go));
        f.switch_to(go);
        f.push(Call(None, step.into(), vec![d, s]));
        f.push(Bin(if up { BinOp::Sub } else { BinOp::Add }, e, e, s));
        f.push(Jump(head));
        f.switch_to(done);
    }
    // Word `at` keeps its first `count` digits; they go up by one if the rest of the number is above one half of their
    // last place, or equal to it and that last digit is odd.
    let (at, count, unit, never, whole) = (f.vreg(), f.vreg(), f.vreg(), f.block(), k(&mut f, WHOLE));
    f.push(Div(at, n, nine));
    f.push(Bin(BinOp::Add, at, at, whole));
    f.push(Rem(count, n, nine));
    let left = bin(&mut f, BinOp::Sub, nine, count);
    let pow = pow10(&mut f, left);
    f.push(FToInt(unit, pow, never)); // 10..=10^9
    let (p, v, tail) = (limb(&mut f, d, at), f.vreg(), f.vreg());
    let word = load(&mut f, p, 0);
    f.push(Rem(tail, word, unit));
    f.push(Div(v, word, unit));
    let (before, none) = (load(&mut f, p, -8), cmp(&mut f, Cond::E, count, zero));
    let before = bin(&mut f, BinOp::And, before, none);
    let odd = bin(&mut f, BinOp::Or, v, before);
    let (rest, last) = (bin(&mut f, BinOp::And, odd, one), k(&mut f, LIMBS - 1));
    let words = bin(&mut f, BinOp::Sub, last, at);
    count_loop(&mut f, words, 1, |f, i| {
        let q = limb(f, p, i);
        let w = load(f, q, 8);
        f.push(Bin(BinOp::Or, rest, rest, w));
    });
    let half = bin(&mut f, BinOp::Shr, unit, one);
    let (above, equal) = (cmp(&mut f, Cond::G, tail, half), cmp(&mut f, Cond::E, tail, half));
    let rest = cmp(&mut f, Cond::Ne, rest, zero);
    let tie_up = bin(&mut f, BinOp::And, equal, rest);
    let up = bin(&mut f, BinOp::Or, above, tie_up);
    f.push(Bin(BinOp::Add, v, v, up));
    let w = bin(&mut f, BinOp::Mul, v, unit);
    f.push(Store(p, 0, w));
    let (carry, over, sum) = (f.block(), f.block(), f.block());
    f.push(Jump(carry));
    f.switch_to(carry);
    let w = load(&mut f, p, 0);
    let full = cmp(&mut f, Cond::Ge, w, base);
    f.push(Branch(full, over, sum));
    f.switch_to(over);
    let w = bin(&mut f, BinOp::Sub, w, base);
    f.push(Store(p, 0, w));
    let w = load(&mut f, p, -8);
    let w = bin(&mut f, BinOp::Add, w, one);
    f.push(Store(p, -8, w));
    let eight = k(&mut f, 8);
    f.push(Bin(BinOp::Sub, p, p, eight));
    f.push(Jump(carry));
    f.switch_to(sum);
    // The first word that is not 0, or the last one before the point.
    let (top, units, skip, next, write) = (k(&mut f, 0), k(&mut f, WHOLE - 1), f.block(), f.block(), f.block());
    f.push(Jump(skip));
    f.switch_to(skip);
    let p = limb(&mut f, d, top);
    let (w, end) = (load(&mut f, p, 0), cmp(&mut f, Cond::E, top, units));
    let stop = bin(&mut f, BinOp::Or, w, end);
    f.push(Branch(stop, write, next));
    f.switch_to(next);
    f.push(Bin(BinOp::Add, top, top, one));
    f.push(Jump(skip));
    // The digits from the last one: v has the next `count` of them, word `at` had them; `n - i` digits are written.
    f.switch_to(write);
    let p = limb(&mut f, d, at);
    let w = load(&mut f, p, 0);
    f.push(Div(v, w, unit));
    let (end, i, any) = (bin(&mut f, BinOp::Add, d, size), f.vreg(), k(&mut f, 0));
    let w = f.vreg();
    f.push(Copy(w, end));
    f.push(Copy(i, n));
    let (head, refill, have, point, digit, more, minus, out) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    f.push(Branch(count, have, refill));
    f.switch_to(refill);
    f.push(Bin(BinOp::Sub, at, at, one));
    let p = limb(&mut f, d, at);
    f.push(Load(v, p, 0));
    f.push(Copy(count, nine));
    f.push(Jump(have));
    f.switch_to(have);
    let (here, some) = (cmp(&mut f, Cond::E, i, zero), cmp(&mut f, Cond::Ne, n, zero));
    let here = bin(&mut f, BinOp::And, here, some);
    f.push(Branch(here, point, digit));
    let put = |f: &mut FnBuilder, c: V| {
        f.push(Bin(BinOp::Sub, w, w, one));
        f.push(Store8(w, 0, c));
    };
    f.switch_to(point);
    let dot = k(&mut f, b'.' as i64);
    put(&mut f, dot);
    f.push(Jump(digit));
    f.switch_to(digit);
    let (c, c0) = (f.vreg(), k(&mut f, b'0' as i64));
    f.push(Rem(c, v, ten));
    f.push(Div(v, v, ten));
    f.push(Bin(BinOp::Or, any, any, c));
    let c = bin(&mut f, BinOp::Add, c, c0);
    put(&mut f, c);
    f.push(Bin(BinOp::Sub, count, count, one));
    f.push(Bin(BinOp::Sub, i, i, one));
    let (frac, higher) = (cmp(&mut f, Cond::Ge, i, zero), cmp(&mut f, Cond::G, at, top));
    let go = bin(&mut f, BinOp::Or, frac, higher);
    let go = bin(&mut f, BinOp::Or, go, v);
    f.push(Branch(go, head, more));
    f.switch_to(more);
    let (nonzero, negative) = (cmp(&mut f, Cond::Ne, any, zero), cmp(&mut f, Cond::Ne, sign, zero));
    let signed = bin(&mut f, BinOp::And, nonzero, negative);
    f.push(Branch(signed, minus, out));
    f.switch_to(minus);
    let c = k(&mut f, b'-' as i64);
    put(&mut f, c);
    f.push(Jump(out));
    f.switch_to(out);
    let len = bin(&mut f, BinOp::Sub, end, w);
    let s = str_new(&mut f, len);
    let to = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![to, w, len]));
    f.push(Call(None, "rt_mem_free".into(), vec![d]));
    f.push(Ret(Some(s)));
    f.switch_to(never);
    f.push(Trap);
    f.finish()
}

// ---- lists ----

/// Whether the elements of list l are refs: its drop function tells.
fn has_refs(f: &mut FnBuilder, l: V) -> V {
    let (drop, refs) = (drop_addr(f, l), f.vreg());
    f.push(AddrFunc(refs, "rt_list_drop_refs".into()));
    cmp(f, Cond::E, drop, refs)
}

/// rt_list_extend(l, from): the elements that `from` has now are added to l, which may be the same list.
fn rt_list_extend() -> Func {
    let mut f = FnBuilder::new("rt_list_extend", 2);
    let (l, from) = (f.param(0), f.param(1));
    let (n, refs) = (load(&mut f, from, 16), has_refs(&mut f, l));
    count_loop(&mut f, n, 1, |f, i| {
        let (inc, push, p) = (f.block(), f.block(), elem_at(f, from, i)); // `push` may move the elements
        let e = load(f, p, 0);
        f.push(Branch(refs, inc, push));
        f.switch_to(inc);
        f.push(Call(None, "rt_inc".into(), vec![e]));
        f.push(Jump(push));
        f.switch_to(push);
        f.push(Call(None, "rt_list_push".into(), vec![l, e]));
    });
    f.push(Ret(None));
    f.finish()
}

/// rt_list_concat(a, b) -> new list of the elements of both.
fn rt_list_concat() -> Func {
    let mut f = FnBuilder::new("rt_list_concat", 2);
    let (a, b) = (f.param(0), f.param(1));
    let (la, lb, refs) = (load(&mut f, a, 16), load(&mut f, b, 16), has_refs(&mut f, a));
    let n = bin(&mut f, BinOp::Add, la, lb);
    let r = call(&mut f, "rt_list_new", vec![n, refs]);
    for l in [a, b] { f.push(Call(None, "rt_list_extend".into(), vec![r, l])); }
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_list_clear(l): l swaps its contents with a new list, which is released.
fn rt_list_clear() -> Func {
    let mut f = FnBuilder::new("rt_list_clear", 1);
    let (l, zero) = (f.param(0), k(&mut f, 0));
    let refs = has_refs(&mut f, l);
    let empty = call(&mut f, "rt_list_new", vec![zero, refs]);
    for off in [16, 24, 32] {
        let (a, b) = (load(&mut f, l, off), load(&mut f, empty, off));
        f.push(Store(l, off, b));
        f.push(Store(empty, off, a));
    }
    f.push(Call(None, "rt_dec".into(), vec![empty]));
    f.push(Ret(None));
    f.finish()
}

/// rt_list_sum(l, line) -> int, panics on overflow; rt_list_sum_float(l, line) -> float. 0 for an empty list.
fn rt_list_sum(name: &str, float: bool) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (l, line, sum, over) = (f.param(0), f.param(1), k(&mut f, 0), f.block());
    let n = load(&mut f, l, 16);
    count_loop(&mut f, n, 1, |f, i| {
        let p = elem_at(f, l, i);
        let e = load(f, p, 0);
        f.push(if float { FBin(FOp::Add, sum, sum, e) } else { AddO(sum, sum, e, over) });
    });
    f.push(Ret(Some(sum)));
    f.switch_to(over);
    let one = k(&mut f, 1);
    panic_if(&mut f, one, "msg_overflow", line);
    f.push(Ret(None));
    f.finish()
}

/// rt_list_insert(l, i, v, line): v moves in before element i, or at the end if i = len.
fn rt_list_insert() -> Func {
    let mut f = FnBuilder::new("rt_list_insert", 4);
    let (l, i, v, line) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (len, zero) = (load(&mut f, l, 16), k(&mut f, 0));
    let (low, high) = (cmp(&mut f, Cond::L, i, zero), cmp(&mut f, Cond::G, i, len));
    let bad = bin(&mut f, BinOp::Or, low, high);
    panic_if(&mut f, bad, "msg_bounds", line);
    f.push(Call(None, "rt_list_push".into(), vec![l, v])); // makes room
    let (p, moved) = (elem_at(&mut f, l, len), bin(&mut f, BinOp::Sub, len, i));
    count_loop(&mut f, moved, 1, |f, _| { // from the end back
        let (e, eight) = (load(f, p, -8), k(f, 8));
        f.push(Store(p, 0, e));
        f.push(Bin(BinOp::Sub, p, p, eight));
    });
    f.push(Store(p, 0, v));
    f.push(Ret(None));
    f.finish()
}

/// rt_list_remove(l, i, line) -> element i, owned by the caller; the later ones move down.
fn rt_list_remove() -> Func {
    let mut f = FnBuilder::new("rt_list_remove", 3);
    let (l, i, line) = (f.param(0), f.param(1), f.param(2));
    let p = elem_addr(&mut f, l, i, line);
    let (v, len, one) = (load(&mut f, p, 0), load(&mut f, l, 16), k(&mut f, 1));
    let last = bin(&mut f, BinOp::Sub, len, one);
    let moved = bin(&mut f, BinOp::Sub, last, i);
    count_loop(&mut f, moved, 1, |f, _| {
        let (e, eight) = (load(f, p, 8), k(f, 8));
        f.push(Store(p, 0, e));
        f.push(Bin(BinOp::Add, p, p, eight));
    });
    f.push(Store(l, 16, last));
    f.push(Ret(Some(v)));
    f.finish()
}

fn rt_list_reverse() -> Func {
    let mut f = FnBuilder::new("rt_list_reverse", 1);
    let l = f.param(0);
    let (len, one) = (load(&mut f, l, 16), k(&mut f, 1));
    let (half, last) = (bin(&mut f, BinOp::Shr, len, one), bin(&mut f, BinOp::Sub, len, one));
    count_loop(&mut f, half, 1, |f, i| {
        let j = bin(f, BinOp::Sub, last, i);
        let (p, q) = (elem_at(f, l, i), elem_at(f, l, j));
        let (x, y) = (load(f, p, 0), load(f, q, 0));
        f.push(Store(p, 0, y));
        f.push(Store(q, 0, x));
    });
    f.push(Ret(None));
    f.finish()
}

/// `name(f, a, b)` -> whether element a belongs before b (both borrowed), as `rt_list_sort` asks it; `f` is the closure
/// of sort_by.
fn before(name: &str, body: impl FnOnce(&mut FnBuilder, V, V, V) -> V) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (clo, a, b) = (f.param(0), f.param(1), f.param(2));
    let r = body(&mut f, clo, a, b);
    f.push(Ret(Some(r)));
    f.finish()
}

fn before_fns() -> [Func; 5] {
    let ask = |refs: bool| move |f: &mut FnBuilder, clo: V, a: V, b: V| {
        if refs { // the closure releases its arguments
            for v in [a, b] { f.push(Call(None, "rt_inc".into(), vec![v])); }
        }
        let (code, r) = (load(f, clo, 16), f.vreg());
        f.push(CallInd(Some(r), code, vec![clo, a, b]));
        r
    };
    [
        before("rt_before_int", |f, _, a, b| cmp(f, Cond::L, a, b)),
        before("rt_before_str", |f, _, a, b| {
            let (d, zero) = (call(f, "rt_str_cmp", vec![a, b]), k(f, 0));
            cmp(f, Cond::L, d, zero)
        }),
        // NaNs after everything else
        before("rt_before_float", |f, _, a, b| {
            let (less, a_num, b_nan) = (fcmp(f, FCond::Lt, a, b), fcmp(f, FCond::Eq, a, a), fcmp(f, FCond::Ne, b, b));
            let last = bin(f, BinOp::And, a_num, b_nan);
            bin(f, BinOp::Or, less, last)
        }),
        before("rt_before_by", ask(false)),
        before("rt_before_by_refs", ask(true)),
    ]
}

/// rt_list_sort(l, before, f): stable merge sort, bottom up. It sorts a copy, since `before` may run user code that
/// changes l; at the end the copy's buffer becomes l's, and what l holds by then is released.
fn rt_list_sort() -> Func {
    let mut f = FnBuilder::new("rt_list_sort", 3);
    let (l, before, clo) = (f.param(0), f.param(1), f.param(2));
    let (zero, one, eight, three) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 8), k(&mut f, 3));
    let len = load(&mut f, l, 16);
    let own = call(&mut f, "rt_list_slice", vec![l, zero, len, zero]);
    let (cap, src) = (load(&mut f, own, 24), load(&mut f, own, 32));
    let size = bin(&mut f, BinOp::Shl, cap, three);
    let dst = call(&mut f, "rt_mem_alloc", vec![size]);
    // Byte offsets: runs of `w` bytes are sorted; [lo, mid) and [mid, hi) of src are merged into dst.
    let (n, w) = (bin(&mut f, BinOp::Shl, len, three), k(&mut f, 8));
    let (lo, mid, hi, i, j, o) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
    let (x, y, right) = (f.vreg(), f.vreg(), f.vreg());
    let (pass, runs, run, merge, next, left, both, take_l, take_r, merged, swap, done) = (
        f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(),
    );
    f.push(Jump(pass));
    f.switch_to(pass);
    f.push(Copy(lo, zero));
    let more = cmp(&mut f, Cond::L, w, n);
    f.push(Branch(more, runs, done));
    f.switch_to(runs);
    let more = cmp(&mut f, Cond::L, lo, n);
    f.push(Branch(more, run, swap));
    f.switch_to(run);
    for (to, from) in [(mid, lo), (hi, mid)] { // to = min(from + w, n)
        let (cut, go) = (f.block(), f.block());
        f.push(Bin(BinOp::Add, to, from, w));
        let past = cmp(&mut f, Cond::G, to, n);
        f.push(Branch(past, cut, go));
        f.switch_to(cut);
        f.push(Copy(to, n));
        f.push(Jump(go));
        f.switch_to(go);
    }
    for (to, from) in [(i, lo), (j, mid), (o, lo)] { f.push(Copy(to, from)); }
    f.push(Jump(merge));
    f.switch_to(merge);
    let more = cmp(&mut f, Cond::L, o, hi);
    f.push(Branch(more, next, merged));
    f.switch_to(next);
    let more = cmp(&mut f, Cond::L, i, mid);
    let (px, py) = (bin(&mut f, BinOp::Add, src, i), bin(&mut f, BinOp::Add, src, j));
    f.push(Branch(more, left, take_r));
    f.switch_to(left);
    let more = cmp(&mut f, Cond::L, j, hi);
    f.push(Branch(more, both, take_l));
    f.switch_to(both);
    f.push(Load(x, px, 0));
    f.push(Load(y, py, 0));
    f.push(CallInd(Some(right), before, vec![clo, y, x])); // only then: equal elements keep their order
    f.push(Branch(right, take_r, take_l));
    for (blk, p, at) in [(take_l, px, i), (take_r, py, j)] {
        f.switch_to(blk);
        let (v, to) = (load(&mut f, p, 0), bin(&mut f, BinOp::Add, dst, o));
        f.push(Store(to, 0, v));
        f.push(Bin(BinOp::Add, at, at, eight));
        f.push(Bin(BinOp::Add, o, o, eight));
        f.push(Jump(merge));
    }
    f.switch_to(merged);
    f.push(Copy(lo, hi));
    f.push(Jump(runs));
    f.switch_to(swap);
    f.push(Copy(x, src));
    f.push(Copy(src, dst));
    f.push(Copy(dst, x));
    f.push(Bin(BinOp::Shl, w, w, one));
    f.push(Jump(pass));
    f.switch_to(done);
    f.push(Store(own, 32, src));
    f.push(Call(None, "rt_mem_free".into(), vec![dst]));
    for off in [16, 24, 32] {
        let (a, b) = (load(&mut f, l, off), load(&mut f, own, off));
        f.push(Store(l, off, b));
        f.push(Store(own, off, a));
    }
    f.push(Call(None, "rt_dec".into(), vec![own]));
    f.push(Ret(None));
    f.finish()
}

/// Called by `lower` rather than `add_runtime`: these functions need `add_rodata`.
pub fn add_everyday_runtime(m: &mut Module) {
    m.funcs.extend([
        str_case("rt_str_upper", "case_upper"), str_case("rt_str_lower", "case_lower"), rt_str_trim(), rt_str_replace(),
        rt_str_has_at(), rt_str_cmp(), rt_str_byte(), rt_str_to_float(), rt_float_nearest(), rt_dec_double(), rt_dec_halve(), rt_dec_whole(), rt_float_to_fixed(),
        rt_list_insert(), rt_list_remove(), rt_list_reverse(), rt_list_sort(),
        rt_str_repeat(), rt_str_count(), rt_list_extend(), rt_list_concat(), rt_list_clear(), rt_list_sum("rt_list_sum", false), rt_list_sum("rt_list_sum_float", true),
    ]);
    m.funcs.extend(before_fns());
}

/// Add the tables and texts of the functions above that the program kept, so that others stay as small as they were.
pub fn add_rodata(m: &mut Module) {
    let mut add = |func: &str, name: &str, bytes: fn() -> Vec<u8>| {
        if m.funcs.iter().any(|f| f.name == func) { m.rodata.push((name.into(), bytes())); }
    };
    add("rt_str_upper", "case_upper", || case_table(true));
    add("rt_str_lower", "case_lower", || case_table(false));
    add("rt_str_replace", "msg_replace_empty", || lp(b"cannot replace an empty str"));
    add("rt_str_count", "msg_count_empty", || lp(b"cannot count an empty str"));
    add("rt_float_to_fixed", "msg_digits", || lp(b"digits must be 0 to 15"));
    add("rt_show_open", "show_dots", || crate::fs::str_object("..."));
    add("rt_fs_list", "fs_msg_notdir", || crate::fs::str_object(": not a directory"));
    add("rt_fs_fail_dir", "fs_msg_no_folder", || crate::fs::str_object(": not a directory"));
    add("rt_fs_fail_dir", "fs_msg_not_empty", || crate::fs::str_object(": folder is not empty"));
    add("rt_fs_fail_dir", "fs_msg_other_disk", || crate::fs::str_object(": is on another disk"));
    if m.funcs.iter().any(|f| ["rt_math_sin", "rt_math_cos", "rt_math_tan"].contains(&f.name.as_str())) {
        m.rodata.push(("math_two_over_pi".into(), crate::math::two_over_pi()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_tables() {
        let read = |upper| -> Vec<char> {
            case_table(upper).chunks(4).map(|b| char::from_u32(u32::from_le_bytes(b.try_into().unwrap())).unwrap()).collect()
        };
        let (up, low) = (read(true), read(false));
        for (l, u) in "azążśźćńółęéüÿœžŋ".chars().zip("AZĄŻŚŹĆŃÓŁĘÉÜŸŒŽŊ".chars()) {
            assert_eq!((up[l as usize], low[u as usize], up[u as usize], low[l as usize]), (u, l, u, l));
        }
        for c in "ßıİŉſĸµ÷×[`{@0 \0\u{80}\u{9f}ª".chars() {
            assert_eq!((up[c as usize], low[c as usize]), (c, c), "{c}");
        }
        // the length in bytes stays, and the maps undo each other
        for c in '\0'..'\u{180}' {
            let (u, l) = (up[c as usize], low[c as usize]);
            assert!(u.len_utf8() == c.len_utf8() && l.len_utf8() == c.len_utf8(), "{c}");
            assert!(u == c || low[u as usize] == c, "{c}");
            assert!(l == c || up[l as usize] == c, "{c}");
        }
    }
}
