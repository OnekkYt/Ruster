//! What codegen decides per function before it emits code: a cleaned-up copy of the IR, the order of its blocks,
//! and where every vreg lives.
//! Nothing in the IR can take the address of a vreg, and the IR is not SSA: a vreg may be written in several blocks.
use crate::ir::{Abi, BinOp, BlockId, Func, Inst, V};
use crate::x86::{Cond, Reg, Reg::*};
use std::collections::BTreeMap;

/// Where a vreg lives.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Loc {
    /// [rbp + n]
    Slot(i32),
    /// its own register for as long as it is live; never rax, rcx or rdx, codegen's scratch registers
    Reg(Reg),
    /// an xmm register for as long as it is live; never xmm0 or xmm1, codegen's scratch registers
    Xmm(u8),
    /// never in memory: the instruction that defines the vreg is dropped and each use gets the constant
    Imm(i64),
    /// nothing reads it
    None,
}

pub struct Plan {
    pub f: Func,
    /// The blocks to emit, in this order; block 0 is first.
    pub order: Vec<BlockId>,
    pub loc: Vec<Loc>,
    /// Per vreg, how many instruction operands read it.
    pub uses: Vec<u32>,
    /// Per vreg: a checked operation writes it, but its old value is read where that operation jumps to on failure.
    pub keep_old: Vec<bool>,
    /// Bytes of frame below rbp.
    pub frame: i32,
    /// Nothing is addressed through rbp and rsp needs no reset: the function can leave both alone.
    pub frameless: bool,
    /// Callee-saved registers this function writes and the rbp offsets that keep them.
    pub saved: Vec<(Reg, i32)>,
}

/// Every vreg in its own stack slot and the blocks as they are: the simplest correct plan, kept to test the other against.
pub fn all_slots(f: &Func) -> Plan {
    let mut saved = vec![];
    if f.abi == Abi::Win64 { saved = vec![(Rsi, -8 * (f.nvregs as i32 + 1)), (Rdi, -8 * (f.nvregs as i32 + 2))]; }
    Plan {
        order: (0..f.blocks.len() as BlockId).collect(),
        loc: (0..f.nvregs as i32).map(|v| Loc::Slot(-8 * (v + 1))).collect(),
        uses: vec![],
        keep_old: vec![],
        frameless: false,
        frame: 8 * (f.nvregs as i32 + saved.len() as i32),
        saved,
        f: f.clone(),
    }
}

pub fn plan(f: &Func) -> Plan {
    let mut f = f.clone();
    thread_jumps(&mut f);
    drop_rc_pairs(&mut f);
    skip_copies(&mut f);
    let (mut loc, uses) = fold(&mut f);
    write_directly(&mut f, &uses);
    let order = order(&mut f);
    let live = Liveness::of(&mut f, &order, &uses, &loc);
    let mut saved = if f.abi == Abi::Win64 { vec![Rsi, Rdi] } else { vec![] }; // any internal callee may write these two
    assign(&mut f, &order, &live, &mut loc, &mut saved);
    let mut frame = 0;
    let mut slot = || { frame += 8; -frame };
    let saved: Vec<_> = saved.into_iter().map(|r| (r, slot())).collect();
    for v in 0..f.nvregs as usize {
        if loc[v] != Loc::None || uses[v] == 0 { continue }
        let pushed = f.params.iter().position(|&p| p as usize == v).filter(|&i| i >= ARGS.len() && f.abi == Abi::Internal);
        loc[v] = Loc::Slot(match pushed { Some(i) => 16 + 8 * (i - ARGS.len()) as i32, None => slot() }); // it can stay where it is
    }
    let frameless = frame == 0 && f.params.len() <= ARGS.len()
        && !f.blocks.iter().flatten().any(|i| matches!(i, Inst::CallImport(..) | Inst::CallSysV(..)));
    Plan { f, order, loc, uses, keep_old: live.keep_old, frameless, frame, saved }
}

