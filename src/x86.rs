//! Minimal x86-64 encoder. Memory operands are always `[base + disp32]`.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reg { Rax = 0, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14, R15 }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cond { O = 0, E = 4, Ne = 5, L = 0xC, Le = 0xE, G = 0xF, Ge = 0xD, A = 7, Ae = 3, B = 2, Be = 6, P = 0xA, Np = 0xB }

impl Cond {
    /// The opposite condition (an x86 condition code and its opposite differ in the lowest bit).
    pub fn not(self) -> Cond {
        use Cond::*;
        match self {
            O => unreachable!("no caller inverts an overflow check"),
            E => Ne, Ne => E, L => Ge, Ge => L, Le => G, G => Le, A => Be, Be => A, Ae => B, B => Ae, P => Np, Np => P,
        }
    }
    /// The condition that holds for `b ? a` when `self` holds for `a ? b`.
    pub fn swap(self) -> Cond {
        use Cond::*;
        match self { L => G, G => L, Le => Ge, Ge => Le, A => B, B => A, Ae => Be, Be => Ae, c => c }
    }
}

/// Two-operand instructions that share their encodings; the value is the opcode extension.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Alu { Add = 0, Or = 1, And = 4, Sub = 5, Xor = 6, Cmp = 7 }

#[derive(Default)]
pub struct Asm { pub code: Vec<u8> }

fn rex(reg: u8, rm: u8) -> u8 { 0x48 | ((reg >> 3) << 2) | (rm >> 3) }

impl Asm {
    pub fn new() -> Asm { Asm::default() }
    fn b(&mut self, bytes: &[u8]) { self.code.extend_from_slice(bytes); }
    fn rr(&mut self, op: &[u8], reg: u8, rm: u8) {
        self.code.push(rex(reg, rm));
        self.b(op);
        self.code.push(0xC0 | (reg & 7) << 3 | (rm & 7));
    }
    fn mem(&mut self, op: &[u8], reg: u8, base: Reg, disp: i32) {
        let base = base as u8;
        self.code.push(rex(reg, base));
        self.b(op);
        self.code.push(0x80 | (reg & 7) << 3 | (base & 7));
        if base & 7 == 4 { self.code.push(0x24); }
        self.b(&disp.to_le_bytes());
    }
    fn mem32(&mut self, op: &[u8], reg: u8, base: Reg, disp: i32) {
        let base = base as u8;
        if reg >= 8 || base >= 8 {
            self.code.push(0x40 | ((reg >> 3) << 2) | (base >> 3));
        }
        self.b(op);
        self.code.push(0x80 | (reg & 7) << 3 | (base & 7));
        if base & 7 == 4 { self.code.push(0x24); }
        self.b(&disp.to_le_bytes());
    }
    fn ext(&mut self, op: u8, ext: u8, r: Reg) { self.rr(&[op], ext, r as u8); }
    fn imm(&mut self, ext: u8, r: Reg, v: i32) {
        self.rr(&[0x81], ext, r as u8);
        self.b(&v.to_le_bytes());
    }
    fn rel32(&mut self, op: &[u8]) -> usize {
        self.b(op);
        self.b(&[0; 4]);
        self.code.len() - 4
    }

