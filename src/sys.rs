//! `time`, `random` and `os` std modules: the checker signatures and the parts of their runtime that need no
//! system call; the rest is `add_std_os` in os_linux.rs and os_windows.rs. Every function gets a trailing `loc`.
use crate::ast::Program;
use crate::codegen::Target;
use crate::ir::{FOp, FnBuilder, Inst::*, Module, V};
use crate::runtime::k;
use crate::types::Type;

/// Newer than programs with a file `time.rus`: such a file is what `use time` means then (see `is_std`).
pub const MODULES: &[&str] = &["time", "random", "os"];

/// Every name `signature` knows, for typo suggestions.
pub const FNS: &[&str] = &["time.now", "time.ticks", "time.sleep"];

/// Parameter and result types of std function `name` (`time.now`, ...), if it is one.
pub fn signature(name: &str) -> Option<(Vec<Type>, Type)> {
    use Type::{Float, Int, Void};
    Some(match name {
        "time.now" => (vec![], Float),
        "time.ticks" => (vec![], Int),
        "time.sleep" => (vec![Int], Void),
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

/// Added after the rest of the runtime, and only for the modules in use: data stays in the file even if unused.
pub fn add_sys_runtime(m: &mut Module, prog: &Program, target: Target) {
    let used = |name: &str| prog.uses.iter().flatten().any(|u| u == name) && !is_file(prog, name);
    if !MODULES.iter().any(|n| used(n)) { return }
    match target {
        Target::Linux => crate::os_linux::add_std_os(m),
        Target::Windows => crate::os_windows::add_std_os(m),
    }
}
