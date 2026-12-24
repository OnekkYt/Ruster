//! IR -> x86-64. `opt::plan` says where each vreg lives: a register, a stack slot, or nowhere (a constant).
//! rax/rcx/rdx are scratch. Internal calls: the first args in `opt::ARGS`, the rest pushed right-to-left and popped by
//! the caller, so the callee reads arg i at [rbp+16+8(i-6)]; result in rax; rbx, rbp and r12-r15 are preserved.
//! (`Mode::Slots` pushes every arg.)
//! `CallImport`/`Abi::Win64` follow Microsoft x64; `CallSysV`/`Abi::SysV` follow System V AMD64.
use crate::{elf, opt, pe};
use crate::ir::{Abi, BinOp, BlockId, FCond, FOp, Inst, Module, V};
use crate::opt::{Loc, Plan};
use crate::x86::{Alu, Asm, Cond, Reg, Reg::*};
use std::collections::HashMap;

const SYS_ARGS: [Reg; 6] = [Rdi, Rsi, Rdx, R10, R8, R9];

/// Patch sites: code offsets of rel32 fields awaiting a target.
struct Fixups {
    funcs: Vec<(usize, String)>,
    data: Vec<(usize, String)>,
    imports: Vec<(usize, &'static str, &'static str)>,
    sysv_imports: Vec<(usize, &'static str, &'static str)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target { Linux, Windows }

/// How to compile the functions. Programs always get `Opt`; `Slots` (one instruction at a time, every vreg in memory)
/// is what the tests compare it with. `RUSTER_CODEGEN=slots` in the environment selects it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Opt,
    Slots,
    /// `Opt`, and after each call the registers it may change hold garbage: a Linux callee that happens to leave them
    /// alone must not hide a mistake that a Windows one would show. `RUSTER_CODEGEN=poison`.
    Poison,
}

/// Machine code before layout. Calls between functions are resolved; `data`, `imports`, and `sysv_imports` are the
/// rip-relative disp32 sites still awaiting the address of a rodata/data symbol or of the IAT/GOT slot of (lib, symbol).
pub struct Code {
    pub code: Vec<u8>,
    pub func_off: HashMap<String, usize>,
    pub data: Vec<(usize, String)>,
    pub imports: Vec<(usize, &'static str, &'static str)>,
    pub sysv_imports: Vec<(usize, &'static str, &'static str)>,
}

pub fn generate(m: &Module, mode: Mode) -> Code {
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
        emit_func(&mut a, f, &mut fx, mode);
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
    let mode = match std::env::var("RUSTER_CODEGEN").as_deref() { Ok("slots") => Mode::Slots, Ok("poison") => Mode::Poison, _ => Mode::Opt };
    compile_mode(m, entry, target, gui, mode)
}