/// Registers a call may change. (On Windows rsi and rdi survive one, but internal functions write them.)
pub const CALLER_SAVED: [Reg; 6] = [Rsi, Rdi, R8, R9, R10, R11];
/// Where the first arguments of internal calls go.
pub const ARGS: [Reg; 6] = CALLER_SAVED;
/// For floats, and changed by calls. Microsoft x64 wants xmm6 and up preserved, so nothing ever writes those.
pub const XMM: [u8; 4] = [2, 3, 4, 5];
/// Registers every function gives back as it got them, in all three conventions.
pub const CALLEE_SAVED: [Reg; 5] = [Rbx, R12, R13, R14, R15];

/// Instruction `i` (counted from 1 in emission order) reads at position 2i and writes at 2i + 1.
/// A vreg whose last read is at 2i can share its register with one first written at 2i + 1.
struct Liveness {
    /// Per vreg: first and last position where its value matters (first > last: never).
    range: Vec<(u32, u32)>,
    /// Not analysed (see `MAX_BITS`): has to live in memory.
    memory: Vec<bool>,
    keep_old: Vec<bool>,
}

/// Bits of liveness sets (vregs live between blocks x blocks) one function may use: 32 MiB. A single function of tens of
/// thousands of lines passes it; there, only vregs used within one block get registers.
const MAX_BITS: usize = 1 << 28;

impl Liveness {
    fn of(f: &mut Func, order: &[BlockId], uses: &[u32], loc: &[Loc]) -> Liveness {
        let n = f.nvregs as usize;
        const NONE: u32 = u32::MAX;
        // Give a number to each vreg that can be live where a block starts.
        let (mut home, mut num, mut globals) = (vec![NONE; n], vec![NONE; n], 0u32);
        // (Constants have a place already; nothing defines them any more.)
        let mut global = |v: V| if num[v as usize] == NONE && loc[v as usize] == Loc::None { num[v as usize] = globals; globals += 1; };
        for &p in &f.params { if uses[p as usize] > 0 { global(p) } }
        for &b in order {
            for i in &f.blocks[b as usize] {
                i.uses(|v| if home[v as usize] != b { global(v) });
                if let Some(d) = i.def() {
                    if home[d as usize] == NONE { home[d as usize] = b } else if home[d as usize] != b { global(d) }
                }
            }
        }
        let mut l = Liveness { range: vec![(NONE, 0); n], memory: vec![false; n], keep_old: vec![false; n] };
        let words = (globals as usize).div_ceil(64);
        let analysed = words * 64 * f.blocks.len() <= MAX_BITS;
        if !analysed {
            for v in 0..n { l.memory[v] = num[v] != NONE; }
        }
        let words = if analysed { words } else { 0 };
        // Per block: the numbers read before a write, those written, and those live at its start.
        let size = words * f.blocks.len();
        let (mut read, mut written, mut live) = (vec![0u64; size], vec![0u64; size], vec![0u64; size]);
        let row = |b: BlockId| b as usize * words..(b as usize + 1) * words;
        let bit = |v: V| Some(num[v as usize]).filter(|&g| g != NONE && words > 0).map(|g| (g as usize / 64, 1u64 << (g % 64)));
        for &b in order {
            let (read, written) = (&mut read[row(b)], &mut written[row(b)]);
            for i in &f.blocks[b as usize] {
                i.uses(|v| if let Some((w, m)) = bit(v) { if written[w] & m == 0 { read[w] |= m } });
                if let Some((w, m)) = i.def().and_then(bit) { written[w] |= m }
            }
        }
        // (block, target, leaves from the middle of the block)
        let mut edges: Vec<Vec<(BlockId, bool)>> = vec![vec![]; f.blocks.len()];
        for &b in order {
            let last = f.blocks[b as usize].len() - 1;
            edges[b as usize] = f.blocks[b as usize].iter_mut().enumerate().flat_map(|(k, i)| i.targets().into_iter().map(move |t| (*t, k < last))).collect();
        }
        let mut changed = words > 0;
        while changed {
            changed = false;
            for &b in order.iter().rev() {
                for w in 0..words {
                    let at = |b: BlockId| b as usize * words + w;
                    let (mut out, mut mid) = (0, 0);
                    // What a jump from the middle needs counts as needed since the block's start: simple, and never too little.
                    for &(t, m) in &edges[b as usize] { if m { mid |= live[at(t)] } else { out |= live[at(t)] } }
                    let new = read[at(b)] | (out & !written[at(b)]) | mid;
                    if new != live[at(b)] { live[at(b)] = new; changed = true; }
                }
            }
        }
        let vregs: Vec<V> = { let mut x = vec![0; globals as usize]; for v in 0..n { if num[v] != NONE { x[num[v] as usize] = v as V } } x };
        let mut at = 1; // instruction number
        let mut extend = |v: V, p: u32| { let r = &mut l.range[v as usize]; r.0 = r.0.min(p); r.1 = r.1.max(p); };
        let live_at = |b: BlockId, f: &mut dyn FnMut(V)| for (w, bits) in live[row(b)].iter().enumerate() {
            let mut bits = *bits;
            while bits != 0 { f(vregs[w * 64 + bits.trailing_zeros() as usize]); bits &= bits - 1; }
        };
        for &p in &f.params { if uses[p as usize] > 0 { extend(p, 0) } }
        for &b in order {
            live_at(b, &mut |v| extend(v, 2 * at));
            for i in &mut f.blocks[b as usize] {
                i.uses(|v| extend(v, 2 * at));
                if let Some(d) = i.def() { extend(d, 2 * at + 1); }
                let d = i.def();
                for t in i.targets() {
                    // still needed after the write at 2 * at + 1, which the jump skips
                    live_at(*t, &mut |v| { extend(v, 2 * at + 2); if d == Some(v) { l.keep_old[v as usize] = true } });
                }
                at += 1;
            }
        }
        l
    }
}

