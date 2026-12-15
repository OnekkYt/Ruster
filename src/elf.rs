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

pub const BASE_VADDR: u64 = 0x400000;
const INTERP: &[u8] = b"/lib64/ld-linux-x86-64.so.2\0";

pub struct DynamicLayout {
    pub rodata_vaddr: u64,
    pub data_vaddr: u64,
    pub got: Vec<u64>,
}

struct DynPlan {
    ro_off: u64,
    hash_off: u64,
    dynsym_off: u64,
    dynstr_off: u64,
    dynstr: Vec<u8>,
    lib_offs: Vec<u64>,
    sym_offs: Vec<u64>,
    rela_off: u64,
    rela_len: u64,
    rx_len: u64,
    rw_file_off: u64,
    rw_vaddr: u64,
    dyn_len: u64,
    got_off: u64,
    got_len: u64,
    data_off: u64,
}

fn dyn_plan(code_len: usize, rodata_len: usize, libs: &[&str], syms: &[&str]) -> DynPlan {
    let ro_off = align(code_len as u64, 16);
    let hash_off = align(ro_off + rodata_len as u64, 8);
    let hash_len = (4 + syms.len() as u64) * 4;
    let dynsym_off = align(hash_off + hash_len, 8);
    let dynsym_len = (1 + syms.len() as u64) * 24;
    let dynstr_off = dynsym_off + dynsym_len;
    let mut dynstr = vec![0u8];
    let mut lib_offs = Vec::with_capacity(libs.len());
    for lib in libs {
        lib_offs.push(dynstr.len() as u64);
        dynstr.extend_from_slice(lib.as_bytes());
        dynstr.push(0);
    }
    let mut sym_offs = Vec::with_capacity(syms.len());
    for sym in syms {
        sym_offs.push(dynstr.len() as u64);
        dynstr.extend_from_slice(sym.as_bytes());
        dynstr.push(0);
    }
    let rela_off = align(dynstr_off + dynstr.len() as u64, 8);
    let rela_len = syms.len() as u64 * 24;
    let rx_len = rela_off + rela_len;
    let rw_file_off = align(PAGE + rx_len, PAGE);
    let rw_vaddr = align(CODE_VADDR + rx_len, PAGE);
    let dyn_len = (libs.len() as u64 + 9) * 16;
    let got_off = dyn_len;
    let got_len = syms.len() as u64 * 8;
    let data_off = align(got_off + got_len, 8);
    DynPlan {
        ro_off, hash_off, dynsym_off, dynstr_off, dynstr, lib_offs, sym_offs,
        rela_off, rela_len, rx_len, rw_file_off, rw_vaddr, dyn_len, got_off, got_len, data_off,
    }
}

pub fn dynamic_layout(code_len: usize, rodata_len: usize, libs: &[&str], syms: &[&str]) -> DynamicLayout {
    let p = dyn_plan(code_len, rodata_len, libs, syms);
    DynamicLayout {
        rodata_vaddr: CODE_VADDR + p.ro_off,
        data_vaddr: p.rw_vaddr + p.data_off,
        got: (0..syms.len()).map(|i| p.rw_vaddr + p.got_off + 8 * i as u64).collect(),
    }
}

