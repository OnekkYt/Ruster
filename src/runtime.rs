//! Runtime helpers, built as IR functions and appended to the user's module.
use crate::ir::{Abi, BinOp, FCond, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::codegen::Target;
use crate::x86::Cond;

/// Length-prefixed rodata blob: 8-byte little-endian length, then the bytes.
pub fn lp(s: &[u8]) -> Vec<u8> {
    let mut v = (s.len() as u64).to_le_bytes().to_vec();
    v.extend(s);
    v
}

pub(crate) fn k(f: &mut FnBuilder, n: i64) -> V {
    let v = f.vreg();
    f.push(Const(v, n));
    v
}

pub(crate) fn bin(f: &mut FnBuilder, op: BinOp, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(Bin(op, v, a, b));
    v
}

pub(crate) fn data(f: &mut FnBuilder, sym: &str) -> V {
    let v = f.vreg();
    f.push(AddrData(v, sym.into()));
    v
}

pub(crate) fn load(f: &mut FnBuilder, base: V, off: i32) -> V {
    let v = f.vreg();
    f.push(Load(v, base, off));
    v
}

pub(crate) fn cmp(f: &mut FnBuilder, c: Cond, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(Cmp(c, v, a, b));
    v
}

pub(crate) fn call(f: &mut FnBuilder, name: &str, args: Vec<V>) -> V {
    let v = f.vreg();
    f.push(Call(Some(v), name.into(), args));
    v
}

pub(crate) const ATOMIC_OBJ: i64 = -2;
pub(crate) const TLS_PAGE: i64 = 8192;
pub(crate) const TLS_SELF: i32 = 0;
pub(crate) const TLS_IS_MAIN: i32 = 8;
pub(crate) const TLS_POOL_NEXT: i32 = 16;
pub(crate) const TLS_CHUNK_PTR: i32 = 24;
pub(crate) const TLS_CHUNK_END: i32 = 32;
pub(crate) const TLS_PENDING: i32 = 40;
pub(crate) const TLS_FREEING: i32 = 48;
pub(crate) const TLS_LIVE_OBJS: i32 = 56;
pub(crate) const TLS_OS_SCRATCH: i32 = 64;
pub(crate) const TLS_OS_GUARANTEE: i32 = 72;
pub(crate) const TLS_SIGALT: i32 = 80;
pub(crate) const TLS_NUMBUF: i32 = 104;
pub(crate) const TLS_FLTBUF: i32 = 144;
pub(crate) const TLS_FREE_LISTS: i32 = 208;
/// From a thread's free list slot to the same size's spare list and to the byte count of the free list.
const SPARE: i32 = 8 * (SMALL_MAX as i32 / 16 + 1);
const FREE_BYTES: i32 = 2 * SPARE;
const _: () = assert!((TLS_FREE_LISTS + 3 * SPARE) as i64 <= TLS_PAGE);

pub(crate) fn rt_slot(f: &mut FnBuilder, threaded: bool, sym: &str, tls_off: i32) -> V {
    if !threaded {
        data(f, sym)
    } else {
        let tls = call(f, "os_tls_get", vec![]);
        let off = k(f, tls_off as i64);
        bin(f, BinOp::Add, tls, off)
    }
}

fn exit_group(f: &mut FnBuilder, code: i64) {
    let c = k(f, code);
    f.push(Call(None, "os_exit".into(), vec![c]));
}

/// rt_write_all(fd, p, n): write n bytes, going on after a short write or an interrupt and waiting while a non-blocking
/// fd is full (Linux only: a Windows os_write never says -EAGAIN). Any other error drops the rest silently: a program
/// may have no stdout.
fn rt_write_all(target: Target) -> Func {
    let mut f = FnBuilder::new("rt_write_all", 3);
    let (fd, p, left, zero) = (f.param(0), f.param(1), f.param(2), k(&mut f, 0));
    let (head, wr, failed, moved, done) = (f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::G, left, zero);
    f.push(Branch(more, wr, done));
    f.switch_to(wr);
    let n = call(&mut f, "os_write", vec![fd, p, left]);
    let ok = cmp(&mut f, Cond::G, n, zero);
    f.push(Branch(ok, moved, failed));
    f.switch_to(moved);
    f.push(Bin(BinOp::Add, p, p, n));
    f.push(Bin(BinOp::Sub, left, left, n));
    f.push(Jump(head));
    f.switch_to(failed);
    if target == Target::Linux {
        let (full, chk, eagain, eintr) = (f.block(), f.block(), k(&mut f, -11), k(&mut f, -4));
        let is_full = cmp(&mut f, Cond::E, n, eagain);
        f.push(Branch(is_full, full, chk));
        f.switch_to(full);
        f.push(Call(None, "os_wait_writable".into(), vec![fd]));
        f.push(Jump(head));
        f.switch_to(chk);
        let again = cmp(&mut f, Cond::E, n, eintr);
        f.push(Branch(again, head, done));
    } else {
        f.push(Jump(done));
    }
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// rt_write(fd, p): write the length-prefixed string at `p` to `fd`.
fn rt_write() -> Func {
    let mut f = FnBuilder::new("rt_write", 2);
    let (fd, p) = (f.param(0), f.param(1));
    let eight = k(&mut f, 8);
    let data = bin(&mut f, BinOp::Add, p, eight);
    let n = f.vreg();
    f.push(Load(n, p, 0));
    f.push(Call(None, "rt_write_all".into(), vec![fd, data, n]));
    f.push(Ret(None));
    f.finish()
}

/// rt_fmt_int(n) -> start: decimal `n` (any i64) in `numbuf`, ending at numbuf+32.
fn rt_fmt_int(threaded: bool) -> Func {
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
    let pos = num_end(&mut f, threaded);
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
fn num_end(f: &mut FnBuilder, threaded: bool) -> V {
    let buf = rt_slot(f, threaded, "numbuf", TLS_NUMBUF);
    let thirty2 = k(f, 32);
    bin(f, BinOp::Add, buf, thirty2)
}

/// rt_write_int(fd, n, nl): decimal `n` to `fd`, plus a newline when `nl` is 1.
fn rt_write_int(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_write_int", 3);
    let (fd, n, nl) = (f.param(0), f.param(1), f.param(2));
    let pos = call(&mut f, "rt_fmt_int", vec![n]);
    let (end0, nlch) = (num_end(&mut f, threaded), k(&mut f, 10));
    f.push(Store8(end0, 0, nlch));
    let end = bin(&mut f, BinOp::Add, end0, nl);
    let len = bin(&mut f, BinOp::Sub, end, pos);
    f.push(Call(None, "rt_write_all".into(), vec![fd, pos, len]));
    f.push(Ret(None));
    f.finish()
}

fn rt_print_int(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_print_int", 1);
    if threaded {
        let lk = data(&mut f, "io_stdout_lock");
        f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
        let (fd, nl) = (k(&mut f, 1), k(&mut f, 1));
        f.push(Call(None, "rt_write_int".into(), vec![fd, f.param(0), nl]));
        f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
        f.push(Ret(None));
        return f.finish();
    }
    let (fd, nl) = (k(&mut f, 1), k(&mut f, 1));
    f.push(Call(None, "rt_write_int".into(), vec![fd, f.param(0), nl]));
    f.push(Ret(None));
    f.finish()
}

fn rt_print_bool(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_print_bool", 1);
    if threaded {
        let lk = data(&mut f, "io_stdout_lock");
        f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
        let (t, e, done) = (f.block(), f.block(), f.block());
        f.push(Branch(f.param(0), t, e));
        for (b, sym) in [(t, "str_true"), (e, "str_false")] {
            f.switch_to(b);
            let (fd, p) = (k(&mut f, 1), f.vreg());
            f.push(AddrData(p, sym.into()));
            f.push(Call(None, "rt_write".into(), vec![fd, p]));
            f.push(Jump(done));
        }
        f.switch_to(done);
        f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
        f.push(Ret(None));
        return f.finish();
    }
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

/// rt_panic_enter(): the first failing thread takes `panic_lock` (its thread id, one atomic word) and keeps it until
/// the process ends, so exactly one thread reports; the others sleep. The owner may enter again: its panic can run
/// out of memory (the Windows message box allocates) or of stack.
fn rt_panic_enter() -> Func {
    let mut f = FnBuilder::new("rt_panic_enter", 0);
    let (lk, zero, me, old) = (data(&mut f, "panic_lock"), k(&mut f, 0), call(&mut f, "os_thread_id", vec![]), f.vreg());
    f.push(AtomicCas32(old, lk, zero, me));
    let (taken, other, mine) = (f.block(), f.block(), f.block());
    f.push(Branch(old, taken, mine));
    f.switch_to(taken);
    let again = cmp(&mut f, Cond::E, old, me);
    f.push(Branch(again, mine, other));
    f.switch_to(other);
    f.push(Call(None, "os_sleep_forever".into(), vec![]));
    f.push(Jump(other));
    f.switch_to(mine);
    f.push(Ret(None));
    f.finish()
}

/// rt_panic(msg, loc): `panic at <file>:<line>: <msg>\n` on stderr, exit 101. `loc` is
/// `(file index << 32) | line`; rodata `file_names` holds the length-prefixed names back to back.
/// `gui`: also show it in a message box, as GUI programs have no console.
fn rt_panic(gui: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_panic", 2);
    let (msg, loc) = (f.param(0), f.param(1));
    if threaded {
        f.push(Call(None, "rt_panic_enter".into(), vec![]));
    }
    let (fd, zero) = (k(&mut f, 2), k(&mut f, 0));
    let write = |f: &mut FnBuilder, p: V| f.push(Call(None, "rt_write".into(), vec![fd, p]));
    let sym = |f: &mut FnBuilder, n: &str| { let p = f.vreg(); f.push(AddrData(p, n.into())); p };
    let p = sym(&mut f, "panic_pre");
    write(&mut f, p);
    let (c32, mask, eight, one) = (k(&mut f, 32), k(&mut f, 0xffff_ffff), k(&mut f, 8), k(&mut f, 1));
    let idx = bin(&mut f, BinOp::Shr, loc, c32);
    let line = bin(&mut f, BinOp::And, loc, mask);
    let name = sym(&mut f, "file_names");
    let (head, skip, found) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head); // skip `idx` names
    let more = cmp(&mut f, Cond::Ne, idx, zero);
    f.push(Branch(more, skip, found));
    f.switch_to(skip);
    let len = f.vreg();
    f.push(Load(len, name, 0));
    f.push(Bin(BinOp::Add, name, name, len));
    f.push(Bin(BinOp::Add, name, name, eight));
    f.push(Bin(BinOp::Sub, idx, idx, one));
    f.push(Jump(head));
    f.switch_to(found);
    write(&mut f, name);
    let p = sym(&mut f, "str_colon");
    write(&mut f, p);
    f.push(Call(None, "rt_write_int".into(), vec![fd, line, zero]));
    let p = sym(&mut f, "str_colon_sp");
    write(&mut f, p);
    write(&mut f, msg);
    let p = sym(&mut f, "str_nl");
    write(&mut f, p);
    if gui {
        f.push(Call(None, "ui_panic_box".into(), vec![name, line, msg]));
    }
    if threaded {
        let c = k(&mut f, 101);
        f.push(Call(None, "os_exit_now".into(), vec![c]));
    } else {
        exit_group(&mut f, 101);
    }
    f.push(Ret(None));
    f.finish()
}

// ---- heap ----
// Blocks: [b] = block size (a multiple of 16), user memory p = b + 8. Sizes <= SMALL_MAX come from
// per-size free lists (`free_lists` + size/2, linked through [b]) refilled from 64 KiB chunks;
// bigger blocks are their own mmap, rounded to pages.
// With threads, the free lists are per thread, and a block may be freed on another thread than the one that
// allocated it. So a free list that reaches CACHE bytes becomes the thread's spare list, and the spare it replaces goes
// as a whole to `shared_lists` (+ size/2; lists linked through the last word of their first block, which keeps the
// freed mark at [b + 8]), where any thread that runs dry takes it. Two lists per size mean at least CACHE bytes of
// frees or allocations between two uses of `heap_lock`. A finished thread's lists stay in its pooled ThreadState.
const SMALL_MAX: i64 = 4096;
const CHUNK: i64 = 65536;
const CACHE: i64 = 16384;
/// Written into the rc of a freed object: no live count (> 0) or immortal mark (-1) can equal it.
const FREED: i64 = i64::MIN;
/// The rc of an object whose strong count reached 0 while weak references remain: dropped, memory kept
/// until its weak count reaches 0.
const ZOMBIE: i64 = i64::MIN + 1;
/// Object header word `[8]`: drop fn address (low 32 bits; code sits far below 4 GiB) | weak count << 32.
const WEAK_ONE: i64 = 1 << 32;

/// The drop fn address in p's header word `[8]` (0 for none).
pub(crate) fn drop_addr(f: &mut FnBuilder, p: V) -> V {
    let (w, mask) = (load(f, p, 8), k(f, 0xffff_ffff));
    bin(f, BinOp::And, w, mask)
}

/// p's weak count.
fn weak_count(f: &mut FnBuilder, p: V) -> V {
    let (w, c32) = (load(f, p, 8), k(f, 32));
    bin(f, BinOp::Shr, w, c32)
}

/// os_alloc(len), or `panic: out of memory` when it returns 0.
pub(crate) fn alloc_or_oom(f: &mut FnBuilder, len: V) -> V {
    let r = call(f, "os_alloc", vec![len]);
    let (oom, ok, z) = (f.block(), f.block(), k(f, 0));
    let bad = cmp(f, Cond::E, r, z);
    f.push(Branch(bad, oom, ok));
    f.switch_to(oom);
    f.push(Call(None, "rt_oom".into(), vec![]));
    f.push(Jump(oom)); // rt_oom never returns
    f.switch_to(ok);
    r
}

/// `panic: out of memory` on stderr, exit 101 (no source location, like stack overflow). `gui`: also in a message box.
fn rt_oom(gui: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_oom", 0);
    if threaded {
        f.push(Call(None, "rt_panic_enter".into(), vec![]));
    }
    let (fd, p) = (k(&mut f, 2), data(&mut f, "msg_oom"));
    f.push(Call(None, "rt_write".into(), vec![fd, p]));
    if gui {
        f.push(Call(None, "ui_oom_box".into(), vec![]));
    }
    if threaded {
        let c = k(&mut f, 101);
        f.push(Call(None, "os_exit_now".into(), vec![c]));
    } else {
        exit_group(&mut f, 101);
    }
    f.push(Ret(None));
    f.finish()
}

fn tls_addr(f: &mut FnBuilder, tls: Option<V>, sym: &str, off: i32) -> V {
    match tls {
        None => data(f, sym),
        Some(t) => {
            let o = k(f, off as i64);
            bin(f, BinOp::Add, t, o)
        }
    }
}

fn rt_mem_alloc(leak_check: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_mem_alloc", 1);
    let n = f.param(0);
    let tls = threaded.then(|| call(&mut f, "os_tls_get", vec![]));
    count_live(&mut f, leak_check, tls, 1); // every block, objects and list buffers alike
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
    let b = alloc_or_oom(&mut f, len);
    f.push(Store(b, 0, len));
    let p = bin(&mut f, BinOp::Add, b, eight);
    f.push(Ret(Some(p)));

    f.switch_to(small);
    let (lists, one) = (tls_addr(&mut f, tls, "free_lists", TLS_FREE_LISTS), k(&mut f, 1));
    let off = bin(&mut f, BinOp::Shr, size, one);
    let slot = bin(&mut f, BinOp::Add, lists, off);
    let head = load(&mut f, slot, 0);
    if threaded {
        let (dry, take) = (f.block(), f.block());
        f.push(Branch(head, reuse, dry));
        // Unlocked look at the shared list (one aligned word): rt_mem_take looks again under the lock.
        f.switch_to(dry);
        let sh = data(&mut f, "shared_lists");
        let shared = bin(&mut f, BinOp::Add, sh, off);
        let (spare, any) = (load(&mut f, slot, SPARE), load(&mut f, shared, 0));
        let any = bin(&mut f, BinOp::Or, spare, any);
        f.push(Branch(any, take, fresh));
        f.switch_to(take);
        f.push(Call(Some(head), "rt_mem_take".into(), vec![slot, shared, size]));
        f.push(Branch(head, reuse, fresh));
    } else {
        f.push(Branch(head, reuse, fresh));
    }

    // Reused memory is dirty: zero it (size - 8 >= 8 bytes, a multiple of 8).
    f.switch_to(reuse);
    let next = load(&mut f, head, 0);
    f.push(Store(slot, 0, next));
    if threaded {
        let held = load(&mut f, slot, FREE_BYTES);
        let held = bin(&mut f, BinOp::Sub, held, size);
        f.push(Store(slot, FREE_BYTES, held));
    }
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

    // Fresh chunk memory is still zero from os_alloc.
    f.switch_to(fresh);
    let (cp, ce) = (tls_addr(&mut f, tls, "chunk_ptr", TLS_CHUNK_PTR), tls_addr(&mut f, tls, "chunk_end", TLS_CHUNK_END));
    let cur = load(&mut f, cp, 0);
    let lim = load(&mut f, ce, 0);
    let nxt = bin(&mut f, BinOp::Add, cur, size);
    let full = cmp(&mut f, Cond::G, nxt, lim);
    f.push(Branch(full, refill, bump));
    f.switch_to(refill);
    let ck = k(&mut f, CHUNK);
    let c = alloc_or_oom(&mut f, ck);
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

fn rt_mem_free(leak_check: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_mem_free", 1);
    let tls = threaded.then(|| call(&mut f, "os_tls_get", vec![]));
    count_live(&mut f, leak_check, tls, -1);
    let (big, small) = (f.block(), f.block());
    let (eight, max, one) = (k(&mut f, 8), k(&mut f, SMALL_MAX), k(&mut f, 1));
    let p = f.param(0);
    let b = bin(&mut f, BinOp::Sub, p, eight);
    let size = load(&mut f, b, 0);
    let is_big = cmp(&mut f, Cond::G, size, max);
    f.push(Branch(is_big, big, small));
    f.switch_to(big);
    f.push(Call(None, "os_free".into(), vec![b, size]));
    f.push(Ret(None));
    f.switch_to(small);
    let lists = tls_addr(&mut f, tls, "free_lists", TLS_FREE_LISTS);
    let off = bin(&mut f, BinOp::Shr, size, one);
    let slot = bin(&mut f, BinOp::Add, lists, off);
    let head = load(&mut f, slot, 0);
    f.push(Store(b, 0, head));
    f.push(Store(slot, 0, b));
    if threaded {
        let (held, cache) = (load(&mut f, slot, FREE_BYTES), k(&mut f, CACHE));
        let held = bin(&mut f, BinOp::Add, held, size);
        f.push(Store(slot, FREE_BYTES, held));
        let (give, done) = (f.block(), f.block());
        let full = cmp(&mut f, Cond::Ge, held, cache);
        f.push(Branch(full, give, done));
        f.switch_to(give);
        let sh = data(&mut f, "shared_lists");
        let shared = bin(&mut f, BinOp::Add, sh, off);
        f.push(Call(None, "rt_mem_give".into(), vec![slot, shared, size]));
        f.push(Jump(done));
        f.switch_to(done);
    }
    f.push(Ret(None));
    f.finish()
}

/// rt_mem_give(slot, shared, size): the full free list becomes the spare list; the old spare goes to the shared lists.
fn rt_mem_give() -> Func {
    let mut f = FnBuilder::new("rt_mem_give", 3);
    let (slot, shared, size) = (f.param(0), f.param(1), f.param(2));
    let (full, old, zero, eight) = (load(&mut f, slot, 0), load(&mut f, slot, SPARE), k(&mut f, 0), k(&mut f, 8));
    f.push(Store(slot, SPARE, full));
    f.push(Store(slot, 0, zero));
    f.push(Store(slot, FREE_BYTES, zero));
    let (share, done) = (f.block(), f.block());
    f.push(Branch(old, share, done));
    f.switch_to(share);
    let (lk, end) = (data(&mut f, "heap_lock"), bin(&mut f, BinOp::Add, old, size));
    let link = bin(&mut f, BinOp::Sub, end, eight);
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let next = load(&mut f, shared, 0);
    f.push(Store(link, 0, next));
    f.push(Store(shared, 0, old));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// rt_mem_take(slot, shared, size) -> head of the free list, refilled from the spare or else a shared list; 0 if none.
fn rt_mem_take() -> Func {
    let mut f = FnBuilder::new("rt_mem_take", 3);
    let (slot, shared, size) = (f.param(0), f.param(1), f.param(2));
    let (list, zero, eight, cache) = (load(&mut f, slot, SPARE), k(&mut f, 0), k(&mut f, 8), k(&mut f, CACHE));
    let (look, pop, unlock, got, none) = (f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Store(slot, SPARE, zero));
    f.push(Branch(list, got, look));
    f.switch_to(look);
    let lk = data(&mut f, "heap_lock");
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    f.push(Load(list, shared, 0));
    f.push(Branch(list, pop, unlock));
    f.switch_to(pop);
    let end = bin(&mut f, BinOp::Add, list, size);
    let link = bin(&mut f, BinOp::Sub, end, eight);
    let next = load(&mut f, link, 0);
    f.push(Store(shared, 0, next));
    f.push(Jump(unlock));
    f.switch_to(unlock);
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Branch(list, got, none));
    f.switch_to(got);
    f.push(Store(slot, 0, list));
    f.push(Store(slot, FREE_BYTES, cache)); // every spare and shared list was full
    f.push(Ret(Some(list)));
    f.switch_to(none);
    f.push(Ret(Some(zero)));
    f.finish()
}

/// `live_objects += d` when leak checking; counts live allocator blocks (objects and list buffers).
fn count_live(f: &mut FnBuilder, leak_check: bool, tls: Option<V>, d: i64) {
    if leak_check {
        let (lo, dv) = (tls_addr(f, tls, "live_objects", TLS_LIVE_OBJS), k(f, d));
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

/// Shared head of rt_inc/rt_dec: returns to `ret` when p is 0 or immortal, panics on a freed or zombie
/// object; otherwise leaves the builder in a fresh block and returns p's rc.
fn rc_guard(f: &mut FnBuilder, p: V, ret: crate::ir::BlockId) -> V {
    let (live, chk, uaf, ok) = (f.block(), f.block(), f.block(), f.block());
    f.push(Branch(p, live, ret));
    f.switch_to(live);
    let rc = load(f, p, 0);
    let zombie = k(f, ZOMBIE); // FREED and ZOMBIE are checked first: they are negative too
    let is_freed = cmp(f, Cond::Le, rc, zombie);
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

fn rt_inc(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_inc", 1);
    let (p, ret) = (f.param(0), f.block());
    if !threaded {
        let rc = rc_guard(&mut f, p, ret);
        let one = k(&mut f, 1);
        let rc1 = bin(&mut f, BinOp::Add, rc, one);
        f.push(Store(p, 0, rc1));
        f.push(Jump(ret));
        f.switch_to(ret);
        f.push(Ret(None));
        return f.finish();
    }
    let (live, chk, neg, atomic_blk, non_atomic, uaf) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(p, live, ret));
    f.switch_to(live);
    let rc = load(&mut f, p, 0);
    let zombie = k(&mut f, ZOMBIE);
    let is_freed = cmp(&mut f, Cond::Le, rc, zombie);
    f.push(Branch(is_freed, uaf, chk));
    f.switch_to(chk);
    let zero = k(&mut f, 0);
    let is_neg = cmp(&mut f, Cond::L, rc, zero);
    f.push(Branch(is_neg, neg, non_atomic));
    f.switch_to(neg);
    let atom_k = k(&mut f, ATOMIC_OBJ);
    let is_atom = cmp(&mut f, Cond::E, rc, atom_k);
    f.push(Branch(is_atom, atomic_blk, ret));
    f.switch_to(atomic_blk);
    let (c16, one_a) = (k(&mut f, 16), k(&mut f, 1));
    let addr = bin(&mut f, BinOp::Add, p, c16);
    let old = f.vreg();
    f.push(AtomicAdd64(old, addr, one_a));
    let bad_atom = cmp(&mut f, Cond::Le, old, zero);
    f.push(Branch(bad_atom, uaf, ret));
    f.switch_to(non_atomic);
    let one_n = k(&mut f, 1);
    let rc1 = bin(&mut f, BinOp::Add, rc, one_n);
    f.push(Store(p, 0, rc1));
    f.push(Jump(ret));
    f.switch_to(uaf);
    let (msg, line) = (data(&mut f, "msg_uaf"), k(&mut f, 0));
    f.push(Call(None, "rt_panic".into(), vec![msg, line]));
    f.push(Jump(uaf));
    f.switch_to(ret);
    f.push(Ret(None));
    f.finish()
}

/// Iterative release: dead objects are pushed on `pending` (linked through their rc field) and only
/// the outermost rt_dec drains it, so drop functions that dec children never recurse.
fn rt_dec(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_dec", 1);
    let (p, ret) = (f.param(0), f.block());
    let (dead, start, head, body, drop, free, done) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    if !threaded {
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
        let (dropped, zombie) = (f.block(), f.block());
        let d = drop_addr(&mut f, q);
        f.push(Branch(d, drop, dropped));
        f.switch_to(drop);
        f.push(CallInd(None, d, vec![q])); // decs children: may push more onto pending
        f.push(Jump(dropped));
        // Read after the drop: it may have released weak references to q itself.
        f.switch_to(dropped);
        let wc = weak_count(&mut f, q);
        f.push(Branch(wc, zombie, free));
        f.switch_to(zombie);
        let zk = k(&mut f, ZOMBIE);
        f.push(Store(q, 0, zk)); // rt_weak_dec frees it when the last weak reference goes
        f.push(Jump(head));
        f.switch_to(free);
        f.push(Call(None, "rt_mem_free".into(), vec![q]));
        f.push(Jump(head));
        f.switch_to(done);
        let zero = k(&mut f, 0);
        f.push(Store(freeing, 0, zero));
        f.push(Jump(ret));
        f.switch_to(ret);
        f.push(Ret(None));
        return f.finish();
    }
    let (live, chk, neg, atomic_blk, ok_atom, non_atomic, uaf) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(p, live, ret));
    f.switch_to(live);
    let rc = load(&mut f, p, 0);
    let zombie = k(&mut f, ZOMBIE);
    let is_freed = cmp(&mut f, Cond::Le, rc, zombie);
    f.push(Branch(is_freed, uaf, chk));
    f.switch_to(chk);
    let zero = k(&mut f, 0);
    let is_neg = cmp(&mut f, Cond::L, rc, zero);
    f.push(Branch(is_neg, neg, non_atomic));
    f.switch_to(neg);
    let atom_k = k(&mut f, ATOMIC_OBJ);
    let is_atom = cmp(&mut f, Cond::E, rc, atom_k);
    f.push(Branch(is_atom, atomic_blk, ret));
    f.switch_to(atomic_blk);
    let (c16, m1) = (k(&mut f, 16), k(&mut f, -1));
    let addr = bin(&mut f, BinOp::Add, p, c16);
    let old = f.vreg();
    f.push(AtomicAdd64(old, addr, m1));
    let bad_atom = cmp(&mut f, Cond::Le, old, zero);
    f.push(Branch(bad_atom, uaf, ok_atom));
    f.switch_to(ok_atom);
    let one_a = k(&mut f, 1);
    let last = cmp(&mut f, Cond::E, old, one_a);
    f.push(Branch(last, dead, ret));
    f.switch_to(non_atomic);
    let one_n = k(&mut f, 1);
    let rc1 = bin(&mut f, BinOp::Sub, rc, one_n);
    f.push(Store(p, 0, rc1));
    f.push(Branch(rc1, ret, dead));
    f.switch_to(uaf);
    let (msg, line) = (data(&mut f, "msg_uaf"), k(&mut f, 0));
    f.push(Call(None, "rt_panic".into(), vec![msg, line]));
    f.push(Jump(uaf));

    f.switch_to(dead);
    let tls = call(&mut f, "os_tls_get", vec![]);
    let (poff, foff) = (k(&mut f, TLS_PENDING as i64), k(&mut f, TLS_FREEING as i64));
    let (pend, freeing) = (bin(&mut f, BinOp::Add, tls, poff), bin(&mut f, BinOp::Add, tls, foff));
    let old = load(&mut f, pend, 0);
    f.push(Store(p, 0, old));
    f.push(Store(pend, 0, p));
    let busy = load(&mut f, freeing, 0);
    f.push(Branch(busy, ret, start));

    f.switch_to(start);
    let one_s = k(&mut f, 1);
    f.push(Store(freeing, 0, one_s));
    f.push(Jump(head));
    f.switch_to(head);
    let q = load(&mut f, pend, 0);
    f.push(Branch(q, body, done));
    f.switch_to(body);
    let rest = load(&mut f, q, 0);
    f.push(Store(pend, 0, rest));
    let freed = k(&mut f, FREED);
    f.push(Store(q, 0, freed));
    let (dropped, zombie) = (f.block(), f.block());
    let d = drop_addr(&mut f, q);
    f.push(Branch(d, drop, dropped));
    f.switch_to(drop);
    f.push(CallInd(None, d, vec![q]));
    f.push(Jump(dropped));
    f.switch_to(dropped);
    let wc = weak_count(&mut f, q);
    f.push(Branch(wc, zombie, free));
    f.switch_to(zombie);
    let zk = k(&mut f, ZOMBIE);
    f.push(Store(q, 0, zk));
    f.push(Jump(head));
    f.switch_to(free);
    f.push(Call(None, "rt_mem_free".into(), vec![q]));
    f.push(Jump(head));
    f.switch_to(done);
    let zero_d = k(&mut f, 0);
    f.push(Store(freeing, 0, zero_d));
    f.push(Jump(ret));
    f.switch_to(ret);
    f.push(Ret(None));
    f.finish()
}

/// rt_weak_set(obj, off, target or 0): point the weak field at `[obj + off]` at the target (its weak count
/// goes up), releasing the old target's weak reference. Immortal targets keep weak count 0.
fn rt_weak_set() -> Func {
    let mut f = FnBuilder::new("rt_weak_set", 3);
    let (o, off, t) = (f.param(0), f.param(1), f.param(2));
    let (live, inc, set) = (f.block(), f.block(), f.block());
    f.push(Branch(t, live, set));
    f.switch_to(live);
    let (rc, neg1) = (load(&mut f, t, 0), k(&mut f, -1));
    let imm = cmp(&mut f, Cond::E, rc, neg1);
    f.push(Branch(imm, set, inc));
    f.switch_to(inc);
    let (w, one) = (load(&mut f, t, 8), k(&mut f, WEAK_ONE));
    let w1 = bin(&mut f, BinOp::Add, w, one);
    f.push(Store(t, 8, w1));
    f.push(Jump(set));
    f.switch_to(set);
    let p = bin(&mut f, BinOp::Add, o, off);
    let old = load(&mut f, p, 0);
    f.push(Store(p, 0, t));
    f.push(Call(None, "rt_weak_dec".into(), vec![old]));
    f.push(Ret(None));
    f.finish()
}

/// rt_weak_dec(target or 0): drop one weak reference; a zombie whose weak count reaches 0 is freed.
/// The target may be mid-drop or queued in `pending` (its rc is then not ZOMBIE): the free loop frees it.
fn rt_weak_dec() -> Func {
    let mut f = FnBuilder::new("rt_weak_dec", 1);
    let t = f.param(0);
    let (live, dec, zchk, free, ret) = (f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(t, live, ret));
    f.switch_to(live);
    let (rc, neg1) = (load(&mut f, t, 0), k(&mut f, -1));
    let imm = cmp(&mut f, Cond::E, rc, neg1);
    f.push(Branch(imm, ret, dec));
    f.switch_to(dec);
    let (w, one) = (load(&mut f, t, 8), k(&mut f, WEAK_ONE));
    let w1 = bin(&mut f, BinOp::Sub, w, one);
    f.push(Store(t, 8, w1));
    let zk = k(&mut f, ZOMBIE);
    let is_z = cmp(&mut f, Cond::E, rc, zk);
    f.push(Branch(is_z, zchk, ret));
    f.switch_to(zchk);
    let wc = weak_count(&mut f, t);
    f.push(Branch(wc, ret, free));
    f.switch_to(free);
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Jump(ret));
    f.switch_to(ret);
    f.push(Ret(None));
    f.finish()
}

/// rt_weak_get(obj, off) -> the target of weak field `[obj + off]`, inc'd; 0 when unset or a zombie.
fn rt_weak_get() -> Func {
    let mut f = FnBuilder::new("rt_weak_get", 2);
    let (o, off) = (f.param(0), f.param(1));
    let (set, alive, gone) = (f.block(), f.block(), f.block());
    let p = bin(&mut f, BinOp::Add, o, off);
    let t = load(&mut f, p, 0);
    f.push(Branch(t, set, gone));
    f.switch_to(set);
    let (rc, zk) = (load(&mut f, t, 0), k(&mut f, ZOMBIE));
    let is_z = cmp(&mut f, Cond::E, rc, zk);
    f.push(Branch(is_z, gone, alive));
    f.switch_to(alive);
    f.push(Call(None, "rt_inc".into(), vec![t]));
    f.push(Ret(Some(t)));
    f.switch_to(gone);
    let z = k(&mut f, 0);
    f.push(Ret(Some(z)));
    f.finish()
}

/// Loop i = 0, step, 2 * step, ... while i < n, running `body(f, i)`; continues after the loop.
pub(crate) fn count_loop(f: &mut FnBuilder, n: V, step: i64, mut body: impl FnMut(&mut FnBuilder, V)) {
    let (head, bod, done) = (f.block(), f.block(), f.block());
    let (i, zero, st) = (f.vreg(), k(f, 0), k(f, step));
    f.push(Copy(i, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(f, Cond::L, i, n);
    f.push(Branch(more, bod, done));
    f.switch_to(bod);
    body(f, i);
    f.push(Bin(BinOp::Add, i, i, st));
    f.push(Jump(head));
    f.switch_to(done);
}

/// Address of element i of list l (no bounds check).
pub(crate) fn elem_at(f: &mut FnBuilder, l: V, i: V) -> V {
    let (buf, three) = (load(f, l, 32), k(f, 3));
    let off = bin(f, BinOp::Shl, i, three);
    bin(f, BinOp::Add, buf, off)
}

/// Worklist context for deep copying (32 bytes, `rt_mem_alloc`):
/// `[0] vis` (`rt_map_new(0)`: orig addr -> copy addr), `[8] work` (plain list of triples `(orig, copy, fill_fn)`),
/// `[16] weaks` (plain list of triples `(copy_obj, field_off, orig_target)`), `[24] cross_thread` (0 = local `copy`, 1 = thread transfer).
fn rt_copy_begin() -> Func {
    let mut f = FnBuilder::new("rt_copy_begin", 1);
    let cross = f.param(0);
    let zero = k(&mut f, 0);
    let vis = call(&mut f, "rt_map_new", vec![zero]);
    let work = call(&mut f, "rt_list_new", vec![zero, zero]);
    let weaks = call(&mut f, "rt_list_new", vec![zero, zero]);
    let sz = k(&mut f, 32);
    let ctx = call(&mut f, "rt_mem_alloc", vec![sz]);
    f.push(Store(ctx, 0, vis));
    f.push(Store(ctx, 8, work));
    f.push(Store(ctx, 16, weaks));
    f.push(Store(ctx, 24, cross));
    f.push(Ret(Some(ctx)));
    f.finish()
}

/// rt_copy_push(ctx, orig, copy, fill_fn): push one copy shell whose children still need filling.
fn rt_copy_push() -> Func {
    let mut f = FnBuilder::new("rt_copy_push", 4);
    let (ctx, orig, copy, fill) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let work = load(&mut f, ctx, 8);
    for v in [orig, copy, fill] {
        f.push(Call(None, "rt_list_push".into(), vec![work, v]));
    }
    f.push(Ret(None));
    f.finish()
}

/// rt_copy_finish(ctx): drain the copy worklist iteratively, resolve recorded weak fields, and free `ctx`.
/// For targets inside `vis`, weak fields re-point to the target's copy; for targets outside `vis`, local
/// `copy` (`cross_thread == 0`) keeps the original target while cross-thread copy leaves the field `0` (`none`),
/// except for immortal targets, which every thread may share.
fn rt_copy_finish(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_copy_finish", 1);
    let ctx = f.param(0);
    let (vis, work, weaks, cross) = (load(&mut f, ctx, 0), load(&mut f, ctx, 8), load(&mut f, ctx, 16), load(&mut f, ctx, 24));
    let (w_head, w_body, w_done) = (f.block(), f.block(), f.block());
    let three = k(&mut f, 3);
    f.push(Jump(w_head));
    f.switch_to(w_head);
    let wlen = load(&mut f, work, 16);
    f.push(Branch(wlen, w_body, w_done));
    f.switch_to(w_body);
    let n = bin(&mut f, BinOp::Sub, wlen, three);
    f.push(Store(work, 16, n));
    let a = elem_at(&mut f, work, n);
    let (orig, copy, fill) = (load(&mut f, a, 0), load(&mut f, a, 8), load(&mut f, a, 16));
    f.push(CallInd(None, fill, vec![orig, copy, ctx]));
    f.push(Jump(w_head));
    f.switch_to(w_done);

    let nw = load(&mut f, weaks, 16);
    count_loop(&mut f, nw, 3, |f, i| {
        let a = elem_at(f, weaks, i);
        let (o, off, t) = (load(f, a, 0), load(f, a, 8), load(f, a, 16));
        let (live, check_vis, hit, miss, local, next) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
        f.push(Branch(t, live, next));
        f.switch_to(live);
        let slot = call(f, "rt_map_slot", vec![vis, t]);
        f.push(Jump(check_vis));
        f.switch_to(check_vis);
        f.push(Branch(slot, hit, miss));
        f.switch_to(hit);
        let c = load(f, slot, 0);
        f.push(Call(None, "rt_weak_set".into(), vec![o, off, c]));
        f.push(Jump(next));
        f.switch_to(miss);
        if threaded {
            let sent = f.block();
            f.push(Branch(cross, sent, local));
            f.switch_to(sent);
            let (rc, neg1) = (load(f, t, 0), k(f, -1));
            let imm = cmp(f, Cond::E, rc, neg1);
            f.push(Branch(imm, local, next));
        } else {
            f.push(Branch(cross, next, local));
        }
        f.switch_to(local);
        f.push(Call(None, "rt_weak_set".into(), vec![o, off, t]));
        f.push(Jump(next));
        f.switch_to(next);
    });
    for obj in [vis, work, weaks] {
        f.push(Call(None, "rt_dec".into(), vec![obj]));
    }
    f.push(Call(None, "rt_mem_free".into(), vec![ctx]));
    f.push(Ret(None));
    f.finish()
}

/// rt_copy_str(s, ctx) -> owned str for a copied slot: shares `s` for local `copy` (or immortal rodata);
/// clones mortal heap strings (deduplicated via `vis`) when `cross_thread != 0`.
fn rt_copy_str() -> Func {
    let mut f = FnBuilder::new("rt_copy_str", 2);
    let (s, ctx) = (f.param(0), f.param(1));
    let (share, clone, mortal, seen, fresh) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let cross = load(&mut f, ctx, 24);
    f.push(Branch(cross, clone, share));
    f.switch_to(share);
    f.push(Call(None, "rt_inc".into(), vec![s]));
    f.push(Ret(Some(s)));
    f.switch_to(clone);
    let (rc, zero) = (load(&mut f, s, 0), k(&mut f, 0));
    let imm = cmp(&mut f, Cond::L, rc, zero);
    f.push(Branch(imm, share, mortal));
    f.switch_to(mortal);
    let vis = load(&mut f, ctx, 0);
    let slot = call(&mut f, "rt_map_slot", vec![vis, s]);
    f.push(Branch(slot, seen, fresh));
    f.switch_to(seen);
    let c = load(&mut f, slot, 0);
    f.push(Call(None, "rt_inc".into(), vec![c]));
    f.push(Ret(Some(c)));
    f.switch_to(fresh);
    let len = load(&mut f, s, 16);
    let n = str_new(&mut f, len);
    let (dst, src) = (bytes(&mut f, n), bytes(&mut f, s));
    f.push(Call(None, "rt_memcpy".into(), vec![dst, src, len]));
    f.push(Call(None, "rt_map_insert".into(), vec![vis, s, n]));
    f.push(Ret(Some(n)));
    f.finish()
}

fn copy_entry(name: &str, cross: i64) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let flag = k(&mut f, cross);
    let ctx = call(&mut f, "rt_copy_begin", vec![flag]);
    let r = f.vreg();
    f.push(CallInd(Some(r), f.param(1), vec![f.param(0), ctx]));
    f.push(Call(None, "rt_copy_finish".into(), vec![ctx]));
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_copy(x, stub_fn) -> local deep copy of `x` (borrowed); `rt_send_copy` -> isolated cross-thread deep copy.
fn rt_copy() -> Func { copy_entry("rt_copy", 0) }
fn rt_send_copy() -> Func { copy_entry("rt_send_copy", 1) }

// ---- strings: header, [16] len, [24..] bytes ----

/// rt_memcpy(dst, src, n): copy n bytes, 8 at a time and the last few one by one; the ranges must not overlap.
fn rt_memcpy() -> Func {
    let mut f = FnBuilder::new("rt_memcpy", 3);
    let (dst, src, n) = (f.param(0), f.param(1), f.param(2));
    let end = bin(&mut f, BinOp::Add, src, n);
    for step in [8, 1] {
        let (head, body, done) = (f.block(), f.block(), f.block());
        let (room, st, c) = (k(&mut f, step - 1), k(&mut f, step), f.vreg());
        let lim = bin(&mut f, BinOp::Sub, end, room);
        f.push(Jump(head));
        f.switch_to(head);
        let more = cmp(&mut f, Cond::L, src, lim);
        f.push(Branch(more, body, done));
        f.switch_to(body);
        f.push(if step == 8 { Load(c, src, 0) } else { Load8(c, src, 0) });
        f.push(if step == 8 { Store(dst, 0, c) } else { Store8(dst, 0, c) });
        f.push(Bin(BinOp::Add, src, src, st));
        f.push(Bin(BinOp::Add, dst, dst, st));
        f.push(Jump(head));
        f.switch_to(done);
    }
    f.push(Ret(None));
    f.finish()
}

/// New string object of length n (bytes uninitialised for the caller to fill).
pub(crate) fn str_new(f: &mut FnBuilder, n: V) -> V {
    let (hdr, drop) = (k(f, 24), k(f, 0));
    let size = bin(f, BinOp::Add, n, hdr);
    let s = call(f, "rt_alloc", vec![size, drop]);
    f.push(Store(s, 16, n));
    s
}

pub(crate) fn bytes(f: &mut FnBuilder, s: V) -> V {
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

/// rt_str_eq(a, b): same length, then 8 bytes at a time and the last few one by one.
fn rt_str_eq() -> Func {
    let mut f = FnBuilder::new("rt_str_eq", 2);
    let (a, b) = (f.param(0), f.param(1));
    let (cmp_len, start, yes, no) = (f.block(), f.block(), f.block(), f.block());
    let same = cmp(&mut f, Cond::E, a, b);
    f.push(Branch(same, yes, cmp_len));
    f.switch_to(cmp_len);
    let (la, lb) = (load(&mut f, a, 16), load(&mut f, b, 16));
    let eq_len = cmp(&mut f, Cond::E, la, lb);
    f.push(Branch(eq_len, start, no));
    f.switch_to(start);
    let end = bin(&mut f, BinOp::Add, a, la); // a and b move along their bytes, which start at +24
    for step in [8, 1] {
        let (head, body, next, done) = (f.block(), f.block(), f.block(), f.block());
        let (room, st, x, y) = (k(&mut f, step - 1), k(&mut f, step), f.vreg(), f.vreg());
        let lim = bin(&mut f, BinOp::Sub, end, room);
        f.push(Jump(head));
        f.switch_to(head);
        let more = cmp(&mut f, Cond::L, a, lim);
        f.push(Branch(more, body, done));
        f.switch_to(body);
        for (v, p) in [(x, a), (y, b)] {
            f.push(if step == 8 { Load(v, p, 24) } else { Load8(v, p, 24) });
        }
        let eq = cmp(&mut f, Cond::E, x, y);
        f.push(Branch(eq, next, no));
        f.switch_to(next);
        f.push(Bin(BinOp::Add, a, a, st));
        f.push(Bin(BinOp::Add, b, b, st));
        f.push(Jump(head));
        f.switch_to(done);
    }
    f.push(Jump(yes));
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

fn rt_int_to_str(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_int_to_str", 1);
    let n = f.param(0);
    let pos = call(&mut f, "rt_fmt_int", vec![n]);
    let end = num_end(&mut f, threaded);
    let n = bin(&mut f, BinOp::Sub, end, pos);
    let s = str_new(&mut f, n);
    let d = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![d, pos, n]));
    f.push(Ret(Some(s)));
    f.finish()
}

pub(crate) fn kf(f: &mut FnBuilder, x: f64) -> V { k(f, x.to_bits() as i64) }

pub(crate) fn fbin(f: &mut FnBuilder, op: FOp, a: V, b: V) -> V {
    let v = f.vreg();
    f.push(FBin(op, v, a, b));
    v
}

pub(crate) fn fcmp(f: &mut FnBuilder, c: FCond, a: V, b: V) -> V {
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
pub(crate) fn pow10(f: &mut FnBuilder, kk: V) -> V {
    let (t, three) = (data(f, "pow10"), k(f, 3));
    let off = bin(f, BinOp::Shl, kk, three);
    let p = bin(f, BinOp::Add, t, off);
    load(f, p, 0)
}

/// rt_float_to_str(bits) -> str: `nan`, `inf`, `-inf`, else 15 significant digits with trailing zeros
/// trimmed: plain (`0.3`, `2.0`, `123456.789`) or `<d.ddd>e<exp>` when the exponent is >= 15 or < -5.
/// shortcut: scaling by powers of ten rounds once or twice, so the 15th digit can be off by one, for
/// ordinary magnitudes too (~1.7% of random values; 0.7093239911970365 prints 0.709323991197037, not
/// ...036); switch to exact big-integer scaling if that ever matters.
fn rt_float_to_str(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_float_to_str", 1);
    let bits = f.param(0);
    let buf = rt_slot(&mut f, threaded, "fltbuf", TLS_FLTBUF);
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
    let end = num_end(&mut f, threaded);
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
    let pe = num_end(&mut f, threaded);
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
    let buf = rt_slot(&mut f, threaded, "fltbuf", TLS_FLTBUF);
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
fn rt_print_str(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_print_str", 1);
    if threaded {
        let lk = data(&mut f, "io_stdout_lock");
        f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
        let (fd, c16) = (k(&mut f, 1), k(&mut f, 16));
        let s = f.param(0);
        let lp = bin(&mut f, BinOp::Add, s, c16);
        f.push(Call(None, "rt_write".into(), vec![fd, lp]));
        let nl = data(&mut f, "str_nl");
        f.push(Call(None, "rt_write".into(), vec![fd, nl]));
        f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
        f.push(Ret(None));
        return f.finish();
    }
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
pub(crate) fn panic_if(f: &mut FnBuilder, bad: V, msg: &str, line: V) {
    let (p, ok) = (f.block(), f.block());
    f.push(Branch(bad, p, ok));
    f.switch_to(p);
    let m = data(f, msg);
    f.push(Call(None, "rt_panic".into(), vec![m, line]));
    f.push(Jump(p)); // rt_panic never returns
    f.switch_to(ok);
}

/// Address of element i of list l, panicking at `line` unless 0 <= i < len.
pub(crate) fn elem_addr(f: &mut FnBuilder, l: V, i: V, line: V) -> V {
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

/// Drop fn `name` that releases the ref at `[16]`: an `error`'s message (`rt_error_drop`), or the value
/// of a box holding a captured ref variable (`rt_box_drop_ref`).
fn drop_slot16(name: &str) -> Func {
    let mut f = FnBuilder::new(name, 1);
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

// ---- str and list methods ----

/// Return an `int?` holding n when `ok` is nonzero, else the shared none (ends the function).
pub(crate) fn ret_int_opt(f: &mut FnBuilder, n: V, ok: V) {
    let (some, none) = (f.block(), f.block());
    f.push(Branch(ok, some, none));
    f.switch_to(none);
    let nv = data(f, "opt_none");
    f.push(Ret(Some(nv)));
    f.switch_to(some);
    let (size, zero, one) = (k(f, 32), k(f, 0), k(f, 1));
    let o = call(f, "rt_alloc", vec![size, zero]);
    f.push(Store(o, 16, one));
    f.push(Store(o, 24, n));
    f.push(Ret(Some(o)));
}

/// rt_str_find_from(s, t, from) -> first index >= from where t occurs in s, or -1.
fn rt_str_find_from() -> Func {
    let mut f = FnBuilder::new("rt_str_find_from", 3);
    let (s, t, from) = (f.param(0), f.param(1), f.param(2));
    let (ls, lt, one, zero) = (load(&mut f, s, 16), load(&mut f, t, 16), k(&mut f, 1), k(&mut f, 0));
    let (i, j) = (f.vreg(), f.vreg());
    let (head, inner, inhead, inbody, adv, step, hit, miss) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Copy(i, from));
    f.push(Jump(head));
    f.switch_to(head);
    let end = bin(&mut f, BinOp::Add, i, lt);
    let past = cmp(&mut f, Cond::G, end, ls);
    f.push(Branch(past, miss, inner));
    f.switch_to(inner);
    f.push(Copy(j, zero));
    f.push(Jump(inhead));
    f.switch_to(inhead);
    let more = cmp(&mut f, Cond::L, j, lt);
    f.push(Branch(more, inbody, hit));
    f.switch_to(inbody);
    let (pi, x, y) = (bin(&mut f, BinOp::Add, i, j), f.vreg(), f.vreg());
    let (ps, pt) = (bin(&mut f, BinOp::Add, s, pi), bin(&mut f, BinOp::Add, t, j));
    f.push(Load8(x, ps, 24));
    f.push(Load8(y, pt, 24));
    let eq = cmp(&mut f, Cond::E, x, y);
    f.push(Branch(eq, adv, step));
    f.switch_to(adv);
    f.push(Bin(BinOp::Add, j, j, one));
    f.push(Jump(inhead));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(hit);
    f.push(Ret(Some(i)));
    f.switch_to(miss);
    let m1 = k(&mut f, -1);
    f.push(Ret(Some(m1)));
    f.finish()
}

/// rt_str_find(s, t) -> int?
fn rt_str_find() -> Func {
    let mut f = FnBuilder::new("rt_str_find", 2);
    let (s, t) = (f.param(0), f.param(1));
    let zero = k(&mut f, 0);
    let n = call(&mut f, "rt_str_find_from", vec![s, t, zero]);
    let ok = cmp(&mut f, Cond::Ge, n, zero);
    ret_int_opt(&mut f, n, ok);
    f.finish()
}

/// rt_str_slice(s, a, b, line) -> new str of bytes [a, b); panics unless 0 <= a <= b <= len.
fn rt_str_slice() -> Func {
    let mut f = FnBuilder::new("rt_str_slice", 4);
    let (s, a, b, line) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (zero, len) = (k(&mut f, 0), load(&mut f, s, 16));
    let (c1, c2, c3) = (cmp(&mut f, Cond::L, a, zero), cmp(&mut f, Cond::L, b, a), cmp(&mut f, Cond::G, b, len));
    let c = bin(&mut f, BinOp::Or, c1, c2);
    let bad = bin(&mut f, BinOp::Or, c, c3);
    panic_if(&mut f, bad, "msg_bounds", line);
    let n = bin(&mut f, BinOp::Sub, b, a);
    let r = str_new(&mut f, n);
    let (d, sb) = (bytes(&mut f, r), bytes(&mut f, s));
    let src = bin(&mut f, BinOp::Add, sb, a);
    f.push(Call(None, "rt_memcpy".into(), vec![d, src, n]));
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_split(s, sep, line) -> list[str]; an empty sep panics.
fn rt_str_split() -> Func {
    let mut f = FnBuilder::new("rt_str_split", 3);
    let (s, sep, line) = (f.param(0), f.param(1), f.param(2));
    let (ls, lsep, zero, one) = (load(&mut f, s, 16), load(&mut f, sep, 16), k(&mut f, 0), k(&mut f, 1));
    let empty = cmp(&mut f, Cond::E, lsep, zero);
    panic_if(&mut f, empty, "msg_empty_sep", line);
    let (four, pos) = (k(&mut f, 4), f.vreg());
    let out = call(&mut f, "rt_list_new", vec![four, one]);
    f.push(Copy(pos, zero));
    let (head, found, last) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let idx = call(&mut f, "rt_str_find_from", vec![s, sep, pos]);
    let miss = cmp(&mut f, Cond::L, idx, zero);
    f.push(Branch(miss, last, found));
    f.switch_to(found);
    let piece = call(&mut f, "rt_str_slice", vec![s, pos, idx, line]);
    f.push(Call(None, "rt_list_push".into(), vec![out, piece]));
    let next = bin(&mut f, BinOp::Add, idx, lsep);
    f.push(Copy(pos, next));
    f.push(Jump(head));
    f.switch_to(last);
    let piece = call(&mut f, "rt_str_slice", vec![s, pos, ls, line]);
    f.push(Call(None, "rt_list_push".into(), vec![out, piece]));
    f.push(Ret(Some(out)));
    f.finish()
}

/// rt_str_to_int(s) -> int?: an optional `-`, then digits only; overflow is none.
fn rt_str_to_int() -> Func {
    let mut f = FnBuilder::new("rt_str_to_int", 1);
    let s = f.param(0);
    let (len, zero, one) = (load(&mut f, s, 16), k(&mut f, 0), k(&mut f, 1));
    let (i, acc, neg, c) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
    let (fail, sign, head, body, mul, step, done, flip, fin) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Copy(acc, zero));
    let none_len = cmp(&mut f, Cond::E, len, zero);
    f.push(Branch(none_len, fail, sign));
    f.switch_to(sign);
    f.push(Load8(c, s, 24));
    let m = k(&mut f, b'-' as i64);
    let is_neg = cmp(&mut f, Cond::E, c, m);
    f.push(Copy(neg, is_neg));
    f.push(Copy(i, is_neg));
    let only = cmp(&mut f, Cond::E, i, len); // a lone `-`
    f.push(Branch(only, fail, head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, len);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let p = bin(&mut f, BinOp::Add, s, i);
    f.push(Load8(c, p, 24));
    let (c0, c9, ten) = (k(&mut f, 48), k(&mut f, 9), k(&mut f, 10));
    let d = bin(&mut f, BinOp::Sub, c, c0);
    let (lo, hi) = (cmp(&mut f, Cond::L, d, zero), cmp(&mut f, Cond::G, d, c9));
    let bad = bin(&mut f, BinOp::Or, lo, hi);
    f.push(Branch(bad, fail, mul));
    f.switch_to(mul);
    // Accumulate negatively so that i64::MIN fits.
    f.push(MulO(acc, acc, ten, fail));
    f.push(SubO(acc, acc, d, fail));
    f.push(Jump(step));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Branch(neg, fin, flip));
    f.switch_to(flip);
    f.push(NegO(acc, acc, fail));
    f.push(Jump(fin));
    f.switch_to(fin);
    ret_int_opt(&mut f, acc, one);
    f.switch_to(fail);
    let nv = data(&mut f, "opt_none");
    f.push(Ret(Some(nv)));
    f.finish()
}

/// Emit a loop over list l with index vreg i; `body(f, element_address)` may end in a different block.
fn each_elem(f: &mut FnBuilder, l: V, i: V, mut body: impl FnMut(&mut FnBuilder, V)) {
    let (head, bod, done) = (f.block(), f.block(), f.block());
    let (n, zero, one, three) = (load(f, l, 16), k(f, 0), k(f, 1), k(f, 3));
    f.push(Copy(i, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(f, Cond::L, i, n);
    f.push(Branch(more, bod, done));
    f.switch_to(bod);
    let (buf, off) = (load(f, l, 32), bin(f, BinOp::Shl, i, three));
    let a = bin(f, BinOp::Add, buf, off);
    body(f, a);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
}

/// `lsep` for every element but the first (index i), else 0.
fn gap(f: &mut FnBuilder, i: V, lsep: V) -> V {
    let zero = k(f, 0);
    let later = cmp(f, Cond::G, i, zero);
    let mask = bin(f, BinOp::Sub, zero, later);
    bin(f, BinOp::And, lsep, mask)
}

/// rt_list_join(l, sep) -> str: the elements (all strs) separated by sep.
fn rt_list_join() -> Func {
    let mut f = FnBuilder::new("rt_list_join", 2);
    let (l, sep) = (f.param(0), f.param(1));
    let (lsep, zero, total, i, dst) = (load(&mut f, sep, 16), k(&mut f, 0), f.vreg(), f.vreg(), f.vreg());
    f.push(Copy(total, zero));
    each_elem(&mut f, l, i, |f, a| {
        let e = load(f, a, 0);
        let le = load(f, e, 16);
        let g = gap(f, i, lsep);
        f.push(Bin(BinOp::Add, total, total, le));
        f.push(Bin(BinOp::Add, total, total, g));
    });
    let r = str_new(&mut f, total);
    let d0 = bytes(&mut f, r);
    f.push(Copy(dst, d0));
    let sb = bytes(&mut f, sep);
    each_elem(&mut f, l, i, |f, a| {
        let g = gap(f, i, lsep);
        f.push(Call(None, "rt_memcpy".into(), vec![dst, sb, g]));
        f.push(Bin(BinOp::Add, dst, dst, g));
        let e = load(f, a, 0);
        let (le, eb) = (load(f, e, 16), bytes(f, e));
        f.push(Call(None, "rt_memcpy".into(), vec![dst, eb, le]));
        f.push(Bin(BinOp::Add, dst, dst, le));
    });
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_list_slice(l, a, b, line) -> new list of elements [a, b) (refs inc'd); panics unless 0 <= a <= b <= len.
fn rt_list_slice() -> Func {
    let mut f = FnBuilder::new("rt_list_slice", 4);
    let (l, a, b, line) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (zero, len) = (k(&mut f, 0), load(&mut f, l, 16));
    let (c1, c2, c3) = (cmp(&mut f, Cond::L, a, zero), cmp(&mut f, Cond::L, b, a), cmp(&mut f, Cond::G, b, len));
    let c = bin(&mut f, BinOp::Or, c1, c2);
    let bad = bin(&mut f, BinOp::Or, c, c3);
    panic_if(&mut f, bad, "msg_bounds", line);
    // Whether the elements are refs is told by the list's drop fn.
    let (drop, refs_fn, n) = (drop_addr(&mut f, l), f.vreg(), bin(&mut f, BinOp::Sub, b, a));
    f.push(AddrFunc(refs_fn, "rt_list_drop_refs".into()));
    let refs = cmp(&mut f, Cond::E, drop, refs_fn);
    let out = call(&mut f, "rt_list_new", vec![n, refs]);
    let (i, one, three) = (f.vreg(), k(&mut f, 1), k(&mut f, 3));
    let (head, body, incb, store, done) = (f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Copy(i, a));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, b);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let (buf, off) = (load(&mut f, l, 32), bin(&mut f, BinOp::Shl, i, three));
    let sa = bin(&mut f, BinOp::Add, buf, off);
    let e = load(&mut f, sa, 0);
    f.push(Branch(refs, incb, store));
    f.switch_to(incb);
    f.push(Call(None, "rt_inc".into(), vec![e]));
    f.push(Jump(store));
    f.switch_to(store);
    f.push(Call(None, "rt_list_push".into(), vec![out, e]));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(Some(out)));
    f.finish()
}

/// rt_list_contains(l, x, kind) -> bool; kind 0 compares the words (int, bool), 1 str contents, 2 floats with `==`.
fn rt_list_contains() -> Func {
    let mut f = FnBuilder::new("rt_list_contains", 3);
    let (l, x, kind) = (f.param(0), f.param(1), f.param(2));
    let (i, r) = (f.vreg(), f.vreg());
    let (zero, one) = (k(&mut f, 0), k(&mut f, 1));
    let (found, notfound) = (f.block(), f.block());
    each_elem(&mut f, l, i, |f, a| {
        let e = load(f, a, 0);
        let (words, other, strs, floats, join, next) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
        let is0 = cmp(f, Cond::E, kind, zero);
        f.push(Branch(is0, words, other));
        f.switch_to(words);
        let q = cmp(f, Cond::E, e, x);
        f.push(Copy(r, q));
        f.push(Jump(join));
        f.switch_to(other);
        let is1 = cmp(f, Cond::E, kind, one);
        f.push(Branch(is1, strs, floats));
        f.switch_to(strs);
        let q = call(f, "rt_str_eq", vec![e, x]);
        f.push(Copy(r, q));
        f.push(Jump(join));
        f.switch_to(floats);
        let q = f.vreg();
        f.push(FCmp(FCond::Eq, q, e, x));
        f.push(Copy(r, q));
        f.push(Jump(join));
        f.switch_to(join);
        f.push(Branch(r, found, next));
        f.switch_to(next);
    });
    f.push(Jump(notfound));
    f.switch_to(found);
    f.push(Ret(Some(one)));
    f.switch_to(notfound);
    f.push(Ret(Some(zero)));
    f.finish()
}

fn rt_tls_acquire() -> Func {
    let mut f = FnBuilder::new("rt_tls_acquire", 0);
    let (lk, pool) = (data(&mut f, "thread_lock"), data(&mut f, "thread_state_pool"));
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let head = load(&mut f, pool, 0);
    let (reuse, fresh) = (f.block(), f.block());
    f.push(Branch(head, reuse, fresh));
    f.switch_to(reuse);
    let next = load(&mut f, head, TLS_POOL_NEXT);
    f.push(Store(pool, 0, next));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    let zero = k(&mut f, 0);
    f.push(Store(head, TLS_POOL_NEXT, zero));
    f.push(Store(head, TLS_IS_MAIN, zero));
    f.push(Ret(Some(head)));
    f.switch_to(fresh);
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    let sz = k(&mut f, TLS_PAGE);
    let tls = alloc_or_oom(&mut f, sz);
    f.push(Store(tls, TLS_SELF, tls));
    f.push(Ret(Some(tls)));
    f.finish()
}

fn rt_thread_inc_active() -> Func {
    let mut f = FnBuilder::new("rt_thread_inc_active", 0);
    let (lk, at, one) = (data(&mut f, "thread_lock"), data(&mut f, "active_threads"), k(&mut f, 1));
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let n = load(&mut f, at, 0);
    let n1 = bin(&mut f, BinOp::Add, n, one);
    f.push(Store(at, 0, n1));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Ret(None));
    f.finish()
}

fn rt_thread_finish() -> Func {
    let mut f = FnBuilder::new("rt_thread_finish", 1);
    let tls = f.param(0);
    let (zero, one, lo) = (k(&mut f, 0), k(&mut f, 1), data(&mut f, "live_objects"));
    let delta = load(&mut f, tls, TLS_LIVE_OBJS);
    f.push(Store(tls, TLS_LIVE_OBJS, zero));
    let old_lo = f.vreg();
    f.push(AtomicAdd64(old_lo, lo, delta));
    let (lk, pool, at, cv) = (
        data(&mut f, "thread_lock"),
        data(&mut f, "thread_state_pool"),
        data(&mut f, "active_threads"),
        data(&mut f, "active_cond"),
    );
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let next = load(&mut f, pool, 0);
    f.push(Store(tls, TLS_POOL_NEXT, next));
    f.push(Store(pool, 0, tls));
    let n = load(&mut f, at, 0);
    let n1 = bin(&mut f, BinOp::Sub, n, one);
    f.push(Store(at, 0, n1));
    let (done, wake) = (f.block(), f.block());
    f.push(Branch(n1, done, wake));
    f.switch_to(wake);
    f.push(Call(None, "os_cond_broadcast".into(), vec![cv]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Ret(None));
    f.finish()
}

fn rt_threads_wait_all() -> Func {
    let mut f = FnBuilder::new("rt_threads_wait_all", 0);
    let (lk, at, cv, one) = (
        data(&mut f, "thread_lock"),
        data(&mut f, "active_threads"),
        data(&mut f, "active_cond"),
        k(&mut f, 1),
    );
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let (head, wait, done) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let n = load(&mut f, at, 0);
    f.push(Branch(n, wait, done));
    f.switch_to(wait);
    f.push(Call(None, "os_cond_wait".into(), vec![cv, lk]));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Call(None, "os_reap_threads".into(), vec![one]));
    f.push(Ret(None));
    f.finish()
}

/// `gui`: the program uses `ui`: on Windows, add the window runtime and the panic message box; on Linux, use libc/GTK.
pub fn add_runtime(m: &mut Module, leak_check: bool, target: Target, gui: bool, threaded: bool) {
    let win_gui = gui && target == Target::Windows;
    let mut s = FnBuilder::new("_start", 0);
    s.push(Call(None, "os_init".into(), vec![]));
    s.push(Call(None, "u_main".into(), vec![]));
    if threaded {
        s.push(Call(None, "rt_threads_wait_all".into(), vec![]));
    }
    if leak_check {
        let (leak, ok) = (s.block(), s.block());
        let lo = data(&mut s, "live_objects");
        let n = load(&mut s, lo, 0);
        let n = if threaded {
            let tls = call(&mut s, "os_tls_get", vec![]);
            let ml = load(&mut s, tls, TLS_LIVE_OBJS);
            bin(&mut s, BinOp::Add, n, ml)
        } else {
            n
        };
        s.push(Branch(n, leak, ok));
        s.switch_to(leak);
        let (fd, zero, pre, post) = (k(&mut s, 2), k(&mut s, 0), data(&mut s, "leak_pre"), data(&mut s, "leak_post"));
        s.push(Call(None, "rt_write".into(), vec![fd, pre]));
        s.push(Call(None, "rt_write_int".into(), vec![fd, n, zero]));
        s.push(Call(None, "rt_write".into(), vec![fd, post]));
        if win_gui {
            s.push(Call(None, "ui_leak_box".into(), vec![n])); // GUI programs have no console
        }
        exit_group(&mut s, 102);
        s.push(Ret(None));
        s.switch_to(ok);
        if win_gui {
            // GDI objects a canvas paint did not give back (see ui_windows::ui_canvas_proc)
            let (gdi_leak, ok) = (s.block(), s.block());
            let flag = data(&mut s, "ui_gdi_leak");
            let leaked = load(&mut s, flag, 0);
            s.push(Branch(leaked, gdi_leak, ok));
            s.switch_to(gdi_leak);
            let (fd, msg) = (k(&mut s, 2), data(&mut s, "leak_gdi"));
            s.push(Call(None, "rt_write".into(), vec![fd, msg]));
            let gdi = k(&mut s, -1);
            s.push(Call(None, "ui_leak_box".into(), vec![gdi]));
            exit_group(&mut s, 102);
            s.push(Ret(None));
            s.switch_to(ok);
        }
    }
    exit_group(&mut s, 0);
    let ret_val = if target == Target::Linux && gui { Some(k(&mut s, 0)) } else { None };
    s.push(Ret(ret_val)); // unreachable: exit_group never returns
    let mut start = s.finish();
    if target == Target::Linux && gui {
        start.abi = Abi::SysV;
    }
    m.funcs.extend([
        start, rt_oom(win_gui, threaded), rt_write_all(target), rt_write(), rt_fmt_int(threaded), rt_write_int(threaded),
        rt_print_int(threaded), rt_print_bool(threaded), rt_panic(win_gui, threaded),
        rt_mem_alloc(leak_check, threaded), rt_mem_free(leak_check, threaded), rt_alloc(), rt_inc(threaded), rt_dec(threaded),
        rt_weak_set(), rt_weak_dec(), rt_weak_get(),
        rt_copy_begin(), rt_copy_push(), rt_copy_finish(threaded), rt_copy_str(), rt_copy(), rt_send_copy(),
        rt_memcpy(), rt_str_concat(), rt_str_eq(), rt_str_len(), rt_int_to_str(threaded), rt_print_str(threaded),
        rt_list_new(), rt_list_drop_plain(), rt_list_drop_refs(), rt_list_get(), rt_list_set(), rt_list_push(),
        rt_list_pop(), rt_list_len(), rt_drop_payload(), drop_slot16("rt_error_drop"), drop_slot16("rt_box_drop_ref"),
        rt_str_find_from(), rt_str_find(), rt_str_slice(), rt_str_split(), rt_str_to_int(), rt_list_join(), rt_list_slice(), rt_list_contains(),
        rt_put_digits(), rt_put_zeros(), rt_float_to_str(threaded), rt_print_float(),
    ]);
    if threaded {
        m.funcs.extend([rt_mem_give(), rt_mem_take(), rt_panic_enter(), rt_tls_acquire(), rt_thread_inc_active(), rt_thread_finish(), rt_threads_wait_all()]);
        crate::thread::add_thread_runtime(m);
    }
    crate::map::add_map_runtime(m);
    crate::fs::add_fs_runtime(m, threaded);
    match target {
        Target::Linux => {
            crate::os_linux::add_os_linux(m, gui, threaded);
            if gui { crate::ui_linux::add_ui_linux(m, threaded); }
        }
        Target::Windows => {
            crate::os_windows::add_os_windows(m, gui, threaded);
            if gui { crate::ui_windows::add_ui_windows(m, leak_check, threaded) }
        }
    }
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
        ("msg_empty_sep", b"empty separator"),
        ("leak_pre", b"leak: "),
        ("leak_post", b" objects\n"),
    ] {
        m.rodata.push((n.into(), lp(b)));
    }
    if threaded {
        m.rodata.push(("msg_cannot_create_thread".into(), lp(b"cannot create thread")));
        if target == Target::Linux {
            m.data.push(("sigaction_buf".into(), 32));
        }
        m.data.push(("live_objects".into(), 8));
        m.data.push(("shared_lists".into(), SPARE as u64));
        for n in [
            "io_stdout_lock", "io_stdin_lock", "panic_lock", "heap_lock",
            "thread_lock", "active_threads", "active_cond", "thread_state_pool",
        ] {
            m.data.push((n.into(), 8));
        }
    } else {
        m.data.push(("numbuf".into(), 40));
        m.data.push(("fltbuf".into(), 64));
        if target == Target::Linux {
            m.data.push(("sigaltstack_buf".into(), 24));
            m.data.push(("sigaction_buf".into(), 32));
        }
        m.data.push(("free_lists".into(), 8 * (SMALL_MAX as u64 / 16 + 1)));
        for n in ["chunk_ptr", "chunk_end", "pending", "freeing", "live_objects"] {
            m.data.push((n.into(), 8));
        }
    }
}