pub fn compile_mode(m: &Module, entry: &str, target: Target, gui: bool, mode: Mode) -> Vec<u8> {
    let Code { code, func_off, data, imports, mut sysv_imports } = generate(m, mode);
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

fn emit_func(a: &mut Asm, f: &crate::ir::Func, fx: &mut Fixups, mode: Mode) {
    let p = &if mode == Mode::Slots { opt::all_slots(f) } else { opt::plan(f) };
    let start = (a.code.len(), fx.funcs.len(), fx.data.len(), fx.imports.len(), fx.sysv_imports.len());
    let (off, jumps) = emit_blocks(a, p, fx, mode, vec![]);
    if mode == Mode::Slots {
        for (at, b) in jumps { a.patch_rel32(at, off[b as usize]); }
        return;
    }
    // Again, now that the distances are known: a jump that reaches its block with one byte gets the short form.
    // That only brings blocks closer to each other, so what fits stays fitting.
    let short: Vec<bool> = jumps.iter().map(|&(at, b)| i8::try_from(off[b as usize] as i64 - (at as i64 + 4)).is_ok()).collect();
    a.code.truncate(start.0);
    fx.funcs.truncate(start.1);
    fx.data.truncate(start.2);
    fx.imports.truncate(start.3);
    fx.sysv_imports.truncate(start.4);
    let (off, jumps) = emit_blocks(a, p, fx, mode, short.clone());
    for ((at, b), short) in jumps.into_iter().zip(short) {
        if short { a.patch_rel8(at, off[b as usize]) } else { a.patch_rel32(at, off[b as usize]) }
    }
}

/// Emit the function with unpatched jumps; returns the blocks' offsets and the jumps (offset to patch, target).
fn emit_blocks(a: &mut Asm, p: &Plan, fx: &mut Fixups, mode: Mode, short: Vec<bool>) -> (Vec<usize>, Vec<(usize, BlockId)>) {
    let mut e = Emit { a, fx, p, frame: (p.frame + 15) & !15, abi: p.f.abi, mode, jumps: vec![], short, next: None };
    e.prologue();
    let mut block_off = vec![0usize; p.f.blocks.len()];
    for (k, &b) in p.order.iter().enumerate() {
        block_off[b as usize] = e.a.code.len();
        e.next = p.order.get(k + 1).copied();
        let mut insts = p.f.blocks[b as usize].iter().peekable();
        while let Some(inst) = insts.next() {
            // A comparison only the next branch reads becomes one compare and jump.
            if let (Some(d), Some(&&Inst::Branch(c, t, el))) = (inst.def(), insts.peek()) {
                if mode != Mode::Slots && d == c && p.uses[d as usize] == 1 && e.compare_branch(inst, t, el) {
                    insts.next();
                    continue;
                }
            }
            e.inst(inst);
        }
    }
    (block_off, e.jumps)
}

/// The second operand of a two-operand instruction.
enum Opnd { R(Reg), M(i32), I(i32) }

struct Emit<'a> {
    a: &'a mut Asm,
    fx: &'a mut Fixups,
    p: &'a Plan,
    /// rsp is always rbp - frame outside a call sequence
    frame: i32,
    abi: Abi,
    mode: Mode,
    /// rel32 (or rel8) sites awaiting a block's address
    jumps: Vec<(usize, BlockId)>,
    /// per jump: known to reach with a rel8 (empty: nothing is known yet)
    short: Vec<bool>,
    /// the block emitted after this one
    next: Option<BlockId>,
}

