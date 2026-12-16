//! Thread and typed channel runtime (`spawn`, `thread.join`, `channel[T]`).
use crate::ir::{BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{ATOMIC_OBJ, bin, bytes, call, count_loop, data, k, load, lp, str_new};
use crate::x86::Cond;

/// Channel layout (80 bytes via `rt_mem_alloc`):
/// `[0] ATOMIC_OBJ (-2)`, `[8] rt_chan_drop`, `[16] atomic_rc`, `[24] mutex`, `[32] cond`,
/// `[40] buf` (`cap * 8` bytes), `[48] cap` (power of 2), `[56] head`, `[64] len`,
/// `[72] flags` (bit 0 = closed, bit 1 = elem_is_ref).
const CHAN_SIZE: i64 = 80;
const CHAN_INIT_CAP: i64 = 8;
const OFF_MUTEX: i64 = 24;
const OFF_COND: i64 = 32;
const OFF_BUF: i32 = 40;
const OFF_CAP: i32 = 48;
const OFF_HEAD: i32 = 56;
const OFF_LEN: i32 = 64;
const OFF_FLAGS: i32 = 72;

fn chan_sync(f: &mut FnBuilder, ch: V) -> (V, V) {
    let (om, oc) = (k(f, OFF_MUTEX), k(f, OFF_COND));
    (bin(f, BinOp::Add, ch, om), bin(f, BinOp::Add, ch, oc))
}

fn chan_slot(f: &mut FnBuilder, buf: V, idx: V, three: V) -> V {
    let off = bin(f, BinOp::Shl, idx, three);
    bin(f, BinOp::Add, buf, off)
}

fn rt_chan_new() -> Func {
    let mut f = FnBuilder::new("rt_chan_new", 1);
    let elem_ref = f.param(0);
    let (sz, cap, cap_bytes) = (k(&mut f, CHAN_SIZE), k(&mut f, CHAN_INIT_CAP), k(&mut f, CHAN_INIT_CAP * 8));
    let ch = call(&mut f, "rt_mem_alloc", vec![sz]);
    let buf = call(&mut f, "rt_mem_alloc", vec![cap_bytes]);
    let (atom, drop, one) = (k(&mut f, ATOMIC_OBJ), f.vreg(), k(&mut f, 1));
    f.push(AddrFunc(drop, "rt_chan_drop".into()));
    let flags = bin(&mut f, BinOp::Shl, elem_ref, one);
    f.push(Store(ch, 0, atom));
    f.push(Store(ch, 8, drop));
    f.push(Store(ch, 16, one));
    f.push(Store(ch, OFF_BUF, buf));
    f.push(Store(ch, OFF_CAP, cap));
    f.push(Store(ch, OFF_FLAGS, flags));
    f.push(Ret(Some(ch)));
    f.finish()
}

fn rt_chan_send() -> Func {
    let mut f = FnBuilder::new("rt_chan_send", 3);
    let (ch, val, loc) = (f.param(0), f.param(1), f.param(2));
    let (lk, cv) = chan_sync(&mut f, ch);
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let (flags, one) = (load(&mut f, ch, OFF_FLAGS), k(&mut f, 1));
    let closed = bin(&mut f, BinOp::And, flags, one);
    let (is_closed, open) = (f.block(), f.block());
    f.push(Branch(closed, is_closed, open));

    f.switch_to(is_closed);
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    let two = k(&mut f, 2);
    let is_ref = bin(&mut f, BinOp::And, flags, two);
    let (dec_val, panic_blk) = (f.block(), f.block());
    f.push(Branch(is_ref, dec_val, panic_blk));
    f.switch_to(dec_val);
    f.push(Call(None, "rt_dec".into(), vec![val]));
    f.push(Jump(panic_blk));
    f.switch_to(panic_blk);
    let msg = data(&mut f, "msg_channel_closed");
    f.push(Call(None, "rt_panic".into(), vec![msg, loc]));
    f.push(Jump(panic_blk));

    f.switch_to(open);
    let (buf, cap, head, len) = (load(&mut f, ch, OFF_BUF), load(&mut f, ch, OFF_CAP), load(&mut f, ch, OFF_HEAD), load(&mut f, ch, OFF_LEN));
    let full = f.vreg();
    f.push(Cmp(Cond::E, full, len, cap));
    let (grow, push) = (f.block(), f.block());
    f.push(Branch(full, grow, push));

    f.switch_to(grow);
    let three = k(&mut f, 3);
    let new_cap = bin(&mut f, BinOp::Shl, cap, one);
    let new_bytes = bin(&mut f, BinOp::Shl, new_cap, three);
    let new_buf = call(&mut f, "rt_mem_alloc", vec![new_bytes]);
    let old_mask = bin(&mut f, BinOp::Sub, cap, one);
    count_loop(&mut f, len, 1, |f, i| {
        let sum = bin(f, BinOp::Add, head, i);
        let sidx = bin(f, BinOp::And, sum, old_mask);
        let sp = chan_slot(f, buf, sidx, three);
        let elem = load(f, sp, 0);
        let dp = chan_slot(f, new_buf, i, three);
        f.push(Store(dp, 0, elem));
    });
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    let zero = k(&mut f, 0);
    f.push(Store(ch, OFF_BUF, new_buf));
    f.push(Store(ch, OFF_CAP, new_cap));
    f.push(Store(ch, OFF_HEAD, zero));
    f.push(Jump(push));

    f.switch_to(push);
    let (b, c, h) = (load(&mut f, ch, OFF_BUF), load(&mut f, ch, OFF_CAP), load(&mut f, ch, OFF_HEAD));
    let mask = bin(&mut f, BinOp::Sub, c, one);
    let sum = bin(&mut f, BinOp::Add, h, len);
    let tail = bin(&mut f, BinOp::And, sum, mask);
    let three_p = k(&mut f, 3);
    let dp = chan_slot(&mut f, b, tail, three_p);
    f.push(Store(dp, 0, val));
    let nl = bin(&mut f, BinOp::Add, len, one);
    f.push(Store(ch, OFF_LEN, nl));
    f.push(Call(None, "os_cond_signal".into(), vec![cv]));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Ret(None));
    f.finish()
}

