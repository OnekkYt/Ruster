//! OS layer, Linux x86-64: the only module that issues raw syscalls. os_windows.rs provides the same `os_*` functions.
//! Contract (both targets): fd 0/1/2 are stdin/stdout/stderr; results are a count/fd or a negative Linux errno
//! (2 ENOENT, 4 EINTR, 13 EACCES, 21 EISDIR, 22 EINVAL, 36 ENAMETOOLONG, ...), which fs.rs turns into messages;
//! `cpath` is a NUL-terminated UTF-8 buffer.
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{alloc_or_oom, bin, call, cmp, data, k, load, rt_slot, TLS_IS_MAIN, TLS_PAGE, TLS_SELF, TLS_SIGALT};
use crate::sys::fraction;
use crate::x86::Cond;

/// A worker's stack: 8 MiB, like main's default limit, plus the guard page.
const STATIC_STACK_SIZE: i64 = 8 * 1024 * 1024 + 4096;
const ALT_STACK_SIZE: i64 = 65536;
const CLONE_FLAGS: i64 = 0x0039_0f00;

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

/// os_wait_writable(fd), fd 1 or 2: poll until a full non-blocking stdout or stderr takes bytes again (or fails).
/// Each fd has its own static pollfd; with threads, a lock is held around every print and panic.
fn os_wait_writable() -> Func {
    let mut f = FnBuilder::new("os_wait_writable", 1);
    let (fd, fds, three, one, forever, out) = (f.param(0), data(&mut f, "poll_fds"), k(&mut f, 3), k(&mut f, 1), k(&mut f, -1), k(&mut f, 4 << 32));
    let off = bin(&mut f, BinOp::Shl, fd, three);
    let (p, v) = (bin(&mut f, BinOp::Add, fds, off), bin(&mut f, BinOp::Or, fd, out));
    f.push(Store(p, 0, v)); // { fd, events: POLLOUT, revents: 0 }
    sys(&mut f, 7, &[p, one, forever]);
    f.push(Ret(None));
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

/// Immediate process termination without running libc atexit handlers (safe from any worker thread).
fn os_exit_now() -> Func {
    let mut f = FnBuilder::new("os_exit_now", 1);
    let c = f.param(0);
    sys(&mut f, 231, &[c]);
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
    let neg = cmp(&mut f, Cond::L, r, z);
    f.push(Branch(neg, fail, ok));
    f.switch_to(fail);
    f.push(Ret(Some(z)));
    f.switch_to(ok);
    f.push(Ret(Some(r)));
    f.finish()
}

/// os_delete(cpath): unlink, or rmdir for a folder; -21 (EISDIR) for `.`, which rmdir calls invalid.
fn os_delete() -> Func {
    let mut f = FnBuilder::new("os_delete", 1);
    let (p, eisdir, einval) = (f.param(0), k(&mut f, -21), k(&mut f, -22));
    let r = sys(&mut f, 87, &[p]);
    let (folder, dot, done) = (f.block(), f.block(), f.block());
    let c = cmp(&mut f, Cond::E, r, eisdir);
    f.push(Branch(c, folder, done));
    f.switch_to(folder);
    let e = sys(&mut f, 84, &[p]);
    f.push(Copy(r, e));
    let c = cmp(&mut f, Cond::E, r, einval);
    f.push(Branch(c, dot, done));
    f.switch_to(dot);
    f.push(Copy(r, eisdir));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(Some(r)));
    f.finish()
}

fn os_is_dir() -> Func {
    let mut f = FnBuilder::new("os_is_dir", 1);
    let (p, flags, zero) = (f.param(0), k(&mut f, 0x210000), k(&mut f, 0)); // O_PATH | O_DIRECTORY
    let fd = sys(&mut f, 2, &[p, flags, zero]);
    let (yes, no, ok) = (f.block(), f.block(), cmp(&mut f, Cond::Ge, fd, zero));
    f.push(Branch(ok, yes, no));
    f.switch_to(yes);
    f.push(Call(None, "os_close".into(), vec![fd]));
    f.push(Jump(no));
    f.switch_to(no);
    f.push(Ret(Some(ok)));
    f.finish()
}