/// rax, rcx and rdx are scratch: no vreg lives there, and any instruction may overwrite them.
impl Emit<'_> {
    fn loc(&self, v: V) -> Loc { self.p.loc[v as usize] }

    fn ld(&mut self, r: Reg, v: V) { self.ld_loc(r, self.loc(v)) }

    fn ld_loc(&mut self, r: Reg, l: Loc) {
        match l {
            Loc::Slot(n) => self.a.load(r, Rbp, n),
            Loc::Reg(s) => if s != r { self.a.mov_rr(r, s) },
            Loc::Xmm(x) => self.a.movq_rx(r, x),
            Loc::Imm(k) => self.a.mov_ri(r, k),
            Loc::None => unreachable!("a vreg is read but has no place (compiler bug)"),
        }
    }

    fn st(&mut self, v: V, r: Reg) {
        match self.loc(v) {
            Loc::Slot(n) => self.a.store(Rbp, n, r),
            Loc::Reg(d) => if d != r { self.a.mov_rr(d, r) },
            Loc::Xmm(x) => self.a.movq_xr(x, r),
            Loc::None => {}
            Loc::Imm(_) => unreachable!("v{v} is a constant but is written (compiler bug)"),
        }
    }

    /// Load all registers `to` as if at once: each source may be another one's target. `scratch` is neither.
    fn move_all(&mut self, mut to: Vec<(Reg, Loc)>, scratch: Reg) {
        to.retain(|&(r, l)| l != Loc::Reg(r));
        while !to.is_empty() {
            match (0..to.len()).find(|&i| to.iter().all(|&(_, l)| l != Loc::Reg(to[i].0))) {
                Some(i) => { let (r, l) = to.remove(i); self.ld_loc(r, l) }
                None => { // only cycles are left: open one
                    let Loc::Reg(r) = to[0].1 else { unreachable!("a cycle of registers") };
                    self.a.mov_rr(scratch, r);
                    for (_, l) in &mut to { if *l == Loc::Reg(r) { *l = Loc::Reg(scratch) } }
                }
            }
        }
    }

    /// Load the args of a call into `regs`, as many as there are; clobbers rax.
    fn load_args(&mut self, regs: &[Reg], args: &[V]) {
        let to = regs.iter().zip(args).map(|(&r, &v)| (r, self.loc(v))).collect();
        self.move_all(to, Rax);
    }

    /// The register that holds `v`: its own, or `scratch` after loading it there.
    fn reg(&mut self, v: V, scratch: Reg) -> Reg {
        if let Loc::Reg(r) = self.loc(v) { return r }
        self.ld(scratch, v);
        scratch
    }

    /// Where to compute `d`: its own register, or rax for `st` to store. The operands may live in that register too,
    /// so it must not be written before the last of them is read.
    fn dst(&self, d: V) -> Reg { match self.loc(d) { Loc::Reg(r) => r, _ => Rax } }

    /// Like `dst`, for an instruction that can jump away: rax if `d`'s old value is needed there.
    fn dst_checked(&self, d: V) -> Reg { if self.mode != Mode::Slots && self.p.keep_old[d as usize] { Rax } else { self.dst(d) } }

    fn opnd(&mut self, v: V, scratch: Reg) -> Opnd {
        match self.loc(v) {
            Loc::Imm(_) if self.imm32(v).is_some() => Opnd::I(self.imm32(v).unwrap()),
            Loc::Slot(n) if self.mode != Mode::Slots => Opnd::M(n),
            _ => Opnd::R(self.reg(v, scratch)),
        }
    }

    fn is_imm(&self, v: V) -> bool { matches!(self.loc(v), Loc::Imm(_)) }

    fn prologue(&mut self) {
        let mut frame = self.frame;
        if !self.p.frameless {
            self.a.push(Rbp);
            self.a.mov_rr(Rbp, Rsp);
            // Probe each page top-down so a stack overflow faults in the guard page instead of skipping it. What stays
            // unprobed leaves room for the args of a call: the next push must land less than a page below the last touch.
            if frame > 3840 { self.a.xor_rr(Rax, Rax); }
            while frame > 3840 {
                let n = frame.min(4096);
                self.a.sub_ri32(Rsp, n);
                self.a.store(Rsp, 0, Rax);
                frame -= n;
            }
            if frame > 0 { self.a.sub_ri32(Rsp, frame); }
        }
        for &(r, n) in &self.p.saved { self.a.store(Rbp, n, r); }
        let (regs, stack): (&[Reg], i32) = match self.abi {
            Abi::Internal if self.mode == Mode::Slots => (&[], 16),
            Abi::Internal => (&opt::ARGS, 16),
            Abi::Win64 => (&WIN64_ARGS, 48), // past the return address and the shadow space
            Abi::SysV => (&SYSV_ARGS, 16),
        };
        let mut to = vec![];
        for (&v, &r) in self.p.f.params.iter().zip(regs) {
            match self.loc(v) { Loc::Reg(d) => to.push((d, Loc::Reg(r))), _ => self.st(v, r) }
        }
        self.move_all(to, Rax);
        for (i, &v) in self.p.f.params.iter().enumerate().skip(regs.len()) {
            let (n, r) = (stack + 8 * (i - regs.len()) as i32, self.dst(v));
            if self.loc(v) != Loc::Slot(n) && self.loc(v) != Loc::None { self.a.load(r, Rbp, n); self.st(v, r); }
        }
    }

    /// Compare `x` with `y`; returns the condition that then tells whether `x c y`.
    fn cmp(&mut self, c: Cond, x: V, y: V) -> Cond {
        let (c, x, y) = if self.is_imm(x) && !self.is_imm(y) { (c.swap(), y, x) } else { (c, x, y) };
        let x = self.reg(x, Rax);
        match self.opnd(y, Rcx) {
            Opnd::I(0) => self.a.test_rr(x, x), // the flags of `cmp x, 0`
            y => self.alu_op(Alu::Cmp, x, y),
        }
        c
    }

    /// Compare two floats; `A`/`Ae` then tell whether the first is greater (or equal), as `<` and `<=` swap operands.
    /// ucomisd sets ZF=PF=CF=1 when unordered, which makes `A`/`Ae` false.
    fn fcmp(&mut self, c: FCond, x: V, y: V) {
        let (l, r) = if matches!(c, FCond::Lt | FCond::Le) { (y, x) } else { (x, y) };
        let (l, r) = (self.xmm(l, 0), self.xmm(r, 1));
        self.a.ucomisd(l, r);
    }

    /// The xmm register that holds float `v`: its own, or `scratch` (0 or 1) after loading it there.
    fn xmm(&mut self, v: V, scratch: u8) -> u8 {
        match self.loc(v) {
            Loc::Xmm(x) => return x,
            Loc::Slot(n) if self.mode != Mode::Slots => self.a.load_x(scratch, Rbp, n),
            _ => { let r = self.reg(v, Rax); self.a.movq_xr(scratch, r) }
        }
        scratch
    }

    /// Like `dst`, for a float: its own register or xmm0, for `stf` to store.
    fn dstf(&self, d: V) -> u8 { match self.loc(d) { Loc::Xmm(x) => x, _ => 0 } }

    fn stf(&mut self, d: V, x: u8) {
        match self.loc(d) {
            Loc::Xmm(y) => if x != y { self.a.movaps(y, x) },
            Loc::Slot(n) if self.mode != Mode::Slots => self.a.store_x(Rbp, n, x),
            _ => { let r = self.dst(d); self.a.movq_rx(r, x); self.st(d, r) }
        }
    }

    /// `inst` (a comparison) and a branch on its result; false if `inst` is something else.
    fn compare_branch(&mut self, inst: &Inst, t: BlockId, e: BlockId) -> bool {
        match *inst {
            Inst::Cmp(c, _, x, y) => { let c = self.cmp(c, x, y); self.branch(c, t, e) }
            Inst::FCmp(c, _, x, y) => {
                self.fcmp(c, x, y);
                match c {
                    FCond::Eq => { self.jcc(Cond::P, e); self.branch(Cond::E, t, e) }
                    FCond::Ne => { self.jcc(Cond::P, t); self.branch(Cond::Ne, t, e) }
                    FCond::Lt | FCond::Gt => self.branch(Cond::A, t, e),
                    FCond::Le | FCond::Ge => self.branch(Cond::Ae, t, e),
                }
            }
            _ => return false,
        }
        true
    }

    fn is_short(&self) -> bool { self.short.get(self.jumps.len()) == Some(&true) }

    fn jcc(&mut self, c: Cond, b: BlockId) {
        let at = if self.is_short() { self.a.jcc_rel8(c) } else { self.a.jcc_rel32(c) };
        self.jumps.push((at, b));
    }

    fn jmp(&mut self, b: BlockId) {
        if self.mode != Mode::Slots && self.next == Some(b) { return }
        let at = if self.is_short() { self.a.jmp_rel8() } else { self.a.jmp_rel32() };
        self.jumps.push((at, b));
    }

    fn branch(&mut self, c: Cond, t: BlockId, e: BlockId) {
        if self.mode != Mode::Slots && self.next == Some(t) { return self.jcc(c.not(), e) }
        self.jcc(c, t);
        self.jmp(e);
    }

    /// d = x op y, with a jump to `ovf` on signed overflow (`d` keeps its old value then).
    fn alu(&mut self, op: BinOp, d: V, x: V, y: V, ovf: Option<BlockId>) {
        let commutes = !matches!(op, BinOp::Sub | BinOp::Shl | BinOp::Shr);
        let (mut x, mut y) = if commutes && self.is_imm(x) { (y, x) } else { (x, y) };
        let mut r = if ovf.is_some() { self.dst_checked(d) } else { self.dst(d) };
        if self.loc(y) == Loc::Reg(r) && x != y { // loading x into r first would lose y
            if commutes { (x, y) = (y, x) } else { r = Rax }
        }
        self.ld(r, x);
        match (op, self.opnd(y, Rcx)) {
            (BinOp::Mul, Opnd::R(y)) => self.a.imul_rr(r, y),
            (BinOp::Mul, Opnd::M(n)) => self.a.imul_rm(r, Rbp, n),
            (BinOp::Mul, Opnd::I(k)) => self.a.imul_rri32(r, r, k),
            (BinOp::Shl, Opnd::I(k)) => self.a.shl_ri(r, k as u8 & 63),
            (BinOp::Shr, Opnd::I(k)) => self.a.shr_ri(r, k as u8 & 63),
            (BinOp::Shl | BinOp::Shr, _) => {
                self.ld(Rcx, y);
                if op == BinOp::Shl { self.a.shl_cl(r) } else { self.a.shr_cl(r) }
            }
            (_, y) => {
                let op = match op { BinOp::Add => Alu::Add, BinOp::Sub => Alu::Sub, BinOp::And => Alu::And, BinOp::Or => Alu::Or, _ => Alu::Xor };
                self.alu_op(op, r, y);
            }
        }
        if let Some(o) = ovf { self.jcc(Cond::O, o); }
        self.st(d, r);
    }

    /// d = x / k or x % k without a division, which takes 15 to 90 cycles: the high half of x * m, shifted, is the quotient.
    fn div_by(&mut self, k: i32, div: bool, d: V, x: V) {
        let (m, shift) = opt::magic(k as i64);
        let n = self.reg(x, Rcx);
        self.a.mov_ri(Rax, m);
        self.a.imul_wide(n);
        // m stands for m + 2^64 (or m - 2^64) when its sign is not k's
        if k > 0 && m < 0 { self.a.add_rr(Rdx, n); }
        if k < 0 && m > 0 { self.a.sub_rr(Rdx, n); }
        if shift > 0 { self.a.sar_ri(Rdx, shift); }
        self.a.mov_rr(Rax, Rdx);
        self.a.shr_ri(Rax, 63);
        self.a.add_rr(Rax, Rdx); // round toward zero: + 1 if negative
        if div { return self.st(d, Rax) }
        self.a.imul_rri32(Rax, Rax, k);
        if n != Rcx { self.a.mov_rr(Rcx, n); }
        self.a.sub_rr(Rcx, Rax);
        self.st(d, Rcx);
    }

    fn alu_op(&mut self, op: Alu, r: Reg, y: Opnd) {
        match y {
            Opnd::R(y) => self.a.alu_rr(op, r, y),
            Opnd::M(n) => self.a.alu_rm(op, r, Rbp, n),
            Opnd::I(k) => self.a.alu_ri32(op, r, k),
        }
    }

    /// The constant `v` always is, if an instruction can hold it as a sign-extended 32-bit immediate.
    fn imm32(&self, v: V) -> Option<i32> {
        match self.loc(v) { Loc::Imm(k) => k.try_into().ok(), _ => None }
    }

    fn inst(&mut self, inst: &Inst) {
        match inst {
            Inst::Const(d, k) => { let r = self.dst(*d); self.a.mov_ri(r, *k); self.st(*d, r) }
            Inst::Copy(d, s) if matches!(self.loc(*d), Loc::Xmm(_)) => { let x = self.xmm(*s, 0); self.stf(*d, x) }
            Inst::Copy(d, s) => { let r = self.dst(*d); self.ld(r, *s); self.st(*d, r) }
            Inst::Bin(op, d, x, y) => self.alu(*op, *d, *x, *y, None),
            Inst::AddO(d, x, y, o) => self.alu(BinOp::Add, *d, *x, *y, Some(*o)),
            Inst::SubO(d, x, y, o) => self.alu(BinOp::Sub, *d, *x, *y, Some(*o)),
            Inst::MulO(d, x, y, o) => self.alu(BinOp::Mul, *d, *x, *y, Some(*o)),
            Inst::MulHi(d, x, y) => { self.ld(Rax, *x); let y = self.reg(*y, Rcx); self.a.mul_wide(y); self.st(*d, Rdx) }
            Inst::NegO(d, x, o) => {
                let r = self.dst_checked(*d);
                self.ld(r, *x);
                self.a.neg(r);
                self.jcc(Cond::O, *o);
                self.st(*d, r);
            }
            Inst::Div(d, x, y) | Inst::Rem(d, x, y) => {
                let div = matches!(inst, Inst::Div(..));
                if let Some(k) = self.imm32(*y).filter(|k| k.unsigned_abs() >= 2) {
                    return self.div_by(k, div, *d, *x);
                }
                self.ld(Rax, *x);
                let y = self.reg(*y, Rcx);
                self.a.cqo();
                self.a.idiv(y);
                self.st(*d, if div { Rax } else { Rdx });
            }
            Inst::Cmp(c, d, x, y) => {
                let (c, r) = (self.cmp(*c, *x, *y), self.dst(*d));
                self.a.setcc(c, r);
                self.st(*d, r);
            }
            Inst::FBin(op, d, x, y) => {
                let mut r = self.dstf(*d);
                if self.loc(*y) == Loc::Xmm(r) && x != y { r = 0 } // loading x into r first would lose y
                let x = self.xmm(*x, r);
                if x != r { self.a.movaps(r, x); }
                let y = self.xmm(*y, 1);
                match op {
                    FOp::Add => self.a.addsd(r, y),
                    FOp::Sub => self.a.subsd(r, y),
                    FOp::Mul => self.a.mulsd(r, y),
                    FOp::Div => self.a.divsd(r, y),
                }
                self.stf(*d, r);
            }
            Inst::FCmp(c, d, x, y) => {
                self.fcmp(*c, *x, *y);
                let r = self.dst(*d);
                match c {
                    FCond::Eq => { self.a.setcc(Cond::E, r); self.a.setcc(Cond::Np, Rcx); self.a.and_rr(r, Rcx) }
                    FCond::Ne => { self.a.setcc(Cond::Ne, r); self.a.setcc(Cond::P, Rcx); self.a.or_rr(r, Rcx) }
                    FCond::Lt | FCond::Gt => self.a.setcc(Cond::A, r),
                    FCond::Le | FCond::Ge => self.a.setcc(Cond::Ae, r),
                }
                self.st(*d, r);
            }
            Inst::IntToF(d, x) => {
                let x = self.reg(*x, Rax);
                let r = self.dstf(*d);
                if self.mode != Mode::Slots { self.a.xorps(r, r); } // cvtsi2sd keeps the upper half: do not wait for its last writer
                self.a.cvtsi2sd(r, x);
                self.stf(*d, r);
            }
            Inst::FSqrt(d, x) => { let (x, r) = (self.xmm(*x, 1), self.dstf(*d)); self.a.sqrtsd(r, x); self.stf(*d, r) }
            Inst::FToInt(d, x, bad) => {
                self.ld(Rax, *x);
                self.a.movq_xr(0, Rax);
                self.a.cvttsd2si(Rcx, 0);
                // cvttsd2si yields i64::MIN for NaN/out of range; that is right only for -2^63 itself.
                self.a.mov_ri(Rdx, i64::MIN);
                self.a.cmp_rr(Rcx, Rdx);
                let ok = self.a.jcc_rel32(Cond::Ne);
                self.a.mov_ri(Rdx, (-9223372036854775808f64).to_bits() as i64);
                self.a.cmp_rr(Rax, Rdx);
                self.jcc(Cond::Ne, *bad);
                let here = self.a.code.len();
                self.a.patch_rel32(ok, here);
                self.st(*d, Rcx);
            }
            Inst::FNeg(d, x) => {
                self.ld(Rax, *x);
                self.a.mov_ri(Rcx, i64::MIN);
                self.a.xor_rr(Rax, Rcx);
                self.st(*d, Rax);
            }
            Inst::Load(d, b, off) if matches!(self.loc(*d), Loc::Xmm(_)) => { let (b, x) = (self.reg(*b, Rcx), self.dstf(*d)); self.a.load_x(x, b, *off) }
            Inst::Load(d, b, off) => { let (b, r) = (self.reg(*b, Rcx), self.dst(*d)); self.a.load(r, b, *off); self.st(*d, r) }
            Inst::Load8(d, b, off) => { let (b, r) = (self.reg(*b, Rcx), self.dst(*d)); self.a.load8(r, b, *off); self.st(*d, r) }
            Inst::Store(b, off, s) => {
                let b = self.reg(*b, Rcx);
                match (self.imm32(*s), self.loc(*s)) {
                    (Some(k), _) => self.a.store_i32(b, *off, k),
                    (_, Loc::Xmm(x)) => self.a.store_x(b, *off, x),
                    _ => { let s = self.reg(*s, Rax); self.a.store(b, *off, s) }
                }
            }
            Inst::Store8(b, off, s) => {
                let b = self.reg(*b, Rcx);
                match self.loc(*s) {
                    Loc::Imm(k) => self.a.store8_i8(b, *off, k as u8),
                    _ => { let s = self.reg(*s, Rax); self.a.store8(b, *off, s) }
                }
            }
            Inst::Load32(d, b, off) => { let (b, r) = (self.reg(*b, Rcx), self.dst(*d)); self.a.load32(r, b, *off); self.st(*d, r) }
            Inst::Store32(b, off, s) => {
                let b = self.reg(*b, Rcx);
                match self.loc(*s) {
                    Loc::Imm(k) => self.a.store32_i32(b, *off, k as i32),
                    _ => { let s = self.reg(*s, Rax); self.a.store32(b, *off, s) }
                }
            }
            Inst::AtomicAdd64(d, addr, val) => { let p = self.reg(*addr, Rcx); self.ld(Rax, *val); self.a.lock_xadd64(p, 0, Rax); self.st(*d, Rax) }
            Inst::AtomicAdd32(d, addr, val) => { let p = self.reg(*addr, Rcx); self.ld(Rax, *val); self.a.lock_xadd32(p, 0, Rax); self.st(*d, Rax) }
            Inst::AtomicCas32(d, addr, exp, des) => {
                let p = self.reg(*addr, Rcx);
                match self.loc(*exp) { // zero-extended: a successful cmpxchg leaves rax as it is
                    Loc::Slot(n) => self.a.load32(Rax, Rbp, n),
                    Loc::Reg(r) => self.a.mov32_rr(Rax, r),
                    Loc::Imm(k) => self.a.mov_ri(Rax, k as u32 as i64),
                    Loc::Xmm(_) | Loc::None => unreachable!("not a float, and read"),
                }
                let des = self.reg(*des, Rdx);
                self.a.lock_cmpxchg32(p, 0, des);
                self.st(*d, Rax);
            }
            Inst::AtomicXchg32(d, addr, val) => { let p = self.reg(*addr, Rcx); self.ld(Rax, *val); self.a.xchg32(p, 0, Rax); self.st(*d, Rax) }
            Inst::TlsFs0(d) => { let r = self.dst(*d); self.a.load_fs0(r); self.st(*d, r) }
            Inst::LinuxClone(d, flags, stack_top, ctid, tls, entry, arg) => {
                // Child starts on a 16-aligned child stack (stack_top - 16 holds entry, arg) with no parent frame.
                self.ld(Rcx, *stack_top);
                self.a.sub_ri32(Rcx, 16);
                for (n, v) in [(0, *entry), (8, *arg)] { let r = self.reg(v, Rax); self.a.store(Rcx, n, r); }
                let to = vec![(Rsi, Loc::Reg(Rcx)), (Rdi, self.loc(*flags)), (Rdx, self.loc(*ctid)), (R10, self.loc(*ctid)), (R8, self.loc(*tls))];
                self.move_all(to, Rax);
                self.a.mov_ri(Rax, 56);
                self.a.syscall();
                self.a.test_rr(Rax, Rax);
                let parent = self.a.jcc_rel32(Cond::Ne);
                self.a.xor_rr(Rbp, Rbp);
                self.a.pop(Rax);
                self.a.pop(Rdi);
                self.a.call_reg(Rax);
                self.a.mov_ri(Rax, 60);
                self.a.xor_rr(Rdi, Rdi);
                self.a.syscall();
                self.a.ud2();
                let here = self.a.code.len();
                self.a.patch_rel32(parent, here);
                self.called(Some(*d));
            }
            Inst::Call(d, name, args) => {
                let pushed = self.pass_args(args);
                self.fx.funcs.push((self.a.call_rel32(), name.clone()));
                self.finish_call(*d, pushed);
            }
            Inst::CallInd(d, f, args) => {
                self.ld(Rcx, *f); // before an argument takes its register
                let pushed = self.pass_args(args);
                self.a.call_reg(Rcx);
                self.finish_call(*d, pushed);
            }
            Inst::CallImport(d, dll, sym, args) => {
                // Microsoft x64: rsp 16-aligned at the call, 32 bytes of shadow space, then args 5.. on the stack.
                let stack = args.len().saturating_sub(4) as i32;
                self.a.and_ri32(Rsp, -16);
                self.a.sub_ri32(Rsp, (32 + 8 * stack + 15) & !15);
                for (i, v) in args.iter().enumerate().skip(4) {
                    self.ld(Rax, *v);
                    self.a.store(Rsp, 32 + 8 * (i as i32 - 4), Rax);
                }
                self.load_args(&WIN64_ARGS, args);
                self.fx.imports.push((self.a.call_rip_mem(), *dll, *sym));
                // back to the frame: outside a Call's arg pushes rsp is always rbp - frame size
                self.a.mov_rr(Rsp, Rbp);
                self.a.sub_ri32(Rsp, self.frame);
                self.called(*d);
            }
            Inst::CallSysV(d, lib, sym, iargs, fargs) => {
                assert!(fargs.len() <= 8, "CallSysV supports at most 8 float args");
                // System V AMD64: rsp 16-aligned at the call, int args 7.. at [rsp+0], [rsp+8], ...,
                // float args in xmm0..xmm7, int args 1..6 in rdi..r9, al = #xmm args for varargs.
                let stack = iargs.len().saturating_sub(6) as i32;
                self.a.and_ri32(Rsp, -16);
                let space = (8 * stack + 15) & !15;
                if space > 0 {
                    self.a.sub_ri32(Rsp, space);
                }
                for (i, v) in iargs.iter().enumerate().skip(6) {
                    self.ld(Rax, *v);
                    self.a.store(Rsp, 8 * (i as i32 - 6), Rax);
                }
                for (i, v) in fargs.iter().enumerate() {
                    assert!(!matches!(self.loc(*v), Loc::Xmm(_)), "an earlier arg may have overwritten it"); // see `int` in opt::assign
                    self.ld(Rax, *v);
                    self.a.movq_xr(i as u8, Rax);
                }
                self.load_args(&SYSV_ARGS, iargs);
                self.a.mov_ri(Rax, fargs.len() as i64);
                self.fx.sysv_imports.push((self.a.call_rip_mem(), *lib, *sym));
                self.a.mov_rr(Rsp, Rbp);
                self.a.sub_ri32(Rsp, self.frame);
                self.called(*d);
            }
            Inst::AddrFunc(d, name) => { let r = self.dst(*d); let at = self.a.lea_rip(r); self.fx.funcs.push((at, name.clone())); self.st(*d, r) }
            Inst::AddrData(d, name) => { let r = self.dst(*d); let at = self.a.lea_rip(r); self.fx.data.push((at, name.clone())); self.st(*d, r) }
            Inst::Syscall(d, args) => {
                assert!((1..=7).contains(&args.len()), "syscall takes nr and at most 6 args");
                self.ld(Rcx, args[0]); // rcx: lost in the syscall anyway
                self.load_args(&SYS_ARGS, &args[1..]);
                self.a.mov_rr(Rax, Rcx);
                self.a.syscall();
                self.called(Some(*d));
            }
            Inst::Jump(b) => self.jmp(*b),
            Inst::Trap => self.a.ud2(),
            Inst::Branch(c, t, e) => {
                let c = self.reg(*c, Rax);
                self.a.test_rr(c, c);
                self.branch(Cond::Ne, *t, *e);
            }
            Inst::Ret(v) => {
                if let Some(v) = v { self.ld(Rax, *v); }
                for &(r, n) in &self.p.saved { self.a.load(r, Rbp, n); }
                if !self.p.frameless { self.a.leave(); }
                self.a.ret();
            }
        }
    }

    /// The result of a call is in rax; the other caller-saved registers hold nothing.
    fn called(&mut self, d: Option<V>) {
        if self.mode == Mode::Poison {
            for r in opt::CALLER_SAVED.into_iter().chain([Rcx, Rdx]) { self.a.mov_ri(r, 0x0bad_0bad_0bad_0bad); }
            for x in [0, 1].into_iter().chain(opt::XMM) { self.a.movq_xr(x, Rcx); }
        }
        if let Some(d) = d { self.st(d, Rax); }
    }

    /// Put the args of an internal call where the callee expects them; returns how many were pushed. Keeps rcx.
    fn pass_args(&mut self, args: &[V]) -> usize {
        let regs: &[Reg] = if self.mode == Mode::Slots { &[] } else { &opt::ARGS };
        let pushed = &args[regs.len().min(args.len())..];
        for v in pushed.iter().rev() { let r = self.reg(*v, Rax); self.a.push(r); }
        self.load_args(regs, args);
        pushed.len()
    }

    fn finish_call(&mut self, d: Option<V>, n: usize) {
        if n > 0 { self.a.add_ri32(Rsp, 8 * n as i32); }
        self.called(d);
    }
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
                let c = generate(&module(vec![f.finish()]), Mode::Slots);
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
                let tail = asm(|a| { a.mov_rr(Rsp, Rbp); a.sub_ri32(Rsp, frame); a.store(Rbp, -8, Rax) });
                let start = at + 4 + tail.len() - want.len(); // the call ends at at+4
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
        generate(&module(vec![w, f.finish()]), Mode::Slots);
    }

    /// Params 1-4 come from rcx, rdx, r8, r9, the rest from [rbp+48+8*(i-4)];
    /// rsi and rdi (the callee-saved registers generated code writes) are saved and restored before `ret`.
    #[test]
    fn win64_entry_and_return() {
        let mut f = FnBuilder::new("w", 5);
        f.push(Ret(Some(4)));
        let mut f = f.finish();
        f.abi = Abi::Win64;
        let c = generate(&module(vec![f]), Mode::Slots);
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
                let c = generate(&module(vec![f.finish()]), Mode::Slots);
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
                let tail = asm(|a| { a.mov_rr(Rsp, Rbp); a.sub_ri32(Rsp, frame); a.store(Rbp, -8, Rax) });
                let start = at + 4 + tail.len() - want.len();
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
        let c = generate(&module(vec![s]), Mode::Slots);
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
        generate(&module(vec![s, f.finish()]), Mode::Slots);
    }

    #[test]
    #[should_panic(expected = "CallSysV supports at most 8 float args")]
    fn call_sysv_too_many_floats_panics() {
        let mut f = FnBuilder::new("f", 0);
        f.vreg();
        f.push(CallSysV(None, "libc.so.6", "f", vec![], vec![0; 9]));
        f.push(Ret(None));
        generate(&module(vec![f.finish()]), Mode::Slots);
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
