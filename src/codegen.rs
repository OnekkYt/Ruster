//! IR -> x86-64. Every vreg lives in a stack slot; rax/rcx/rdx are scratch.
//! Calls: args pushed right-to-left, caller pops; callee reads arg i at [rbp+16+8i]; result in rax.
use crate::elf;
use crate::ir::{BinOp, FCond, FOp, Inst, Module, V};
use crate::x86::{Asm, Cond, Reg, Reg::*};
use std::collections::HashMap;

const SYS_ARGS: [Reg; 6] = [Rdi, Rsi, Rdx, R10, R8, R9];

fn slot(v: V) -> i32 { -8 * (v as i32 + 1) }

fn ld(a: &mut Asm, r: Reg, v: V) { a.load(r, Rbp, slot(v)) }
fn st(a: &mut Asm, v: V, r: Reg) { a.store(Rbp, slot(v), r) }

/// Patch sites: code offsets of rel32 fields awaiting a target.
struct Fixups {
    funcs: Vec<(usize, String)>,
    data: Vec<(usize, String)>,
}

pub fn compile(m: &Module, entry: &str) -> Vec<u8> {
    let mut a = Asm::new();
    let mut fx = Fixups { funcs: vec![], data: vec![] };
    let mut func_off: HashMap<&str, usize> = HashMap::new();
    for f in &m.funcs {
        assert!(func_off.insert(&f.name, a.code.len()).is_none(), "duplicate function `{}`", f.name);
        emit_func(&mut a, f, &mut fx);
    }
    let code_len = a.code.len();

    // rodata items 16-aligned, data items 8-aligned; sym -> offset within its section
    let mut rodata = Vec::new();
    let mut sym: HashMap<&str, (bool, u64)> = HashMap::new(); // (is_data, offset)
    for (n, bytes) in &m.rodata {
        rodata.resize(rodata.len().next_multiple_of(16), 0);
        assert!(sym.insert(n, (false, rodata.len() as u64)).is_none(), "duplicate symbol `{n}`");
        rodata.extend(bytes);
    }
    let mut data_size = 0u64;
    for (n, size) in &m.data {
        data_size = data_size.next_multiple_of(8);
        assert!(sym.insert(n, (true, data_size)).is_none(), "duplicate symbol `{n}`");
        data_size += size;
    }
    for (n, off, func) in &m.rodata_funcs {
        let at = sym[n.as_str()].1 as usize + off;
        let t = *func_off.get(func.as_str()).unwrap_or_else(|| panic!("unknown function `{func}`"));
        rodata[at..at + 8].copy_from_slice(&(elf::CODE_VADDR + t as u64).to_le_bytes()); // static ELF: fixed address
    }
    let ro_va = elf::rodata_vaddr(code_len);
    let data_va = elf::data_vaddr(code_len, rodata.len());

    for (at, name) in &fx.funcs {
        let t = *func_off.get(name.as_str()).unwrap_or_else(|| panic!("unknown function `{name}`"));
        a.patch_rel32(*at, t);
    }
    for (at, name) in &fx.data {
        let (is_data, off) = *sym.get(name.as_str()).unwrap_or_else(|| panic!("unknown symbol `{name}`"));
        let va = if is_data { data_va } else { ro_va } + off;
        a.patch_rel32(*at, (va - elf::CODE_VADDR) as usize);
    }
    let e = *func_off.get(entry).unwrap_or_else(|| panic!("unknown entry function `{entry}`"));
    elf::write_static(&a.code, &rodata, data_size, e)
}

fn emit_func(a: &mut Asm, f: &crate::ir::Func, fx: &mut Fixups) {
    a.push(Rbp);
    a.mov_rr(Rbp, Rsp);
    let mut frame = ((f.nvregs as i32 * 8) + 15) & !15;
    if frame > 4096 {
        // Probe each page top-down so a stack overflow faults in the guard page instead of skipping it.
        a.xor_rr(Rax, Rax);
        while frame > 4096 {
            a.sub_ri32(Rsp, 4096);
            a.store(Rsp, 0, Rax);
            frame -= 4096;
        }
    }
    a.sub_ri32(Rsp, frame);
    for (i, &p) in f.params.iter().enumerate() {
        a.load(Rax, Rbp, 16 + 8 * i as i32);
        st(a, p, Rax);
    }
    let mut block_off = vec![0usize; f.blocks.len()];
    let mut jumps: Vec<(usize, u32)> = vec![];
    for (bi, block) in f.blocks.iter().enumerate() {
        block_off[bi] = a.code.len();
        for inst in block {
            emit_inst(a, inst, fx, &mut jumps);
        }
    }
    for (at, b) in jumps {
        a.patch_rel32(at, block_off[b as usize]);
    }
}

