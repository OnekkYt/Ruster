//! IR -> x86-64. Every vreg lives in a stack slot; rax/rcx/rdx are scratch.
//! Calls: args pushed right-to-left, caller pops; callee reads arg i at [rbp+16+8i]; result in rax.
//! `CallImport`/`Abi::Win64` follow Microsoft x64; `CallSysV`/`Abi::SysV` follow System V AMD64.
use crate::{elf, pe};
use crate::ir::{Abi, BinOp, FCond, FOp, Inst, Module, V};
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
    imports: Vec<(usize, &'static str, &'static str)>,
    sysv_imports: Vec<(usize, &'static str, &'static str)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target { Linux, Windows }

/// Machine code before layout. Calls between functions are resolved; `data`, `imports`, and `sysv_imports` are the
/// rip-relative disp32 sites still awaiting the address of a rodata/data symbol or of the IAT/GOT slot of (lib, symbol).
pub struct Code {
    pub code: Vec<u8>,
    pub func_off: HashMap<String, usize>,
    pub data: Vec<(usize, String)>,
    pub imports: Vec<(usize, &'static str, &'static str)>,
    pub sysv_imports: Vec<(usize, &'static str, &'static str)>,
}

pub fn generate(m: &Module) -> Code {
    let mut a = Asm::new();
    let mut fx = Fixups { funcs: vec![], data: vec![], imports: vec![], sysv_imports: vec![] };
    let mut func_off: HashMap<String, usize> = HashMap::new();
    let win64: Vec<&str> = m.funcs.iter().filter(|f| f.abi == Abi::Win64).map(|f| f.name.as_str()).collect();
    let sysv: Vec<&str> = m.funcs.iter().filter(|f| f.abi == Abi::SysV).map(|f| f.name.as_str()).collect();
    for inst in m.funcs.iter().flat_map(|f| f.blocks.iter().flatten()) {
        if let Inst::Call(_, n, _) = inst {
            assert!(!win64.contains(&n.as_str()), "internal call to Win64 function `{n}` (compiler bug)");
            assert!(!sysv.contains(&n.as_str()), "internal call to SysV function `{n}` (compiler bug)");
        }
    }
    for f in &m.funcs {
        assert!(func_off.insert(f.name.clone(), a.code.len()).is_none(), "duplicate function `{}`", f.name);
        emit_func(&mut a, f, &mut fx);
    }
    for (at, name) in &fx.funcs {
        let t = *func_off.get(name.as_str()).unwrap_or_else(|| panic!("unknown function `{name}`"));
        a.patch_rel32(*at, t);
    }
    Code { code: a.code, func_off, data: fx.data, imports: fx.imports, sysv_imports: fx.sysv_imports }
}

/// A console program (see `compile_image`).
pub fn compile(m: &Module, entry: &str, target: Target) -> Vec<u8> { compile_image(m, entry, target, false) }

