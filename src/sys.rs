//! `time`, `random`, `os` and `math` std modules: the checker signatures and the parts of their runtime that need no
//! system call (those of `math` are in math.rs); the rest is `add_std_os` in os_linux.rs and os_windows.rs. Every function gets a trailing `loc`.
use crate::ast::Program;
use crate::codegen::Target;
use crate::fs::result;
use crate::ir::{Abi, BinOp, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, bytes, call, cmp, data, k, load, lp, panic_if, str_new};
use crate::types::Type;
use crate::x86::Cond;

/// Newer than programs with a file `time.rus`: such a file is what `use time` means then (see `is_std`).
pub const MODULES: &[&str] = &["time", "random", "os", "math"];

/// Every name `signature` knows, for typo suggestions.
pub const FNS: &[&str] = &[
    "time.now", "time.ticks", "time.sleep", "random.int", "random.float", "random.seed", "os.args", "os.exit", "os.env",
    "math.pi", "math.sqrt", "math.pow", "math.exp", "math.ln", "math.log10", "math.sin", "math.cos", "math.tan", "math.asin", "math.acos", "math.atan", "math.atan2", "math.floor", "math.ceil", "math.round",
];

/// Parameter and result types of std function `name` (`time.now`, ...), if it is one.
pub fn signature(name: &str) -> Option<(Vec<Type>, Type)> {
    use Type::{Float, Int, Str, Void};
    Some(match name {
        "time.now" => (vec![], Float),
        "time.ticks" => (vec![], Int),
        "time.sleep" => (vec![Int], Void),
        "random.int" => (vec![Int, Int], Int),
        "random.float" => (vec![], Float),
        "random.seed" => (vec![Int], Void),
        "os.args" => (vec![], Type::List(Box::new(Str))),
        "os.exit" => (vec![Int], Void),
        "os.env" => (vec![Str], Type::Option(Box::new(Str))),
        "math.pi" => (vec![], Float),
        "math.pow" | "math.atan2" => (vec![Float, Float], Float),
        m if m.starts_with("math.") && FNS.contains(&m) => (vec![Float], Float),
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
    prog.fns.iter().any(|f| of_m(&f.name)) || prog.consts.iter().any(|c| of_m(&c.name)) || prog.structs.iter().any(|s| of_m(&s.name)) || prog.enums.iter().any(|e| of_m(&e.name))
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

/// rt_os_exit(code, loc): ends the process with the low 8 bits of `code`, all that Linux keeps. With threads it takes
/// the panic lock, so that it does not cut off the message of a thread that is failing.
fn rt_os_exit(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_os_exit", 2);
    let (code, mask) = (f.param(0), k(&mut f, 0xff));
    let code = bin(&mut f, BinOp::And, code, mask);
    if threaded {
        f.push(Call(None, "rt_panic_enter".into(), vec![]));
    }
    f.push(Call(None, if threaded { "os_exit_now" } else { "os_exit" }.into(), vec![code]));
    f.push(Ret(None));
    f.finish()
}

// ---- Linux: the program's arguments and environment as the kernel left them, two arrays of C strings that each end
// with a null pointer, the environment right after argv. (Windows: os_windows.rs) ----

/// _start(argc, argv) of programs with `use os`; see compile_image for how it is entered.
fn start_with_args() -> Func {
    let mut f = FnBuilder::new("_start", 2);
    let saved = data(&mut f, "os_argv");
    f.push(Store(saved, 0, f.param(1)));
    f.push(Call(None, "rt_start".into(), vec![]));
    f.push(Ret(None)); // unreachable: rt_start exits
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

/// rt_cstr_to_str(p) -> new str with the bytes up to the NUL.
pub(crate) fn rt_cstr_to_str() -> Func {
    let mut f = FnBuilder::new("rt_cstr_to_str", 1);
    let (p, end, one) = (f.param(0), f.vreg(), k(&mut f, 1));
    let (head, step, done, c) = (f.block(), f.block(), f.block(), f.vreg());
    f.push(Copy(end, p));
    f.push(Jump(head));
    f.switch_to(head);
    f.push(Load8(c, end, 0));
    f.push(Branch(c, step, done));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, end, end, one));
    f.push(Jump(head));
    f.switch_to(done);
    let n = bin(&mut f, BinOp::Sub, end, p);
    let s = str_new(&mut f, n);
    let dst = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![dst, p, n]));
    f.push(Ret(Some(s)));
    f.finish()
}