    pub fn mov_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x89], src as u8, dst as u8) }
    pub fn mov_ri(&mut self, dst: Reg, v: i64) {
        let d = dst as u8;
        self.b(&[0x48 | (d >> 3), 0xB8 + (d & 7)]);
        self.b(&v.to_le_bytes());
    }
    /// dst = zero-extended low 32 bits of src
    pub fn mov32_rr(&mut self, dst: Reg, src: Reg) {
        let (d, s) = (dst as u8, src as u8);
        self.b(&[0x40 | (s >> 3) << 2 | d >> 3, 0x89, 0xC0 | (s & 7) << 3 | (d & 7)]);
    }
    pub fn load(&mut self, dst: Reg, base: Reg, disp: i32) { self.mem(&[0x8B], dst as u8, base, disp) }
    pub fn store(&mut self, base: Reg, disp: i32, src: Reg) { self.mem(&[0x89], src as u8, base, disp) }
    pub fn load32(&mut self, dst: Reg, base: Reg, disp: i32) { self.mem32(&[0x8B], dst as u8, base, disp) }
    pub fn store32(&mut self, base: Reg, disp: i32, src: Reg) { self.mem32(&[0x89], src as u8, base, disp) }
    pub fn load8(&mut self, dst: Reg, base: Reg, disp: i32) { self.mem(&[0x0F, 0xB6], dst as u8, base, disp) }
    pub fn store8(&mut self, base: Reg, disp: i32, src: Reg) { self.mem(&[0x88], src as u8, base, disp) }
    pub fn lock_xadd64(&mut self, base: Reg, disp: i32, reg: Reg) { self.code.push(0xF0); self.mem(&[0x0F, 0xC1], reg as u8, base, disp) }
    pub fn lock_xadd32(&mut self, base: Reg, disp: i32, reg: Reg) { self.code.push(0xF0); self.mem32(&[0x0F, 0xC1], reg as u8, base, disp) }
    pub fn lock_cmpxchg32(&mut self, base: Reg, disp: i32, src: Reg) { self.code.push(0xF0); self.mem32(&[0x0F, 0xB1], src as u8, base, disp) }
    pub fn xchg32(&mut self, base: Reg, disp: i32, reg: Reg) { self.mem32(&[0x87], reg as u8, base, disp) }
    pub fn load_fs0(&mut self, dst: Reg) { let d = dst as u8; self.b(&[0x64, rex(d, 0), 0x8B, (d & 7) << 3 | 4, 0x25, 0, 0, 0, 0]); }
    pub fn pause(&mut self) { self.b(&[0xF3, 0x90]) }
    pub fn add_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x01], src as u8, dst as u8) }
    pub fn sub_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x29], src as u8, dst as u8) }
    pub fn imul_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x0F, 0xAF], dst as u8, src as u8) }
    pub fn and_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x21], src as u8, dst as u8) }
    pub fn or_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x09], src as u8, dst as u8) }
    pub fn xor_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x31], src as u8, dst as u8) }
    pub fn alu_rr(&mut self, op: Alu, dst: Reg, src: Reg) { self.rr(&[(op as u8) << 3 | 1], src as u8, dst as u8) }
    pub fn alu_rm(&mut self, op: Alu, dst: Reg, base: Reg, disp: i32) { self.mem(&[(op as u8) << 3 | 3], dst as u8, base, disp) }
    pub fn alu_ri32(&mut self, op: Alu, dst: Reg, v: i32) { self.imm(op as u8, dst, v) }
    pub fn imul_rm(&mut self, dst: Reg, base: Reg, disp: i32) { self.mem(&[0x0F, 0xAF], dst as u8, base, disp) }
    /// dst = src * v
    pub fn imul_rri32(&mut self, dst: Reg, src: Reg, v: i32) { self.rr(&[0x69], dst as u8, src as u8); self.b(&v.to_le_bytes()) }
    pub fn shl_ri(&mut self, r: Reg, n: u8) { self.ext(0xC1, 4, r); self.code.push(n) }
    pub fn shr_ri(&mut self, r: Reg, n: u8) { self.ext(0xC1, 5, r); self.code.push(n) }
    pub fn store_i32(&mut self, base: Reg, disp: i32, v: i32) { self.mem(&[0xC7], 0, base, disp); self.b(&v.to_le_bytes()) }
    pub fn store32_i32(&mut self, base: Reg, disp: i32, v: i32) { self.mem32(&[0xC7], 0, base, disp); self.b(&v.to_le_bytes()) }
    pub fn store8_i8(&mut self, base: Reg, disp: i32, v: u8) { self.mem(&[0xC6], 0, base, disp); self.code.push(v) }
    pub fn shl_cl(&mut self, r: Reg) { self.ext(0xD3, 4, r) }
    pub fn shr_cl(&mut self, r: Reg) { self.ext(0xD3, 5, r) }
    pub fn cmp_rr(&mut self, a: Reg, b: Reg) { self.rr(&[0x39], b as u8, a as u8) }
    pub fn test_rr(&mut self, a: Reg, b: Reg) { self.rr(&[0x85], b as u8, a as u8) }
    pub fn and_ri32(&mut self, r: Reg, v: i32) { self.imm(4, r, v) }
    pub fn add_ri32(&mut self, r: Reg, v: i32) { self.imm(0, r, v) }
    pub fn sub_ri32(&mut self, r: Reg, v: i32) { self.imm(5, r, v) }
    pub fn neg(&mut self, r: Reg) { self.ext(0xF7, 3, r) }
    pub fn cqo(&mut self) { self.b(&[0x48, 0x99]) }
    pub fn idiv(&mut self, r: Reg) { self.ext(0xF7, 7, r) }
    pub fn setcc(&mut self, c: Cond, r: Reg) {
        let n = r as u8;
        self.b(&[0x40 | (n >> 3), 0x0F, 0x90 + c as u8, 0xC0 | (n & 7)]); // REX so sil/dil work
        self.rr(&[0x0F, 0xB6], n, n);
    }
    // SSE2 scalar double. Operands are xmm register numbers (0-7: no REX needed for xmm-xmm forms).
    fn sse(&mut self, prefix: u8, op: u8, dst: u8, src: u8) {
        self.b(&[prefix, 0x0F, op, 0xC0 | dst << 3 | src]);
    }
    pub fn movq_xr(&mut self, x: u8, r: Reg) { self.code.push(0x66); self.rr(&[0x0F, 0x6E], x, r as u8) }
    pub fn movq_rx(&mut self, r: Reg, x: u8) { self.code.push(0x66); self.rr(&[0x0F, 0x7E], x, r as u8) }
    pub fn addsd(&mut self, d: u8, s: u8) { self.sse(0xF2, 0x58, d, s) }
    pub fn mulsd(&mut self, d: u8, s: u8) { self.sse(0xF2, 0x59, d, s) }
    pub fn subsd(&mut self, d: u8, s: u8) { self.sse(0xF2, 0x5C, d, s) }
    pub fn divsd(&mut self, d: u8, s: u8) { self.sse(0xF2, 0x5E, d, s) }
    pub fn ucomisd(&mut self, a: u8, b: u8) { self.sse(0x66, 0x2E, a, b) }
    pub fn cvtsi2sd(&mut self, x: u8, r: Reg) { self.code.push(0xF2); self.rr(&[0x0F, 0x2A], x, r as u8) }
    pub fn cvttsd2si(&mut self, r: Reg, x: u8) { self.code.push(0xF2); self.rr(&[0x0F, 0x2C], r as u8, x) }
    pub fn push(&mut self, r: Reg) {
        let n = r as u8;
        if n >= 8 { self.code.push(0x41); }
        self.code.push(0x50 + (n & 7));
    }
    pub fn pop(&mut self, r: Reg) {
        let n = r as u8;
        if n >= 8 { self.code.push(0x41); }
        self.code.push(0x58 + (n & 7));
    }
    pub fn call_reg(&mut self, r: Reg) {
        let n = r as u8;
        if n >= 8 { self.code.push(0x41); }
        self.b(&[0xFF, 0xD0 | (n & 7)]);
    }
    pub fn ret(&mut self) { self.b(&[0xC3]) }
    pub fn syscall(&mut self) { self.b(&[0x0F, 0x05]) }
    pub fn leave(&mut self) { self.b(&[0xC9]) }
    pub fn ud2(&mut self) { self.b(&[0x0F, 0x0B]) }
    pub fn jmp_rel32(&mut self) -> usize { self.rel32(&[0xE9]) }
    pub fn jcc_rel32(&mut self, c: Cond) -> usize { self.rel32(&[0x0F, 0x80 + c as u8]) }
    pub fn call_rel32(&mut self) -> usize { self.rel32(&[0xE8]) }
    /// `call qword [rip + disp32]`; returns the disp32 offset (patched like a rel32).
    pub fn call_rip_mem(&mut self) -> usize { self.rel32(&[0xFF, 0x15]) }
    pub fn lea_rip(&mut self, dst: Reg) -> usize {
        let d = dst as u8;
        self.b(&[rex(d, 0), 0x8D, (d & 7) << 3 | 5]);
        self.b(&[0; 4]);
        self.code.len() - 4
    }
    pub fn patch_rel32(&mut self, at: usize, target: usize) {
        let v = i32::try_from(target as i64 - (at as i64 + 4)).expect("rel32 out of range");
        self.code[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Reg::*;

    fn enc(f: impl FnOnce(&mut Asm)) -> Vec<u8> { let mut a = Asm::new(); f(&mut a); a.code }

    #[test]
    #[should_panic(expected = "rel32 out of range")]
    fn rel32_out_of_range_panics() {
        let mut a = Asm::new();
        let at = a.call_rel32();
        a.patch_rel32(at, at + 4 + (1 << 31)); // one past i32::MAX
    }

    #[test]
    fn encodings() {
        assert_eq!(enc(|a| a.mov_rr(Rax, Rcx)), [0x48, 0x89, 0xc8]);
        assert_eq!(enc(|a| a.mov_rr(R8, Rax)), [0x49, 0x89, 0xc0]);
        assert_eq!(enc(|a| a.push(Rbp)), [0x55]);
        assert_eq!(enc(|a| a.mov_rr(Rbp, Rsp)), [0x48, 0x89, 0xe5]);
        assert_eq!(enc(|a| a.ret()), [0xc3]);
        assert_eq!(enc(|a| a.syscall()), [0x0f, 0x05]);
        assert_eq!(enc(|a| a.load(Rax, Rbp, -8)), [0x48, 0x8b, 0x85, 0xf8, 0xff, 0xff, 0xff]);
        assert_eq!(enc(|a| a.store(Rbp, -16, Rcx)), [0x48, 0x89, 0x8d, 0xf0, 0xff, 0xff, 0xff]);
        assert_eq!(enc(|a| a.load(Rax, Rsp, 8)), [0x48, 0x8b, 0x84, 0x24, 8, 0, 0, 0]);
        assert_eq!(enc(|a| a.call_reg(Rax)), [0xff, 0xd0]);
        assert_eq!(enc(|a| a.mov_ri(Rdi, 42)), [0x48, 0xbf, 42, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(enc(|a| a.idiv(Rcx)), [0x48, 0xf7, 0xf9]);
        assert_eq!(enc(|a| a.cqo()), [0x48, 0x99]);
        assert_eq!(enc(|a| a.imul_rr(Rax, Rcx)), [0x48, 0x0f, 0xaf, 0xc1]);
    }

    #[test]
    fn patching() {
        let mut a = Asm::new();
        let at = a.jmp_rel32();
        a.ud2();
        a.patch_rel32(at, a.code.len());
        assert_eq!(a.code, [0xe9, 2, 0, 0, 0, 0x0f, 0x0b]);
    }

    /// Each comment is what `objdump -d -Mintel` prints for the bytes.
    #[test]
    fn objdump_verified_optimizer_forms() {
        let h = |v: &[u8]| v.to_vec();
        assert_eq!(enc(|a| a.alu_rr(Alu::Xor, R12, Rsi)), h(&[0x49,0x31,0xf4])); // xor r12,rsi
        assert_eq!(enc(|a| a.alu_rr(Alu::Add, Rbx, R15)), h(&[0x4c,0x01,0xfb])); // add rbx,r15
        assert_eq!(enc(|a| a.alu_rm(Alu::Add, R13, Rbp, -16)), h(&[0x4c,0x03,0xad,0xf0,0xff,0xff,0xff])); // add r13,QWORD PTR [rbp-0x10]
        assert_eq!(enc(|a| a.alu_rm(Alu::Cmp, Rax, Rbp, -8)), h(&[0x48,0x3b,0x85,0xf8,0xff,0xff,0xff])); // cmp rax,QWORD PTR [rbp-0x8]
        assert_eq!(enc(|a| a.alu_rm(Alu::Sub, Rsi, R12, 8)), h(&[0x49,0x2b,0xb4,0x24,0x08,0x00,0x00,0x00])); // sub rsi,QWORD PTR [r12+0x8]
        assert_eq!(enc(|a| a.alu_ri32(Alu::Cmp, R14, -5)), h(&[0x49,0x81,0xfe,0xfb,0xff,0xff,0xff])); // cmp r14,0xfffffffffffffffb
        assert_eq!(enc(|a| a.alu_ri32(Alu::Or, Rbx, 256)), h(&[0x48,0x81,0xcb,0x00,0x01,0x00,0x00])); // or rbx,0x100
        assert_eq!(enc(|a| a.imul_rm(R12, Rbp, -8)), h(&[0x4c,0x0f,0xaf,0xa5,0xf8,0xff,0xff,0xff])); // imul r12,QWORD PTR [rbp-0x8]
        assert_eq!(enc(|a| a.imul_rri32(Rax, R13, 1000)), h(&[0x49,0x69,0xc5,0xe8,0x03,0x00,0x00])); // imul rax,r13,0x3e8
        assert_eq!(enc(|a| a.imul_rri32(R9, Rcx, -7)), h(&[0x4c,0x69,0xc9,0xf9,0xff,0xff,0xff])); // imul r9,rcx,0xfffffffffffffff9
        assert_eq!(enc(|a| a.shl_ri(R12, 3)), h(&[0x49,0xc1,0xe4,0x03])); // shl r12,0x3
        assert_eq!(enc(|a| a.shr_ri(Rax, 63)), h(&[0x48,0xc1,0xe8,0x3f])); // shr rax,0x3f
        assert_eq!(enc(|a| a.store_i32(R12, 8, -1)), h(&[0x49,0xc7,0x84,0x24,0x08,0x00,0x00,0x00,0xff,0xff,0xff,0xff])); // mov QWORD PTR [r12+0x8],0xffffffffffffffff
        assert_eq!(enc(|a| a.store_i32(Rcx, 256, 5)), h(&[0x48,0xc7,0x81,0x00,0x01,0x00,0x00,0x05,0x00,0x00,0x00])); // mov QWORD PTR [rcx+0x100],0x5
        assert_eq!(enc(|a| a.store32_i32(R13, 0, 1)), h(&[0x41,0xc7,0x85,0x00,0x00,0x00,0x00,0x01,0x00,0x00,0x00])); // mov DWORD PTR [r13+0x0],0x1
        assert_eq!(enc(|a| a.store32_i32(Rcx, 0, -1)), h(&[0xc7,0x81,0x00,0x00,0x00,0x00,0xff,0xff,0xff,0xff])); // mov DWORD PTR [rcx+0x0],0xffffffff
        assert_eq!(enc(|a| a.store8_i8(R15, 0, 200)), h(&[0x49,0xc6,0x87,0x00,0x00,0x00,0x00,0xc8])); // rex.WB mov BYTE PTR [r15+0x0],0xc8
        assert_eq!(enc(|a| a.store8_i8(Rcx, 5, 10)), h(&[0x48,0xc6,0x81,0x05,0x00,0x00,0x00,0x0a])); // rex.W mov BYTE PTR [rcx+0x5],0xa
    }

    #[test]
    fn objdump_verified() {
        use Cond::*;
        let h = |v: &[u8]| v.to_vec();
        assert_eq!(enc(|a| a.setcc(E, Rax)), h(&[0x40,0x0f,0x94,0xc0,0x48,0x0f,0xb6,0xc0]));
        assert_eq!(enc(|a| a.setcc(L, Rsi)), h(&[0x40,0x0f,0x9c,0xc6,0x48,0x0f,0xb6,0xf6]));
        assert_eq!(enc(|a| a.setcc(Ne, R9)), h(&[0x41,0x0f,0x95,0xc1,0x4d,0x0f,0xb6,0xc9]));
        assert_eq!(enc(|a| { a.lea_rip(Rcx); }), h(&[0x48,0x8d,0x0d,0,0,0,0]));
        assert_eq!(enc(|a| { a.lea_rip(R10); }), h(&[0x4c,0x8d,0x15,0,0,0,0]));
        assert_eq!(enc(|a| a.load8(Rax, Rbx, 4)), h(&[0x48,0x0f,0xb6,0x83,4,0,0,0]));
        assert_eq!(enc(|a| a.load8(R9, R11, 0)), h(&[0x4d,0x0f,0xb6,0x8b,0,0,0,0]));
        assert_eq!(enc(|a| a.store8(Rbx, 4, Rsi)), h(&[0x48,0x88,0xb3,4,0,0,0]));
        assert_eq!(enc(|a| a.store8(R8, -1, Rdi)), h(&[0x49,0x88,0xb8,0xff,0xff,0xff,0xff]));
        assert_eq!(enc(|a| a.store8(Rbp, 0, R9)), h(&[0x4c,0x88,0x8d,0,0,0,0]));
        assert_eq!(enc(|a| a.and_ri32(Rax, 255)), h(&[0x48,0x81,0xe0,0xff,0,0,0]));
        assert_eq!(enc(|a| a.add_ri32(Rcx, -5)), h(&[0x48,0x81,0xc1,0xfb,0xff,0xff,0xff]));
        assert_eq!(enc(|a| a.sub_ri32(R9, 16)), h(&[0x49,0x81,0xe9,0x10,0,0,0]));
        assert_eq!(enc(|a| a.neg(Rdx)), h(&[0x48,0xf7,0xda]));
        assert_eq!(enc(|a| a.neg(R8)), h(&[0x49,0xf7,0xd8]));
        assert_eq!(enc(|a| a.test_rr(Rax, Rcx)), h(&[0x48,0x85,0xc8]));
        assert_eq!(enc(|a| a.cmp_rr(Rax, Rcx)), h(&[0x48,0x39,0xc8]));
        assert_eq!(enc(|a| a.cmp_rr(R8, Rcx)), h(&[0x49,0x39,0xc8]));
        assert_eq!(enc(|a| a.add_rr(Rax, Rcx)), h(&[0x48,0x01,0xc8]));
        assert_eq!(enc(|a| a.sub_rr(Rdx, R9)), h(&[0x4c,0x29,0xca]));
        assert_eq!(enc(|a| a.and_rr(Rax, Rcx)), h(&[0x48,0x21,0xc8]));
        assert_eq!(enc(|a| a.or_rr(Rdx, R9)), h(&[0x4c,0x09,0xca]));
        assert_eq!(enc(|a| a.xor_rr(R8, Rcx)), h(&[0x49,0x31,0xc8]));
        assert_eq!(enc(|a| a.shl_cl(Rax)), h(&[0x48,0xd3,0xe0]));
        assert_eq!(enc(|a| a.shr_cl(R9)), h(&[0x49,0xd3,0xe9]));
        assert_eq!(enc(|a| a.pop(Rbp)), h(&[0x5d]));
        assert_eq!(enc(|a| a.pop(R8)), h(&[0x41,0x58]));
        assert_eq!(enc(|a| a.push(R9)), h(&[0x41,0x51]));
        assert_eq!(enc(|a| a.leave()), h(&[0xc9]));
        assert_eq!(enc(|a| a.ud2()), h(&[0x0f,0x0b]));
        assert_eq!(enc(|a| { a.jmp_rel32(); }), h(&[0xe9,0,0,0,0]));
        assert_eq!(enc(|a| { a.jcc_rel32(Ne); }), h(&[0x0f,0x85,0,0,0,0]));
        assert_eq!(enc(|a| { a.call_rel32(); }), h(&[0xe8,0,0,0,0]));
        assert_eq!(enc(|a| a.call_reg(R11)), h(&[0x41,0xff,0xd3]));
        assert_eq!(enc(|a| a.load(R8, Rbp, -8)), h(&[0x4c,0x8b,0x85,0xf8,0xff,0xff,0xff]));
        assert_eq!(enc(|a| a.load(Rax, R9, 8)), h(&[0x49,0x8b,0x81,8,0,0,0]));
        assert_eq!(enc(|a| a.store(Rsp, 8, R10)), h(&[0x4c,0x89,0x94,0x24,8,0,0,0]));
        assert_eq!(enc(|a| a.store(R8, 0, R9)), h(&[0x4d,0x89,0x88,0,0,0,0]));
        assert_eq!(enc(|a| a.movq_xr(0, Rax)), h(&[0x66,0x48,0x0f,0x6e,0xc0]));
        assert_eq!(enc(|a| a.movq_xr(1, Rcx)), h(&[0x66,0x48,0x0f,0x6e,0xc9]));
        assert_eq!(enc(|a| a.movq_rx(Rax, 0)), h(&[0x66,0x48,0x0f,0x7e,0xc0]));
        assert_eq!(enc(|a| a.movq_rx(Rdx, 1)), h(&[0x66,0x48,0x0f,0x7e,0xca]));
        assert_eq!(enc(|a| a.addsd(0, 1)), h(&[0xf2,0x0f,0x58,0xc1]));
        assert_eq!(enc(|a| a.subsd(0, 1)), h(&[0xf2,0x0f,0x5c,0xc1]));
        assert_eq!(enc(|a| a.mulsd(1, 0)), h(&[0xf2,0x0f,0x59,0xc8]));
        assert_eq!(enc(|a| a.divsd(0, 1)), h(&[0xf2,0x0f,0x5e,0xc1]));
        assert_eq!(enc(|a| a.ucomisd(0, 1)), h(&[0x66,0x0f,0x2e,0xc1]));
        assert_eq!(enc(|a| a.cvtsi2sd(0, Rax)), h(&[0xf2,0x48,0x0f,0x2a,0xc0]));
        assert_eq!(enc(|a| a.cvttsd2si(Rcx, 0)), h(&[0xf2,0x48,0x0f,0x2c,0xc8]));
        assert_eq!(enc(|a| a.setcc(A, Rax)), h(&[0x40,0x0f,0x97,0xc0,0x48,0x0f,0xb6,0xc0]));
        assert_eq!(enc(|a| a.setcc(Np, Rcx)), h(&[0x40,0x0f,0x9b,0xc1,0x48,0x0f,0xb6,0xc9]));
        assert_eq!(enc(|a| a.mov_ri(R9, -1)), h(&[0x49,0xb9,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff]));
        assert_eq!(enc(|a| { a.call_rip_mem(); }), h(&[0xff,0x15,0,0,0,0]));
        assert_eq!(enc(|a| a.and_ri32(Rsp, -16)), h(&[0x48,0x81,0xe4,0xf0,0xff,0xff,0xff]));
        assert_eq!(enc(|a| a.sub_ri32(Rsp, 48)), h(&[0x48,0x81,0xec,0x30,0,0,0]));
        assert_eq!(enc(|a| a.store(Rsp, 40, Rax)), h(&[0x48,0x89,0x84,0x24,0x28,0,0,0]));
        assert_eq!(enc(|a| a.load(R9, Rbp, -16)), h(&[0x4c,0x8b,0x8d,0xf0,0xff,0xff,0xff]));
        assert_eq!(enc(|a| a.mov_rr(Rsp, Rbp)), h(&[0x48,0x89,0xec]));
        assert_eq!(enc(|a| a.mov_rr(Rax, Rsp)), h(&[0x48,0x89,0xe0]));
        assert_eq!(enc(|a| a.load(Rsi, Rbp, -24)), h(&[0x48,0x8b,0xb5,0xe8,0xff,0xff,0xff]));
        assert_eq!(enc(|a| a.push(Rsp)), h(&[0x54]));
        assert_eq!(enc(|a| a.pop(Rsi)), h(&[0x5e]));
        assert_eq!(enc(|a| a.movq_xr(2, Rax)), h(&[0x66,0x48,0x0f,0x6e,0xd0]));
        assert_eq!(enc(|a| a.movq_xr(3, Rax)), h(&[0x66,0x48,0x0f,0x6e,0xd8]));
        assert_eq!(enc(|a| a.movq_xr(7, Rax)), h(&[0x66,0x48,0x0f,0x6e,0xf8]));
        assert_eq!(enc(|a| { a.lea_rip(Rdi); }), h(&[0x48,0x8d,0x3d,0,0,0,0]));
        assert_eq!(enc(|a| a.xor_rr(Rbp, Rbp)), h(&[0x48,0x31,0xed]));
        assert_eq!(enc(|a| a.xor_rr(R8, R8)), h(&[0x4d,0x31,0xc0]));
        assert_eq!(enc(|a| a.xor_rr(Rcx, Rcx)), h(&[0x48,0x31,0xc9]));
        assert_eq!(enc(|a| a.mov_rr(R9, Rdx)), h(&[0x49,0x89,0xd1]));
        assert_eq!(enc(|a| a.mov_rr(Rdx, Rsp)), h(&[0x48,0x89,0xe2]));
        assert_eq!(enc(|a| a.load32(Rax, Rcx, 0)), h(&[0x8b,0x81,0,0,0,0]));
        assert_eq!(enc(|a| a.load32(R8, R9, 16)), h(&[0x45,0x8b,0x81,0x10,0,0,0]));
        assert_eq!(enc(|a| a.store32(Rcx, 0, Rax)), h(&[0x89,0x81,0,0,0,0]));
        assert_eq!(enc(|a| a.store32(Rsp, 8, R10)), h(&[0x44,0x89,0x94,0x24,0x08,0,0,0]));
        assert_eq!(enc(|a| a.lock_xadd64(Rcx, 0, Rax)), h(&[0xf0,0x48,0x0f,0xc1,0x81,0,0,0,0]));
        assert_eq!(enc(|a| a.lock_xadd64(R8, 16, R9)), h(&[0xf0,0x4d,0x0f,0xc1,0x88,0x10,0,0,0]));
        assert_eq!(enc(|a| a.lock_xadd32(Rcx, 0, Rax)), h(&[0xf0,0x0f,0xc1,0x81,0,0,0,0]));
        assert_eq!(enc(|a| a.lock_cmpxchg32(Rcx, 0, Rdx)), h(&[0xf0,0x0f,0xb1,0x91,0,0,0,0]));
        assert_eq!(enc(|a| a.xchg32(Rcx, 0, Rax)), h(&[0x87,0x81,0,0,0,0]));
        assert_eq!(enc(|a| a.load_fs0(Rax)), h(&[0x64,0x48,0x8b,0x04,0x25,0,0,0,0]));
        assert_eq!(enc(|a| a.load_fs0(R8)), h(&[0x64,0x4c,0x8b,0x04,0x25,0,0,0,0]));
        assert_eq!(enc(|a| a.pause()), h(&[0xf3,0x90]));
        assert_eq!(enc(|a| a.pop(Rax)), h(&[0x58]));
        assert_eq!(enc(|a| a.pop(Rdi)), h(&[0x5f]));
        assert_eq!(enc(|a| a.xor_rr(Rdi, Rdi)), h(&[0x48,0x31,0xff]));
    }
}
