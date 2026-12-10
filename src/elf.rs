//! Static ELF64 writer: one R+X segment (code, rodata), one R+W zero-filled segment.

pub const CODE_VADDR: u64 = 0x401000;
const PAGE: u64 = 0x1000;

fn align(v: u64, a: u64) -> u64 { (v + a - 1) & !(a - 1) }

pub fn rodata_vaddr(code_len: usize) -> u64 { CODE_VADDR + align(code_len as u64, 16) }

pub fn data_vaddr(code_len: usize, rodata_len: usize) -> u64 {
    align(rodata_vaddr(code_len) + rodata_len as u64, PAGE)
}

pub fn write_static(code: &[u8], rodata: &[u8], data_size: u64, entry_off: usize) -> Vec<u8> {
    let ro_off = align(code.len() as u64, 16) as usize;
    let seg_len = (ro_off + rodata.len()) as u64;
    let mut o = Vec::new();
    let (u16s, u32s, u64s) = (|o: &mut Vec<u8>, v: u16| o.extend(v.to_le_bytes()),
        |o: &mut Vec<u8>, v: u32| o.extend(v.to_le_bytes()),
        |o: &mut Vec<u8>, v: u64| o.extend(v.to_le_bytes()));
    o.extend([0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    u16s(&mut o, 2); // ET_EXEC
    u16s(&mut o, 62); // EM_X86_64
    u32s(&mut o, 1);
    u64s(&mut o, CODE_VADDR + entry_off as u64);
    u64s(&mut o, 64); // phoff
    u64s(&mut o, 0); // shoff
    u32s(&mut o, 0);
    for v in [64u16, 56, 2, 0, 0, 0] { u16s(&mut o, v); } // ehsize phentsize phnum sh*
    // PT_LOAD R+X: file 0x1000 -> CODE_VADDR; PT_LOAD R+W: no file bytes, zero-filled
    let dv = data_vaddr(code.len(), rodata.len());
    for (flags, off, va, filesz, memsz) in
        [(5u32, PAGE, CODE_VADDR, seg_len, seg_len), (6, 0, dv, 0, data_size)]
    {
        u32s(&mut o, 1);
        u32s(&mut o, flags);
        for v in [off, va, va, filesz, memsz, PAGE] { u64s(&mut o, v); }
    }
    o.resize(PAGE as usize, 0);
    o.extend(code);
    o.resize(PAGE as usize + ro_off, 0);
    o.extend(rodata);
    o
}