/// rt_os_args(loc) -> list[str] of argv after the program name.
fn rt_os_args() -> Func {
    let mut f = FnBuilder::new("rt_os_args", 1);
    let (saved, zero, refs, eight) = (data(&mut f, "os_argv"), k(&mut f, 0), k(&mut f, 1), k(&mut f, 8));
    let (list, p) = (call(&mut f, "rt_list_new", vec![zero, refs]), load(&mut f, saved, 0));
    let (next, body, done) = (f.block(), f.block(), f.block());
    let name = load(&mut f, p, 0);
    f.push(Branch(name, next, done)); // a program can be started without even a name
    f.switch_to(next);
    f.push(Bin(BinOp::Add, p, p, eight));
    let arg = load(&mut f, p, 0);
    f.push(Branch(arg, body, done));
    f.switch_to(body);
    let s = call(&mut f, "rt_cstr_to_str", vec![arg]);
    f.push(Call(None, "rt_list_push".into(), vec![list, s]));
    f.push(Jump(next));
    f.switch_to(done);
    f.push(Ret(Some(list)));
    f.finish()
}

/// rt_os_env(name, loc) -> `str?`: the value of the first `name=value` of the environment.
fn rt_os_env() -> Func {
    let mut f = FnBuilder::new("rt_os_env", 2);
    let (name, saved, one, eight, equals) = (f.param(0), data(&mut f, "os_argv"), k(&mut f, 1), k(&mut f, 8), k(&mut f, 61));
    let (len, want, p) = (load(&mut f, name, 16), bytes(&mut f, name), load(&mut f, saved, 0));
    let (args, entry, first, head, ended, value, more, same, step, none) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(args));
    f.switch_to(args); // past the null pointer that ends argv
    let arg = load(&mut f, p, 0);
    f.push(Bin(BinOp::Add, p, p, eight));
    f.push(Branch(arg, args, entry));

    f.switch_to(entry);
    let (e, i, c, w) = (load(&mut f, p, 0), f.vreg(), f.vreg(), f.vreg());
    f.push(Bin(BinOp::Add, p, p, eight));
    f.push(Branch(e, first, none));
    f.switch_to(first);
    let zero = k(&mut f, 0);
    f.push(Copy(i, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let at = bin(&mut f, BinOp::Add, e, i);
    f.push(Load8(c, at, 0));
    let at_end = cmp(&mut f, Cond::E, i, len);
    let is_eq = cmp(&mut f, Cond::E, c, equals);
    f.push(Branch(at_end, ended, more));
    f.switch_to(ended);
    f.push(Branch(is_eq, value, entry));
    f.switch_to(value);
    let from = bin(&mut f, BinOp::Add, at, one);
    let s = call(&mut f, "rt_cstr_to_str", vec![from]);
    let r = result(&mut f, 1, s);
    f.push(Ret(Some(r)));
    f.switch_to(more); // the entry's name ends at its first `=`, the entry at its NUL: a name may hold neither
    let stop = f.block();
    f.push(Branch(is_eq, entry, stop));
    f.switch_to(stop);
    f.push(Branch(c, same, entry));
    f.switch_to(same);
    let at = bin(&mut f, BinOp::Add, want, i);
    f.push(Load8(w, at, 0));
    let eq = cmp(&mut f, Cond::E, c, w);
    f.push(Branch(eq, step, entry));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(none);
    let r = data(&mut f, "opt_none");
    f.push(Ret(Some(r)));
    f.finish()
}

/// Added after the rest of the runtime, and only for the modules in use: data stays in the file even if unused.
pub fn add_sys_runtime(m: &mut Module, prog: &Program, target: Target, threaded: bool) {
    let used = |name: &str| prog.uses.iter().flatten().any(|u| u == name) && !is_file(prog, name);
    if !MODULES.iter().any(|n| used(n)) { return }
    match target {
        Target::Linux => crate::os_linux::add_std_os(m),
        Target::Windows => crate::os_windows::add_std_os(m),
    }
    if used("math") { crate::math::add_math_runtime(m); }
    if used("random") {
        m.funcs.extend([rt_random_next(), rt_random_int(), rt_random_float(), rt_random_seed()]);
        m.data.extend([("random_state".into(), 8), ("random_ready".into(), 8)]);
        m.rodata.push(("msg_random_range".into(), lp(b"random.int needs lo <= hi")));
    }
    if used("os") {
        m.funcs.push(rt_os_exit(threaded));
        if target == Target::Linux {
            // `_start` becomes a function that saves argv and goes on with the old one.
            let start = m.funcs.iter_mut().find(|f| f.name == "_start").unwrap();
            (start.name, start.abi) = ("rt_start".into(), Abi::Internal);
            m.funcs.extend([start_with_args(), rt_os_args(), rt_os_env(), rt_cstr_to_str()]);
            m.data.push(("os_argv".into(), 8));
        }
    }
}