fn rt_chan_recv_fn(name: &str, blocking: bool) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let ch = f.param(0);
    let (lk, cv) = chan_sync(&mut f, ch);
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));

    let (head_blk, has_item, empty, ret_none) = (f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head_blk));
    f.switch_to(head_blk);
    let len = load(&mut f, ch, OFF_LEN);
    f.push(Branch(len, has_item, empty));

    f.switch_to(empty);
    if blocking {
        let (flags, one) = (load(&mut f, ch, OFF_FLAGS), k(&mut f, 1));
        let closed = bin(&mut f, BinOp::And, flags, one);
        let wait = f.block();
        f.push(Branch(closed, ret_none, wait));
        f.switch_to(wait);
        f.push(Call(None, "os_cond_wait".into(), vec![cv, lk]));
        f.push(Jump(head_blk));
    } else {
        f.push(Jump(ret_none));
    }

    f.switch_to(ret_none);
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    let none = data(&mut f, "opt_none");
    f.push(Ret(Some(none)));

    f.switch_to(has_item);
    let (flags, buf, cap, hd) = (load(&mut f, ch, OFF_FLAGS), load(&mut f, ch, OFF_BUF), load(&mut f, ch, OFF_CAP), load(&mut f, ch, OFF_HEAD));
    let (one, two, three) = (k(&mut f, 1), k(&mut f, 2), k(&mut f, 3));
    let slot = chan_slot(&mut f, buf, hd, three);
    let val = load(&mut f, slot, 0);
    let mask = bin(&mut f, BinOp::Sub, cap, one);
    let hd1 = bin(&mut f, BinOp::Add, hd, one);
    let nh = bin(&mut f, BinOp::And, hd1, mask);
    let nl = bin(&mut f, BinOp::Sub, len, one);
    f.push(Store(ch, OFF_HEAD, nh));
    f.push(Store(ch, OFF_LEN, nl));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));

    let is_ref = bin(&mut f, BinOp::And, flags, two);
    let (size, drop) = (k(&mut f, 32), f.vreg());
    let (ref_d, plain_d, make_o) = (f.block(), f.block(), f.block());
    f.push(Branch(is_ref, ref_d, plain_d));
    f.switch_to(ref_d);
    f.push(AddrFunc(drop, "rt_drop_payload".into()));
    f.push(Jump(make_o));
    f.switch_to(plain_d);
    f.push(Const(drop, 0));
    f.push(Jump(make_o));
    f.switch_to(make_o);
    let o = call(&mut f, "rt_alloc", vec![size, drop]);
    f.push(Store(o, 16, one));
    f.push(Store(o, 24, val));
    f.push(Ret(Some(o)));
    f.finish()
}

fn rt_chan_close() -> Func {
    let mut f = FnBuilder::new("rt_chan_close", 1);
    let ch = f.param(0);
    let (lk, cv) = chan_sync(&mut f, ch);
    f.push(Call(None, "os_mutex_lock".into(), vec![lk]));
    let (flags, one) = (load(&mut f, ch, OFF_FLAGS), k(&mut f, 1));
    let f1 = bin(&mut f, BinOp::Or, flags, one);
    f.push(Store(ch, OFF_FLAGS, f1));
    f.push(Call(None, "os_cond_broadcast".into(), vec![cv]));
    f.push(Call(None, "os_mutex_unlock".into(), vec![lk]));
    f.push(Ret(None));
    f.finish()
}

