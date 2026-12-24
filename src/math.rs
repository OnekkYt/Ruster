//! The runtime of the `math` std module (its signatures are in sys.rs). Only SSE2 arithmetic on doubles: no x87 and no
//! library, so every result has the same bits on every system and CPU.
//! The functions compute with sums of two floats `hi + lo` (about 100 bits) and round once at the end, which keeps them
//! within 0.55 ulp of the exact value (worst of 100,000 arguments each: tan 0.54, asin 0.52, the others less). Four series do all the work: sine, cosine, exp and ln; the angles (atan and
//! friends) come from one Newton step on sine and cosine. Every function gets a trailing `loc`, like all of sys.rs.
use crate::ir::{BinOp, FCond, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, data, fbin, fcmp, k, kf, load};
use crate::x86::Cond;

/// hi + lo, where lo is at most half a unit in the last place of hi: hi is the sum rounded.
type D = (V, V);

const PI: (f64, f64) = (3.141592653589793, 1.2246467991473532e-16);
/// ln 2 as a number of 42 bits, whose product with an exponent is exact, and the rest.
const LN2: (f64, f64) = (0.6931471805598903, 5.497923018708371e-14);
const LOG10_E: (f64, f64) = (0.4342944819032518, 1.098319650216765e-17);
const TINY: f64 = 1.0 / (1u64 << 28) as f64; // x^2 / 3 is far below half an ulp of 1 for x < TINY
const SIGN: i64 = i64::MIN;
const NAN: i64 = 0x7FF8_0000_0000_0000;

/// The bits of 2 / pi, last byte first, with 7 zero bytes in front (at the end) as its whole part.
const TWO_OVER_PI: [u64; 19] = [
    0xfb5fb11f8d5d0856, 0x0739f78a5292ea6b, 0x27bac7ebe5f17b3d, 0x463f669e5fea2d75, 0x367ecf27cb09b74f, 0x2f118b5a0a6d1f6d, 0xf897ffde05980fef,
    0x845f8bbdf9283b1f, 0x91d639835339f49c, 0x9c7026b45f7e4139, 0x8235f52ebb4484e9, 0x1deb1cb129a73ee8, 0x492eea09d1921cfe, 0x246e3a424dd2e006,
    0x5163abdebbc561b7, 0x6295993c439041fe, 0x2757d1f534ddc0db, 0xf9836e4e441529fc, 0x00000000000000a2,
];

fn add(f: &mut FnBuilder, a: V, b: V) -> V { fbin(f, FOp::Add, a, b) }
fn sub(f: &mut FnBuilder, a: V, b: V) -> V { fbin(f, FOp::Sub, a, b) }
fn mul(f: &mut FnBuilder, a: V, b: V) -> V { fbin(f, FOp::Mul, a, b) }
fn div(f: &mut FnBuilder, a: V, b: V) -> V { fbin(f, FOp::Div, a, b) }
fn kd(f: &mut FnBuilder, d: (f64, f64)) -> D { (kf(f, d.0), kf(f, d.1)) }
fn to_f(f: &mut FnBuilder, n: V) -> V { let v = f.vreg(); f.push(IntToF(v, n)); v }
fn neg(f: &mut FnBuilder, a: D) -> D { let z = kf(f, 0.0); (sub(f, z, a.0), sub(f, z, a.1)) }

/// a + b exactly, for |a| >= |b|.
fn quick_sum(f: &mut FnBuilder, a: V, b: V) -> D {
    let s = add(f, a, b);
    let t = sub(f, s, a);
    (s, sub(f, b, t))
}

/// a + b exactly.
fn two_sum(f: &mut FnBuilder, a: V, b: V) -> D {
    let s = add(f, a, b);
    let t = sub(f, s, a);
    let (u, db) = (sub(f, s, t), sub(f, b, t));
    let da = sub(f, a, u);
    (s, add(f, da, db))
}

/// a * b exactly (Dekker), for |a| and |b| below 2^990.
fn two_mul(f: &mut FnBuilder, a: V, b: V) -> D {
    let split = |f: &mut FnBuilder, a: V| {
        let c = kf(f, 134217729.0); // 2^27 + 1
        let t = mul(f, c, a);
        let u = sub(f, t, a);
        let hi = sub(f, t, u);
        (hi, sub(f, a, hi))
    };
    let (p, (ah, al), (bh, bl)) = (mul(f, a, b), split(f, a), split(f, b));
    let (hh, hl, lh, ll) = (mul(f, ah, bh), mul(f, ah, bl), mul(f, al, bh), mul(f, al, bl));
    let e = sub(f, hh, p);
    let e = add(f, e, hl);
    let e = add(f, e, lh);
    (p, add(f, e, ll))
}