/// `gui`: on Windows, a GUI image (subsystem 2 and the manifest); on Linux, a dynamic ELF for programs that use `ui`.
pub fn compile_image(m: &Module, entry: &str, target: Target, gui: bool) -> Vec<u8> {
    let Code { code, func_off, data, imports, mut sysv_imports } = generate(m);
    let mut a = Asm { code };
    let main_off = *func_off.get(entry).unwrap_or_else(|| panic!("unknown entry function `{entry}`"));
    let entry_off = if target == Target::Linux && gui {
        let ef = m.funcs.iter().find(|f| f.name == entry).unwrap();
        assert_eq!(ef.abi, Abi::SysV, "dynamic Linux entry `{entry}` must use Abi::SysV (compiler bug)");
        let start = a.code.len();
        a.xor_rr(Rbp, Rbp);
        a.mov_rr(R9, Rdx);
        a.pop(Rsi);
        a.mov_rr(Rdx, Rsp);
        a.and_ri32(Rsp, -16);
        a.push(Rax);
        a.push(Rsp);
        a.xor_rr(R8, R8);
        a.xor_rr(Rcx, Rcx);
        let main_at = a.lea_rip(Rdi);
        a.patch_rel32(main_at, main_off);
        sysv_imports.push((a.call_rip_mem(), "libc.so.6", "__libc_start_main"));
        a.ud2();
        start
    } else if m.funcs.iter().any(|f| f.name == entry && f.abi == Abi::SysV) {
        // Static Linux: the kernel leaves argc and then argv on the stack; hand them over like main(argc, argv).
        let start = a.code.len();
        a.pop(Rdi);
        a.mov_rr(Rsi, Rsp);
        let main_at = a.call_rel32();
        a.patch_rel32(main_at, main_off);
        a.ud2();
        start
    } else {
        main_off
    };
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
    // DLLs and their symbols in first-use order
    let mut dlls: Vec<(&str, Vec<&str>)> = vec![];
    for &(_, dll, s) in &imports {
        match dlls.iter_mut().find(|(d, _)| *d == dll) {
            Some((_, syms)) => if !syms.contains(&s) { syms.push(s) },
            None => dlls.push((dll, vec![s])),
        }
    }
    // Dynamic Linux libraries and symbols in first-use order
    let mut libs: Vec<&str> = vec![];
    let mut syms: Vec<&str> = vec![];
    for &(_, lib, s) in &sysv_imports {
        if !libs.contains(&lib) { libs.push(lib); }
        if !syms.contains(&s) { syms.push(s); }
    }
    let has_static_linux_only = m.funcs.iter().flat_map(|f| f.blocks.iter().flatten())
        .any(|i| matches!(i, Inst::TlsFs0(_) | Inst::LinuxClone(..)));
    // Both images load at a fixed address, so absolute and rip-relative targets come from the same VAs.
    let (code_va, ro_va, data_va, dl, pl) = match target {
        Target::Linux => {
            assert!(imports.is_empty(), "CallImport on the Linux target (compiler bug)");
            assert!(gui || sysv_imports.is_empty(), "CallSysV on a static Linux image (compiler bug)");
            assert!(!gui || !has_static_linux_only, "TlsFs0/LinuxClone are only valid on static Linux (compiler bug)");
            if gui {
                let dl = elf::dynamic_layout(code_len, rodata.len(), &libs, &syms);
                (elf::CODE_VADDR, dl.rodata_vaddr, dl.data_vaddr, Some(dl), None)
            } else {
                (elf::CODE_VADDR, elf::rodata_vaddr(code_len), elf::data_vaddr(code_len, rodata.len()), None, None)
            }
        }
        Target::Windows => {
            assert!(sysv_imports.is_empty(), "CallSysV on the Windows target (compiler bug)");
            assert!(!has_static_linux_only, "TlsFs0/LinuxClone are only valid on static Linux (compiler bug)");
            let syscall = m.funcs.iter().flat_map(|f| f.blocks.iter().flatten()).any(|i| matches!(i, Inst::Syscall(..)));
            assert!(!syscall, "Syscall on the Windows target (compiler bug)");
            let l = pe::layout(code_len, rodata.len(), &dlls);
            let va = |rva: u32| pe::IMAGE_BASE + rva as u64;
            (va(pe::TEXT_RVA), va(l.rodata_rva), va(l.data_rva), None, Some(l))
        }
    };
    // The object header packs a function address into 32 bits (runtime.rs `drop_addr`), so all code must sit below 4 GiB.
    assert!(code_va + code_len as u64 <= 1 << 32, "code ends at {:#x}, above 4 GiB (compiler bug)", code_va + code_len as u64);
    for (n, off, func) in &m.rodata_funcs {
        let at = sym[n.as_str()].1 as usize + off;
        let t = *func_off.get(func.as_str()).unwrap_or_else(|| panic!("unknown function `{func}`"));
        rodata[at..at + 8].copy_from_slice(&(code_va + t as u64).to_le_bytes());
    }
    for (at, name) in &data {
        let (is_data, off) = *sym.get(name.as_str()).unwrap_or_else(|| panic!("unknown symbol `{name}`"));
        let va = if is_data { data_va } else { ro_va } + off;
        a.patch_rel32(*at, (va - code_va) as usize);
    }
    let Some(l) = pl else {
        let Some(dl) = dl else {
            return elf::write_static(&a.code, &rodata, data_size, entry_off);
        };
        for &(at, _, s) in &sysv_imports {
            let j = syms.iter().position(|x| *x == s).unwrap();
            a.patch_rel32(at, (dl.got[j] - elf::CODE_VADDR) as usize);
        }
        return elf::write_dynamic(&a.code, &rodata, data_size, entry_off, &libs, &syms);
    };
    for &(at, dll, s) in &imports {
        let i = dlls.iter().position(|(d, _)| *d == dll).unwrap();
        let j = dlls[i].1.iter().position(|x| *x == s).unwrap();
        a.patch_rel32(at, (l.iat[i][j] - pe::TEXT_RVA) as usize);
    }
    pe::write(&a.code, &rodata, data_size, entry_off, &dlls, gui)
}

