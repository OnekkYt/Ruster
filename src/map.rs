//! Map runtime: insertion-ordered entries plus an open-addressing index (linear probing).
//! Object: header, `[16]` flags (bit0 = str keys, bit1 = ref values), `[24]` len (live entries),
//! `[32]` used (entries appended since the last rebuild, live or removed), `[40]` entries buffer
//! (24 bytes each: key, value, live flag), `[48]` index buffer (8 bytes per slot: 0 = empty,
//! -1 = tombstone, else entry number + 1), `[56]` cap (index slots, a power of two; also the
//! entries capacity). Every entry appended since the last rebuild holds one index slot, so `used`
//! is the index load; the buffers are rt_mem_alloc blocks (zeroed).
use crate::ir::{BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, k, load};
use crate::x86::Cond;

const FLAGS: i32 = 16;
pub(crate) const LEN: i32 = 24;
pub(crate) const USED: i32 = 32;
pub(crate) const ENTRIES: i32 = 40;
const INDEX: i32 = 48;
const CAP: i32 = 56;
const ENTRY: i64 = 24;

pub fn add_map_runtime(m: &mut Module) {
    m.funcs.extend([
        rt_map_new(), rt_map_drop(), rt_map_hash(), rt_map_find(), rt_map_slot(), rt_map_place(),
        rt_map_rebuild(), rt_map_insert(), rt_map_remove(), rt_map_len(), rt_map_items("rt_map_keys", 1, 0), rt_map_items("rt_map_values", 2, 8), rt_map_clear(),
    ]);
}

/// Address of entry n in the entries buffer `ents`.
pub(crate) fn entry(f: &mut FnBuilder, ents: V, n: V) -> V {
    let sz = k(f, ENTRY);
    let off = bin(f, BinOp::Mul, n, sz);
    bin(f, BinOp::Add, ents, off)
}

/// Address of index slot i.
fn slot(f: &mut FnBuilder, idx: V, i: V) -> V {
    let three = k(f, 3);
    let off = bin(f, BinOp::Shl, i, three);
    bin(f, BinOp::Add, idx, off)
}

/// `rt_dec(v)` when `flags & bit` is set.
fn dec_if(f: &mut FnBuilder, flags: V, bit: i64, v: V) {
    let (yes, done, b) = (f.block(), f.block(), k(f, bit));
    let t = bin(f, BinOp::And, flags, b);
    f.push(Branch(t, yes, done));
    f.switch_to(yes);
    f.push(Call(None, "rt_dec".into(), vec![v]));
    f.push(Jump(done));
    f.switch_to(done);
}

/// Loop over entries 0..used of `ents`, running `body(f, entry_address)` for the live ones.
pub(crate) fn each_live(f: &mut FnBuilder, ents: V, used: V, mut body: impl FnMut(&mut FnBuilder, V)) {
    let (head, bod, live, step, done) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let (i, zero, one) = (f.vreg(), k(f, 0), k(f, 1));
    f.push(Copy(i, zero));
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(f, Cond::L, i, used);
    f.push(Branch(more, bod, done));
    f.switch_to(bod);
    let e = entry(f, ents, i);
    let lv = load(f, e, 16);
    f.push(Branch(lv, live, step));
    f.switch_to(live);
    body(f, e);
    f.push(Jump(step));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
}

/// rt_map_new(flags) -> map with 8 index slots.
fn rt_map_new() -> Func {
    let mut f = FnBuilder::new("rt_map_new", 1);
    let (size, drop) = (k(&mut f, 64), f.vreg());
    f.push(AddrFunc(drop, "rt_map_drop".into()));
    let m = call(&mut f, "rt_alloc", vec![size, drop]); // len and used start zeroed
    f.push(Store(m, FLAGS, f.param(0)));
    let (cap, eb, ib) = (k(&mut f, 8), k(&mut f, 8 * ENTRY), k(&mut f, 64));
    f.push(Store(m, CAP, cap));
    let ents = call(&mut f, "rt_mem_alloc", vec![eb]);
    let idx = call(&mut f, "rt_mem_alloc", vec![ib]);
    f.push(Store(m, ENTRIES, ents));
    f.push(Store(m, INDEX, idx));
    f.push(Ret(Some(m)));
    f.finish()
}

/// Drop fn: releases live keys (if str) and values (if ref), then frees both buffers. Like every
/// drop fn it only decs, so the free loop in rt_dec drains whatever this queues.
fn rt_map_drop() -> Func {
    let mut f = FnBuilder::new("rt_map_drop", 1);
    let m = f.param(0);
    let (flags, ents, used, idx) = (load(&mut f, m, FLAGS), load(&mut f, m, ENTRIES), load(&mut f, m, USED), load(&mut f, m, INDEX));
    each_live(&mut f, ents, used, |f, e| {
        let (key, val) = (load(f, e, 0), load(f, e, 8));
        dec_if(f, flags, 1, key);
        dec_if(f, flags, 2, val);
    });
    f.push(Call(None, "rt_mem_free".into(), vec![ents]));
    f.push(Call(None, "rt_mem_free".into(), vec![idx]));
    f.push(Ret(None));
    f.finish()
}

