//! What codegen decides per function before it emits code: a cleaned-up copy of the IR, the order of its blocks,
//! and where every vreg lives.
//! Nothing in the IR can take the address of a vreg, and the IR is not SSA: a vreg may be written in several blocks.
use crate::ir::{Abi, BinOp, BlockId, Func, Inst, V};
use crate::x86::{Cond, Reg, Reg::*};

/// Where a vreg lives.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Loc {
    /// [rbp + n]
    Slot(i32),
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
    /// Bytes of frame below rbp.
    pub frame: i32,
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
        frame: 8 * (f.nvregs as i32 + saved.len() as i32),
        saved,
        f: f.clone(),
    }
}

pub fn plan(f: &Func) -> Plan {
    let mut f = f.clone();
    thread_jumps(&mut f);
    let (mut loc, uses) = fold(&mut f);
    let order = order(&mut f);
    let mut frame = 0;
    let mut slot = || { frame += 8; -frame };
    let saved = if f.abi == Abi::Win64 { vec![(Rsi, slot()), (Rdi, slot())] } else { vec![] };
    for v in 0..f.nvregs as usize {
        if loc[v] == Loc::None && uses[v] > 0 { loc[v] = Loc::Slot(slot()); }
    }
    Plan { f, order, loc, uses, frame, saved }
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
            let pure = matches!(i, Const(..) | Copy(..) | Bin(..) | Cmp(..) | FBin(..) | FCmp(..) | IntToF(..) | FNeg(..) | AddrFunc(..) | AddrData(..));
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