const WIN64_ARGS: [Reg; 4] = [Rcx, Rdx, R8, R9];
const SYSV_ARGS: [Reg; 6] = [Rdi, Rsi, Rdx, Rcx, R8, R9];

/// What an instruction needs to know about its function.
struct Frame { size: i32, abi: Abi, nvregs: u32 }

fn emit_func(a: &mut Asm, f: &crate::ir::Func, fx: &mut Fixups) {
    // Win64: two extra slots past the vregs keep rsi and rdi, the only callee-saved registers
    // generated code writes (it never touches rbx, r12-r15 or xmm6-15).
    let nslots = f.nvregs + if f.abi == Abi::Win64 { 2 } else { 0 };
    let fr = Frame { size: ((nslots as i32 * 8) + 15) & !15, abi: f.abi, nvregs: f.nvregs };
    a.push(Rbp);
    a.mov_rr(Rbp, Rsp);
    let mut frame = fr.size;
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
    match f.abi {
        Abi::Internal => for (i, &p) in f.params.iter().enumerate() {
            a.load(Rax, Rbp, 16 + 8 * i as i32);
            st(a, p, Rax);
        },
        Abi::Win64 => {
            st(a, f.nvregs, Rsi);
            st(a, f.nvregs + 1, Rdi);
            for (i, &p) in f.params.iter().enumerate() {
                match WIN64_ARGS.get(i) {
                    Some(&r) => st(a, p, r),
                    None => { a.load(Rax, Rbp, 48 + 8 * (i as i32 - 4)); st(a, p, Rax) } // past ret addr + shadow space
                }
            }
        }
        Abi::SysV => {
            for (i, &p) in f.params.iter().enumerate() {
                match SYSV_ARGS.get(i) {
                    Some(&r) => st(a, p, r),
                    None => { a.load(Rax, Rbp, 16 + 8 * (i as i32 - 6)); st(a, p, Rax) }
                }
            }
        }
    }
    let mut block_off = vec![0usize; f.blocks.len()];
    let mut jumps: Vec<(usize, u32)> = vec![];
    for (bi, block) in f.blocks.iter().enumerate() {
        block_off[bi] = a.code.len();
        for inst in block {
            emit_inst(a, inst, &fr, fx, &mut jumps);
        }
    }
    for (at, b) in jumps {
        a.patch_rel32(at, block_off[b as usize]);
    }
}