fn dd_add(f: &mut FnBuilder, a: D, b: D) -> D {
    let ((s, e), lo) = (two_sum(f, a.0, b.0), add(f, a.1, b.1));
    let e = add(f, e, lo);
    quick_sum(f, s, e)
}

fn dd_mul(f: &mut FnBuilder, a: D, b: D) -> D {
    let ((p, e), x, y) = (two_mul(f, a.0, b.0), mul(f, a.0, b.1), mul(f, a.1, b.0));
    let lo = add(f, x, y);
    let e = add(f, e, lo);
    quick_sum(f, p, e)
}

fn dd_div(f: &mut FnBuilder, a: D, b: D) -> D {
    let q = div(f, a.0, b.0);
    let ((p, e), x) = (two_mul(f, q, b.0), mul(f, q, b.1));
    let r = sub(f, a.0, p);
    let r = sub(f, r, e);
    let r = add(f, r, a.1);
    let r = sub(f, r, x);
    let r = div(f, r, b.0);
    quick_sum(f, q, r)
}

/// c[0] + z * (c[1] + z * (...))
fn poly(f: &mut FnBuilder, z: V, c: &[f64]) -> V {
    let mut r = kf(f, c[c.len() - 1]);
    for &c in c.iter().rev().skip(1) {
        let (zr, c) = (mul(f, z, r), kf(f, c));
        r = add(f, c, zr);
    }
    r
}

/// 1 / n as a sum of two floats.
fn inverse(n: f64) -> (f64, f64) { let hi = 1.0 / n; (hi, hi.mul_add(-n, 1.0) / n) }

fn factorial(n: u32) -> f64 { (1..=n).map(f64::from).product() } // exact up to 22!

/// Sine (`from` = 1) or cosine (0) of r, |r| <= pi / 4: r^from * (1 + z * (c1 + z * (c2 + ...))) with z = r^2.
fn sine(f: &mut FnBuilder, r: D, from: u32) -> D {
    let term = |i: u32| (if i % 2 == 0 { 1.0 } else { -1.0 }) / factorial(2 * i + from);
    let z = dd_mul(f, r, r);
    let rest: Vec<f64> = (2..=10).map(term).collect();
    let rest = poly(f, z.0, &rest);
    let rest = mul(f, z.0, rest);
    let n = inverse(factorial(2 + from));
    let (c1, zero, one) = (kd(f, (-n.0, -n.1)), k(f, 0), kf(f, 1.0));
    let s = dd_add(f, c1, (rest, zero));
    let s = dd_mul(f, z, s);
    if from == 0 { return dd_add(f, (one, zero), s) }
    let s = dd_mul(f, r, s);
    dd_add(f, r, s)
}

