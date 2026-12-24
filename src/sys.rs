//! `time`, `random` and `os` std modules: the checker signatures and the parts of their runtime that need no
//! system call; the rest is `add_std_os` in os_linux.rs and os_windows.rs. Every function gets a trailing `loc`.
use crate::ast::Program;
use crate::codegen::Target;
use crate::ir::{BinOp, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, data, k, load, lp, panic_if};
use crate::types::Type;
use crate::x86::Cond;

/// Newer than programs with a file `time.rus`: such a file is what `use time` means then (see `is_std`).
pub const MODULES: &[&str] = &["time", "random", "os"];

/// Every name `signature` knows, for typo suggestions.
pub const FNS: &[&str] = &["time.now", "time.ticks", "time.sleep", "random.int", "random.float", "random.seed"];

/// Parameter and result types of std function `name` (`time.now`, ...), if it is one.
pub fn signature(name: &str) -> Option<(Vec<Type>, Type)> {
    use Type::{Float, Int, Void};
    Some(match name {
        "time.now" => (vec![], Float),
        "time.ticks" => (vec![], Int),
        "time.sleep" => (vec![Int], Void),
        "random.int" => (vec![Int, Int], Int),
        "random.float" => (vec![], Float),
        "random.seed" => (vec![Int], Void),
        _ => return None,
    })
}

/// Whether `name` is a function of a std module that no file of the program replaces.
pub fn is_std(prog: &Program, name: &str) -> bool {
    signature(name).is_some() && !is_file(prog, name.split('.').next().unwrap())
}

/// Whether `m` is a file of the program: its items are named `m.<item>`.
fn is_file(prog: &Program, m: &str) -> bool {
    let of_m = |n: &str| n.strip_prefix(m).is_some_and(|r| r.starts_with('.'));
    prog.fns.iter().any(|f| of_m(&f.name)) || prog.structs.iter().any(|s| of_m(&s.name)) || prog.enums.iter().any(|e| of_m(&e.name))
}

/// `whole + part / unit` as a float.
pub(crate) fn fraction(f: &mut FnBuilder, whole: V, part: V, unit: f64) -> V {
    let (u, a, b, q, r) = (k(f, unit.to_bits() as i64), f.vreg(), f.vreg(), f.vreg(), f.vreg());
    f.push(IntToF(a, whole));
    f.push(IntToF(b, part));
    f.push(FBin(FOp::Div, q, b, u));
    f.push(FBin(FOp::Add, r, a, q));
    r
}

/// rt_random_next() -> 64 random bits: SplitMix64. The atomic add gives every thread its own step of the one state.
/// Threads that draw first at the same moment each add a seed before they draw, so none sees an unseeded state.
fn rt_random_next() -> Func {
    let mut f = FnBuilder::new("rt_random_next", 0);
    let (state, ready) = (data(&mut f, "random_state"), data(&mut f, "random_ready"));
    let (seed, go, seeded, old) = (f.block(), f.block(), load(&mut f, ready, 0), f.vreg());
    f.push(Branch(seeded, go, seed));
    f.switch_to(seed);
    let (s, one) = (call(&mut f, "os_random_seed", vec![]), k(&mut f, 1));
    f.push(AtomicAdd64(old, state, s));
    f.push(Store(ready, 0, one));
    f.push(Jump(go));
    f.switch_to(go);
    let step = k(&mut f, 0x9e37_79b9_7f4a_7c15u64 as i64);
    f.push(AtomicAdd64(old, state, step));
    let mut z = bin(&mut f, BinOp::Add, old, step);
    for (shift, mul) in [(30, 0xbf58_476d_1ce4_e5b9u64), (27, 0x94d0_49bb_1331_11eb)] {
        z = xor_shr(&mut f, z, shift);
        let m = k(&mut f, mul as i64);
        z = bin(&mut f, BinOp::Mul, z, m);
    }
    let z = xor_shr(&mut f, z, 31);
    f.push(Ret(Some(z)));
    f.finish()
}

/// `z ^ (z >> n)`
fn xor_shr(f: &mut FnBuilder, z: V, n: i64) -> V {
    let n = k(f, n);
    let s = bin(f, BinOp::Shr, z, n);
    bin(f, BinOp::Xor, z, s)
}

/// rt_random_int(lo, hi, loc): draws as many bits as `hi - lo` has until they are not above it, so every number is
/// equally likely. The difference is an unsigned 64-bit number.
fn rt_random_int() -> Func {
    let mut f = FnBuilder::new("rt_random_int", 3);
    let (lo, hi, loc) = (f.param(0), f.param(1), f.param(2));
    let bad = cmp(&mut f, Cond::G, lo, hi);
    panic_if(&mut f, bad, "msg_random_range", loc);
    let span = bin(&mut f, BinOp::Sub, hi, lo);
    let mut mask = span;
    for n in [1, 2, 4, 8, 16, 32] {
        let n = k(&mut f, n);
        let s = bin(&mut f, BinOp::Shr, mask, n);
        mask = bin(&mut f, BinOp::Or, mask, s);
    }
    let (head, done) = (f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let bits = call(&mut f, "rt_random_next", vec![]);
    let r = bin(&mut f, BinOp::And, bits, mask);
    let above = cmp(&mut f, Cond::A, r, span);
    f.push(Branch(above, head, done));
    f.switch_to(done);
    let r = bin(&mut f, BinOp::Add, lo, r);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_random_float(loc): 53 random bits, all that a float below 1 can hold, divided by 2^53.
fn rt_random_float() -> Func {
    let mut f = FnBuilder::new("rt_random_float", 1);
    let (bits, eleven, zero) = (call(&mut f, "rt_random_next", vec![]), k(&mut f, 11), k(&mut f, 0));
    let n = bin(&mut f, BinOp::Shr, bits, eleven);
    let r = fraction(&mut f, zero, n, (1u64 << 53) as f64);
    f.push(Ret(Some(r)));
    f.finish()
}

fn rt_random_seed() -> Func {
    let mut f = FnBuilder::new("rt_random_seed", 2);
    let (state, ready, one) = (data(&mut f, "random_state"), data(&mut f, "random_ready"), k(&mut f, 1));
    f.push(Store(state, 0, f.param(0)));
    f.push(Store(ready, 0, one));
    f.push(Ret(None));
    f.finish()
}

/// Added after the rest of the runtime, and only for the modules in use: data stays in the file even if unused.
pub fn add_sys_runtime(m: &mut Module, prog: &Program, target: Target) {
    let used = |name: &str| prog.uses.iter().flatten().any(|u| u == name) && !is_file(prog, name);
    if !MODULES.iter().any(|n| used(n)) { return }
    match target {
        Target::Linux => crate::os_linux::add_std_os(m),
        Target::Windows => crate::os_windows::add_std_os(m),
    }
    if used("random") {
        m.funcs.extend([rt_random_next(), rt_random_int(), rt_random_float(), rt_random_seed()]);
        m.data.extend([("random_state".into(), 8), ("random_ready".into(), 8)]);
        m.rodata.push(("msg_random_range".into(), lp(b"random.int needs lo <= hi")));
    }
}