/// Does the instruction change the caller-saved registers?
fn clobbers(i: &Inst) -> bool {
    matches!(i, Inst::Call(..) | Inst::CallInd(..) | Inst::CallImport(..) | Inst::CallSysV(..) | Inst::Syscall(..) | Inst::LinuxClone(..))
}

/// Estimated runs of each block per run of the function: 8 per loop level, half for each side of a branch, 0 if cold.
fn frequency(f: &mut Func, order: &[BlockId]) -> Vec<f32> {
    let mut idx = vec![usize::MAX; f.blocks.len()];
    for (k, &b) in order.iter().enumerate() { idx[b as usize] = k; }
    let last: Vec<Vec<BlockId>> = order.iter().map(|&b| f.blocks[b as usize].last_mut().map_or(vec![], |i| i.targets().into_iter().map(|t| *t).collect())).collect();
    // A jump back from k to h makes h..=k a loop.
    let mut end = vec![0; order.len()];
    for (k, ts) in last.iter().enumerate() { for t in ts { let h = idx[*t as usize]; if h <= k { end[h] = k + 1; } } }
    let mut delta = vec![0i32; order.len() + 1];
    for (h, &e) in end.iter().enumerate().filter(|(_, e)| **e > 0) { delta[h] += 1; delta[e] -= 1; }
    let mut sum = 0;
    let depth: Vec<i32> = delta.iter().map(|d| { sum += d; sum }).collect();
    let (mut p, mut freq) = (vec![0f32; order.len()], vec![0f32; f.blocks.len()]);
    p[0] = 1.0;
    for (k, ts) in last.iter().enumerate() {
        let b = order[k];
        if cold(f, b) { continue }
        p[k] = p[k].min(1.0);
        freq[b as usize] = p[k] * (1u32 << (3 * depth[k].min(8))) as f32;
        let splits = ts.len() == 2 && ts.iter().all(|&t| !cold(f, t) && depth[idx[t as usize]] >= depth[k]);
        for t in ts { let t = idx[*t as usize]; if t > k { p[t] += if splits { p[k] / 2.0 } else { p[k] } } }
    }
    freq
}