/// (n, r) with x = n * pi/2 + r (n only up to a multiple of 4) and |r| <= pi/4, for a finite x >= 0.
/// x is an integer times a power of two; it is multiplied by the 192 bits of 2 / pi that decide the product modulo 4.
fn reduce(f: &mut FnBuilder, x: V) -> (V, D) {
    let (n, hi, lo) = (k(f, 0), f.vreg(), k(f, 0));
    let (big, end, quarter) = (f.block(), f.block(), kf(f, PI.0 / 4.0));
    f.push(Copy(hi, x));
    let small = fcmp(f, FCond::Lt, x, quarter);
    f.push(Branch(small, end, big));
    f.switch_to(big);
    let (c52, mask, lead, c1021) = (k(f, 52), k(f, (1 << 52) - 1), k(f, 1 << 52), k(f, 1021));
    let (exp, m) = (bin(f, BinOp::Shr, x, c52), bin(f, BinOp::And, x, mask));
    let (at, m) = (bin(f, BinOp::Sub, exp, c1021), bin(f, BinOp::Or, m, lead)); // the first of the bits, counted from the table's end
    let (seven, three) = (k(f, 7), k(f, 3));
    let (bits, bytes) = (bin(f, BinOp::And, at, seven), bin(f, BinOp::Shr, at, three));
    let (m, table) = (bin(f, BinOp::Shl, m, bits), data(f, "math_two_over_pi"));
    let p = bin(f, BinOp::Sub, table, bytes);
    let w: Vec<V> = (1..=3).map(|i| load(f, p, 8 * (TWO_OVER_PI.len() as i32 - i))).collect();
    let high = |f: &mut FnBuilder, w: V| { let v = f.vreg(); f.push(MulHi(v, m, w)); v };
    let (h1, h2, l0) = (high(f, w[1]), high(f, w[2]), bin(f, BinOp::Mul, m, w[0]));
    let (l1, p2) = (bin(f, BinOp::Mul, m, w[1]), bin(f, BinOp::Mul, m, w[2]));
    let p1 = bin(f, BinOp::Add, h2, l1);
    let carry = cmp(f, Cond::B, p1, l1);
    let p0 = bin(f, BinOp::Add, l0, h1);
    let p0 = bin(f, BinOp::Add, p0, carry);
    // The top two bits count quarter turns; the nearest one leaves a fraction from -1/2 to 1/2.
    let (half, c62) = (k(f, 1 << 61), k(f, 62));
    let turned = bin(f, BinOp::Add, p0, half);
    f.push(Bin(BinOp::Shr, n, turned, c62));
    let whole = bin(f, BinOp::Shl, n, c62);
    let top = bin(f, BinOp::Sub, p0, whole);
    let (low, c32) = (k(f, 0xFFFF_FFFF), k(f, 32));
    let a1 = bin(f, BinOp::And, top, low);
    let a0 = bin(f, BinOp::Sub, top, a1);
    let (a0, a1) = (to_f(f, a0), to_f(f, a1));
    let mut sum = quick_sum(f, a0, a1);
    let mut unit = 1.0;
    for (w, upper) in [(p1, true), (p1, false), (p2, true)] {
        unit /= (1u64 << 32) as f64;
        let part = bin(f, if upper { BinOp::Shr } else { BinOp::And }, w, if upper { c32 } else { low });
        let (part, u, zero) = (to_f(f, part), kf(f, unit), k(f, 0));
        let part = mul(f, part, u);
        sum = dd_add(f, sum, (part, zero));
    }
    let scale = 0.5 / (1u64 << 62) as f64;
    let c = kd(f, (PI.0 * scale, PI.1 * scale));
    let r = dd_mul(f, sum, c);
    f.push(Copy(hi, r.0));
    f.push(Copy(lo, r.1));
    f.push(Jump(end));
    f.switch_to(end);
    (n, (hi, lo))
}

/// (x without its sign, its sign bit)
fn magnitude(f: &mut FnBuilder, x: V) -> (V, V) {
    let (rest, sign) = (k(f, !SIGN), k(f, SIGN));
    (bin(f, BinOp::And, x, rest), bin(f, BinOp::And, x, sign))
}

/// Return the constant with these bits if `c`, else go on.
fn ret_if(f: &mut FnBuilder, c: V, bits: i64) {
    let (yes, no) = (f.block(), f.block());
    f.push(Branch(c, yes, no));
    f.switch_to(yes);
    let r = k(f, bits);
    f.push(Ret(Some(r)));
    f.switch_to(no);
}

/// Return NaN unless x (without a sign) is at most `max`.
fn nan_above(f: &mut FnBuilder, x: V, max: f64) {
    let (max, ok) = (kf(f, max), f.vreg());
    f.push(FCmp(FCond::Le, ok, x, max));
    let zero = k(f, 0);
    let bad = cmp(f, Cond::E, ok, zero);
    ret_if(f, bad, NAN);
}

#[derive(Clone, Copy, PartialEq)]
enum Trig { Sin, Cos, Tan }

