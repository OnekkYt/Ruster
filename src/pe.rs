//! PE32+ executable writer: `.text` (RX), `.rdata` (R: IAT, rodata, import directory), `.data` (RW, zero
//! fill, omitted when empty), and for GUI images `.rsrc` (R: the application manifest). No relocations: the image
//! must load at `IMAGE_BASE`.

pub const IMAGE_BASE: u64 = 0x40_0000;
pub const TEXT_RVA: u32 = 0x1000;
const PAGE: u32 = 0x1000;
const FILE_ALIGN: u32 = 0x200;

fn align(v: u32, a: u32) -> u32 { (v + a - 1) & !(a - 1) }

/// Where things land in memory, from the sizes alone, so code can be patched before `write`.
pub struct Layout {
    pub rodata_rva: u32,
    pub data_rva: u32,
    /// IAT slot RVA of `imports[i].1[j]` at `iat[i][j]`
    pub iat: Vec<Vec<u32>>,
}

/// `.rdata` bytes when it starts at `rva`; returns (bytes, import directory offset).
/// Order: IAT (one zero-terminated run per DLL), rodata (16-aligned), descriptors + zero descriptor, ILT, hint/names, DLL names.
fn rdata(rva: u32, rodata: &[u8], imports: &[(&str, Vec<&str>)]) -> (Vec<u8>, usize) {
    let thunks: usize = imports.iter().map(|(_, s)| s.len() + 1).sum();
    let ro_off = (thunks * 8).next_multiple_of(16);
    let idir = (ro_off + rodata.len()).next_multiple_of(8);
    let ilt = (idir + 20 * (imports.len() + 1)).next_multiple_of(8);
    let mut o = vec![0u8; ilt + thunks * 8];
    o[ro_off..ro_off + rodata.len()].copy_from_slice(rodata);
    let mut k = 0; // thunk index, shared by the IAT and the ILT
    for (i, (dll, syms)) in imports.iter().enumerate() {
        let d = idir + 20 * i;
        o[d..d + 4].copy_from_slice(&(rva + (ilt + 8 * k) as u32).to_le_bytes()); // OriginalFirstThunk
        o[d + 16..d + 20].copy_from_slice(&(rva + (8 * k) as u32).to_le_bytes()); // FirstThunk
        for s in syms {
            o.resize(o.len().next_multiple_of(2), 0);
            let hint_name = (rva as u64 + o.len() as u64).to_le_bytes();
            o[8 * k..8 * k + 8].copy_from_slice(&hint_name);
            o[ilt + 8 * k..ilt + 8 * k + 8].copy_from_slice(&hint_name);
            o.extend([0, 0]); // hint
            o.extend(s.bytes().chain([0]));
            k += 1;
        }
        k += 1; // the zero terminator
        let name = rva + o.len() as u32;
        o[d + 12..d + 16].copy_from_slice(&name.to_le_bytes());
        o.extend(dll.bytes().chain([0]));
    }
    (o, idir)
}

/// Application manifest of GUI images: comctl32 v6 (visual styles) and per-monitor DPI awareness.
pub const MANIFEST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

/// `.rsrc` bytes when it starts at `rva`: a resource directory with one entry per level, RT_MANIFEST (24) ->
/// id 1 (CREATEPROCESS_MANIFEST_RESOURCE_ID) -> language 0x409, then the data entry and the manifest.
fn rsrc(rva: u32) -> Vec<u8> {
    let mut o = vec![];
    // IMAGE_RESOURCE_DIRECTORY (16 bytes: one id entry) + its entry (id, offset); the high bit marks a subdirectory.
    for (id, next) in [(24u32, 0x8000_0000 | 24u32), (1, 0x8000_0000 | 48), (0x409, 72)] {
        o.extend([0u8; 14]);
        o.extend(1u16.to_le_bytes());
        o.extend(id.to_le_bytes());
        o.extend(next.to_le_bytes());
    }
    // IMAGE_RESOURCE_DATA_ENTRY: data RVA, size, code page, reserved
    for v in [rva + 88, MANIFEST.len() as u32, 0, 0] { o.extend(v.to_le_bytes()); }
    o.extend(MANIFEST);
    o
}

fn rdata_rva(code_len: usize) -> u32 { align(TEXT_RVA + code_len as u32, PAGE) }

pub fn layout(code_len: usize, rodata_len: usize, imports: &[(&str, Vec<&str>)]) -> Layout {
    let rva = rdata_rva(code_len);
    let (bytes, _) = rdata(rva, &vec![0; rodata_len], imports);
    let mut k = 0;
    let iat = imports.iter().map(|(_, syms)| {
        let v = (k..k + syms.len()).map(|j| rva + 8 * j as u32).collect();
        k += syms.len() + 1;
        v
    }).collect();
    Layout { rodata_rva: rva + (k as u32 * 8).next_multiple_of(16), data_rva: align(rva + bytes.len() as u32, PAGE), iat }
}