/// rt_map_hash(m, key) -> hash: FNV-1a 64 of a str key's bytes, `key * 0x9E3779B97F4A7C15` for an
/// int key; then the high half is folded in, since the index uses the low bits.
fn rt_map_hash() -> Func {
    let mut f = FnBuilder::new("rt_map_hash", 2);
    let (m, key) = (f.param(0), f.param(1));
    let (s, n, head, body, fold) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let (h, i, one) = (f.vreg(), f.vreg(), k(&mut f, 1));
    let flags = load(&mut f, m, FLAGS);
    let is_str = bin(&mut f, BinOp::And, flags, one);
    f.push(Branch(is_str, s, n));
    f.switch_to(n);
    let gold = k(&mut f, 0x9E3779B97F4A7C15u64 as i64);
    f.push(Bin(BinOp::Mul, h, key, gold));
    f.push(Jump(fold));
    f.switch_to(s);
    let (basis, prime, zero) = (k(&mut f, 0xcbf29ce484222325u64 as i64), k(&mut f, 0x100000001b3), k(&mut f, 0));
    f.push(Copy(h, basis));
    f.push(Copy(i, zero));
    let len = load(&mut f, key, 16);
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, len);
    f.push(Branch(more, body, fold));
    f.switch_to(body);
    let (p, b) = (bin(&mut f, BinOp::Add, key, i), f.vreg());
    f.push(Load8(b, p, 24));
    f.push(Bin(BinOp::Xor, h, h, b));
    f.push(Bin(BinOp::Mul, h, h, prime));
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(fold);
    let c32 = k(&mut f, 32);
    let hi = bin(&mut f, BinOp::Shr, h, c32);
    let r = bin(&mut f, BinOp::Xor, h, hi);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_map_find(m, key) -> address of the index slot holding key, or 0. Ends because the index
/// always has an empty slot (load <= 2/3).
fn rt_map_find() -> Func {
    let mut f = FnBuilder::new("rt_map_find", 2);
    let (m, key) = (f.param(0), f.param(1));
    let (head, used, check, strs, ints, next, hit, miss) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let h = call(&mut f, "rt_map_hash", vec![m, key]);
    let (cap, idx, ents, flags) = (load(&mut f, m, CAP), load(&mut f, m, INDEX), load(&mut f, m, ENTRIES), load(&mut f, m, FLAGS));
    let (one, m1, i) = (k(&mut f, 1), k(&mut f, -1), f.vreg());
    let mask = bin(&mut f, BinOp::Sub, cap, one);
    let is_str = bin(&mut f, BinOp::And, flags, one);
    f.push(Bin(BinOp::And, i, h, mask));
    f.push(Jump(head));
    f.switch_to(head);
    let sa = slot(&mut f, idx, i);
    let s = load(&mut f, sa, 0);
    f.push(Branch(s, used, miss));
    f.switch_to(used);
    let tomb = cmp(&mut f, Cond::E, s, m1);
    f.push(Branch(tomb, next, check));
    f.switch_to(check);
    let n = bin(&mut f, BinOp::Sub, s, one);
    let e = entry(&mut f, ents, n);
    let ek = load(&mut f, e, 0);
    f.push(Branch(is_str, strs, ints));
    f.switch_to(strs);
    let q = call(&mut f, "rt_str_eq", vec![ek, key]);
    f.push(Branch(q, hit, next));
    f.switch_to(ints);
    let q = cmp(&mut f, Cond::E, ek, key);
    f.push(Branch(q, hit, next));
    f.switch_to(next);
    let i1 = bin(&mut f, BinOp::Add, i, one);
    f.push(Bin(BinOp::And, i, i1, mask));
    f.push(Jump(head));
    f.switch_to(hit);
    f.push(Ret(Some(sa)));
    f.switch_to(miss);
    let zero = k(&mut f, 0);
    f.push(Ret(Some(zero)));
    f.finish()
}