/// Give registers to the vregs that are read and written most, as long as nothing else live at the same time has them.
fn assign(f: &mut Func, order: &[BlockId], live: &Liveness, loc: &mut [Loc], saved: &mut Vec<Reg>) {
    let freq = frequency(f, order);
    let n = f.nvregs as usize;
    // Registers that would save a move: that of another vreg, or the one an argument travels in.
    let (mut weight, mut hint, mut arg) = (vec![0f32; n], vec![V::MAX; n], vec![None; n]);
    let mut float = vec![false; n]; // is computed or used as a float, and never as anything else
    let mut int = vec![false; n];
    let (mut calls, mut at) = (vec![], 1u32);
    if f.abi == Abi::Internal { for (&p, r) in f.params.iter().zip(ARGS) { arg[p as usize] = Some(r) } }
    for &b in order {
        let w = freq[b as usize];
        for i in &f.blocks[b as usize] {
            i.uses(|v| weight[v as usize] += w);
            if let Some(d) = i.def() { weight[d as usize] += w; }
            match i {
                Inst::FBin(..) | Inst::FCmp(..) | Inst::IntToF(..) | Inst::FSqrt(..) => {
                    if !matches!(i, Inst::IntToF(..)) { i.uses(|v| float[v as usize] = true); }
                    if !matches!(i, Inst::FCmp(..)) { float[i.def().unwrap() as usize] = true; }
                }
                Inst::Const(..) | Inst::Copy(..) | Inst::Load(..) | Inst::Store(..) => {} // work with either; an address is no float
                _ => { i.uses(|v| int[v as usize] = true); if let Some(d) = i.def() { int[d as usize] = true } }
            }
            match *i {
                Inst::Copy(d, s) => { hint[d as usize] = s; hint[s as usize] = d; }
                Inst::Bin(_, d, x, _) | Inst::FBin(_, d, x, _) | Inst::AddO(d, x, ..) | Inst::SubO(d, x, ..) | Inst::MulO(d, x, ..) =>
                    if hint[d as usize] == V::MAX { hint[d as usize] = x; },
                Inst::Call(_, _, ref args) | Inst::CallInd(_, _, ref args) => for (&v, r) in args.iter().zip(ARGS) { arg[v as usize] = Some(r) },
                _ => {}
            }
            if clobbers(i) { calls.push(at); }
            at += 1;
        }
    }
    if f.abi == Abi::Internal { for &p in f.params.iter().skip(ARGS.len()) { weight[p as usize] -= 1.0; } } // has to be loaded
    let mut by_weight: Vec<V> = (0..n as V).filter(|&v| {
        let (s, e) = live.range[v as usize];
        s <= e && weight[v as usize] >= 0.0 && loc[v as usize] == Loc::None && !live.memory[v as usize]
    }).collect();
    by_weight.sort_by(|&a, &b| weight[b as usize].total_cmp(&weight[a as usize]));
    let mut taken: Vec<BTreeMap<u32, u32>> = vec![BTreeMap::new(); 16]; // per register: start -> end of the ranges that have it
    let mut floats = taken.clone();
    for v in by_weight {
        let (s, e) = live.range[v as usize];
        // the first call whose result is written after `s`
        let across = calls.get(calls.partition_point(|&i| 2 * i + 1 <= s)).is_some_and(|&i| 2 * i + 1 < e);
        if float[v as usize] && !int[v as usize] && !across {
            let own = |l: &Loc| match l { Loc::Xmm(x) => Some(*x), _ => None };
            let hinted = loc.get(hint[v as usize] as usize).and_then(own);
            let free = |x: &u8| floats[*x as usize].range(..=e).next_back().is_none_or(|(_, &end)| end < s);
            if let Some(x) = hinted.into_iter().chain(XMM).find(free) {
                loc[v as usize] = Loc::Xmm(x);
                floats[x as usize].insert(s, e);
                continue;
            }
        }
        let free = |r: Reg| taken[r as usize].range(..=e).next_back().is_none_or(|(_, &end)| end < s);
        let usable = |r: &Reg| {
            // Another callee-saved register costs a store and a load in every call, also in those that leave early.
            free(*r) && if CALLEE_SAVED.contains(r) { saved.contains(r) || weight[v as usize] > 4.0 } else { !across }
        };
        let hinted = loc.get(hint[v as usize] as usize).and_then(|l| match l { Loc::Reg(r) => Some(*r), _ => None });
        let Some(r) = hinted.into_iter().chain(arg[v as usize]).chain(CALLER_SAVED).chain(CALLEE_SAVED).find(usable) else { continue };
        loc[v as usize] = Loc::Reg(r);
        taken[r as usize].insert(s, e);
        if CALLEE_SAVED.contains(&r) && !saved.contains(&r) { saved.push(r); }
    }
}

