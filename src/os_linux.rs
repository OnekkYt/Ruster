//! OS layer, Linux x86-64: the only module that issues raw syscalls. os_windows.rs provides the same `os_*` functions.
//! Contract (both targets): fd 0/1/2 are stdin/stdout/stderr; results are a count/fd or a negative Linux errno
//! (2 ENOENT, 4 EINTR, 13 EACCES, 21 EISDIR, 22 EINVAL, 36 ENAMETOOLONG, ...), which fs.rs turns into messages;
//! `cpath` is a NUL-terminated UTF-8 buffer.
use crate::ir::{FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{alloc_or_oom, data, k};

/// Issue syscall `nr` with `args`; returns the raw result.
fn sys(f: &mut FnBuilder, nr: i64, args: &[V]) -> V {
    let mut vs = vec![k(f, nr)];
    vs.extend(args);
    let r = f.vreg();
    f.push(Syscall(r, vs));
    r
}

/// Define `name` with `n` params as one syscall `nr` taking the params followed by `extra` constants; returns its result.
fn wrap(name: &str, n: u32, nr: i64, extra: &[i64]) -> Func {
    let mut f = FnBuilder::new(name, n);
    let mut args: Vec<V> = (0..n).map(|i| f.param(i)).collect();
    for &c in extra {
        args.push(k(&mut f, c));
    }
    let r = sys(&mut f, nr, &args);
    f.push(Ret(Some(r)));
    f.finish()
}

fn os_exit(gui: bool) -> Func {
    let mut f = FnBuilder::new("os_exit", 1);
    let c = f.param(0);
    if gui {
        f.push(CallSysV(None, "libc.so.6", "exit", vec![c], vec![]));
    } else {
        sys(&mut f, 231, &[c]);
    }
    f.push(Ret(None));
    f.finish()
}

/// os_alloc(size) -> zeroed page-granular memory, or 0.
fn os_alloc() -> Func {
    let mut f = FnBuilder::new("os_alloc", 1);
    let (z, prot, flags, fd) = (k(&mut f, 0), k(&mut f, 3), k(&mut f, 0x22), k(&mut f, -1));
    let len = f.param(0);
    let r = sys(&mut f, 9, &[z, len, prot, flags, fd, z]);
    // Failure is -errno; real addresses are positive in user space.
    let (fail, ok) = (f.block(), f.block());
    let neg = crate::runtime::cmp(&mut f, crate::x86::Cond::L, r, z);
    f.push(Branch(neg, fail, ok));
    f.switch_to(fail);
    f.push(Ret(Some(z)));
    f.switch_to(ok);
    f.push(Ret(Some(r)));
    f.finish()
}

fn os_exists() -> Func {
    let mut f = FnBuilder::new("os_exists", 1);
    let (p, zero) = (f.param(0), k(&mut f, 0));
    let r = sys(&mut f, 21, &[p, zero]);
    let ok = crate::runtime::cmp(&mut f, crate::x86::Cond::E, r, zero);
    f.push(Ret(Some(ok)));
    f.finish()
}

/// Handler for SIGSEGV/SIGBUS (runs on the alternate stack): `panic: stack overflow`, exit 101.
/// shortcut: every SIGSEGV is reported as stack overflow; distinguish via si_addr vs stack bounds if compiler bugs start hiding behind it.
fn overflow_handler(gui: bool) -> Func {
    let mut f = FnBuilder::new("os_overflow_handler", 0);
    let (fd, p, c) = (k(&mut f, 2), data(&mut f, "msg_stack_overflow"), k(&mut f, 101));
    f.push(Call(None, "rt_write".into(), vec![fd, p]));
    if gui {
        sys(&mut f, 231, &[c]);
    } else {
        f.push(Call(None, "os_exit".into(), vec![c]));
    }
    f.push(Ret(None));
    f.finish()
}

/// sigaction restorer: required by SA_RESTORER but never run, the handler exits.
fn sigreturn_stub() -> Func {
    let mut f = FnBuilder::new("os_sigreturn_stub", 0);
    sys(&mut f, 15, &[]);
    f.push(Ret(None));
    f.finish()
}

/// os_init(): 64 KiB alternate stack plus SIGSEGV/SIGBUS handlers, so a blown stack can still report.
fn os_init() -> Func {
    let mut s = FnBuilder::new("os_init", 0);
    let len = k(&mut s, 65536);
    let stack = alloc_or_oom(&mut s, len);
    let (ss, sa) = (data(&mut s, "sigaltstack_buf"), data(&mut s, "sigaction_buf"));
    let (zero, h, rs) = (k(&mut s, 0), s.vreg(), s.vreg());
    s.push(AddrFunc(h, "os_overflow_handler".into()));
    s.push(AddrFunc(rs, "os_sigreturn_stub".into()));
    s.push(Store(ss, 0, stack));
    s.push(Store(ss, 8, zero));
    s.push(Store(ss, 16, len));
    sys(&mut s, 131, &[ss, zero]);
    let flags = k(&mut s, 0x04000004 | 0x08000000);
    s.push(Store(sa, 0, h));
    s.push(Store(sa, 8, flags));
    s.push(Store(sa, 16, rs));
    s.push(Store(sa, 24, zero));
    let eight = k(&mut s, 8);
    for sig in [11, 7] {
        let sg = k(&mut s, sig);
        sys(&mut s, 13, &[sg, sa, zero, eight]);
    }
    s.push(Ret(None));
    s.finish()
}

pub fn add_os_linux(m: &mut Module, gui: bool) {
    m.funcs.extend([
        wrap("os_write", 3, 1, &[]),
        wrap("os_read", 3, 0, &[]),
        os_exit(gui),
        os_alloc(),
        wrap("os_free", 2, 11, &[]),
        wrap("os_open_read", 1, 2, &[0, 0]),
        wrap("os_open_write", 1, 2, &[0x241, 0o644]),
        wrap("os_close", 1, 3, &[]),
        os_exists(),
        os_init(),
        overflow_handler(gui),
        sigreturn_stub(),
    ]);
}