fn os_exists() -> Func {
    let mut f = FnBuilder::new("os_exists", 1);
    let (p, zero) = (f.param(0), k(&mut f, 0));
    let r = sys(&mut f, 21, &[p, zero]);
    let ok = cmp(&mut f, Cond::E, r, zero);
    f.push(Ret(Some(ok)));
    f.finish()
}

/// Handler for SIGSEGV/SIGBUS (runs on the alternate stack): `panic: stack overflow`, exit 101.
/// shortcut: every SIGSEGV is reported as stack overflow; distinguish via si_addr vs stack bounds if compiler bugs start hiding behind it.
fn overflow_handler(gui: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new("os_overflow_handler", 0);
    if threaded {
        f.push(Call(None, "rt_panic_enter".into(), vec![]));
    }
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

/// os_init(): 64 KiB alternate stack plus SIGSEGV/SIGBUS handlers, so a blown stack can still report;
/// when `threaded`, also initialize the main thread's TLS (`arch_prctl` for static, `pthread_key_create` for dynamic).
fn os_init(gui: bool, threaded: bool) -> Func {
    let mut s = FnBuilder::new("os_init", 0);
    if threaded {
        let zero = k(&mut s, 0);
        if gui {
            let ka = data(&mut s, "os_tls_key");
            let rc = s.vreg();
            s.push(CallSysV(Some(rc), "libc.so.6", "pthread_key_create", vec![ka, zero], vec![]));
            let mask = k(&mut s, 0xffff_ffff);
            let low = bin(&mut s, BinOp::And, rc, mask);
            let (bad, ok) = (s.block(), s.block());
            s.push(Branch(low, bad, ok));
            s.switch_to(bad);
            let c101 = k(&mut s, 101);
            sys(&mut s, 231, &[c101]);
            s.push(Trap);
            s.switch_to(ok);
            let sz = k(&mut s, TLS_PAGE);
            let tls = alloc_or_oom(&mut s, sz);
            let one = k(&mut s, 1);
            s.push(Store(tls, TLS_SELF, tls));
            s.push(Store(tls, TLS_IS_MAIN, one));
            let key = s.vreg();
            s.push(Load32(key, ka, 0));
            s.push(CallSysV(None, "libc.so.6", "pthread_setspecific", vec![key, tls], vec![]));
        } else {
            let sz = k(&mut s, TLS_PAGE);
            let tls = alloc_or_oom(&mut s, sz);
            let (one, op) = (k(&mut s, 1), k(&mut s, 0x1002));
            s.push(Store(tls, TLS_SELF, tls));
            s.push(Store(tls, TLS_IS_MAIN, one));
            sys(&mut s, 158, &[op, tls]);
        }
    }
    let len = k(&mut s, ALT_STACK_SIZE);
    let stack = alloc_or_oom(&mut s, len);
    let (ss, sa) = (rt_slot(&mut s, threaded, "sigaltstack_buf", TLS_SIGALT), data(&mut s, "sigaction_buf"));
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

fn os_tls_get(gui: bool) -> Func {
    let mut f = FnBuilder::new("os_tls_get", 0);
    let r = f.vreg();
    if gui {
        let (ka, key) = (data(&mut f, "os_tls_key"), f.vreg());
        f.push(Load32(key, ka, 0));
        f.push(CallSysV(Some(r), "libc.so.6", "pthread_getspecific", vec![key], vec![]));
    } else {
        f.push(TlsFs0(r));
    }
    f.push(Ret(Some(r)));
    f.finish()
}

/// Drepper 3-state futex mutex: 0 unlocked, 1 locked uncontended, 2 locked contended.
fn os_mutex_lock() -> Func {
    let mut f = FnBuilder::new("os_mutex_lock", 1);
    let m = f.param(0);
    let (zero, one, two, nr, wait_op) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 2), k(&mut f, 202), k(&mut f, 128));
    let c = f.vreg();
    f.push(AtomicCas32(c, m, zero, one));
    let (contend, done, head, wait) = (f.block(), f.block(), f.block(), f.block());
    f.push(Branch(c, contend, done));
    f.switch_to(contend);
    f.push(Jump(head));
    f.switch_to(head);
    let old = f.vreg();
    f.push(AtomicXchg32(old, m, two));
    f.push(Branch(old, wait, done));
    f.switch_to(wait);
    let fw = f.vreg();
    f.push(Syscall(fw, vec![nr, m, wait_op, two, zero, zero, zero]));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

fn os_mutex_unlock() -> Func {
    let mut f = FnBuilder::new("os_mutex_unlock", 1);
    let m = f.param(0);
    let (zero, one, two, nr, wake_op) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 2), k(&mut f, 202), k(&mut f, 129));
    let old = f.vreg();
    f.push(AtomicXchg32(old, m, zero));
    let wake_c = cmp(&mut f, Cond::E, old, two);
    let (wake, done) = (f.block(), f.block());
    f.push(Branch(wake_c, wake, done));
    f.switch_to(wake);
    let fw = f.vreg();
    f.push(Syscall(fw, vec![nr, m, wake_op, one, zero, zero, zero]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

fn os_cond_wait() -> Func {
    let mut f = FnBuilder::new("os_cond_wait", 2);
    let (cv, m) = (f.param(0), f.param(1));
    let (nr, wait_op, zero, seq, fw) = (k(&mut f, 202), k(&mut f, 128), k(&mut f, 0), f.vreg(), f.vreg());
    f.push(Load32(seq, cv, 0));
    f.push(Call(None, "os_mutex_unlock".into(), vec![m]));
    f.push(Syscall(fw, vec![nr, cv, wait_op, seq, zero, zero, zero]));
    f.push(Call(None, "os_mutex_lock".into(), vec![m]));
    f.push(Ret(None));
    f.finish()
}

fn os_cond_wake(name: &str, wake_n: i64) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let (cv, nr, wake_op, one, count, zero, old, fw) = (
        f.param(0), k(&mut f, 202), k(&mut f, 129), k(&mut f, 1), k(&mut f, wake_n), k(&mut f, 0), f.vreg(), f.vreg(),
    );
    f.push(AtomicAdd32(old, cv, one));
    f.push(Syscall(fw, vec![nr, cv, wake_op, count, zero, zero, zero]));
    f.push(Ret(None));
    f.finish()
}

// Static Linux threads (no libc): StaticThread control block is 64 bytes (`rt_mem_alloc`):
// [0] ctid (u32), [8] stack, [16] stack_size, [24] altstack, [32] next, [40] entry, [48] arg, [56] tls.
fn os_linux_static_trampoline() -> Func {
    let mut f = FnBuilder::new("os_linux_static_trampoline", 1);
    let st = f.param(0);
    let (entry, arg, tls, alt) = (load(&mut f, st, 40), load(&mut f, st, 48), load(&mut f, st, 56), load(&mut f, st, 24));
    let (zero, alt_sz, off_ss) = (k(&mut f, 0), k(&mut f, ALT_STACK_SIZE), k(&mut f, TLS_SIGALT as i64));
    let ss = bin(&mut f, BinOp::Add, tls, off_ss);
    f.push(Store(ss, 0, alt));
    f.push(Store(ss, 8, zero));
    f.push(Store(ss, 16, alt_sz));
    sys(&mut f, 131, &[ss, zero]);
    f.push(CallInd(None, entry, vec![arg]));
    f.push(Call(None, "rt_thread_finish".into(), vec![tls]));
    f.push(Ret(None));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

fn static_thread_spawn() -> Func {
    let mut f = FnBuilder::new("os_thread_spawn", 2);
    let (entry, arg) = (f.param(0), f.param(1));
    let zero = k(&mut f, 0);
    f.push(Call(None, "os_reap_threads".into(), vec![zero]));
    let ssz = k(&mut f, STATIC_STACK_SIZE);
    let stack = call(&mut f, "os_alloc", vec![ssz]);
    let (no_stk, guard_chk) = (f.block(), f.block());
    f.push(Branch(stack, guard_chk, no_stk));
    f.switch_to(no_stk);
    f.push(Ret(Some(zero)));

    f.switch_to(guard_chk);
    let pg = k(&mut f, 4096);
    let mp = sys(&mut f, 10, &[stack, pg, zero]); // mprotect(stack, 4096, PROT_NONE)
    let bad_mp = cmp(&mut f, Cond::L, mp, zero);
    let (fail_stk, alt_step) = (f.block(), f.block());
    f.push(Branch(bad_mp, fail_stk, alt_step));
    f.switch_to(fail_stk);
    let u = f.vreg();
    f.push(Call(Some(u), "os_free".into(), vec![stack, ssz]));
    f.push(Ret(Some(zero)));

    f.switch_to(alt_step);
    let alt_sz = k(&mut f, ALT_STACK_SIZE);
    let alt = call(&mut f, "os_alloc", vec![alt_sz]);
    let go = f.block();
    f.push(Branch(alt, go, fail_stk));

    f.switch_to(go);
    let (tls, sz64) = (call(&mut f, "rt_tls_acquire", vec![]), k(&mut f, 64));
    let st = call(&mut f, "rt_mem_alloc", vec![sz64]);
    let one = k(&mut f, 1);
    f.push(Store32(st, 0, one));
    f.push(Store(st, 8, stack));
    f.push(Store(st, 16, ssz));
    f.push(Store(st, 24, alt));
    f.push(Store(st, 32, zero));
    f.push(Store(st, 40, entry));
    f.push(Store(st, 48, arg));
    f.push(Store(st, 56, tls));
    f.push(Call(None, "rt_thread_inc_active".into(), vec![]));
    let (flags, stack_top, tramp, tid) = (k(&mut f, CLONE_FLAGS), bin(&mut f, BinOp::Add, stack, ssz), f.vreg(), f.vreg());
    f.push(AddrFunc(tramp, "os_linux_static_trampoline".into()));
    f.push(LinuxClone(tid, flags, stack_top, st, tls, tramp, st));
    let clone_bad = cmp(&mut f, Cond::L, tid, zero);
    let (fail_clone, ok) = (f.block(), f.block());
    f.push(Branch(clone_bad, fail_clone, ok));
    f.switch_to(fail_clone);
    f.push(Call(None, "rt_thread_finish".into(), vec![tls]));
    f.push(Call(None, "rt_mem_free".into(), vec![st]));
    let u2 = f.vreg();
    f.push(Call(Some(u2), "os_free".into(), vec![alt, alt_sz]));
    f.push(Jump(fail_stk));
    f.switch_to(ok);
    f.push(Ret(Some(st)));
    f.finish()
}

fn free_static_thread(f: &mut FnBuilder, st: V) {
    let (stack, ssz, alt, alt_sz) = (load(f, st, 8), load(f, st, 16), load(f, st, 24), k(f, ALT_STACK_SIZE));
    let (u1, u2) = (f.vreg(), f.vreg());
    f.push(Call(Some(u1), "os_free".into(), vec![stack, ssz]));
    f.push(Call(Some(u2), "os_free".into(), vec![alt, alt_sz]));
    f.push(Call(None, "rt_mem_free".into(), vec![st]));
}

fn wait_ctid_zero(f: &mut FnBuilder, st: V) {
    let (wait_op, zero, head, wait, done) = (k(f, 0), k(f, 0), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let val = f.vreg();
    f.push(Load32(val, st, 0));
    f.push(Branch(val, wait, done));
    f.switch_to(wait);
    sys(f, 202, &[st, wait_op, val, zero, zero, zero]);
    f.push(Jump(head));
    f.switch_to(done);
}

fn static_thread_join() -> Func {
    let mut f = FnBuilder::new("os_thread_join", 1);
    let st = f.param(0);
    wait_ctid_zero(&mut f, st);
    free_static_thread(&mut f, st);
    f.push(Ret(None));
    f.finish()
}

fn static_thread_detach() -> Func {
    let mut f = FnBuilder::new("os_thread_detach", 1);
    let (st, lk, dt) = (f.param(0), data(&mut f, "thread_lock"), data(&mut f, "dead_threads"));
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let head = load(&mut f, dt, 0);
    f.push(Store(st, 32, head));
    f.push(Store(dt, 0, st));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Ret(None));
    f.finish()
}

fn static_reap_threads() -> Func {
    let mut f = FnBuilder::new("os_reap_threads", 1);
    let wait = f.param(0);
    let (lk, dt, zero) = (data(&mut f, "thread_lock"), data(&mut f, "dead_threads"), k(&mut f, 0));
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let list = load(&mut f, dt, 0);
    f.push(Store(dt, 0, zero));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));

    let (cur, keep_head, keep_tail) = (f.vreg(), f.vreg(), f.vreg());
    f.push(Copy(cur, list));
    f.push(Copy(keep_head, zero));
    f.push(Copy(keep_tail, zero));
    let (head, body, busy, do_wait, defer, has_tail, keep_next, free_cur, done, splice, exit) = (
        f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(),
    );
    f.push(Jump(head));
    f.switch_to(head);
    f.push(Branch(cur, body, done));
    f.switch_to(body);
    let next = load(&mut f, cur, 32);
    let val = f.vreg();
    f.push(Load32(val, cur, 0));
    f.push(Branch(val, busy, free_cur));

    f.switch_to(busy);
    f.push(Branch(wait, do_wait, defer));
    f.switch_to(do_wait);
    wait_ctid_zero(&mut f, cur);
    f.push(Jump(free_cur));

    f.switch_to(defer);
    f.push(Store(cur, 32, keep_head));
    f.push(Branch(keep_tail, keep_next, has_tail));
    f.switch_to(has_tail);
    f.push(Copy(keep_tail, cur));
    f.push(Jump(keep_next));
    f.switch_to(keep_next);
    f.push(Copy(keep_head, cur));
    f.push(Copy(cur, next));
    f.push(Jump(head));

    f.switch_to(free_cur);
    free_static_thread(&mut f, cur);
    f.push(Copy(cur, next));
    f.push(Jump(head));

    f.switch_to(done);
    f.push(Branch(keep_tail, splice, exit));
    f.switch_to(splice);
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let old = load(&mut f, dt, 0);
    f.push(Store(keep_tail, 32, old));
    f.push(Store(dt, 0, keep_head));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Jump(exit));
    f.switch_to(exit);
    f.push(Ret(None));
    f.finish()
}