/// `code` is placed at `TEXT_RVA`; `code` and `rodata` must already be patched for `layout`'s addresses.
/// `gui`: subsystem 2 (no console) and the `.rsrc` manifest, placed last so `layout` holds either way.
pub fn write(code: &[u8], rodata: &[u8], data_size: u64, entry_off: usize, imports: &[(&str, Vec<&str>)], gui: bool) -> Vec<u8> {
    let rd_rva = rdata_rva(code.len());
    let (rd, idir) = rdata(rd_rva, rodata, imports);
    let thunks: u32 = imports.iter().map(|(_, s)| s.len() as u32 + 1).sum();
    let data_rva = align(rd_rva + rd.len() as u32, PAGE);
    let data_size = u32::try_from(data_size).expect("data too large for a PE image");
    let nsec: u32 = 2 + (data_size > 0) as u32 + gui as u32;
    let headers = align(0x40 + 4 + 20 + 240 + 40 * nsec, FILE_ALIGN);
    let (text_raw, rd_raw) = (align(code.len() as u32, FILE_ALIGN), align(rd.len() as u32, FILE_ALIGN));
    let rsrc_rva = if data_size > 0 { align(data_rva + data_size, PAGE) } else { data_rva };
    let rs = if gui { rsrc(rsrc_rva) } else { vec![] };
    let rs_raw = align(rs.len() as u32, FILE_ALIGN);
    let image = align(rsrc_rva + rs.len() as u32, PAGE);

    let mut o = Vec::new();
    let w16 = |o: &mut Vec<u8>, v: u16| o.extend(v.to_le_bytes());
    let w32 = |o: &mut Vec<u8>, v: u32| o.extend(v.to_le_bytes());
    let w64 = |o: &mut Vec<u8>, v: u64| o.extend(v.to_le_bytes());
    // DOS header: only e_magic and e_lfanew matter
    o.extend(b"MZ");
    o.resize(0x3c, 0);
    w32(&mut o, 0x40);
    o.extend(b"PE\0\0");
    // COFF header
    w16(&mut o, 0x8664); // AMD64
    w16(&mut o, nsec as u16);
    for v in [0u32, 0, 0] { w32(&mut o, v); } // timestamp, symbol table, symbol count
    w16(&mut o, 240); // SizeOfOptionalHeader
    w16(&mut o, 0x23); // RELOCS_STRIPPED | EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE
    // optional header, PE32+
    w16(&mut o, 0x20b);
    w16(&mut o, 0); // linker version
    for v in [text_raw, rd_raw + rs_raw, data_size, TEXT_RVA + entry_off as u32, TEXT_RVA] { w32(&mut o, v); }
    w64(&mut o, IMAGE_BASE);
    for v in [PAGE, FILE_ALIGN] { w32(&mut o, v); }
    for v in [6u16, 0, 0, 0, 6, 0] { w16(&mut o, v); } // OS, image, subsystem versions
    for v in [0, image, headers, 0] { w32(&mut o, v); } // Win32VersionValue, SizeOfImage, SizeOfHeaders, CheckSum
    w16(&mut o, if gui { 2 } else { 3 }); // GUI or console subsystem
    w16(&mut o, 0x8100); // TERMINAL_SERVER_AWARE | NX_COMPAT; no DYNAMIC_BASE (no relocations)
    for v in [8 << 20, 64 << 10, 1 << 20, 4 << 10] { w64(&mut o, v); } // stack reserve/commit, heap reserve/commit
    w32(&mut o, 0); // LoaderFlags
    w32(&mut o, 16);
    for i in 0..16 {
        let (rva, size) = match i {
            1 if thunks > 0 => (rd_rva + idir as u32, 20 * (imports.len() as u32 + 1)),
            2 if gui => (rsrc_rva, rs.len() as u32),
            12 if thunks > 0 => (rd_rva, 8 * thunks),
            _ => (0, 0),
        };
        w32(&mut o, rva);
        w32(&mut o, size);
    }
    // section headers: name, VirtualSize, RVA, SizeOfRawData, PointerToRawData, 3 unused, characteristics
    let mut section = |name: &[u8; 8], vsize: u32, rva: u32, raw: u32, ptr: u32, chars: u32| {
        o.extend(name);
        for v in [vsize, rva, raw, ptr, 0, 0, 0] { w32(&mut o, v); }
        w32(&mut o, chars);
    };
    section(b".text\0\0\0", code.len() as u32, TEXT_RVA, text_raw, headers, 0x6000_0020); // CODE | EXECUTE | READ
    section(b".rdata\0\0", rd.len() as u32, rd_rva, rd_raw, headers + text_raw, 0x4000_0040); // INITIALIZED_DATA | READ
    if data_size > 0 {
        section(b".data\0\0\0", data_size, data_rva, 0, 0, 0xc000_0080); // UNINITIALIZED_DATA | READ | WRITE
    }
    if gui {
        section(b".rsrc\0\0\0", rs.len() as u32, rsrc_rva, rs_raw, headers + text_raw + rd_raw, 0x4000_0040); // INITIALIZED_DATA | READ
    }
    o.resize(headers as usize, 0);
    o.extend(code);
    o.resize((headers + text_raw) as usize, 0);
    o.extend(&rd);
    o.resize((headers + text_raw + rd_raw) as usize, 0);
    o.extend(&rs);
    o.resize((headers + text_raw + rd_raw + rs_raw) as usize, 0);
    o
}