fn rt_chan_drop() -> Func {
    let mut f = FnBuilder::new("rt_chan_drop", 1);
    let ch = f.param(0);
    let (flags, buf, len) = (load(&mut f, ch, OFF_FLAGS), load(&mut f, ch, OFF_BUF), load(&mut f, ch, OFF_LEN));
    let (two, dec_items, free_buf) = (k(&mut f, 2), f.block(), f.block());
    let is_ref = bin(&mut f, BinOp::And, flags, two);
    f.push(Branch(is_ref, dec_items, free_buf));
    f.switch_to(dec_items);
    let (cap, hd, one, three) = (load(&mut f, ch, OFF_CAP), load(&mut f, ch, OFF_HEAD), k(&mut f, 1), k(&mut f, 3));
    let mask = bin(&mut f, BinOp::Sub, cap, one);
    count_loop(&mut f, len, 1, |f, i| {
        let sum = bin(f, BinOp::Add, hd, i);
        let idx = bin(f, BinOp::And, sum, mask);
        let p = chan_slot(f, buf, idx, three);
        let v = load(f, p, 0);
        f.push(Call(None, "rt_dec".into(), vec![v]));
    });
    f.push(Jump(free_buf));
    f.switch_to(free_buf);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Ret(None));
    f.finish()
}

/// Clone mortal heap `str` for cross-thread `send`; immortal `.rodata` strings return as-is.
fn rt_clone_str() -> Func {
    let mut f = FnBuilder::new("rt_clone_str", 1);
    let s = f.param(0);
    let (imm, clone) = (f.block(), f.block());
    let (rc, zero, is_imm) = (load(&mut f, s, 0), k(&mut f, 0), f.vreg());
    f.push(Cmp(Cond::L, is_imm, rc, zero));
    f.push(Branch(is_imm, imm, clone));
    f.switch_to(imm);
    f.push(Ret(Some(s)));
    f.switch_to(clone);
    let len = load(&mut f, s, 16);
    let n = str_new(&mut f, len);
    let (dst, src) = (bytes(&mut f, n), bytes(&mut f, s));
    f.push(Call(None, "rt_memcpy".into(), vec![dst, src, len]));
    f.push(Ret(Some(n)));
    f.finish()
}

fn rt_thread_run() -> Func {
    let mut f = FnBuilder::new("rt_thread_run", 1);
    let clo = f.param(0);
    let code = load(&mut f, clo, 16);
    f.push(CallInd(None, code, vec![clo]));
    f.push(Call(None, "rt_dec".into(), vec![clo]));
    f.push(Ret(None));
    f.finish()
}

fn rt_spawn() -> Func {
    let mut f = FnBuilder::new("rt_spawn", 2);
    let (clo, loc) = (f.param(0), f.param(1));
    let entry = f.vreg();
    f.push(AddrFunc(entry, "rt_thread_run".into()));
    let h = call(&mut f, "os_thread_spawn", vec![entry, clo]);
    let (bad, ok) = (f.block(), f.block());
    f.push(Branch(h, ok, bad));
    f.switch_to(bad);
    f.push(Call(None, "rt_dec".into(), vec![clo]));
    let msg = data(&mut f, "msg_cannot_create_thread");
    f.push(Call(None, "rt_panic".into(), vec![msg, loc]));
    f.push(Jump(bad));
    f.switch_to(ok);
    let (sz, drop) = (k(&mut f, 24), f.vreg());
    f.push(AddrFunc(drop, "rt_thread_drop".into()));
    let t = call(&mut f, "rt_alloc", vec![sz, drop]);
    f.push(Store(t, 16, h));
    f.push(Ret(Some(t)));
    f.finish()
}

fn thread_release(name: &str, os_fn: &str) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let t = f.param(0);
    let (h, zero) = (load(&mut f, t, 16), k(&mut f, 0));
    let (do_it, done) = (f.block(), f.block());
    f.push(Branch(h, do_it, done));
    f.switch_to(do_it);
    f.push(Store(t, 16, zero));
    f.push(Call(None, os_fn.into(), vec![h]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

pub fn add_thread_runtime(m: &mut Module) {
    m.rodata.push(("msg_channel_closed".into(), lp(b"channel is closed")));
    m.funcs.extend([
        rt_chan_new(),
        rt_chan_send(),
        rt_chan_recv_fn("rt_chan_recv", true),
        rt_chan_recv_fn("rt_chan_try_recv", false),
        rt_chan_close(),
        rt_chan_drop(),
        rt_clone_str(),
        rt_thread_run(),
        rt_spawn(),
        thread_release("rt_thread_join", "os_thread_join"),
        thread_release("rt_thread_drop", "os_thread_detach"),
    ]);
}
