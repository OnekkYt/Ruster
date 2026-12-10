//! Minimal x86-64 encoder. Memory operands are always `[base + disp32]`.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reg { Rax = 0, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11 }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cond { O = 0, E = 4, Ne = 5, L = 0xC, Le = 0xE, G = 0xF, Ge = 0xD }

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
    pub fn load(&mut self, dst: Reg, base: Reg, disp: i32) { self.mem(&[0x8B], dst as u8, base, disp) }
    pub fn store(&mut self, base: Reg, disp: i32, src: Reg) { self.mem(&[0x89], src as u8, base, disp) }
    pub fn load8(&mut self, dst: Reg, base: Reg, disp: i32) { self.mem(&[0x0F, 0xB6], dst as u8, base, disp) }
    pub fn store8(&mut self, base: Reg, disp: i32, src: Reg) { self.mem(&[0x88], src as u8, base, disp) }
    pub fn add_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x01], src as u8, dst as u8) }
    pub fn sub_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x29], src as u8, dst as u8) }
    pub fn imul_rr(&mut self, dst: Reg, src: Reg) { self.rr(&[0x0F, 0xAF], dst as u8, src as u8) }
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
    pub fn lea_rip(&mut self, dst: Reg) -> usize {
        let d = dst as u8;
        self.b(&[rex(d, 0), 0x8D, (d & 7) << 3 | 5]);
        self.b(&[0; 4]);
        self.code.len() - 4
    }
    pub fn patch_rel32(&mut self, at: usize, target: usize) {
        let v = (target as i64 - (at as i64 + 4)) as i32;
        self.code[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Reg::*;

    fn enc(f: impl FnOnce(&mut Asm)) -> Vec<u8> { let mut a = Asm::new(); f(&mut a); a.code }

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
}