fn rt_math_trig(name: &str, what: Trig) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let x = f.param(0);
    let (x, sign) = magnitude(&mut f, x);
    nan_above(&mut f, x, f64::MAX);
    let (n, r) = reduce(&mut f, x);
    let (one, two) = (k(&mut f, 1), k(&mut f, 2));
    let (odd, even) = (f.block(), f.block());
    let q = if what == Trig::Cos { bin(&mut f, BinOp::Add, n, one) } else { n }; // cos x = sin (x + pi/2)
    let is_odd = bin(&mut f, BinOp::And, q, one);
    // sin (n * pi/2 + r) is sin r, cos r, -sin r or -cos r; tan is tan r or -1 / tan r.
    let flip = if what == Trig::Tan { is_odd } else { let b = bin(&mut f, BinOp::And, q, two); bin(&mut f, BinOp::Shr, b, one) };
    f.push(Branch(is_odd, odd, even));
    for (b, from) in [(odd, 0), (even, 1)] {
        f.switch_to(b);
        let v = if what == Trig::Tan {
            let (a, c) = (sine(&mut f, r, from), sine(&mut f, r, 1 - from));
            dd_div(&mut f, a, c)
        } else {
            sine(&mut f, r, from)
        };
        let c63 = k(&mut f, 63);
        let s = bin(&mut f, BinOp::Shl, flip, c63);
        let v = bin(&mut f, BinOp::Xor, v.0, s);
        let v = if what == Trig::Cos { v } else { bin(&mut f, BinOp::Xor, v, sign) };
        f.push(Ret(Some(v)));
    }
    f.finish()
}

/// rt_math_exp_sum(hi, lo) -> e^(hi + lo), infinite or 0 when that is out of range, NaN for NaN.
/// = 2^n * (e^(r/32))^32 with |r| <= ln 2 / 2.
fn rt_math_exp_sum() -> Func {
    let mut f = FnBuilder::new("rt_math_exp_sum", 2);
    let (hi, lo) = (f.param(0), f.param(1));
    let (max, min, nan) = (kf(&mut f, 710.0), kf(&mut f, -746.0), f.block());
    let c = fcmp(&mut f, FCond::Gt, hi, max);
    ret_if(&mut f, c, f64::INFINITY.to_bits() as i64);
    let c = fcmp(&mut f, FCond::Lt, hi, min);
    ret_if(&mut f, c, 0);
    let (inv, round, n) = (kf(&mut f, std::f64::consts::LOG2_E), kf(&mut f, 6755399441055744.0), f.vreg()); // 1.5 * 2^52
    let t = mul(&mut f, hi, inv);
    let t = add(&mut f, t, round);
    let t = sub(&mut f, t, round);
    f.push(FToInt(n, t, nan));
    let (l, one, zero) = (kd(&mut f, LN2), kf(&mut f, 1.0), k(&mut f, 0));
    let (p, q) = (mul(&mut f, t, l.0), mul(&mut f, t, l.1));
    let (h, z) = (sub(&mut f, hi, p), sub(&mut f, zero, q));
    let r = two_sum(&mut f, h, z);
    let r = dd_add(&mut f, r, (lo, zero));
    let s = kf(&mut f, 1.0 / 32.0);
    let r = (mul(&mut f, r.0, s), mul(&mut f, r.1, s));
    // p = e^r - 1; the steps from p to (1 + p)^2 - 1 keep it exact where it is small
    let r2 = dd_mul(&mut f, r, r);
    let half = kf(&mut f, 0.5);
    let r2h = (mul(&mut f, r2.0, half), mul(&mut f, r2.1, half));
    let rest: Vec<f64> = (3..=9).map(|i| 1.0 / factorial(i)).collect();
    let rest = poly(&mut f, r.0, &rest);
    let rest = mul(&mut f, rest, r2.0);
    let rest = mul(&mut f, rest, r.0);
    let p = dd_add(&mut f, r2h, (rest, zero));
    let mut p = dd_add(&mut f, r, p);
    for _ in 0..5 {
        let (twice, square) = ((add(&mut f, p.0, p.0), add(&mut f, p.1, p.1)), dd_mul(&mut f, p, p));
        p = dd_add(&mut f, twice, square);
    }
    let r = dd_add(&mut f, (one, zero), p);
    // 2^n in two steps, each in range; only the last can round (to a subnormal number)
    let (two, bias, c52, a) = (k(&mut f, 2), k(&mut f, 1023), k(&mut f, 52), f.vreg());
    f.push(Div(a, n, two));
    let b = bin(&mut f, BinOp::Sub, n, a);
    let mut r = r.0;
    for e in [a, b] {
        let e = bin(&mut f, BinOp::Add, e, bias);
        let e = bin(&mut f, BinOp::Shl, e, c52);
        r = mul(&mut f, r, e);
    }
    f.push(Ret(Some(r)));
    f.switch_to(nan);
    let r = k(&mut f, NAN);
    f.push(Ret(Some(r)));
    f.finish()
}