/// rt_map_slot(m, key) -> address of key's value, or 0. Borrowed: nothing is inc'd.
fn rt_map_slot() -> Func {
    let mut f = FnBuilder::new("rt_map_slot", 2);
    let (m, key) = (f.param(0), f.param(1));
    let (found, none) = (f.block(), f.block());
    let sa = call(&mut f, "rt_map_find", vec![m, key]);
    f.push(Branch(sa, found, none));
    f.switch_to(found);
    let (s, one, ents) = (load(&mut f, sa, 0), k(&mut f, 1), load(&mut f, m, ENTRIES));
    let n = bin(&mut f, BinOp::Sub, s, one);
    let e = entry(&mut f, ents, n);
    let eight = k(&mut f, 8);
    let va = bin(&mut f, BinOp::Add, e, eight);
    f.push(Ret(Some(va)));
    f.switch_to(none);
    let zero = k(&mut f, 0);
    f.push(Ret(Some(zero)));
    f.finish()
}

/// rt_map_place(m, h, n): point the first empty index slot probed from hash h at entry n.
fn rt_map_place() -> Func {
    let mut f = FnBuilder::new("rt_map_place", 3);
    let (m, h, n) = (f.param(0), f.param(1), f.param(2));
    let (head, next, put) = (f.block(), f.block(), f.block());
    let (cap, idx, one, i) = (load(&mut f, m, CAP), load(&mut f, m, INDEX), k(&mut f, 1), f.vreg());
    let mask = bin(&mut f, BinOp::Sub, cap, one);
    f.push(Bin(BinOp::And, i, h, mask));
    f.push(Jump(head));
    f.switch_to(head);
    let sa = slot(&mut f, idx, i);
    let s = load(&mut f, sa, 0);
    f.push(Branch(s, next, put));
    f.switch_to(next);
    let i1 = bin(&mut f, BinOp::Add, i, one);
    f.push(Bin(BinOp::And, i, i1, mask));
    f.push(Jump(head));
    f.switch_to(put);
    let n1 = bin(&mut f, BinOp::Add, n, one);
    f.push(Store(sa, 0, n1));
    f.push(Ret(None));
    f.finish()
}

/// rt_map_rebuild(m): new buffers holding only the live entries, in order; tombstones are gone.
/// The new cap is the smallest power of two >= 8 above 3 * len: double the old one when nothing was
/// removed, and bounded by the live count however much churn came before.
fn rt_map_rebuild() -> Func {
    let mut f = FnBuilder::new("rt_map_rebuild", 1);
    let m = f.param(0);
    let (head, dbl, go) = (f.block(), f.block(), f.block());
    let (len, three, one, cap) = (load(&mut f, m, LEN), k(&mut f, 3), k(&mut f, 1), f.vreg());
    let need = bin(&mut f, BinOp::Mul, len, three);
    let eight = k(&mut f, 8);
    f.push(Copy(cap, eight));
    f.push(Jump(head));
    f.switch_to(head);
    let small = cmp(&mut f, Cond::Ge, need, cap);
    f.push(Branch(small, dbl, go));
    f.switch_to(dbl);
    f.push(Bin(BinOp::Shl, cap, cap, one));
    f.push(Jump(head));
    f.switch_to(go);
    let (old_ents, old_idx, used) = (load(&mut f, m, ENTRIES), load(&mut f, m, INDEX), load(&mut f, m, USED));
    let sz = k(&mut f, ENTRY);
    let eb = bin(&mut f, BinOp::Mul, cap, sz);
    let ib = bin(&mut f, BinOp::Shl, cap, three);
    let ents = call(&mut f, "rt_mem_alloc", vec![eb]);
    let idx = call(&mut f, "rt_mem_alloc", vec![ib]);
    f.push(Store(m, ENTRIES, ents));
    f.push(Store(m, INDEX, idx));
    f.push(Store(m, CAP, cap));
    let (j, zero) = (f.vreg(), k(&mut f, 0));
    f.push(Copy(j, zero));
    each_live(&mut f, old_ents, used, |f, e| {
        let d = entry(f, ents, j);
        for off in [0, 8, 16] {
            let w = load(f, e, off);
            f.push(Store(d, off, w));
        }
        let key = load(f, e, 0);
        let h = call(f, "rt_map_hash", vec![m, key]);
        f.push(Call(None, "rt_map_place".into(), vec![m, h, j]));
        f.push(Bin(BinOp::Add, j, j, one));
    });
    f.push(Store(m, USED, j));
    f.push(Call(None, "rt_mem_free".into(), vec![old_ents]));
    f.push(Call(None, "rt_mem_free".into(), vec![old_idx]));
    f.push(Ret(None));
    f.finish()
}