/// A block that never leaves: it ends in a call that does not return (`Jump` to itself) or in `Trap`.
fn cold(f: &Func, b: BlockId) -> bool {
    match f.blocks[b as usize].last() {
        Some(Inst::Jump(t)) => *t == b,
        Some(Inst::Trap) => true,
        _ => false,
    }
}

/// Reachable blocks in reverse postorder, the first target of a branch right after it where possible; cold blocks last.
fn order(f: &mut Func) -> Vec<BlockId> {
    let succs: Vec<Vec<BlockId>> =
        f.blocks.iter_mut().map(|b| b.iter_mut().flat_map(|i| i.targets().into_iter().map(|t| *t)).collect()).collect();
    let mut seen = vec![false; f.blocks.len()];
    let (mut post, mut stack) = (vec![], vec![(0 as BlockId, succs[0].len())]);
    seen[0] = true;
    while let Some((b, left)) = stack.last_mut() {
        if *left == 0 {
            post.push(*b);
            stack.pop();
            continue;
        }
        *left -= 1;
        let s = succs[*b as usize][*left];
        if !std::mem::replace(&mut seen[s as usize], true) { stack.push((s, succs[s as usize].len())); }
    }
    post.reverse();
    post.sort_by_key(|&b| b != 0 && cold(f, b));
    post
}

/// Make jumps skip what they would only pass through: blocks that hold nothing but a jump, and the second test of an
/// `and`/`or` whose first operand already decided it (`r = a; if a: goto rhs else goto end`, `end: if r ...`).
fn thread_jumps(f: &mut Func) {
    use Inst::*;
    let only_jump: Vec<Option<BlockId>> =
        f.blocks.iter().enumerate().map(|(b, i)| match i[..] { [Jump(t)] if t != b as BlockId => Some(t), _ => None }).collect();
    let retest: Vec<Option<(V, BlockId, BlockId)>> =
        f.blocks.iter().map(|i| match i[..] { [Branch(r, t, e)] => Some((r, t, e)), _ => None }).collect();
    for b in &mut f.blocks {
        for t in b.iter_mut().flat_map(|i| i.targets()) {
            for _ in 0..8 { // enough for nested ifs that end together; a cycle of empty blocks must not hang
                match only_jump[*t as usize] { Some(n) => *t = n, None => break }
            }
        }
        // `r` is a copy of the vreg `a` when the block ends
        let (n, a) = (b.len(), |r: V, i: Option<&Inst>| match i { Some(Copy(d, s)) if *d == r => Some(*s), _ => None });
        match b.last().cloned() {
            Some(Jump(t)) => if let Some((r, yes, no)) = retest[t as usize] {
                let c = a(r, b[..n - 1].last()).unwrap_or(r);
                b[n - 1] = Branch(c, yes, no);
            },
            Some(Branch(c, mut yes, mut no)) => {
                if let Some((r, y, _)) = retest[yes as usize] { if r == c || a(r, b[..n - 1].last()) == Some(c) { yes = y; } }
                if let Some((r, _, z)) = retest[no as usize] { if r == c || a(r, b[..n - 1].last()) == Some(c) { no = z; } }
                b[n - 1] = Branch(c, yes, no);
            }
            _ => {}
        }
    }
}

/// A read of `p.x` or `xs[i]` takes a reference to the object and gives it back. When nothing in between can release
/// anything, the count ends where it was and the object cannot die meanwhile, so neither call is needed.
fn drop_rc_pairs(f: &mut Func) {
    use Inst::*;
    /// Runtime functions that change no count and call nothing that does.
    const NO_RC: [&str; 6] = ["rt_list_get", "rt_list_set", "rt_list_push", "rt_list_len", "rt_str_len", "rt_str_eq"];
    let cold: Vec<bool> = (0..f.blocks.len()).map(|b| cold(f, b as BlockId)).collect();
    for b in &mut f.blocks {
        let (mut open, mut drop): (Vec<(V, usize)>, _) = (vec![], vec![false; b.len()]); // rt_inc calls waiting for their rt_dec
        for (k, i) in b.iter_mut().enumerate() {
            if let Some(d) = i.def() { open.retain(|o| o.0 != d) }
            match i {
                Call(_, n, a) if n == "rt_inc" => open.push((a[0], k)),
                Call(_, n, a) if n == "rt_dec" => match open.iter().rposition(|o| o.0 == a[0]) {
                    Some(o) => { drop[open.remove(o).1] = true; drop[k] = true; }
                    None => open.clear(),
                },
                Call(_, n, _) if NO_RC.contains(&n.as_str()) => {}
                Call(..) | CallInd(..) | CallImport(..) | CallSysV(..) | Syscall(..) | LinuxClone(..) => open.clear(),
                // an object pointer never leaves by one of these; a jump to a panic ends the program
                _ => if i.targets().iter().any(|t| !cold[**t as usize]) { open.clear() },
            }
        }
        let mut k = 0;
        b.retain(|_| { k += 1; !drop[k - 1] });
    }
}