/// ln x for a finite x > 0: x = 2^e * m with m around 1, and ln m = 2 * atanh s = 2 * (s + s^3/3 + s^5/5 + ...) with
/// s = (m - 1) / (m + 1).
fn ln(f: &mut FnBuilder, x: V) -> D {
    let (y, off) = (f.vreg(), k(f, 1024));
    let (sub_n, go, min) = (f.block(), f.block(), kf(f, f64::MIN_POSITIVE));
    f.push(Copy(y, x));
    let c = fcmp(f, FCond::Lt, x, min);
    f.push(Branch(c, sub_n, go));
    f.switch_to(sub_n);
    let two54 = kf(f, (1u64 << 54) as f64);
    f.push(FBin(FOp::Mul, y, x, two54));
    f.push(Const(off, 1024 + 54));
    f.push(Jump(go));
    f.switch_to(go);
    let (root, c52) = (k(f, std::f64::consts::FRAC_1_SQRT_2.to_bits() as i64 - (1024 << 52)), k(f, 52));
    let e = bin(f, BinOp::Sub, y, root);
    let e = bin(f, BinOp::Shr, e, c52);
    let c1024 = k(f, 1024);
    let (e, shift) = (bin(f, BinOp::Sub, e, off), bin(f, BinOp::Sub, e, c1024));
    let shift = bin(f, BinOp::Shl, shift, c52);
    let m = bin(f, BinOp::Sub, y, shift);
    let (one, zero, e) = (kf(f, 1.0), k(f, 0), to_f(f, e));
    let (a, b) = (sub(f, m, one), two_sum(f, m, one));
    let s = dd_div(f, (a, zero), b);
    let z = dd_mul(f, s, s);
    let rest: Vec<f64> = (4..=14).map(|i| 1.0 / (2 * i + 1) as f64).collect();
    let mut q = (poly(f, z.0, &rest), zero);
    for n in [7.0, 5.0, 3.0] {
        let (c, zq) = (kd(f, inverse(n)), if n == 7.0 { (mul(f, z.0, q.0), zero) } else { dd_mul(f, z, q) });
        q = dd_add(f, c, zq);
    }
    let q = dd_mul(f, z, q);
    let q = dd_mul(f, s, q);
    let s = dd_add(f, s, q);
    let (l, s) = (kd(f, LN2), (add(f, s.0, s.0), add(f, s.1, s.1)));
    let (p, q) = (mul(f, e, l.0), mul(f, e, l.1));
    let el = quick_sum(f, p, q);
    dd_add(f, el, s)
}

/// rt_math_ln, rt_math_log10
fn log(name: &str, base: Option<(f64, f64)>) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let x = f.param(0);
    let (zero, inf) = (k(&mut f, 0), kf(&mut f, f64::INFINITY));
    let c = fcmp(&mut f, FCond::Eq, x, zero);
    ret_if(&mut f, c, f64::NEG_INFINITY.to_bits() as i64);
    let c = fcmp(&mut f, FCond::Eq, x, inf);
    ret_if(&mut f, c, f64::INFINITY.to_bits() as i64);
    let ok = fcmp(&mut f, FCond::Gt, x, zero);
    let bad = cmp(&mut f, Cond::E, ok, zero);
    ret_if(&mut f, bad, NAN);
    let mut r = ln(&mut f, x);
    if let Some(b) = base {
        let b = kd(&mut f, b);
        r = dd_mul(&mut f, r, b);
    }
    f.push(Ret(Some(r.0)));
    f.finish()
}