pub fn write_dynamic(code: &[u8], rodata: &[u8], data_size: u64, entry_off: usize, libs: &[&str], syms: &[&str]) -> Vec<u8> {
    let p = dyn_plan(code.len(), rodata.len(), libs, syms);
    let phnum = 7u16;
    let ph_size = phnum as u64 * 56;
    let interp_off = 64 + ph_size;
    let r_len = interp_off + INTERP.len() as u64;
    let mut o = Vec::new();
    let u16s = |o: &mut Vec<u8>, v: u16| o.extend(v.to_le_bytes());
    let u32s = |o: &mut Vec<u8>, v: u32| o.extend(v.to_le_bytes());
    let u64s = |o: &mut Vec<u8>, v: u64| o.extend(v.to_le_bytes());
    let i64s = |o: &mut Vec<u8>, v: i64| o.extend(v.to_le_bytes());

    o.extend([0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    u16s(&mut o, 2); // ET_EXEC
    u16s(&mut o, 62); // EM_X86_64
    u32s(&mut o, 1);
    u64s(&mut o, CODE_VADDR + entry_off as u64);
    u64s(&mut o, 64); // e_phoff
    u64s(&mut o, 0); // e_shoff
    u32s(&mut o, 0);
    for v in [64u16, 56, phnum, 0, 0, 0] { u16s(&mut o, v); }

    let mut phdr = |ty: u32, flags: u32, off: u64, va: u64, filesz: u64, memsz: u64, al: u64| {
        u32s(&mut o, ty);
        u32s(&mut o, flags);
        for v in [off, va, va, filesz, memsz, al] { u64s(&mut o, v); }
    };
    phdr(6, 4, 64, BASE_VADDR + 64, ph_size, ph_size, 8); // PT_PHDR
    phdr(3, 4, interp_off, BASE_VADDR + interp_off, INTERP.len() as u64, INTERP.len() as u64, 1); // PT_INTERP
    phdr(1, 4, 0, BASE_VADDR, r_len, r_len, PAGE); // PT_LOAD R
    phdr(1, 5, PAGE, CODE_VADDR, p.rx_len, p.rx_len, PAGE); // PT_LOAD RX
    phdr(1, 6, p.rw_file_off, p.rw_vaddr, p.got_off + p.got_len, p.data_off + data_size, PAGE); // PT_LOAD RW
    phdr(2, 6, p.rw_file_off, p.rw_vaddr, p.dyn_len, p.dyn_len, 8); // PT_DYNAMIC
    phdr(0x6474e551, 6, 0, 0, 0, 0, 16); // PT_GNU_STACK (RW)

    o.extend_from_slice(INTERP);
    o.resize(PAGE as usize, 0);
    o.extend_from_slice(code);
    o.resize((PAGE + p.ro_off) as usize, 0);
    o.extend_from_slice(rodata);

    // .hash: nbucket=1, nchain=syms.len()+1, bucket[0]=0, chain=[0..]
    o.resize((PAGE + p.hash_off) as usize, 0);
    u32s(&mut o, 1);
    u32s(&mut o, syms.len() as u32 + 1);
    for _ in 0..syms.len() + 2 { u32s(&mut o, 0); }

    // .dynsym: STN_UNDEF followed by STB_GLOBAL | STT_FUNC entries
    o.resize((PAGE + p.dynsym_off) as usize, 0);
    o.extend([0u8; 24]);
    for &off in &p.sym_offs {
        u32s(&mut o, off as u32);
        o.extend([0x12u8, 0, 0, 0]);
        u64s(&mut o, 0);
        u64s(&mut o, 0);
    }

    // .dynstr
    o.extend_from_slice(&p.dynstr);

    // .rela.dyn: R_X86_64_GLOB_DAT (6) into GOT
    o.resize((PAGE + p.rela_off) as usize, 0);
    for i in 0..syms.len() {
        u64s(&mut o, p.rw_vaddr + p.got_off + 8 * i as u64);
        u64s(&mut o, ((1 + i as u64) << 32) | 6);
        i64s(&mut o, 0);
    }

    // .dynamic + zero-initialized .got
    o.resize(p.rw_file_off as usize, 0);
    let mut dyn_ent = |tag: i64, val: u64| { i64s(&mut o, tag); u64s(&mut o, val); };
    for &off in &p.lib_offs { dyn_ent(1, off); } // DT_NEEDED
    dyn_ent(4, CODE_VADDR + p.hash_off); // DT_HASH
    dyn_ent(5, CODE_VADDR + p.dynstr_off); // DT_STRTAB
    dyn_ent(6, CODE_VADDR + p.dynsym_off); // DT_SYMTAB
    dyn_ent(7, CODE_VADDR + p.rela_off); // DT_RELA
    dyn_ent(8, p.rela_len); // DT_RELASZ
    dyn_ent(9, 24); // DT_RELAENT
    dyn_ent(10, p.dynstr.len() as u64); // DT_STRSZ
    dyn_ent(11, 24); // DT_SYMENT
    dyn_ent(0, 0); // DT_NULL
    o.resize((p.rw_file_off + p.got_off + p.got_len) as usize, 0);
    o
}