/// Within a block, read the original instead of a copy for as long as neither changes.
fn skip_copies(f: &mut Func) {
    for b in &mut f.blocks {
        let mut copies: Vec<(V, V)> = vec![];
        for i in b {
            i.uses_mut(|v| if let Some(c) = copies.iter().find(|c| c.0 == *v) { *v = c.1 });
            if let Some(d) = i.def() { copies.retain(|c| c.0 != d && c.1 != d) }
            if let Inst::Copy(d, s) = *i {
                if copies.len() == 16 { copies.remove(0); } // keeps long blocks linear
                if d != s { copies.push((d, s)) }
            }
        }
    }
}

/// `t = x op y; d = t`, with no other reader of `t`, becomes `d = x op y`.
fn write_directly(f: &mut Func, uses: &[u32]) {
    for b in &mut f.blocks {
        for k in 1..b.len() {
            let Inst::Copy(d, t) = b[k] else { continue };
            if uses[t as usize] == 1 && b[k - 1].def() == Some(t) {
                *b[k - 1].def_mut().unwrap() = d;
                b[k] = Inst::Copy(d, d); // nothing
            }
        }
        b.retain(|i| !matches!(i, Inst::Copy(d, s) if d == s));
    }
}

/// Compute what is known, then drop pure instructions nobody reads. Returns the constants and the read counts.
/// A vreg is a constant if its only definition is one. (Reading it on a path without that definition would be
/// reading an uninitialised vreg, which may hold anything.)
fn fold(f: &mut Func) -> (Vec<Loc>, Vec<u32>) {
    use Inst::*;
    let mut defs = vec![0u32; f.nvregs as usize];
    for &p in &f.params { defs[p as usize] += 1; }
    for d in f.blocks.iter().flatten().filter_map(|i| i.def()) { defs[d as usize] += 1; }
    let mut loc = vec![Loc::None; f.nvregs as usize];
    // In this order a definition comes before what it dominates.
    for b in order(f) {
        for i in &mut f.blocks[b as usize] {
            let c = |v: V| match loc[v as usize] { Loc::Imm(k) => Some(k), _ => None };
            let known = match *i {
                Const(_, k) => Some(k),
                Copy(_, x) => c(x),
                Bin(op, _, x, y) => match (c(x), c(y)) {
                    (Some(x), Some(y)) => Some(match op {
                        BinOp::Add => x.wrapping_add(y),
                        BinOp::Sub => x.wrapping_sub(y),
                        BinOp::Mul => x.wrapping_mul(y),
                        BinOp::And => x & y,
                        BinOp::Or => x | y,
                        BinOp::Xor => x ^ y,
                        BinOp::Shl => x.wrapping_shl(y as u32), // the count is taken mod 64, as `shl r, cl` does
                        BinOp::Shr => (x as u64).wrapping_shr(y as u32) as i64,
                    }),
                    (Some(0), _) | (_, Some(0)) if op == BinOp::And => Some(0),
                    _ => None,
                },
                AddO(_, x, y, _) => c(x).zip(c(y)).and_then(|(x, y)| x.checked_add(y)),
                SubO(_, x, y, _) => c(x).zip(c(y)).and_then(|(x, y)| x.checked_sub(y)),
                MulO(_, x, y, _) => c(x).zip(c(y)).and_then(|(x, y)| x.checked_mul(y)),
                NegO(_, x, _) => c(x).and_then(i64::checked_neg),
                Cmp(cond, _, x, y) => c(x).zip(c(y)).and_then(|(x, y)| Some(match cond {
                    Cond::E => x == y,
                    Cond::Ne => x != y,
                    Cond::L => x < y,
                    Cond::Le => x <= y,
                    Cond::G => x > y,
                    Cond::Ge => x >= y,
                    _ => return None,
                } as i64)),
                Branch(x, t, e) => {
                    if let Some(k) = c(x) { *i = Jump(if k != 0 { t } else { e }); }
                    None
                }
                _ => None,
            };
            if let (Some(k), Some(d)) = (known, i.def()) {
                if defs[d as usize] == 1 { loc[d as usize] = Loc::Imm(k); }
                *i = Const(d, k);
            }
        }
    }
    let live = order(f); // folded branches may have cut blocks off
    let mut keep = vec![false; f.blocks.len()];
    for &b in &live { keep[b as usize] = true; }
    for (b, _) in keep.iter().enumerate().filter(|(_, k)| !**k) { f.blocks[b].clear(); }
    let mut uses = vec![0u32; f.nvregs as usize];
    for i in f.blocks.iter().flatten() { i.uses(|v| uses[v as usize] += 1); }
    // Backwards, so that a dropped instruction's operands can go too.
    for &b in live.iter().rev() {
        let mut kept = vec![];
        for i in std::mem::take(&mut f.blocks[b as usize]).into_iter().rev() {
            let pure = matches!(i, Const(..) | Copy(..) | Bin(..) | Cmp(..) | FBin(..) | FCmp(..) | IntToF(..) | FSqrt(..) | MulHi(..) | FNeg(..) | AddrFunc(..) | AddrData(..));
            match i.def() {
                Some(d) if pure && (uses[d as usize] == 0 || matches!(loc[d as usize], Loc::Imm(_))) => i.uses(|v| uses[v as usize] -= 1),
                _ => kept.push(i),
            }
        }
        kept.reverse();
        f.blocks[b as usize] = kept;
    }
    (loc, uses)
}