fn emit_inst(a: &mut Asm, inst: &Inst, fx: &mut Fixups, jumps: &mut Vec<(usize, u32)>) {
    match inst {
        Inst::Const(d, k) => { a.mov_ri(Rax, *k); st(a, *d, Rax) }
        Inst::Copy(d, s) => { ld(a, Rax, *s); st(a, *d, Rax) }
        Inst::Bin(op, d, x, y) => {
            ld(a, Rax, *x);
            ld(a, Rcx, *y);
            match op {
                BinOp::Add => a.add_rr(Rax, Rcx),
                BinOp::Sub => a.sub_rr(Rax, Rcx),
                BinOp::Mul => a.imul_rr(Rax, Rcx),
                BinOp::And => a.and_rr(Rax, Rcx),
                BinOp::Or => a.or_rr(Rax, Rcx),
                BinOp::Xor => a.xor_rr(Rax, Rcx),
                BinOp::Shl => a.shl_cl(Rax),
                BinOp::Shr => a.shr_cl(Rax),
            }
            st(a, *d, Rax);
        }
        Inst::AddO(d, x, y, o) | Inst::SubO(d, x, y, o) | Inst::MulO(d, x, y, o) => {
            ld(a, Rax, *x);
            ld(a, Rcx, *y);
            match inst {
                Inst::AddO(..) => a.add_rr(Rax, Rcx),
                Inst::SubO(..) => a.sub_rr(Rax, Rcx),
                _ => a.imul_rr(Rax, Rcx),
            }
            jumps.push((a.jcc_rel32(Cond::O), *o)); 
            st(a, *d, Rax);
        }
        Inst::NegO(d, x, o) => {
            ld(a, Rax, *x);
            a.neg(Rax);
            jumps.push((a.jcc_rel32(Cond::O), *o));
            st(a, *d, Rax);
        }
        Inst::Div(d, x, y) | Inst::Rem(d, x, y) => {
            ld(a, Rax, *x);
            ld(a, Rcx, *y);
            a.cqo();
            a.idiv(Rcx);
            st(a, *d, if matches!(inst, Inst::Div(..)) { Rax } else { Rdx });
        }
        Inst::Cmp(c, d, x, y) => {
            ld(a, Rax, *x);
            ld(a, Rcx, *y);
            a.cmp_rr(Rax, Rcx);
            a.setcc(*c, Rax);
            st(a, *d, Rax);
        }
        Inst::FBin(op, d, x, y) => {
            ld(a, Rax, *x);
            a.movq_xr(0, Rax);
            ld(a, Rax, *y);
            a.movq_xr(1, Rax);
            match op {
                FOp::Add => a.addsd(0, 1),
                FOp::Sub => a.subsd(0, 1),
                FOp::Mul => a.mulsd(0, 1),
                FOp::Div => a.divsd(0, 1),
            }
            a.movq_rx(Rax, 0);
            st(a, *d, Rax);
        }
        Inst::FCmp(c, d, x, y) => {
            // ucomisd sets ZF=PF=CF=1 when unordered; `A`/`Ae` are false then, so < and <= swap operands.
            let (l, r) = if matches!(c, FCond::Lt | FCond::Le) { (*y, *x) } else { (*x, *y) };
            ld(a, Rax, l);
            a.movq_xr(0, Rax);
            ld(a, Rax, r);
            a.movq_xr(1, Rax);
            a.ucomisd(0, 1);
            match c {
                FCond::Eq => { a.setcc(Cond::E, Rax); a.setcc(Cond::Np, Rcx); a.and_rr(Rax, Rcx) }
                FCond::Ne => { a.setcc(Cond::Ne, Rax); a.setcc(Cond::P, Rcx); a.or_rr(Rax, Rcx) }
                FCond::Lt | FCond::Gt => a.setcc(Cond::A, Rax),
                FCond::Le | FCond::Ge => a.setcc(Cond::Ae, Rax),
            }
            st(a, *d, Rax);
        }
        Inst::IntToF(d, x) => {
            ld(a, Rax, *x);
            a.cvtsi2sd(0, Rax);
            a.movq_rx(Rax, 0);
            st(a, *d, Rax);
        }
        Inst::FToInt(d, x, bad) => {
            ld(a, Rax, *x);
            a.movq_xr(0, Rax);
            a.cvttsd2si(Rcx, 0);
            // cvttsd2si yields i64::MIN for NaN/out of range; that is right only for -2^63 itself.
            a.mov_ri(Rdx, i64::MIN);
            a.cmp_rr(Rcx, Rdx);
            let ok = a.jcc_rel32(Cond::Ne);
            a.mov_ri(Rdx, (-9223372036854775808f64).to_bits() as i64);
            a.cmp_rr(Rax, Rdx);
            jumps.push((a.jcc_rel32(Cond::Ne), *bad));
            a.patch_rel32(ok, a.code.len());
            st(a, *d, Rcx);
        }
        Inst::FNeg(d, x) => {
            ld(a, Rax, *x);
            a.mov_ri(Rcx, i64::MIN);
            a.xor_rr(Rax, Rcx);
            st(a, *d, Rax);
        }
        Inst::Load(d, b, off) => { ld(a, Rcx, *b); a.load(Rax, Rcx, *off); st(a, *d, Rax) }
        Inst::Load8(d, b, off) => { ld(a, Rcx, *b); a.load8(Rax, Rcx, *off); st(a, *d, Rax) }
        Inst::Store(b, off, s) => { ld(a, Rcx, *b); ld(a, Rax, *s); a.store(Rcx, *off, Rax) }
        Inst::Store8(b, off, s) => { ld(a, Rcx, *b); ld(a, Rax, *s); a.store8(Rcx, *off, Rax) }
        Inst::Call(d, name, args) => {
            push_args(a, args);
            fx.funcs.push((a.call_rel32(), name.clone()));
            finish_call(a, *d, args.len());
        }
        Inst::CallInd(d, f, args) => {
            push_args(a, args);
            ld(a, Rax, *f);
            a.call_reg(Rax);
            finish_call(a, *d, args.len());
        }
        Inst::AddrFunc(d, name) => { fx.funcs.push((a.lea_rip(Rax), name.clone())); st(a, *d, Rax) }
        Inst::AddrData(d, name) => { fx.data.push((a.lea_rip(Rax), name.clone())); st(a, *d, Rax) }
        Inst::Syscall(d, args) => {
            assert!((1..=7).contains(&args.len()), "syscall takes nr and at most 6 args");
            for (r, v) in SYS_ARGS.iter().zip(&args[1..]) { ld(a, *r, *v); }
            ld(a, Rax, args[0]);
            a.syscall();
            st(a, *d, Rax);
        }
        Inst::Jump(b) => jumps.push((a.jmp_rel32(), *b)),
        Inst::Trap => a.ud2(),
        Inst::Branch(c, t, e) => {
            ld(a, Rax, *c);
            a.test_rr(Rax, Rax);
            jumps.push((a.jcc_rel32(Cond::Ne), *t));
            jumps.push((a.jmp_rel32(), *e));
        }
        Inst::Ret(v) => {
            if let Some(v) = v { ld(a, Rax, *v); }
            a.leave();
            a.ret();
        }
    }
}

fn push_args(a: &mut Asm, args: &[V]) {
    for v in args.iter().rev() { ld(a, Rax, *v); a.push(Rax); }
}

fn finish_call(a: &mut Asm, d: Option<V>, n: usize) {
    if n > 0 { a.add_ri32(Rsp, 8 * n as i32); }
    if let Some(d) = d { st(a, d, Rax); }
}