/// rt_map_insert(m, key, v): key must be absent; key and v move in. Rebuilds first when one more
/// entry would pass 2/3 load.
fn rt_map_insert() -> Func {
    let mut f = FnBuilder::new("rt_map_insert", 3);
    let (m, key, v) = (f.param(0), f.param(1), f.param(2));
    let (grow, go) = (f.block(), f.block());
    let h = call(&mut f, "rt_map_hash", vec![m, key]);
    let (used, cap, one, three) = (load(&mut f, m, USED), load(&mut f, m, CAP), k(&mut f, 1), k(&mut f, 3));
    let u1 = bin(&mut f, BinOp::Add, used, one);
    let load3 = bin(&mut f, BinOp::Mul, u1, three);
    let cap2 = bin(&mut f, BinOp::Shl, cap, one);
    let full = cmp(&mut f, Cond::G, load3, cap2);
    f.push(Branch(full, grow, go));
    f.switch_to(grow);
    f.push(Call(None, "rt_map_rebuild".into(), vec![m]));
    f.push(Jump(go));
    f.switch_to(go);
    let (used, ents) = (load(&mut f, m, USED), load(&mut f, m, ENTRIES));
    let e = entry(&mut f, ents, used);
    f.push(Store(e, 0, key));
    f.push(Store(e, 8, v));
    f.push(Store(e, 16, one));
    f.push(Call(None, "rt_map_place".into(), vec![m, h, used]));
    let (u1, len) = (bin(&mut f, BinOp::Add, used, one), load(&mut f, m, LEN));
    f.push(Store(m, USED, u1));
    let len1 = bin(&mut f, BinOp::Add, len, one);
    f.push(Store(m, LEN, len1));
    f.push(Ret(None));
    f.finish()
}

/// rt_map_remove(m, key) -> bool: whether key was there; its stored key and value are released.
fn rt_map_remove() -> Func {
    let mut f = FnBuilder::new("rt_map_remove", 2);
    let (m, key) = (f.param(0), f.param(1));
    let (found, none) = (f.block(), f.block());
    let sa = call(&mut f, "rt_map_find", vec![m, key]);
    f.push(Branch(sa, found, none));
    f.switch_to(found);
    let (s, one, m1, zero) = (load(&mut f, sa, 0), k(&mut f, 1), k(&mut f, -1), k(&mut f, 0));
    f.push(Store(sa, 0, m1));
    let ents = load(&mut f, m, ENTRIES);
    let n = bin(&mut f, BinOp::Sub, s, one);
    let e = entry(&mut f, ents, n);
    f.push(Store(e, 16, zero));
    let len = load(&mut f, m, LEN);
    let len1 = bin(&mut f, BinOp::Sub, len, one);
    f.push(Store(m, LEN, len1));
    let (flags, key, val) = (load(&mut f, m, FLAGS), load(&mut f, e, 0), load(&mut f, e, 8));
    dec_if(&mut f, flags, 1, key);
    dec_if(&mut f, flags, 2, val);
    f.push(Ret(Some(one)));
    f.switch_to(none);
    let zero = k(&mut f, 0);
    f.push(Ret(Some(zero)));
    f.finish()
}

fn rt_map_len() -> Func {
    let mut f = FnBuilder::new("rt_map_len", 1);
    let m = f.param(0);
    let n = load(&mut f, m, LEN);
    f.push(Ret(Some(n)));
    f.finish()
}

/// rt_map_clear(m): m swaps its contents with a new map, which is released.
fn rt_map_clear() -> Func {
    let mut f = FnBuilder::new("rt_map_clear", 1);
    let m = f.param(0);
    let flags = load(&mut f, m, FLAGS);
    let empty = call(&mut f, "rt_map_new", vec![flags]);
    for off in [LEN, USED, ENTRIES, INDEX, CAP] {
        let (a, b) = (load(&mut f, m, off), load(&mut f, empty, off));
        f.push(Store(m, off, b));
        f.push(Store(empty, off, a));
    }
    f.push(Call(None, "rt_dec".into(), vec![empty]));
    f.push(Ret(None));
    f.finish()
}

/// rt_map_keys(m) -> new list of the keys in insertion order, rt_map_values(m) of the values (refs inc'd): the word at
/// `at` of each entry; `bit` of the flags says whether they are refs.
fn rt_map_items(name: &str, bit: i64, at: i32) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let m = f.param(0);
    let (len, flags, bit) = (load(&mut f, m, LEN), load(&mut f, m, FLAGS), k(&mut f, bit));
    let refs = bin(&mut f, BinOp::And, flags, bit);
    let l = call(&mut f, "rt_list_new", vec![len, refs]);
    let (ents, used) = (load(&mut f, m, ENTRIES), load(&mut f, m, USED));
    each_live(&mut f, ents, used, |f, e| {
        let (inc, push) = (f.block(), f.block());
        let v = load(f, e, at);
        f.push(Branch(refs, inc, push));
        f.switch_to(inc);
        f.push(Call(None, "rt_inc".into(), vec![v]));
        f.push(Jump(push));
        f.switch_to(push);
        f.push(Call(None, "rt_list_push".into(), vec![l, v]));
    });
    f.push(Ret(Some(l)));
    f.finish()
}