fn rt_math_exp() -> Func {
    let mut f = FnBuilder::new("rt_math_exp", 2);
    let (x, zero) = (f.param(0), k(&mut f, 0));
    let r = call(&mut f, "rt_math_exp_sum", vec![x, zero]);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_math_pow(x, y, loc): e^(y * ln |x|), with the special cases of C.
fn rt_math_pow() -> Func {
    let mut f = FnBuilder::new("rt_math_pow", 3);
    let (x, y, one_f, zero, one) = (f.param(0), f.param(1), kf(&mut f, 1.0), k(&mut f, 0), k(&mut f, 1));
    let (y0, x1) = (fcmp(&mut f, FCond::Eq, y, zero), fcmp(&mut f, FCond::Eq, x, one_f));
    let c = bin(&mut f, BinOp::Or, y0, x1);
    ret_if(&mut f, c, 1f64.to_bits() as i64);
    let (xn, yn) = (fcmp(&mut f, FCond::Ne, x, x), fcmp(&mut f, FCond::Ne, y, y));
    let c = bin(&mut f, BinOp::Or, xn, yn);
    ret_if(&mut f, c, NAN);
    let ((ax, neg), (ay, _)) = (magnitude(&mut f, x), magnitude(&mut f, y));
    let (inf, huge) = (kf(&mut f, f64::INFINITY), kf(&mut f, (1u128 << 70) as f64));
    let (x_inf, y_huge) = (fcmp(&mut f, FCond::Eq, ax, inf), fcmp(&mut f, FCond::Ge, ay, huge));
    let x_edge = { let z = fcmp(&mut f, FCond::Eq, ax, zero); bin(&mut f, BinOp::Or, z, x_inf) };
    let edge = bin(&mut f, BinOp::Or, x_edge, y_huge);

    // The sign: that of x if y is an odd integer. Other results than NaN of a negative x need an integer y.
    let (sign, minus, fits, not_whole, magnitudes, i) = (k(&mut f, 0), f.block(), f.block(), f.block(), f.block(), f.vreg());
    f.push(Branch(neg, minus, magnitudes));
    f.switch_to(minus);
    let two53 = kf(&mut f, (1u64 << 53) as f64);
    let even = fcmp(&mut f, FCond::Ge, ay, two53);
    f.push(Branch(even, magnitudes, fits));
    f.switch_to(fits);
    f.push(FToInt(i, y, magnitudes)); // never leaves: |y| < 2^53
    let (back, c63) = (to_f(&mut f, i), k(&mut f, 63));
    f.push(Bin(BinOp::Shl, sign, i, c63));
    let whole = fcmp(&mut f, FCond::Eq, back, y);
    f.push(Branch(whole, magnitudes, not_whole));
    f.switch_to(not_whole);
    f.push(Copy(sign, zero));
    let bad = bin(&mut f, BinOp::Xor, x_edge, one);
    ret_if(&mut f, bad, NAN);
    f.push(Jump(magnitudes));

    f.switch_to(magnitudes);
    let (far, near) = (f.block(), f.block());
    f.push(Branch(edge, far, near));
    f.switch_to(far); // 1, infinity or 0
    let same = fcmp(&mut f, FCond::Eq, ax, one_f);
    ret_if(&mut f, same, 1f64.to_bits() as i64);
    let (large, up) = (fcmp(&mut f, FCond::Gt, ax, one_f), fcmp(&mut f, FCond::Gt, y, zero));
    let grows = cmp(&mut f, Cond::E, large, up);
    let r = bin(&mut f, BinOp::Mul, grows, inf); // the bits of infinity, or 0
    let r = bin(&mut f, BinOp::Or, r, sign);
    f.push(Ret(Some(r)));
    f.switch_to(near);
    let l = ln(&mut f, ax);
    let p = dd_mul(&mut f, l, (y, zero));
    let r = call(&mut f, "rt_math_exp_sum", vec![p.0, p.1]);
    let r = bin(&mut f, BinOp::Or, r, sign);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_math_angle(yh, yl, xh, xl) -> the angle from 0 to pi of the point (x, y), y >= 0 and both finite.
fn rt_math_angle() -> Func {
    let mut f = FnBuilder::new("rt_math_angle", 4);
    let (y, x) = ((f.param(0), f.param(1)), (f.param(2), f.param(3)));
    let zero = k(&mut f, 0);
    // The angle a of the short side and the long one, up to pi/4; then the angle is a, pi/2 - a, pi/2 + a or pi - a.
    let (long, short) = ((f.vreg(), f.vreg()), (f.vreg(), f.vreg()));
    let (xh, back) = magnitude(&mut f, x.0);
    let xl = bin(&mut f, BinOp::Xor, x.1, back);
    let steep = fcmp(&mut f, FCond::Gt, y.0, xh);
    let (tall, flat, sides) = (f.block(), f.block(), f.block());
    f.push(Branch(steep, tall, flat));
    for (b, l, s) in [(tall, y, (xh, xl)), (flat, (xh, xl), y)] {
        f.switch_to(b);
        for (d, v) in [(long.0, l.0), (long.1, l.1), (short.0, s.0), (short.1, s.1)] { f.push(Copy(d, v)); }
        f.push(Jump(sides));
    }
    f.switch_to(sides);
    let a = (k(&mut f, 0), k(&mut f, 0));
    let (some, full, turn) = (f.block(), f.block(), f.block());
    f.push(Branch(long.0, some, turn)); // atan2(0, 0)
    f.switch_to(some);
    f.push(FBin(FOp::Div, a.0, short.0, long.0));
    let tiny = kf(&mut f, TINY);
    let c = fcmp(&mut f, FCond::Lt, a.0, tiny);
    f.push(Branch(c, turn, full)); // atan a = a - a^3/3 + ...
    f.switch_to(full);
    let limit = 2f64.powi(500);
    for (cond, limit, by) in [(FCond::Gt, limit, 2f64.powi(-600)), (FCond::Lt, 1.0 / limit, 2f64.powi(600))] {
        let (scale, next, limit) = (f.block(), f.block(), kf(&mut f, limit));
        let c = fcmp(&mut f, cond, long.0, limit);
        f.push(Branch(c, scale, next));
        f.switch_to(scale);
        let by = kf(&mut f, by);
        for v in [long.0, long.1, short.0, short.1] { f.push(FBin(FOp::Mul, v, v, by)); }
        f.push(Jump(next));
        f.switch_to(next);
    }
    // An angle g that is off by less than 0.005, and the small angle from there to the point.
    let (t, c, one) = (a.0, kf(&mut f, 0.28), kf(&mut f, 1.0));
    let d = mul(&mut f, t, t);
    let d = mul(&mut f, d, c);
    let d = add(&mut f, d, one);
    let g = div(&mut f, t, d);
    let (s, c) = (sine(&mut f, (g, zero), 1), sine(&mut f, (g, zero), 0));
    let (p, q) = (dd_mul(&mut f, short, c), dd_mul(&mut f, long, s));
    let q = neg(&mut f, q);
    let up = dd_add(&mut f, p, q);
    let (u, v) = (mul(&mut f, long.0, c.0), mul(&mut f, short.0, s.0));
    let along = add(&mut f, u, v);
    let d = div(&mut f, up.0, along);
    let z = mul(&mut f, d, d);
    let p = poly(&mut f, z, &[1.0, -1.0 / 3.0, 1.0 / 5.0, -1.0 / 7.0]);
    let d = mul(&mut f, d, p);
    let sum = quick_sum(&mut f, g, d);
    f.push(Copy(a.0, sum.0));
    f.push(Copy(a.1, sum.1));
    f.push(Jump(turn));
    f.switch_to(turn);
    for (c, from) in [(steep, (PI.0 / 2.0, PI.1 / 2.0)), (back, PI)] { // a = from - a
        let (yes, next) = (f.block(), f.block());
        f.push(Branch(c, yes, next));
        f.switch_to(yes);
        let (from, m) = (kd(&mut f, from), neg(&mut f, a));
        let r = dd_add(&mut f, from, m);
        f.push(Copy(a.0, r.0));
        f.push(Copy(a.1, r.1));
        f.push(Jump(next));
        f.switch_to(next);
    }
    f.push(Ret(Some(a.0)));
    f.finish()
}

fn rt_math_atan2(name: &str) -> Func {
    let one_arg = name == "rt_math_atan";
    let mut f = FnBuilder::new(name, if one_arg { 2 } else { 3 });
    let (y, x, zero) = (f.param(0), if one_arg { kf(&mut f, 1.0) } else { f.param(1) }, k(&mut f, 0));
    let ((ay, sign), (ax, back)) = (magnitude(&mut f, y), magnitude(&mut f, x));
    nan_above(&mut f, ay, f64::INFINITY);
    nan_above(&mut f, ax, f64::INFINITY);
    let inf = kf(&mut f, f64::INFINITY);
    let (yi, xi) = (cmp(&mut f, Cond::E, ay, inf), cmp(&mut f, Cond::E, ax, inf));
    let any = bin(&mut f, BinOp::Or, yi, xi);
    let (far, go) = (f.block(), f.block());
    f.push(Branch(any, far, go));
    f.switch_to(far); // only which of them are infinite counts
    f.push(IntToF(ay, yi));
    f.push(IntToF(ax, xi));
    f.push(Jump(go));
    f.switch_to(go);
    let x = bin(&mut f, BinOp::Or, ax, back);
    let r = call(&mut f, "rt_math_angle", vec![ay, zero, x, zero]);
    let r = bin(&mut f, BinOp::Or, r, sign);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_math_asin and rt_math_acos: x is one side of a right-angled triangle, sqrt(1 - x^2) the other.
fn arc(name: &str, sine: bool) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (x, zero, one) = (f.param(0), k(&mut f, 0), kf(&mut f, 1.0));
    let (ax, sign) = magnitude(&mut f, x);
    nan_above(&mut f, ax, 1.0);
    let p = two_mul(&mut f, ax, ax);
    let p = neg(&mut f, p);
    let w = dd_add(&mut f, (one, zero), p);
    let q = f.vreg();
    f.push(FSqrt(q, w.0));
    let s = two_mul(&mut f, q, q);
    let s = neg(&mut f, s);
    let r = dd_add(&mut f, w, s);
    let (two_q, tiny) = (add(&mut f, q, q), kf(&mut f, 1e-300)); // q may be 0
    let two_q = add(&mut f, two_q, tiny);
    let e = div(&mut f, r.0, two_q);
    let q = quick_sum(&mut f, q, e);
    if sine {
        let r = call(&mut f, "rt_math_angle", vec![ax, zero, q.0, q.1]);
        let r = bin(&mut f, BinOp::Or, r, sign);
        f.push(Ret(Some(r)));
    } else {
        let r = call(&mut f, "rt_math_angle", vec![q.0, q.1, x, zero]);
        f.push(Ret(Some(r)));
    }
    f.finish()
}

fn rt_math_sqrt() -> Func {
    let mut f = FnBuilder::new("rt_math_sqrt", 2);
    let r = f.vreg();
    f.push(FSqrt(r, f.param(0)));
    f.push(Ret(Some(r)));
    f.finish()
}

fn rt_math_pi() -> Func {
    let mut f = FnBuilder::new("rt_math_pi", 1);
    let r = kf(&mut f, PI.0);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_math_floor, _ceil, _round (half away from zero), by way of an int: roundsd needs SSE4.1. A result of 0 has the
/// sign of x.
fn whole(name: &str) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (x, i, large) = (f.param(0), f.vreg(), f.block());
    f.push(FToInt(i, x, large));
    let t = to_f(&mut f, i);
    let (_, sign) = magnitude(&mut f, x);
    let r = match name {
        "rt_math_floor" => { let c = fcmp(&mut f, FCond::Gt, t, x); let c = to_f(&mut f, c); sub(&mut f, t, c) }
        "rt_math_ceil" => { let c = fcmp(&mut f, FCond::Lt, t, x); let c = to_f(&mut f, c); add(&mut f, t, c) }
        _ => {
            let (d, half) = (sub(&mut f, x, t), kf(&mut f, 0.5));
            let (d, _) = magnitude(&mut f, d);
            let c = fcmp(&mut f, FCond::Ge, d, half);
            let c = to_f(&mut f, c);
            let c = bin(&mut f, BinOp::Or, c, sign);
            add(&mut f, t, c)
        }
    };
    let r = bin(&mut f, BinOp::Or, r, sign);
    f.push(Ret(Some(r)));
    f.switch_to(large); // whole already, infinite or NaN
    f.push(Ret(Some(x)));
    f.finish()
}

pub fn add_math_runtime(m: &mut Module) {
    m.funcs.extend([
        rt_math_trig("rt_math_sin", Trig::Sin), rt_math_trig("rt_math_cos", Trig::Cos), rt_math_trig("rt_math_tan", Trig::Tan),
        rt_math_exp_sum(), rt_math_exp(), log("rt_math_ln", None), log("rt_math_log10", Some(LOG10_E)), rt_math_pow(),
        rt_math_angle(), rt_math_atan2("rt_math_atan"), rt_math_atan2("rt_math_atan2"), arc("rt_math_asin", true), arc("rt_math_acos", false),
        rt_math_sqrt(), rt_math_pi(), whole("rt_math_floor"), whole("rt_math_ceil"), whole("rt_math_round"),
    ]);
}

pub fn two_over_pi() -> Vec<u8> { TWO_OVER_PI.iter().flat_map(|w| w.to_le_bytes()).collect() }