// Dynamic Linux threads (libc.so.6 pthreads so glibc maintains %fs):
fn os_linux_pthread_trampoline() -> Func {
    let mut f = FnBuilder::new("os_linux_pthread_trampoline", 1);
    let sa = f.param(0);
    let (entry, arg, tls) = (load(&mut f, sa, 0), load(&mut f, sa, 8), load(&mut f, sa, 16));
    let (ka, key) = (data(&mut f, "os_tls_key"), f.vreg());
    f.push(Load32(key, ka, 0));
    f.push(CallSysV(None, "libc.so.6", "pthread_setspecific", vec![key, tls], vec![]));
    f.push(Call(None, "rt_mem_free".into(), vec![sa]));
    let (alt_sz, zero, off_ss) = (k(&mut f, ALT_STACK_SIZE), k(&mut f, 0), k(&mut f, TLS_SIGALT as i64));
    let alt = alloc_or_oom(&mut f, alt_sz);
    let ss = bin(&mut f, BinOp::Add, tls, off_ss);
    f.push(Store(ss, 0, alt));
    f.push(Store(ss, 8, zero));
    f.push(Store(ss, 16, alt_sz));
    sys(&mut f, 131, &[ss, zero]);
    f.push(CallInd(None, entry, vec![arg]));
    let dis = k(&mut f, 2); // SS_DISABLE
    f.push(Store(ss, 0, zero));
    f.push(Store(ss, 8, dis));
    f.push(Store(ss, 16, zero));
    sys(&mut f, 131, &[ss, zero]);
    let u = f.vreg();
    f.push(Call(Some(u), "os_free".into(), vec![alt, alt_sz]));
    let key2 = f.vreg();
    f.push(Load32(key2, ka, 0));
    f.push(CallSysV(None, "libc.so.6", "pthread_setspecific", vec![key2, zero], vec![]));
    f.push(Call(None, "rt_thread_finish".into(), vec![tls]));
    f.push(Ret(Some(zero)));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

fn pthread_spawn() -> Func {
    let mut f = FnBuilder::new("os_thread_spawn", 2);
    let (entry, arg) = (f.param(0), f.param(1));
    let tls = call(&mut f, "rt_tls_acquire", vec![]);
    let (sz24, sz8, zero) = (k(&mut f, 24), k(&mut f, 8), k(&mut f, 0));
    let sa = call(&mut f, "rt_mem_alloc", vec![sz24]);
    f.push(Store(sa, 0, entry));
    f.push(Store(sa, 8, arg));
    f.push(Store(sa, 16, tls));
    let tid_buf = call(&mut f, "rt_mem_alloc", vec![sz8]);
    f.push(Call(None, "rt_thread_inc_active".into(), vec![]));
    let (tramp, rc) = (f.vreg(), f.vreg());
    f.push(AddrFunc(tramp, "os_linux_pthread_trampoline".into()));
    f.push(CallSysV(Some(rc), "libc.so.6", "pthread_create", vec![tid_buf, zero, tramp, sa], vec![]));
    let mask = k(&mut f, 0xffff_ffff);
    let low = bin(&mut f, BinOp::And, rc, mask);
    let tid = load(&mut f, tid_buf, 0);
    f.push(Call(None, "rt_mem_free".into(), vec![tid_buf]));
    let (bad, ok) = (f.block(), f.block());
    f.push(Branch(low, bad, ok));
    f.switch_to(bad);
    f.push(Call(None, "rt_thread_finish".into(), vec![tls]));
    f.push(Call(None, "rt_mem_free".into(), vec![sa]));
    f.push(Ret(Some(zero)));
    f.switch_to(ok);
    f.push(Ret(Some(tid)));
    f.finish()
}

fn pthread_join() -> Func {
    let mut f = FnBuilder::new("os_thread_join", 1);
    let (tid, zero) = (f.param(0), k(&mut f, 0));
    f.push(CallSysV(None, "libc.so.6", "pthread_join", vec![tid, zero], vec![]));
    f.push(Ret(None));
    f.finish()
}

fn pthread_detach() -> Func {
    let mut f = FnBuilder::new("os_thread_detach", 1);
    let tid = f.param(0);
    f.push(CallSysV(None, "libc.so.6", "pthread_detach", vec![tid], vec![]));
    f.push(Ret(None));
    f.finish()
}

fn pthread_reap_threads() -> Func {
    let mut f = FnBuilder::new("os_reap_threads", 1);
    f.push(Ret(None));
    f.finish()
}

/// rt_time_now(loc) -> seconds since 1970 as a float; rt_time_ticks(loc) -> milliseconds since an unspecified start.
fn clock(name: &str, id: i64, result: fn(&mut FnBuilder, V, V) -> V) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let (size, id) = (k(&mut f, 16), k(&mut f, id));
    let ts = call(&mut f, "rt_mem_alloc", vec![size]); // struct timespec { sec, nsec }
    sys(&mut f, 228, &[id, ts]);
    let (sec, nsec) = (load(&mut f, ts, 0), load(&mut f, ts, 8));
    f.push(Call(None, "rt_mem_free".into(), vec![ts]));
    let r = result(&mut f, sec, nsec);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_time_sleep(ms, loc): nanosleep, which leaves the rest of the time in the same timespec after a signal.
fn rt_time_sleep() -> Func {
    let mut f = FnBuilder::new("rt_time_sleep", 2);
    let (ms, zero) = (f.param(0), k(&mut f, 0));
    let (wait, head, done) = (f.block(), f.block(), f.block());
    let some = cmp(&mut f, Cond::G, ms, zero);
    f.push(Branch(some, wait, done));
    f.switch_to(wait);
    let (size, thousand, million) = (k(&mut f, 16), k(&mut f, 1000), k(&mut f, 1_000_000));
    let (ts, sec, rest) = (call(&mut f, "rt_mem_alloc", vec![size]), f.vreg(), f.vreg());
    f.push(Div(sec, ms, thousand));
    f.push(Rem(rest, ms, thousand));
    let nsec = bin(&mut f, BinOp::Mul, rest, million);
    f.push(Store(ts, 0, sec));
    f.push(Store(ts, 8, nsec));
    f.push(Jump(head));
    f.switch_to(head);
    let (r, eintr, free) = (sys(&mut f, 35, &[ts, ts]), k(&mut f, -4), f.block());
    let again = cmp(&mut f, Cond::E, r, eintr);
    f.push(Branch(again, head, free));
    f.switch_to(free);
    f.push(Call(None, "rt_mem_free".into(), vec![ts]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// os_random_seed() -> 64 bits from getrandom, or the nanoseconds of the clock if a kernel or sandbox refuses it.
fn os_random_seed() -> Func {
    let mut f = FnBuilder::new("os_random_seed", 0);
    let (size, zero, eight) = (k(&mut f, 16), k(&mut f, 0), k(&mut f, 8));
    let p = call(&mut f, "rt_mem_alloc", vec![size]);
    sys(&mut f, 228, &[zero, p]);
    let nsec = bin(&mut f, BinOp::Add, p, eight);
    sys(&mut f, 318, &[nsec, eight, zero]);
    let v = load(&mut f, nsec, 0);
    f.push(Call(None, "rt_mem_free".into(), vec![p]));
    f.push(Ret(Some(v)));
    f.finish()
}

/// The system calls behind `time`, `random` and `os` (see sys.rs).
pub fn add_std_os(m: &mut Module) {
    m.funcs.extend([
        clock("rt_time_now", 0, |f, sec, nsec| fraction(f, sec, nsec, 1e9)),
        clock("rt_time_ticks", 1, |f, sec, nsec| {
            let (thousand, million, ms) = (k(f, 1000), k(f, 1_000_000), f.vreg());
            let whole = bin(f, BinOp::Mul, sec, thousand);
            f.push(Div(ms, nsec, million));
            bin(f, BinOp::Add, whole, ms)
        }),
        rt_time_sleep(),
        os_random_seed(),
    ]);
}

/// os_list(cpath, len, list) -> 0 or -errno: adds the names in the folder to the list.
fn os_list() -> Func {
    let mut f = FnBuilder::new("os_list", 3);
    let (path, list, zero, flags, size) = (f.param(0), f.param(2), k(&mut f, 0), k(&mut f, 0x10000), k(&mut f, 1 << 15));
    let (opened, bad, read, chk, some, entry, close) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let fd = sys(&mut f, 2, &[path, flags, zero]); // O_RDONLY | O_DIRECTORY
    let failed = cmp(&mut f, Cond::L, fd, zero);
    f.push(Branch(failed, bad, opened));
    f.switch_to(bad);
    f.push(Ret(Some(fd)));
    f.switch_to(opened);
    let (buf, off) = (call(&mut f, "rt_mem_alloc", vec![size]), f.vreg());
    f.push(Jump(read));
    f.switch_to(read);
    let (n, eintr) = (sys(&mut f, 217, &[fd, buf, size]), k(&mut f, -4)); // getdents64
    f.push(Copy(off, zero));
    let again = cmp(&mut f, Cond::E, n, eintr);
    f.push(Branch(again, read, chk));
    f.switch_to(chk);
    let more = cmp(&mut f, Cond::G, n, zero);
    f.push(Branch(more, some, close));
    f.switch_to(some);
    let more = cmp(&mut f, Cond::L, off, n);
    f.push(Branch(more, entry, read));
    f.switch_to(entry); // struct linux_dirent64 { u64 ino; i64 off; u16 reclen; u8 type; char name[] }
    let (p, reclen, mask, at) = (bin(&mut f, BinOp::Add, buf, off), f.vreg(), k(&mut f, 0xffff), k(&mut f, 19));
    f.push(Load32(reclen, p, 16));
    let reclen = bin(&mut f, BinOp::And, reclen, mask);
    let name = bin(&mut f, BinOp::Add, p, at);
    let s = call(&mut f, "rt_cstr_to_str", vec![name]);
    f.push(Call(None, "rt_fs_add_name".into(), vec![list, s]));
    f.push(Bin(BinOp::Add, off, off, reclen));
    f.push(Jump(some));
    f.switch_to(close);
    f.push(Call(None, "os_close".into(), vec![fd]));
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Ret(Some(n)));
    f.finish()
}

/// `os_list` and, unless `use os` brought it, the string conversion it needs.
pub fn add_os_list(m: &mut Module) {
    m.funcs.push(os_list());
    if !m.funcs.iter().any(|f| f.name == "rt_cstr_to_str") { m.funcs.push(crate::sys::rt_cstr_to_str()); }
}

pub fn add_os_linux(m: &mut Module, gui: bool, threaded: bool) {
    m.funcs.extend([
        wrap("os_write", 3, 1, &[]),
        wrap("os_read", 3, 0, &[]),
        os_wait_writable(),
        os_exit(gui),
        os_alloc(),
        wrap("os_free", 2, 11, &[]),
        wrap("os_open_read", 1, 2, &[0, 0]),
        wrap("os_open_write", 1, 2, &[0x241, 0o644]),  // O_WRONLY | O_CREAT | O_TRUNC
        wrap("os_open_append", 1, 2, &[0x441, 0o644]), // O_WRONLY | O_CREAT | O_APPEND
        os_delete(),
        wrap("os_make_dir", 1, 83, &[0o777]),          // mkdir
        wrap("os_rename", 2, 82, &[]),
        os_is_dir(),
        wrap("os_close", 1, 3, &[]),
        os_exists(),
        os_init(gui, threaded),
        overflow_handler(gui, threaded),
        sigreturn_stub(),
    ]);
    m.data.push(("poll_fds".into(), 24)); // struct pollfd for fds 0-2
    if threaded {
        m.funcs.extend([
            os_exit_now(),
            wrap("os_thread_id", 0, 186, &[]),
            wrap("os_sleep_forever", 0, 34, &[]), // pause(); returns after a signal, so the caller loops
            os_tls_get(gui),
            os_mutex_lock(),
            os_mutex_unlock(),
            os_cond_wait(),
            os_cond_wake("os_cond_signal", 1),
            os_cond_wake("os_cond_broadcast", 0x7fff_ffff),
        ]);
        if gui {
            m.funcs.extend([
                os_linux_pthread_trampoline(),
                pthread_spawn(),
                pthread_join(),
                pthread_detach(),
                pthread_reap_threads(),
            ]);
            m.data.push(("os_tls_key".into(), 8));
        } else {
            m.funcs.extend([
                os_linux_static_trampoline(),
                static_thread_spawn(),
                static_thread_join(),
                static_thread_detach(),
                static_reap_threads(),
            ]);
            m.data.push(("dead_threads".into(), 8));
        }
    }
}