fn emit_inst(a: &mut Asm, inst: &Inst, fr: &Frame, fx: &mut Fixups, jumps: &mut Vec<(usize, u32)>) {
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
        Inst::Load32(d, b, off) => { ld(a, Rcx, *b); a.load32(Rax, Rcx, *off); st(a, *d, Rax) }
        Inst::Store32(b, off, s) => { ld(a, Rcx, *b); ld(a, Rax, *s); a.store32(Rcx, *off, Rax) }
        Inst::AtomicAdd64(d, addr, val) => { ld(a, Rcx, *addr); ld(a, Rax, *val); a.lock_xadd64(Rcx, 0, Rax); st(a, *d, Rax) }
        Inst::AtomicAdd32(d, addr, val) => { ld(a, Rcx, *addr); ld(a, Rax, *val); a.lock_xadd32(Rcx, 0, Rax); st(a, *d, Rax) }
        Inst::AtomicCas32(d, addr, exp, des) => {
            ld(a, Rcx, *addr);
            a.load32(Rax, Rbp, slot(*exp));
            ld(a, Rdx, *des);
            a.lock_cmpxchg32(Rcx, 0, Rdx);
            st(a, *d, Rax);
        }
        Inst::AtomicXchg32(d, addr, val) => { ld(a, Rcx, *addr); ld(a, Rax, *val); a.xchg32(Rcx, 0, Rax); st(a, *d, Rax) }
        Inst::TlsFs0(d) => { a.load_fs0(Rax); st(a, *d, Rax) }
        Inst::LinuxClone(d, flags, stack_top, ctid, tls, entry, arg) => {
            // Child starts on a 16-aligned child stack (stack_top - 16 holds entry, arg) with no parent frame.
            ld(a, Rsi, *stack_top);
            a.sub_ri32(Rsi, 16);
            ld(a, Rax, *entry);
            a.store(Rsi, 0, Rax);
            ld(a, Rax, *arg);
            a.store(Rsi, 8, Rax);
            ld(a, Rdi, *flags);
            ld(a, Rdx, *ctid);
            a.mov_rr(R10, Rdx);
            ld(a, R8, *tls);
            a.mov_ri(Rax, 56);
            a.syscall();
            a.test_rr(Rax, Rax);
            let parent = a.jcc_rel32(Cond::Ne);
            a.xor_rr(Rbp, Rbp);
            a.pop(Rax);
            a.pop(Rdi);
            a.call_reg(Rax);
            a.mov_ri(Rax, 60);
            a.xor_rr(Rdi, Rdi);
            a.syscall();
            a.ud2();
            a.patch_rel32(parent, a.code.len());
            st(a, *d, Rax);
        }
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
        Inst::CallImport(d, dll, sym, args) => {
            // Microsoft x64: rsp 16-aligned at the call, 32 bytes of shadow space, then args 5.. on the stack.
            let stack = args.len().saturating_sub(4) as i32;
            a.and_ri32(Rsp, -16);
            a.sub_ri32(Rsp, (32 + 8 * stack + 15) & !15);
            for (i, v) in args.iter().enumerate().skip(4) {
                ld(a, Rax, *v);
                a.store(Rsp, 32 + 8 * (i as i32 - 4), Rax);
            }
            for (r, v) in WIN64_ARGS.iter().zip(args) { ld(a, *r, *v); }
            fx.imports.push((a.call_rip_mem(), *dll, *sym));
            // back to the frame: outside a Call's arg pushes rsp is always rbp - frame size
            a.mov_rr(Rsp, Rbp);
            a.sub_ri32(Rsp, fr.size);
            if let Some(d) = d { st(a, *d, Rax); }
        }
        Inst::CallSysV(d, lib, sym, iargs, fargs) => {
            assert!(fargs.len() <= 8, "CallSysV supports at most 8 float args");
            // System V AMD64: rsp 16-aligned at the call, int args 7.. at [rsp+0], [rsp+8], ...,
            // float args in xmm0..xmm7, int args 1..6 in rdi..r9, al = #xmm args for varargs.
            let stack = iargs.len().saturating_sub(6) as i32;
            a.and_ri32(Rsp, -16);
            let space = (8 * stack + 15) & !15;
            if space > 0 {
                a.sub_ri32(Rsp, space);
            }
            for (i, v) in iargs.iter().enumerate().skip(6) {
                ld(a, Rax, *v);
                a.store(Rsp, 8 * (i as i32 - 6), Rax);
            }
            for (i, v) in fargs.iter().enumerate() {
                ld(a, Rax, *v);
                a.movq_xr(i as u8, Rax);
            }
            for (r, v) in SYSV_ARGS.iter().zip(iargs) { ld(a, *r, *v); }
            a.mov_ri(Rax, fargs.len() as i64);
            fx.sysv_imports.push((a.call_rip_mem(), *lib, *sym));
            a.mov_rr(Rsp, Rbp);
            a.sub_ri32(Rsp, fr.size);
            if let Some(d) = d { st(a, *d, Rax); }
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
            if fr.abi == Abi::Win64 {
                ld(a, Rsi, fr.nvregs);
                ld(a, Rdi, fr.nvregs + 1);
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Abi, FnBuilder, Inst::*};

    fn module(funcs: Vec<crate::ir::Func>) -> Module {
        Module { funcs, rodata: vec![], rodata_funcs: vec![], data: vec![] }
    }

    fn asm(f: impl FnOnce(&mut Asm)) -> Vec<u8> { let mut a = Asm::new(); f(&mut a); a.code }

    /// The bytes of `CallImport(Some(v0), .., [v0; nargs])` in a function of `nvregs` vregs must be:
    /// align rsp to 16, reserve 32 bytes of shadow space plus stack args (a multiple of 16),
    /// args 5-6 at [rsp+32], [rsp+40], args 1-4 in rcx, rdx, r8, r9, `call [rip+disp32]`, rsp back to the frame.
    #[test]
    fn call_import_aligns_and_reserves_shadow_space() {
        for (nvregs, frame) in [(1u32, 16i32), (3, 32), (513, 4112)] {
            for (nargs, space) in [(0usize, 32i32), (4, 32), (6, 48)] {
                let mut f = FnBuilder::new("f", 0);
                for _ in 0..nvregs { f.vreg(); }
                f.push(CallImport(Some(0), "kernel32.dll", "Probe", vec![0; nargs]));
                f.push(Ret(None));
                let c = generate(&module(vec![f.finish()]));
                let want = asm(|a| {
                    a.and_ri32(Rsp, -16);
                    a.sub_ri32(Rsp, space);
                    for i in 4..nargs { a.load(Rax, Rbp, -8); a.store(Rsp, 32 + 8 * (i as i32 - 4), Rax); }
                    for r in [Rcx, Rdx, R8, R9].iter().take(nargs) { a.load(*r, Rbp, -8); }
                    a.call_rip_mem();
                    a.mov_rr(Rsp, Rbp);
                    a.sub_ri32(Rsp, frame);
                    a.store(Rbp, -8, Rax);
                });
                assert_eq!(c.imports.len(), 1);
                let (at, dll, sym) = c.imports[0];
                assert_eq!((dll, sym), ("kernel32.dll", "Probe"));
                let start = at + 4 + 3 + 7 + 7 - want.len(); // the call ends at at+4; then mov, sub, store
                assert_eq!(&c.code[start..start + want.len()], &want[..], "nvregs {nvregs}, nargs {nargs}");
                assert_eq!(&c.code[at - 2..at], [0xff, 0x15]);
            }
        }
    }

    #[test]
    #[should_panic(expected = "CallImport on the Linux target")]
    fn call_import_on_linux_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        f.push(CallImport(None, "kernel32.dll", "ExitProcess", vec![]));
        f.push(Ret(None));
        compile(&module(vec![f.finish()]), "_start", Target::Linux);
    }

    #[test]
    #[should_panic(expected = "Syscall on the Windows target")]
    fn syscall_on_windows_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        let v = f.vreg();
        f.push(Const(v, 60));
        f.push(Syscall(v, vec![v, v]));
        f.push(Ret(None));
        compile(&module(vec![f.finish()]), "_start", Target::Windows);
    }

    #[test]
    #[should_panic(expected = "internal call to Win64 function `w`")]
    fn internal_call_to_win64_function_is_a_compiler_bug() {
        let mut w = FnBuilder::new("w", 0);
        w.push(Ret(None));
        let mut w = w.finish();
        w.abi = Abi::Win64;
        let mut f = FnBuilder::new("f", 0);
        f.push(Call(None, "w".into(), vec![]));
        f.push(Ret(None));
        generate(&module(vec![w, f.finish()]));
    }

    /// Params 1-4 come from rcx, rdx, r8, r9, the rest from [rbp+48+8*(i-4)];
    /// rsi and rdi (the callee-saved registers generated code writes) are saved and restored before `ret`.
    #[test]
    fn win64_entry_and_return() {
        let mut f = FnBuilder::new("w", 5);
        f.push(Ret(Some(4)));
        let mut f = f.finish();
        f.abi = Abi::Win64;
        let c = generate(&module(vec![f]));
        let want = asm(|a| {
            a.push(Rbp);
            a.mov_rr(Rbp, Rsp);
            a.sub_ri32(Rsp, 64); // 5 params + rsi, rdi slots, 16-aligned
            a.store(Rbp, -48, Rsi);
            a.store(Rbp, -56, Rdi);
            for (i, r) in [Rcx, Rdx, R8, R9].into_iter().enumerate() { a.store(Rbp, -8 * (i as i32 + 1), r); }
            a.load(Rax, Rbp, 48);
            a.store(Rbp, -40, Rax);
            a.load(Rax, Rbp, -40);
            a.load(Rsi, Rbp, -48);
            a.load(Rdi, Rbp, -56);
            a.leave();
            a.ret();
        });
        assert_eq!(c.code, want);
    }

    #[test]
    fn call_sysv_aligns_and_loads_int_and_float_args() {
        for (nvregs, frame) in [(1u32, 16i32), (3, 32), (513, 4112)] {
            for (ni, nf, space) in [(0usize, 0usize, 0i32), (6, 0, 0), (7, 0, 16), (8, 3, 16), (1, 4, 0), (9, 8, 32)] {
                let mut f = FnBuilder::new("f", 0);
                for _ in 0..nvregs { f.vreg(); }
                f.push(CallSysV(Some(0), "libc.so.6", "Probe", vec![0; ni], vec![0; nf]));
                f.push(Ret(None));
                let c = generate(&module(vec![f.finish()]));
                assert_eq!(c.sysv_imports.len(), 1);
                assert!(c.imports.is_empty());
                let (at, lib, sym) = c.sysv_imports[0];
                assert_eq!((lib, sym), ("libc.so.6", "Probe"));
                let want = asm(|a| {
                    a.and_ri32(Rsp, -16);
                    if space > 0 { a.sub_ri32(Rsp, space); }
                    for i in 6..ni { a.load(Rax, Rbp, -8); a.store(Rsp, 8 * (i as i32 - 6), Rax); }
                    for i in 0..nf { a.load(Rax, Rbp, -8); a.movq_xr(i as u8, Rax); }
                    for r in [Rdi, Rsi, Rdx, Rcx, R8, R9].iter().take(ni) { a.load(*r, Rbp, -8); }
                    a.mov_ri(Rax, nf as i64);
                    a.call_rip_mem();
                    a.mov_rr(Rsp, Rbp);
                    a.sub_ri32(Rsp, frame);
                    a.store(Rbp, -8, Rax);
                });
                let start = at + 4 + 3 + 7 + 7 - want.len();
                assert_eq!(&c.code[start..start + want.len()], &want[..], "nvregs {nvregs}, ni {ni}, nf {nf}");
                assert_eq!(&c.code[at - 2..at], [0xff, 0x15]);
            }
        }
    }

    #[test]
    fn sysv_entry_and_return() {
        let mut s = FnBuilder::new("s", 8);
        s.push(Ret(Some(7)));
        let mut s = s.finish();
        s.abi = Abi::SysV;
        let c = generate(&module(vec![s]));
        let want = asm(|a| {
            a.push(Rbp);
            a.mov_rr(Rbp, Rsp);
            a.sub_ri32(Rsp, 64);
            for (i, r) in [Rdi, Rsi, Rdx, Rcx, R8, R9].into_iter().enumerate() { a.store(Rbp, -8 * (i as i32 + 1), r); }
            a.load(Rax, Rbp, 16);
            a.store(Rbp, -56, Rax);
            a.load(Rax, Rbp, 24);
            a.store(Rbp, -64, Rax);
            a.load(Rax, Rbp, -64);
            a.leave();
            a.ret();
        });
        assert_eq!(c.code, want);
    }

    #[test]
    #[should_panic(expected = "CallSysV on the Windows target")]
    fn call_sysv_on_windows_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        f.push(CallSysV(None, "libc.so.6", "exit", vec![], vec![]));
        f.push(Ret(None));
        compile(&module(vec![f.finish()]), "_start", Target::Windows);
    }

    #[test]
    #[should_panic(expected = "CallSysV on a static Linux image")]
    fn call_sysv_on_static_linux_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        f.push(CallSysV(None, "libc.so.6", "exit", vec![], vec![]));
        f.push(Ret(None));
        compile(&module(vec![f.finish()]), "_start", Target::Linux);
    }

    #[test]
    #[should_panic(expected = "internal call to SysV function `s`")]
    fn internal_call_to_sysv_function_is_a_compiler_bug() {
        let mut s = FnBuilder::new("s", 0);
        s.push(Ret(None));
        let mut s = s.finish();
        s.abi = Abi::SysV;
        let mut f = FnBuilder::new("f", 0);
        f.push(Call(None, "s".into(), vec![]));
        f.push(Ret(None));
        generate(&module(vec![s, f.finish()]));
    }

    #[test]
    #[should_panic(expected = "CallSysV supports at most 8 float args")]
    fn call_sysv_too_many_floats_panics() {
        let mut f = FnBuilder::new("f", 0);
        f.vreg();
        f.push(CallSysV(None, "libc.so.6", "f", vec![], vec![0; 9]));
        f.push(Ret(None));
        generate(&module(vec![f.finish()]));
    }

    #[test]
    #[should_panic(expected = "TlsFs0/LinuxClone are only valid on static Linux")]
    fn tls_fs0_on_windows_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        let v = f.vreg();
        f.push(TlsFs0(v));
        f.push(Ret(None));
        compile_image(&module(vec![f.finish()]), "_start", Target::Windows, false);
    }

    #[test]
    #[should_panic(expected = "TlsFs0/LinuxClone are only valid on static Linux")]
    fn tls_fs0_on_dynamic_linux_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        let v = f.vreg();
        f.push(TlsFs0(v));
        f.push(Ret(Some(v)));
        let mut f = f.finish();
        f.abi = Abi::SysV;
        compile_image(&module(vec![f]), "_start", Target::Linux, true);
    }

    #[test]
    #[should_panic(expected = "TlsFs0/LinuxClone are only valid on static Linux")]
    fn linux_clone_on_windows_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        let v = f.vreg();
        f.push(LinuxClone(v, v, v, v, v, v, v));
        f.push(Ret(None));
        compile_image(&module(vec![f.finish()]), "_start", Target::Windows, false);
    }

    #[test]
    #[should_panic(expected = "TlsFs0/LinuxClone are only valid on static Linux")]
    fn linux_clone_on_dynamic_linux_is_a_compiler_bug() {
        let mut f = FnBuilder::new("_start", 0);
        let v = f.vreg();
        f.push(LinuxClone(v, v, v, v, v, v, v));
        f.push(Ret(Some(v)));
        let mut f = f.finish();
        f.abi = Abi::SysV;
        compile_image(&module(vec![f]), "_start", Target::Linux, true);
    }
}