/// (m, s) such that for every i64 x, x / d is the high 64 bits of x * m, shifted right by s, plus 1 if negative
/// (after adding or subtracting x if m does not fit; see `div_by` in codegen). |d| >= 2.
/// Hacker's Delight, 10-1: the smallest p >= 64 with 2^p > nc * (|d| - 2^p mod |d|), nc being the largest x with x mod |d| = |d| - 1.
pub fn magic(d: i64) -> (i64, u8) {
    let ad = d.unsigned_abs() as u128;
    let t = (1u128 << 63) + (d < 0) as u128;
    let nc = t - 1 - t % ad;
    let p = (64..128).find(|&p| (1u128 << p) > nc * (ad - (1u128 << p) % ad)).expect("p <= 126 for 64-bit divisors");
    let m = ((1u128 << p) + ad - (1u128 << p) % ad) / ad;
    ((if d < 0 { (m as i64).wrapping_neg() } else { m as i64 }), (p - 64) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_divides() {
        let mut seed = 1u64;
        let mut rnd = || { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (seed >> 1) as i64 ^ (seed >> 40) as i64 };
        assert_eq!([magic(7), magic(3), magic(-5), magic(10)], [(0x4924924924924925, 1), (0x5555555555555556, 0), (-0x6666666666666667, 1), (0x6666666666666667, 2)]);
        let ds = (2..300).chain([625, 1000, 641, 65536, 1 << 30, i32::MAX as i64, i32::MIN as i64]).flat_map(|d| [d, -d]);
        for d in ds.filter(|d| i32::try_from(*d).is_ok()) {
            let (m, s) = magic(d);
            let near = [0, 1, d, d - 1, d + 1, i64::MAX / d * d, i64::MIN / d * d].into_iter().flat_map(|x: i64| [x, x.wrapping_neg(), x.wrapping_add(1), x.wrapping_sub(1)]);
            for x in near.chain([i64::MIN, i64::MIN + 1, i64::MAX, i64::MAX - 1]).chain((0..200).map(|i| rnd() >> (i % 64))).collect::<Vec<_>>() {
                let mut h = ((x as i128 * m as i128) >> 64) as i64;
                if d > 0 && m < 0 { h = h.wrapping_add(x) }
                if d < 0 && m > 0 { h = h.wrapping_sub(x) }
                h >>= s;
                assert_eq!(h + (h < 0) as i64, x / d, "{x} / {d}");
            }
        }
    }

    /// Follow every path through the plan's blocks, tracking which vreg's value each register holds, and complain when
    /// an instruction reads a vreg whose register holds something else. Shares nothing with `Liveness` and `assign`.
    fn check(p: &Plan) {
        type State = [Option<V>; 24]; // xmm registers from 16 on
        let name = &p.f.name;
        let reg = |v: V| match p.loc[v as usize] { Loc::Reg(r) => Some(r as usize), Loc::Xmm(x) => Some(16 + x as usize), _ => None };
        for v in 0..p.f.nvregs {
            if let Loc::Xmm(x) = p.loc[v as usize] { assert!(XMM.contains(&x)); }
            let Loc::Reg(r) = p.loc[v as usize] else { continue };
            assert!(CALLER_SAVED.contains(&r) || p.saved.iter().any(|(s, _)| *s == r), "{name}: v{v} in unsaved {r:?}");
        }
        let mut slots: Vec<i32> = p.loc.iter().filter_map(|l| match l { Loc::Slot(n) => Some(*n), _ => None }).chain(p.saved.iter().map(|s| s.1)).collect();
        slots.sort();
        assert!(slots.windows(2).all(|w| w[0] != w[1]), "{name}: two values share a slot");
        assert!(slots.first().is_none_or(|&n| n >= -p.frame), "{name}: a slot below the frame");

        let mut entry: State = [None; 24];
        for &v in &p.f.params {
            let Some(r) = reg(v) else { continue };
            assert!(entry[r].replace(v).is_none(), "{name}: two params in register {r}");
        }
        let mut at: Vec<Option<State>> = vec![None; p.f.blocks.len()];
        at[0] = Some(entry);
        let mut todo = vec![0 as BlockId];
        while let Some(b) = todo.pop() {
            let mut s = at[b as usize].unwrap();
            for i in &p.f.blocks[b as usize] {
                i.uses(|v| if let Some(r) = reg(v) {
                    assert_eq!(s[r], Some(v), "{name}: block {b}: {i:?} reads v{v} from register {r}");
                });
                if clobbers(i) { for r in CALLER_SAVED.map(|r| r as usize).into_iter().chain(18..24) { s[r] = None } }
                let (d, mut left) = (i.def(), s);
                if let Some(d) = d {
                    // A checked operation may work in its result's register before it jumps.
                    if let Some(r) = reg(d) { s[r] = Some(d); if !p.keep_old[d as usize] { left[r] = None } }
                }
                for t in i.clone().targets() {
                    let old = at[*t as usize];
                    let new = match old { None => left, Some(o) => std::array::from_fn(|r| o[r].filter(|_| o[r] == left[r])) };
                    if old != Some(new) { at[*t as usize] = Some(new); todo.push(*t) }
                }
            }
        }
    }

    /// The checker above on every function of every test program, for both targets, with and without --leak-check.
    #[test]
    fn registers_hold_what_is_read() {
        use crate::{codegen::Target, lower, modules, types};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let (mut dirs, mut files, mut funcs, mut in_regs) = (vec![root.join("tests"), root.join("tools/winpack")], vec![], 0, 0);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
                if e.is_dir() { dirs.push(e) } else if e.extension().is_some_and(|x| x == "rus") { files.push(e) }
            }
        }
        for path in files {
            let Ok((mut prog, names, mut fixes, autofix, _)) = modules::load(&path) else { continue };
            if types::check_with_autofix(&mut prog, &autofix, &mut fixes).is_err() { continue }
            for (target, leak) in [(Target::Linux, false), (Target::Linux, true), (Target::Windows, false), (Target::Windows, true)] {
                for f in &lower::lower(&prog, &names, leak, target).funcs {
                    let p = plan(f);
                    check(&p);
                    funcs += 1;
                    in_regs += p.loc.iter().filter(|l| matches!(l, Loc::Reg(_) | Loc::Xmm(_))).count();
                }
            }
        }
        assert!(funcs > 10_000 && in_regs > 100_000, "only {funcs} functions with {in_regs} vregs in registers checked");
    }
}
