use ruster::elf;
use ruster::x86::{Asm, Reg::*};
use std::os::unix::fs::PermissionsExt;

#[test]
fn elf_exits_42() {
    let mut a = Asm::new();
    a.mov_ri(Rax, 60);
    a.mov_ri(Rdi, 42);
    a.syscall();
    let bin = elf::write_static(&a.code, &[], 0, 0);
    let path = std::env::temp_dir().join(format!("ruster_exit42_{}", std::process::id()));
    std::fs::write(&path, bin).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let status = exec_retry(&path, None).status;
    let _ = std::fs::remove_file(&path);
    assert_eq!(status.code(), Some(42));
}

use std::path::{Path, PathBuf};
use std::process::Command;

fn ruster(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ruster")).args(args).output().unwrap()
}

/// Run `path`, retrying ETXTBSY: a forked child of a parallel test can briefly hold the fresh file open.
/// `stdin`, if given, is a file piped to the program; otherwise stdin is empty. The current folder is the temp
/// folder, so test programs use relative file names, as the Windows test pack runs them next to its exes.
fn exec_retry(path: &Path, stdin: Option<&Path>) -> std::process::Output {
    let mut tries = 0;
    loop {
        let mut cmd = Command::new(path);
        cmd.current_dir(std::env::temp_dir());
        cmd.stdin(match stdin {
            Some(p) => std::process::Stdio::from(std::fs::File::open(p).unwrap()),
            None => std::process::Stdio::null(),
        });
        match cmd.output() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => break r.unwrap(),
        }
    }
}

fn unique_out(src: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let stem = src.file_stem().unwrap().to_string_lossy();
    std::env::temp_dir().join(format!("ruster_{}_{}_{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst), stem))
}

/// Compile `path`; returns (exit code, stderr).
fn compile(path: &Path) -> (i32, String) {
    let out = unique_out(path);
    let target = header(path, "target").unwrap_or_else(|| if cfg!(windows) { "windows" } else { "linux" }.into());
    let r = ruster(&["build", "--target", &target, path.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    let _ = std::fs::remove_file(&out);
    (r.status.code().unwrap_or(-1), String::from_utf8_lossy(&r.stderr).into_owned())
}

/// Compile and run `path` with `--leak-check`; returns (exit code, stdout, stderr).
/// `codegen` is the value of RUSTER_CODEGEN (see `codegen::Mode`): a program must behave the same in every mode.
fn run_program(path: &Path, codegen: &str) -> (i32, String, String) {
    let out = unique_out(path);
    let b = Command::new(env!("CARGO_BIN_EXE_ruster"))
        .args(["build", path.to_str().unwrap(), "-o", out.to_str().unwrap(), "--leak-check"])
        .env("RUSTER_CODEGEN", codegen)
        .output()
        .unwrap();
    assert_eq!(b.status.code(), Some(0), "{}: {}", path.display(), String::from_utf8_lossy(&b.stderr));
    let stdin = path.with_extension("stdin");
    let r = exec_retry(&out, stdin.is_file().then_some(&stdin));
    let _ = std::fs::remove_file(&out);
    (
        r.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&r.stdout).into_owned(),
        String::from_utf8_lossy(&r.stderr).into_owned(),
    )
}

const MODES: [&str; 3] = ["", "slots", "poison"];

fn rus_files(dir: &str) -> Vec<PathBuf> {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(dir);
    let mut v: Vec<PathBuf> = match std::fs::read_dir(d) {
        // A subfolder is one multi-file test whose entry is its `main.rus`.
        Ok(rd) => rd
            .map(|e| e.unwrap().path())
            .filter_map(|p| if p.is_dir() { Some(p.join("main.rus")) } else { p.extension().map_or(false, |e| e == "rus").then_some(p) })
            .collect(),
        Err(_) => vec![], // missing folder = nothing to run
    };
    v.sort();
    v
}

/// Value of the first `# <key>: ...` header line.
fn header(path: &Path, key: &str) -> Option<String> {
    let pre = format!("# {}:", key);
    std::fs::read_to_string(path).unwrap().lines().find_map(|l| l.strip_prefix(&pre).map(|s| s.trim().to_string()))
}

/// Each `tests/programs/x.rus` must exit 0 with stdout equal to `x.expected` and no stderr (no leak report).
#[test]
fn programs() {
    for (p, mode) in rus_files("programs").into_iter().flat_map(|p| MODES.map(|m| (p.clone(), m))) {
        let (code, out, err) = run_program(&p, mode);
        let want = std::fs::read_to_string(p.with_extension("expected"))
            .unwrap_or_else(|_| panic!("{}: missing .expected file", p.display()));
        assert_eq!(code, 0, "{}: stderr {}", p.display(), err);
        assert_eq!(out, want, "{}", p.display());
        assert_eq!(err, "", "{}", p.display());
    }
}

/// Each `tests/panics/x.rus` has `# panic: <msg>`; expects exit 101 and stderr containing it.
#[test]
fn panics() {
    for (p, mode) in rus_files("panics").into_iter().flat_map(|p| MODES.map(|m| (p.clone(), m))) {
        let want = header(&p, "panic").unwrap_or_else(|| panic!("{}: no # panic: header", p.display()));
        let (code, _, err) = run_program(&p, mode);
        assert_eq!(code, 101, "{}", p.display());
        assert!(err.contains(&want), "{}: stderr {:?} lacks {:?}", p.display(), err, want);
    }
}

/// Each `tests/errors/x.rus` has `# error: <substring>`; expects exit 1 and stderr containing it.
#[test]
fn errors() {
    for p in rus_files("errors") {
        let want = header(&p, "error").unwrap_or_else(|| panic!("{}: no # error: header", p.display()));
        let (code, err) = compile(&p);
        assert_eq!(code, 1, "{}: {}", p.display(), err);
        assert!(err.contains(&want), "{}: stderr {:?} lacks {:?}", p.display(), err, want);
    }
}

mod ir_tests {
    use ruster::{codegen, elf};
    use ruster::ir::{BinOp, FnBuilder, Inst::*, Module};
    use ruster::x86::Cond;
    use std::os::unix::fs::PermissionsExt;

    fn run_elf(bin: Vec<u8>) -> (i32, Vec<u8>, Vec<u8>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("ruster_ir_{}_{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::write(&path, bin).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut tries = 0;
        let r = loop {
            match std::process::Command::new(&path).output() {
                Err(e) if e.raw_os_error() == Some(26) && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                r => break r.unwrap(),
            }
        };
        let _ = std::fs::remove_file(&path);
        // Killed by a signal: minus the signal number.
        (r.status.code().unwrap_or_else(|| -std::os::unix::process::ExitStatusExt::signal(&r.status).unwrap()), r.stdout, r.stderr)
    }

    fn module(funcs: Vec<ruster::ir::Func>) -> Module {
        Module { funcs, rodata: vec![], rodata_funcs: vec![], data: vec![] }
    }

    #[test]
    fn ir_trap_kills_with_sigill() {
        let mut s = FnBuilder::new("_start", 0);
        s.push(Trap);
        assert_eq!(run_elf(codegen::compile(&module(vec![s.finish()]), "_start", codegen::Target::Linux)).0, -4);
    }

    #[test]
    fn ir_exit_code() {
        let mut add = FnBuilder::new("add", 2);
        let r = add.vreg();
        add.push(Bin(BinOp::Add, r, add.param(0), add.param(1)));
        add.push(Ret(Some(r)));
        let mut s = FnBuilder::new("_start", 0);
        let (a, b, r, nr) = (s.vreg(), s.vreg(), s.vreg(), s.vreg());
        s.push(Const(a, 40));
        s.push(Const(b, 2));
        s.push(Call(Some(r), "add".into(), vec![a, b]));
        s.push(Const(nr, 60));
        s.push(Syscall(r, vec![nr, r]));
        s.push(Jump(0));
        let m = module(vec![add.finish(), s.finish()]);
        assert_eq!(run_elf(codegen::compile(&m, "_start", codegen::Target::Linux)).0, 42);
    }

    #[test]
    fn ir_branch_loop() {
        let mut s = FnBuilder::new("_start", 0);
        let (i, sum, one, lim, c, nr) = (s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg());
        let (head, body, done) = (s.block(), s.block(), s.block());
        s.push(Const(i, 1));
        s.push(Const(sum, 0));
        s.push(Const(one, 1));
        s.push(Const(lim, 10));
        s.push(Jump(head));
        s.switch_to(head);
        s.push(Cmp(Cond::Le, c, i, lim));
        s.push(Branch(c, body, done));
        s.switch_to(body);
        s.push(Bin(BinOp::Add, sum, sum, i));
        s.push(Bin(BinOp::Add, i, i, one));
        s.push(Jump(head));
        s.switch_to(done);
        s.push(Const(nr, 60));
        s.push(Syscall(sum, vec![nr, sum]));
        s.push(Jump(done));
        assert_eq!(run_elf(codegen::compile(&module(vec![s.finish()]), "_start", codegen::Target::Linux)).0, 55);
    }

    #[test]
    fn ir_rodata_write() {
        let mut s = FnBuilder::new("_start", 0);
        let (nr, fd, p, n, ex) = (s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg());
        s.push(Const(nr, 1));
        s.push(Const(fd, 1));
        s.push(AddrData(p, "b".into()));
        s.push(Const(n, 6));
        s.push(Syscall(nr, vec![nr, fd, p, n]));
        s.push(Const(ex, 60));
        s.push(Const(n, 0));
        s.push(Syscall(ex, vec![ex, n]));
        s.push(Jump(0));
        let m = Module {
            funcs: vec![s.finish()],
            rodata: vec![("a".into(), b"xyz".to_vec()), ("b".into(), b"hello\n".to_vec())],
            rodata_funcs: vec![],
            data: vec![],
        };
        let (code, out, _) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, out), (0, b"hello\n".to_vec()));
    }

    #[test]
    fn ir_data_store_load_and_arith() {
        // store 7 in data "x" and byte 3 in "y"; load back; exercise ops; exit with result
        let mut s = FnBuilder::new("_start", 0);
        let v = |s: &mut FnBuilder| s.vreg();
        let (px, py, seven, three, a, b, t, nr) = (v(&mut s), v(&mut s), v(&mut s), v(&mut s), v(&mut s), v(&mut s), v(&mut s), v(&mut s));
        let (big, one, ovf) = (v(&mut s), v(&mut s), s.block());
        let ok = s.block();
        s.push(AddrData(px, "x".into()));
        s.push(AddrData(py, "y".into()));
        s.push(Const(seven, 7));
        s.push(Const(three, 3));
        s.push(Store(px, 8, seven));
        s.push(Store8(py, 1, three));
        s.push(Load(a, px, 8)); // 7
        s.push(Load8(b, py, 1)); // 3
        s.push(Bin(BinOp::Shl, t, a, b)); // 56
        s.push(Bin(BinOp::Or, t, t, three)); // 59
        s.push(Bin(BinOp::Xor, t, t, a)); // 60
        s.push(Bin(BinOp::And, t, t, t));
        s.push(Rem(a, t, seven)); // 60 % 7 = 4
        s.push(Div(b, t, seven)); // 8
        s.push(Bin(BinOp::Shr, b, b, three)); // 1
        s.push(Bin(BinOp::Add, a, a, b)); // 5
        s.push(Const(big, i64::MAX));
        s.push(Const(one, 1));
        s.push(AddO(t, big, one, ovf)); // overflows -> ovf
        s.push(Jump(ok));
        s.switch_to(ok);
        s.push(Const(nr, 60));
        s.push(Const(a, 99));
        s.push(Syscall(nr, vec![nr, a]));
        s.push(Jump(ok));
        s.switch_to(ovf);
        s.push(Const(nr, 60));
        s.push(Syscall(nr, vec![nr, a]));
        s.push(Jump(ovf));
        let m = Module { funcs: vec![s.finish()], rodata: vec![], rodata_funcs: vec![], data: vec![("x".into(), 16), ("y".into(), 4)] };
        assert_eq!(run_elf(codegen::compile(&m, "_start", codegen::Target::Linux)).0, 5);
    }

    /// Random functions over a fixed set of vregs: any block can jump to any other (a counter ends it), overflow blocks
    /// read what the failed operation would have replaced, args spill over the argument registers, callees are called
    /// directly and through addresses, imports of both conventions are called and call back. Every value goes into the
    /// result, which must not depend on the codegen mode.
    /// `RUSTER_FUZZ=<first seed>,<count>` runs others.
    #[test]
    fn random_ir_is_the_same_in_every_mode() {
        use ruster::ir::{BlockId, FCond, FOp, Inst, V};
        struct Rng(u64);
        impl Rng {
            fn n(&mut self, n: usize) -> usize {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (self.0 >> 33) as usize % n
            }
            fn of<T: std::marker::Copy>(&mut self, xs: &[T]) -> T { let i = self.n(xs.len()); xs[i] }
        }
        const INTS: [i64; 16] = [0, 1, -1, 2, 7, 8, 63, 127, 128, -129, 1000, i64::MAX, i64::MIN, 1 << 31, -(1 << 31), 1 << 40];
        const CONDS: [Cond; 6] = [Cond::E, Cond::Ne, Cond::L, Cond::Le, Cond::G, Cond::Ge];
        // stand-ins for imports, named after how many integer (and float) args they take
        const WIN: [&str; 8] = ["0", "1", "2", "3", "4", "5", "6", "7"];
        const SYSV: [[&str; 4]; 9] = [
            ["00", "01", "02", "03"], ["10", "11", "12", "13"], ["20", "21", "22", "23"], ["30", "31", "32", "33"], ["40", "41", "42", "43"],
            ["50", "51", "52", "53"], ["60", "61", "62", "63"], ["70", "71", "72", "73"], ["80", "81", "82", "83"],
        ];
        /// The program with its imports: each checks the alignment of rsp (and `al`), makes a number out of its args and
        /// changes every register its convention lets it change; `back` calls `cbw`/`cbs` and checks what those must keep.
        fn link(c: codegen::Code) -> Vec<u8> {
            use ruster::x86::{Asm, Reg::{self, *}};
            const K: i64 = 0x5a5a_1234_5678_9abc;
            const WARGS: [Reg; 4] = [Rcx, Rdx, R8, R9];
            const SARGS: [Reg; 6] = [Rdi, Rsi, Rdx, Rcx, R8, R9];
            let mut a = Asm { code: c.code };
            let (mut bad, mut table): (Vec<usize>, Vec<(bool, &str, usize)>) = (vec![], vec![]);
            let all = WIN.iter().enumerate().map(|(n, s)| (true, *s, n, 0)).chain((0..9).flat_map(|n| (0..4).map(move |m| (false, SYSV[n][m], n, m))));
            for (win, name, n, m) in all.chain([(true, "back", 0, 0), (false, "back", 0, 0)]) {
                table.push((win, name, a.code.len()));
                a.mov_rr(R10, Rsp);
                a.and_ri32(R10, 15);
                a.sub_ri32(R10, 8);
                bad.push(a.jcc_rel32(Cond::Ne));
                if !win {
                    a.sub_ri32(Rax, m as i32);
                    bad.push(a.jcc_rel32(Cond::Ne));
                }
                if win { for off in [8, 16, 24, 32] { a.store(Rsp, off, R10); } } // the shadow space is the callee's
                a.mov_ri(Rax, n as i64);
                let regs: &[Reg] = if win { &WARGS } else { &SARGS };
                if name == "back" {
                    let keep: &[Reg] = if win { &[Rbp, Rbx, R12, R13, R14, R15, Rsi, Rdi] } else { &[Rbp, Rbx, R12, R13, R14, R15] };
                    let (first, space) = if win { (32, 88) } else { (0, 56) }; // leaves rsp aligned after the pushes
                    for r in keep { a.push(*r); }
                    a.sub_ri32(Rsp, space);
                    for r in keep { a.mov_ri(*r, K); }
                    if win { for x in 6..8 { a.movq_xr(x, Rbx); } }
                    for i in 0..10 {
                        a.mov_ri(R11, i as i64 * 1234567 - 3);
                        match regs.get(i) { Some(r) => a.mov_rr(*r, R11), None => a.store(Rsp, first + 8 * (i - regs.len()) as i32, R11) }
                    }
                    let at = a.call_rel32();
                    a.patch_rel32(at, c.func_off[if win { "cbw" } else { "cbs" }]);
                    a.mov_ri(R11, K);
                    for r in keep { a.cmp_rr(*r, R11); bad.push(a.jcc_rel32(Cond::Ne)); }
                    if win { for x in 6..8 { a.movq_rx(R10, x); a.cmp_rr(R10, R11); bad.push(a.jcc_rel32(Cond::Ne)); } }
                    a.add_ri32(Rsp, space);
                    for r in keep.iter().rev() { a.pop(*r); }
                }
                for i in 0..n {
                    a.imul_rri32(Rax, Rax, 31);
                    match regs.get(i) {
                        Some(r) => a.add_rr(Rax, *r),
                        None => { a.load(R10, Rsp, if win { 40 } else { 8 } + 8 * (i - regs.len()) as i32); a.add_rr(Rax, R10) }
                    }
                }
                for x in 0..m { a.imul_rri32(Rax, Rax, 31); a.movq_rx(R10, x as u8); a.add_rr(Rax, R10); }
                for r in [Rcx, Rdx, R8, R9, R10, R11] { a.mov_ri(r, K); }
                if !win { for r in [Rsi, Rdi] { a.mov_ri(r, K); } }
                for x in 0..if win { 6 } else { 8 } { a.movq_xr(x, R10); }
                a.ret();
            }
            for at in bad { a.patch_rel32(at, a.code.len()); }
            a.ud2();
            let rodata: Vec<u8> = table.iter().flat_map(|t| (elf::CODE_VADDR + t.2 as u64).to_le_bytes()).collect();
            let (ro, data) = (elf::rodata_vaddr(a.code.len()) - elf::CODE_VADDR, elf::data_vaddr(a.code.len(), rodata.len()) - elf::CODE_VADDR);
            for (win, list) in [(true, &c.imports), (false, &c.sysv_imports)] {
                for (at, _, sym) in list { a.patch_rel32(*at, ro as usize + 8 * table.iter().position(|t| (t.0, t.1) == (win, *sym)).unwrap()); }
            }
            for (at, sym) in &c.data { a.patch_rel32(*at, data as usize + if sym == "mem" { 96 } else { 0 }); } // written out after the results
            elf::write_static(&a.code, &rodata, 160, c.func_off["_start"])
        }
        let func = |r: &mut Rng, name: &str, nparams: u32, callees: &[(String, u32)]| {
            let mut f = FnBuilder::new(name, nparams);
            let (mem, target, fuel, stop) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
            f.push(AddrData(mem, "mem".into()));
            let consts: Vec<V> = (0..6).map(|_| { let v = f.vreg(); f.push(Const(v, r.of(&INTS))); v }).collect();
            let nvars = 3 + r.n(28);
            let vars: Vec<V> = (0..nparams).chain((0..nvars).map(|_| f.vreg())).collect();
            for &v in &vars[nparams as usize..] {
                let k = if r.n(3) == 0 { (r.n(2000) as f64 / 8.0 - 100.0).to_bits() as i64 } else { r.of(&INTS) };
                f.push(Const(v, k));
            }
            let (nblocks, out) = (1 + r.n(9), f.block());
            let blocks: Vec<BlockId> = (0..nblocks).map(|_| f.block()).collect();
            f.push(Const(fuel, 12));
            f.push(Jump(blocks[0]));
            for &b in &blocks {
                f.switch_to(b);
                let body = f.block();
                let (one, zero) = (f.vreg(), f.vreg());
                f.push(Const(one, 1));
                f.push(Const(zero, 0));
                f.push(Bin(BinOp::Sub, fuel, fuel, one));
                f.push(Cmp(Cond::Le, stop, fuel, zero));
                f.push(Branch(stop, out, body));
                f.switch_to(body);
                let mut temps: Vec<V> = vec![]; // written once, in this block
                for _ in 0..r.n(14) {
                    let any = |r: &mut Rng| match r.n(4) { 0 => r.of(&consts), 1 if !temps.is_empty() => r.of(&temps), _ => r.of(&vars) };
                    let (x, y, z) = (any(r), any(r), any(r));
                    let d = if r.n(3) == 0 { f.vreg() } else { r.of(&vars) };
                    let off = 8 * r.n(8) as i32;
                    let other = r.of(&blocks);
                    let fc = r.of(&[FCond::Eq, FCond::Ne, FCond::Lt, FCond::Le, FCond::Gt, FCond::Ge]);
                    let i: Inst = match r.n(33) {
                        0 => Copy(d, x),
                        1 => Const(d, r.of(&INTS)),
                        2..=6 => Bin(r.of(&[BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::And, BinOp::Or, BinOp::Xor, BinOp::Shl, BinOp::Shr]), d, x, y),
                        7 => AddO(d, x, y, other),
                        8 => SubO(d, x, y, other),
                        9 => MulO(d, x, y, other),
                        10 => NegO(d, x, other),
                        11 => { // a divisor from 1 to 255
                            let (t, m) = (f.vreg(), f.vreg());
                            f.push(Const(m, 254));
                            f.push(Bin(BinOp::And, t, y, m));
                            f.push(Bin(BinOp::Or, t, t, one));
                            if r.n(2) == 0 { Div(d, x, t) } else { Rem(d, x, t) }
                        }
                        12 => { // a constant divisor
                            let t = f.vreg();
                            f.push(Const(t, r.of(&[2, 3, -3, 7, 10, 64, 1000, -1024, 1 << 33])));
                            if r.n(2) == 0 { Div(d, x, t) } else { Rem(d, x, t) }
                        }
                        13 | 14 => Cmp(r.of(&CONDS), d, x, y),
                        15 | 16 => FBin(r.of(&[FOp::Add, FOp::Sub, FOp::Mul, FOp::Div]), d, x, y),
                        17 => FCmp(fc, d, x, y),
                        18 => IntToF(d, x),
                        19 => FToInt(d, x, other),
                        20 => FNeg(d, x),
                        31 => FSqrt(d, x),
                        32 => MulHi(d, x, y),
                        21 => if off > 40 { Load32(d, mem, off + 4) } else if off > 24 { Load8(d, mem, off + 3) } else { Load(d, mem, off) },
                        22 => if off > 40 { Store32(mem, off, x) } else if off > 24 { Store8(mem, off + 1, x) } else { Store(mem, off, x) },
                        23 => match r.n(4) {
                            0 => AtomicAdd64(d, mem, x),
                            1 => AtomicAdd32(d, mem, x),
                            2 => AtomicXchg32(d, mem, x),
                            _ => AtomicCas32(d, mem, x, y),
                        },
                        24 => { // close(-1) = -EBADF, whatever the other args
                            let (nr, bad) = (f.vreg(), f.vreg());
                            f.push(Const(nr, 3));
                            f.push(Const(bad, -1));
                            Syscall(d, vec![nr, bad, x, y, z, x, y])
                        }
                        25 => {
                            let n = r.n(8);
                            if r.n(3) == 0 { CallImport(Some(d), "w", "back", vec![]) } else { CallImport(Some(d), "w", WIN[n], (0..n).map(|_| any(r)).collect()) }
                        }
                        26 => {
                            let (n, m) = (r.n(9), r.n(4));
                            if r.n(3) == 0 { CallSysV(Some(d), "s", "back", vec![], vec![]) } else {
                                CallSysV(Some(d), "s", SYSV[n][m], (0..n).map(|_| any(r)).collect(), (0..m).map(|_| any(r)).collect())
                            }
                        }
                        _ if !callees.is_empty() => {
                            let (name, n) = &callees[r.n(callees.len())];
                            let args = (0..*n).map(|_| any(r)).collect();
                            let d = if r.n(5) == 0 { None } else { Some(d) };
                            if r.n(3) == 0 { f.push(AddrFunc(target, name.clone())); CallInd(d, target, args) } else { Call(d, name.clone(), args) }
                        }
                        _ => Copy(d, y),
                    };
                    if let Some(d) = i.def().filter(|d| !vars.contains(d)) { temps.push(d) }
                    f.push(i);
                }
                let (x, y) = (r.of(&vars), r.of(&vars));
                let (t, e) = (r.of(&blocks), r.of(&blocks));
                match r.n(4) {
                    0 => f.push(Jump(t)),
                    1 => f.push(Branch(x, t, e)),
                    k => {
                        let c = f.vreg();
                        f.push(if k == 2 { Cmp(r.of(&CONDS), c, x, y) } else { FCmp(FCond::Lt, c, x, y) });
                        f.push(Branch(c, t, e));
                    }
                }
            }
            f.switch_to(out);
            let (h, k, all) = (f.vreg(), f.vreg(), r.n(2) == 0); // else some vregs die early
            f.push(Const(h, 1));
            f.push(Const(k, 1000003));
            for v in vars.into_iter().filter(|_| all || r.n(3) == 0) { f.push(Bin(BinOp::Mul, h, h, k)); f.push(Bin(BinOp::Xor, h, h, v)); }
            f.push(Ret(Some(h)));
            f.finish()
        };
        let range = std::env::var("RUSTER_FUZZ").unwrap_or("1,150".into());
        let (first, count) = range.split_once(',').map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap())).unwrap();
        for seed in first..first + count {
            let mut r = Rng(seed);
            let mut callees: Vec<(String, u32)> = vec![];
            let mut funcs = vec![];
            for i in 0..12 {
                let (name, n) = (format!("f{i}"), r.n(10) as u32);
                funcs.push(func(&mut r, &name, n, &callees[i / 4 * 4..])); // calls nest at most 4 deep, or loops would take ages
                callees.push((name, n));
            }
            let mut s = FnBuilder::new("_start", 0);
            let res = s.vreg();
            s.push(AddrData(res, "res".into()));
            for (i, (name, n)) in callees.iter().enumerate() {
                let args = (0..*n).map(|_| { let v = s.vreg(); s.push(Const(v, r.of(&INTS))); v }).collect();
                let x = s.vreg();
                s.push(Call(Some(x), name.clone(), args));
                s.push(Store(res, 8 * i as i32, x));
            }
            let v: Vec<V> = [1, 1, 160, 60, 0].iter().map(|&k| { let v = s.vreg(); s.push(Const(v, k)); v }).collect();
            let t = s.vreg();
            s.push(Syscall(t, vec![v[0], v[1], res, v[2]]));
            s.push(Syscall(t, vec![v[3], v[4]]));
            s.push(Trap);
            funcs.push(s.finish());
            for (name, abi) in [("cbw", ruster::ir::Abi::Win64), ("cbs", ruster::ir::Abi::SysV)] {
                let n = r.n(10) as u32;
                let mut f = func(&mut r, name, n, &callees[..1]);
                // called back from imports, so it must not call them
                for i in f.blocks.iter_mut().flatten() {
                    if let CallImport(d, ..) | CallSysV(d, ..) = i { *i = Const(d.unwrap(), 5) }
                }
                f.abi = abi;
                funcs.push(f);
            }
            for f in &mut funcs[..1] { // the callbacks call it
                for i in f.blocks.iter_mut().flatten() { if let CallImport(d, ..) | CallSysV(d, ..) = i { *i = Const(d.unwrap(), 6) } }
            }
            let m = module(funcs);
            let [slots, opt, poison] = [codegen::Mode::Slots, codegen::Mode::Opt, codegen::Mode::Poison].map(|mode| run_elf(link(codegen::generate(&m, mode))));
            assert_eq!((slots.0, slots.1.len()), (0, 160), "seed {seed}");
            assert_eq!(slots, opt, "seed {seed}");
            assert_eq!(slots, poison, "seed {seed}, poison");
        }
    }

    /// Linux stand-in for a DLL import: `CallImport` goes through an IAT slot in rodata to a hand-written
    /// Win64 stub. The stub dies (SIGILL) unless rsp was 16-aligned at the call, scribbles over its shadow
    /// space, then calls the Win64-ABI IR function `sum6` with the callee-saved registers set and dies unless they
    /// survive. `sum6` itself makes an internal `Call` and a nested `CallImport` (to `Probe2`, which also checks
    /// alignment) with more values live across them than there are registers. Both stubs change all volatile registers.
    #[test]
    fn call_import_reaches_win64_function() {
        use ruster::ir::{Abi, BinOp::*};
        use ruster::x86::{Asm, Cond::Ne, Reg::*};
        const K: i64 = 0x5a5a_1234_5678_9abc;
        const SAVED: [ruster::x86::Reg; 7] = [Rbx, Rsi, Rdi, R12, R13, R14, R15];
        for mode in [codegen::Mode::Slots, codegen::Mode::Opt, codegen::Mode::Poison] {
            for (nvregs, nargs) in [1u32, 3, 513].into_iter().flat_map(|v| [(v, 0usize), (v, 4), (v, 6)]) {
                for pad in [0usize, 1] {
                    // sum6(a..f) = Probe2(dbl(1a + 2b + ... + 6f), 6) = 2(1a + ... + 6f) + 6;
                    // its syscall (getpid) writes rsi and rdi
                    let mut dbl = FnBuilder::new("dbl", 1);
                    let d = dbl.vreg();
                    dbl.push(Bin(Add, d, dbl.param(0), dbl.param(0)));
                    dbl.push(Ret(Some(d)));
                    let mut w = FnBuilder::new("sum6", 6);
                    let (acc, k, t, nr) = (w.vreg(), w.vreg(), w.vreg(), w.vreg());
                    w.push(Const(acc, 0));
                    let extra: Vec<_> = (0..8).map(|i| { // 1..=8, as every arg is 1
                        let e = w.vreg();
                        w.push(Const(k, i));
                        w.push(Bin(Add, e, w.param(i as u32 % 6), k));
                        e
                    }).collect();
                    for i in 0..6 {
                        w.push(Const(k, i as i64 + 1));
                        w.push(Bin(Mul, t, w.param(i), k));
                        w.push(Bin(Add, acc, acc, t));
                    }
                    w.push(Const(nr, 39));
                    w.push(Syscall(t, vec![nr, acc, acc, acc, acc, acc, acc]));
                    w.push(Call(Some(t), "dbl".into(), vec![acc]));
                    w.push(CallImport(Some(acc), "kernel32.dll", "Probe2", vec![t, k]));
                    for e in extra { w.push(Bin(Add, acc, acc, e)); }
                    w.push(Const(k, 36));
                    w.push(Bin(Sub, acc, acc, k));
                    w.push(Ret(Some(acc)));
                    let mut w = w.finish();
                    w.abi = Abi::Win64;
                    // caller's frame holds `nvregs` vregs; v0 = 1 is every arg; returns sum6's result or 1
                    let mut g = FnBuilder::new("caller", 0);
                    for _ in 0..nvregs { g.vreg(); }
                    g.push(Const(0, 1));
                    g.push(CallImport(if nargs == 6 { Some(0) } else { None }, "kernel32.dll", "Probe", vec![0; nargs]));
                    g.push(Ret(Some(0)));
                    // `pad` extra pushed args shift caller's frame by 8
                    let mut s = FnBuilder::new("_start", 0);
                    let (p, r, nr) = (s.vreg(), s.vreg(), s.vreg());
                    s.push(Const(p, 0));
                    s.push(Call(Some(r), "caller".into(), vec![p; pad]));
                    s.push(Const(nr, 60));
                    s.push(Syscall(r, vec![nr, r]));
                    s.push(Jump(0));
                    let c = codegen::generate(&module(vec![w, dbl.finish(), g.finish(), s.finish()]), mode);

                    let mut a = Asm { code: c.code };
                    let stub = a.code.len();
                    let mut bad = vec![];
                    a.mov_rr(Rax, Rsp);
                    a.and_ri32(Rax, 15);
                    a.mov_ri(R10, 8);
                    a.cmp_rr(Rax, R10);
                    bad.push(a.jcc_rel32(Ne));
                    a.mov_ri(Rax, -1);
                    for off in [8, 16, 24, 32] { a.store(Rsp, off, Rax); }
                    for r in SAVED { a.push(r); }
                    for r in SAVED { a.mov_ri(r, K); }
                    // args 6 then 5: at [rsp+48+56], [rsp+40+56] after the seven pushes
                    a.load(Rax, Rsp, 104);
                    a.push(Rax);
                    a.load(Rax, Rsp, 104);
                    a.push(Rax);
                    a.sub_ri32(Rsp, 32);
                    let at = a.call_rel32();
                    a.patch_rel32(at, c.func_off["sum6"]);
                    a.add_ri32(Rsp, 48);
                    a.mov_ri(R10, K);
                    for r in SAVED {
                        a.cmp_rr(r, R10);
                        bad.push(a.jcc_rel32(Ne));
                    }
                    for r in SAVED.into_iter().rev() { a.pop(r); }
                    for r in [Rcx, Rdx, R8, R9, R10, R11] { a.mov_ri(r, K); }
                    a.ret();
                    // Probe2(x, y) = x + y, after the same alignment check and shadow-space scribble
                    let stub2 = a.code.len();
                    a.mov_rr(Rax, Rsp);
                    a.and_ri32(Rax, 15);
                    a.mov_ri(R10, 8);
                    a.cmp_rr(Rax, R10);
                    bad.push(a.jcc_rel32(Ne));
                    a.mov_ri(Rax, -1);
                    for off in [8, 16, 24, 32] { a.store(Rsp, off, Rax); }
                    a.mov_rr(Rax, Rcx);
                    a.add_rr(Rax, Rdx);
                    for r in [Rcx, Rdx, R8, R9, R10, R11] { a.mov_ri(r, K); }
                    a.ret();
                    for at in bad { a.patch_rel32(at, a.code.len()); }
                    a.ud2();

                    let iat = elf::rodata_vaddr(a.code.len());
                    for &(at, _, sym) in &c.imports {
                        a.patch_rel32(at, (iat - elf::CODE_VADDR) as usize + if sym == "Probe2" { 8 } else { 0 });
                    }
                    let iat_bytes = [stub, stub2].map(|o| (elf::CODE_VADDR + o as u64).to_le_bytes()).concat();
                    let bin = elf::write_static(&a.code, &iat_bytes, 0, c.func_off["_start"]);
                    let want = if nargs == 6 { 48 } else { 1 };
                    assert_eq!(run_elf(bin).0, want, "{mode:?}, nvregs {nvregs}, nargs {nargs}, pad {pad}");
                }
            }
        }
    }

    /// User module whose `u_main` allocates one 24-byte object, then runs `then` on it; runtime added.
    fn heap_program(leak_check: bool, then: &[&str]) -> Module {
        let mut f = FnBuilder::new("u_main", 0);
        let (size, drop, p) = (f.vreg(), f.vreg(), f.vreg());
        f.push(Const(size, 24));
        f.push(Const(drop, 0));
        f.push(Call(Some(p), "rt_alloc".into(), vec![size, drop]));
        for name in then {
            f.push(Call(None, name.to_string(), vec![p]));
        }
        f.push(Ret(None));
        let mut m = module(vec![f.finish()]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        ruster::runtime::add_runtime(&mut m, leak_check, codegen::Target::Linux, false, false);
        m
    }

    /// `rt_utf8_to_utf16` (the Windows path converter; target-independent IR) run on Linux: each NUL-terminated
    /// input becomes NUL-terminated UTF-16LE in a fresh rt_mem_alloc block, or 0 (nothing left allocated) for invalid UTF-8.
    #[test]
    fn utf8_to_utf16() {
        let valid = ["", "a", "\u{e9}", "\u{20ac}", "\u{1f600}", "\u{7f}\u{80}\u{7ff}\u{800}\u{d7ff}\u{e000}\u{ffff}\u{10000}\u{10ffff}", "a\u{e9}\u{20ac}\u{1f600}z"];
        let invalid: [&[u8]; 17] = [
            b"\xff", b"\x80", b"a\xbfb", b"\xc3", b"\xc3(", b"\xc0\x80", b"\xc1\xbf", b"\xe0\x80\x80", b"\xe0\x9f\xbf", b"\xed\xa0\x80",
            b"\xed\xbf\xbf", b"\xf0\x8f\xbf\xbf", b"\xf4\x90\x80\x80", b"\xf5\x80\x80\x80", b"\xe2\x82", b"\xf0\x9f\x98", b"ok\xf8",
        ];
        let cases: Vec<(Vec<u8>, Option<Vec<u8>>)> = valid.iter()
            .map(|s| (s.as_bytes().to_vec(), Some(s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect())))
            .chain(invalid.iter().map(|b| (b.to_vec(), None)))
            .collect();
        let mut m = module(vec![]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        m.rodata.push(("bang".into(), ruster::runtime::lp(b"!!")));
        let mut f = FnBuilder::new("u_main", 0);
        let mut want = vec![];
        for (i, (input, out)) in cases.iter().enumerate() {
            m.rodata.push((format!("in{i}"), input.iter().copied().chain([0]).collect()));
            let (p, r, fd, n, bang) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
            let (ok, bad, next) = (f.block(), f.block(), f.block());
            f.push(AddrData(p, format!("in{i}")));
            f.push(Call(Some(r), "rt_utf8_to_utf16".into(), vec![p]));
            f.push(Const(fd, 1));
            f.push(Branch(r, ok, bad));
            f.switch_to(ok);
            f.push(Const(n, out.as_ref().map_or(2, |o| o.len() as i64)));
            f.push(Call(None, "os_write".into(), vec![fd, r, n]));
            f.push(Call(None, "rt_mem_free".into(), vec![r]));
            f.push(Jump(next));
            f.switch_to(bad);
            f.push(AddrData(bang, "bang".into()));
            f.push(Call(None, "rt_write".into(), vec![fd, bang]));
            f.push(Jump(next));
            f.switch_to(next);
            want.extend(out.clone().unwrap_or(b"!!".to_vec()));
        }
        f.push(Ret(None));
        m.funcs.push(f.finish());
        ruster::runtime::add_runtime(&mut m, true, codegen::Target::Linux, false, false);
        m.funcs.push(ruster::os_windows::rt_utf8_to_utf16());
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(out, want);
    }

    /// The target-independent parts of Windows console input, run on Linux. `os_win_console_units(total)` looks at
    /// the UTF-16 units ReadConsoleW left in `os_win_wbuf`: -1 (end of input) for Ctrl+Z alone or Ctrl+Z CR LF; otherwise
    /// the count to convert, minus a trailing high surrogate kept in `os_win_pending` for the next read.
    /// `os_win_carry_take(buf, n)` hands out converted bytes from `os_win_carry` [pos, end) across reads.
    #[test]
    fn console_input_helpers() {
        let cases: [(&[u16], i64, i64); 8] = [
            (&[0x1a], -1, 0),
            (&[0x1a, 13, 10], -1, 0),
            (&[0x1a, 0x61], 2, 0),
            (&[0x1a, 13, 10, 0x61], 4, 0),
            (&[0x68, 0x69, 13, 10], 4, 0),
            (&[0x61, 0xd83d], 1, 0xd83d),
            (&[0xd83d], 0, 0xd83d),
            (&[0xd83d, 0xde00], 2, 0),
        ];
        let mut m = module(vec![]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        m.rodata.push(("hello".into(), b"hello".to_vec()));
        let mut f = FnBuilder::new("u_main", 0);
        let mut want = String::new();
        let (wbuf, pend, zero) = (f.vreg(), f.vreg(), f.vreg());
        f.push(AddrData(wbuf, "os_win_wbuf".into()));
        f.push(AddrData(pend, "os_win_pending".into()));
        f.push(Const(zero, 0));
        for (i, (units, n, held)) in cases.iter().enumerate() {
            m.rodata.push((format!("u{i}"), units.iter().flat_map(|u| u.to_le_bytes()).collect()));
            let (src, len, total, r, p) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
            f.push(Store(pend, 0, zero));
            f.push(AddrData(src, format!("u{i}")));
            f.push(Const(len, 2 * units.len() as i64));
            f.push(Call(None, "rt_memcpy".into(), vec![wbuf, src, len]));
            f.push(Const(total, units.len() as i64));
            f.push(Call(Some(r), "os_win_console_units".into(), vec![total]));
            f.push(Call(None, "rt_print_int".into(), vec![r]));
            f.push(Load(p, pend, 0));
            f.push(Call(None, "rt_print_int".into(), vec![p]));
            want += &format!("{n}\n{held}\n");
        }
        let (carry, pos, end, src, five, buf, out, one) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(AddrData(carry, "os_win_carry".into()));
        f.push(AddrData(pos, "os_win_carry_pos".into()));
        f.push(AddrData(end, "os_win_carry_end".into()));
        f.push(AddrData(src, "hello".into()));
        f.push(Const(five, 5));
        f.push(Call(None, "rt_memcpy".into(), vec![carry, src, five]));
        f.push(Store(pos, 0, zero));
        f.push(Store(end, 0, five));
        f.push(AddrData(buf, "io_buf".into()));
        f.push(Const(out, 1));
        f.push(Const(one, 1));
        for ask in [2, 10, 10] {
            let (n, got) = (f.vreg(), f.vreg());
            f.push(Const(n, ask));
            f.push(Call(Some(got), "os_win_carry_take".into(), vec![buf, n]));
            f.push(Call(None, "rt_print_int".into(), vec![got]));
            f.push(Call(None, "os_write".into(), vec![out, buf, got]));
            f.push(Call(None, "rt_print_int".into(), vec![one]));
        }
        want += "2\nhe1\n3\nllo1\n0\n1\n";
        f.push(Ret(None));
        m.funcs.push(f.finish());
        ruster::runtime::add_runtime(&mut m, false, codegen::Target::Linux, false, false);
        ruster::os_windows::add_console_input(&mut m);
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), want);
    }

    /// The text box line-ending helpers (target-independent IR), run on Linux. `ui_cstr(s, 1)` is set_text's
    /// NUL-terminated copy with each lone `\n` made `\r\n` (an existing `\r\n` and a lone `\r` stay);
    /// `ui_crlf_to_lf(s)` turns text()'s `\r\n` into `\n` in place (a lone `\r` stays). `ui_amp(s)` doubles each `&` of a button or menu text. Nothing leaks.
    #[test]
    fn text_box_line_endings() {
        let cases = [("", "", ""), ("\n", "\r\n", "\n"), ("\r\n", "\r\n", "\n"), ("a\nb\r\nc\rd", "a\r\nb\r\nc\rd", "a\nb\nc\rd"),
            ("x\n", "x\r\n", "x\n"), ("x\r", "x\r", "x\r"), ("\n\n\r\r\n", "\r\n\r\n\r\r\n", "\n\n\r\n"), ("zażółć 😀\n", "zażółć 😀\r\n", "zażółć 😀\n"),
            ("&a & ż&&", "&a & ż&&", "&a & ż&&")];
        let mut m = module(vec![]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        m.rodata.push(("empty".into(), [(-1i64).to_le_bytes(), [0; 8], [0; 8]].concat()));
        let mut f = FnBuilder::new("u_main", 0);
        let (empty, one, out) = (f.vreg(), f.vreg(), f.vreg());
        f.push(AddrData(empty, "empty".into()));
        f.push(Const(one, 1));
        f.push(Const(out, 1));
        let mut want = vec![];
        for (i, (input, crlf, lf)) in cases.iter().enumerate() {
            let mut lit = [(-1i64).to_le_bytes(), [0; 8], (input.len() as i64).to_le_bytes()].concat();
            lit.extend(input.as_bytes());
            m.rodata.push((format!("s{i}"), lit));
            let (lit, c, n, s) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
            f.push(AddrData(lit, format!("s{i}")));
            f.push(Call(Some(c), "ui_cstr".into(), vec![lit, one]));
            f.push(Const(n, crlf.len() as i64 + 1)); // the NUL too
            f.push(Call(None, "os_write".into(), vec![out, c, n]));
            f.push(Call(None, "rt_mem_free".into(), vec![c]));
            f.push(Call(Some(s), "rt_str_concat".into(), vec![lit, empty])); // a heap copy: converted in place
            f.push(Call(None, "ui_crlf_to_lf".into(), vec![s]));
            f.push(Call(None, "rt_print_str".into(), vec![s]));
            f.push(Call(None, "rt_dec".into(), vec![s]));
            f.push(Call(Some(s), "ui_amp".into(), vec![lit]));
            f.push(Call(None, "rt_print_str".into(), vec![s]));
            f.push(Call(None, "rt_dec".into(), vec![s]));
            want.extend(crlf.bytes().chain([0]).chain(lf.bytes()).chain([b'\n']).chain(input.replace('&', "&&").bytes()).chain([b'\n']));
        }
        f.push(Ret(None));
        m.funcs.push(f.finish());
        ruster::runtime::add_runtime(&mut m, true, codegen::Target::Linux, false, false);
        ruster::ui_windows::add_portable_helpers(&mut m);
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), String::from_utf8_lossy(&want));
    }

    /// The canvas's unit conversion (target-independent IR), run on Linux: `ui_scale(v, dpi, 96)` turns 96-DPI units
    /// into pixels, `ui_scale(px, 96, dpi)` back; both truncate toward zero.
    #[test]
    fn canvas_dpi_scale() {
        let cases = [(96, 100, 100, 100), (120, 100, 125, 80), (144, 100, 150, 66), (192, 100, 200, 50), (120, 10, 12, 8), (120, -10, -12, -8), (144, 0, 0, 0)];
        let mut m = module(vec![]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        let mut f = FnBuilder::new("u_main", 0);
        let mut want = String::new();
        let c96 = f.vreg();
        f.push(Const(c96, 96));
        for (dpi, v, px, back) in cases {
            let (d, x, a, b) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
            f.push(Const(d, dpi));
            f.push(Const(x, v));
            f.push(Call(Some(a), "ui_scale".into(), vec![x, d, c96]));
            f.push(Call(Some(b), "ui_scale".into(), vec![x, c96, d]));
            f.push(Call(None, "rt_print_int".into(), vec![a]));
            f.push(Call(None, "rt_print_int".into(), vec![b]));
            want += &format!("{px}\n{back}\n");
        }
        f.push(Ret(None));
        m.funcs.push(f.finish());
        ruster::runtime::add_runtime(&mut m, false, codegen::Target::Linux, false, false);
        ruster::ui_windows::add_portable_helpers(&mut m);
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), want);
    }

    /// `ui_widen(dst, src, n)` (target-independent IR; the leak box's text), run on Linux: ASCII to UTF-16LE, returns
    /// the end, so pieces append.
    #[test]
    fn widen_ascii() {
        let mut m = module(vec![]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        m.rodata.push(("a".into(), b"leak: ".to_vec()));
        m.rodata.push(("b".into(), b"12 objects".to_vec()));
        let mut f = FnBuilder::new("u_main", 0);
        let (buf, a, b, na, nb, end, len, out, two) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(AddrData(buf, "numbuf".into())); // 40 zeroed bytes, room for 20 units
        f.push(AddrData(a, "a".into()));
        f.push(AddrData(b, "b".into()));
        f.push(Const(na, 6));
        f.push(Const(nb, 10));
        f.push(Call(Some(end), "ui_widen".into(), vec![buf, a, na]));
        f.push(Call(Some(end), "ui_widen".into(), vec![end, b, nb]));
        f.push(Bin(ruster::ir::BinOp::Sub, len, end, buf));
        f.push(Const(two, 2));
        f.push(Bin(ruster::ir::BinOp::Add, len, len, two)); // and the zero unit after it
        f.push(Const(out, 1));
        f.push(Call(None, "os_write".into(), vec![out, buf, len]));
        f.push(Ret(None));
        m.funcs.push(f.finish());
        ruster::runtime::add_runtime(&mut m, false, codegen::Target::Linux, false, false);
        ruster::ui_windows::add_portable_helpers(&mut m);
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(out, "leak: 12 objects\0".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
    }

    #[test]
    fn leak_check_reports_unfreed_object() {
        let (code, _, err) = run_elf(codegen::compile(&heap_program(true, &[]), "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (102, "leak: 1 objects\n"));
    }

    #[test]
    fn freed_object_is_not_a_leak() {
        let (code, _, err) = run_elf(codegen::compile(&heap_program(true, &["rt_inc", "rt_dec", "rt_dec"]), "_start", codegen::Target::Linux));
        assert_eq!((code, err), (0, vec![]));
    }

    #[test]
    fn inc_after_free_panics() {
        let (code, _, err) = run_elf(codegen::compile(&heap_program(false, &["rt_dec", "rt_inc"]), "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (101, "panic at t.rus:0: use after free (compiler bug)\n"));
    }

    /// A -> B -> C, each parent's drop decs the child at [p+16]; one dec of A must free all three
    /// (B and C are queued on `pending` by the re-entrant rt_dec calls, not freed recursively).
    #[test]
    fn drop_chain_frees_children() {
        let mut d = FnBuilder::new("drop_child", 1);
        let c = d.vreg();
        d.push(Load(c, d.param(0), 16));
        d.push(Call(None, "rt_dec".into(), vec![c]));
        d.push(Ret(None));
        let mut f = FnBuilder::new("u_main", 0);
        let (size, zero, drop) = (f.vreg(), f.vreg(), f.vreg());
        f.push(Const(size, 24));
        f.push(Const(zero, 0));
        f.push(AddrFunc(drop, "drop_child".into()));
        let mut child = f.vreg();
        f.push(Call(Some(child), "rt_alloc".into(), vec![size, zero]));
        for _ in 0..2 {
            let p = f.vreg();
            f.push(Call(Some(p), "rt_alloc".into(), vec![size, drop]));
            f.push(Store(p, 16, child));
            child = p;
        }
        f.push(Call(None, "rt_dec".into(), vec![child]));
        f.push(Ret(None));
        let mut m = module(vec![f.finish(), d.finish()]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        ruster::runtime::add_runtime(&mut m, true, codegen::Target::Linux, false, false);
        let (code, _, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
    }

    #[test]
    fn send_copy_clones_strings_and_clears_external_weaks() {
        let dir = std::env::temp_dir().join(format!("ruster_send_copy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sc.rus");
        std::fs::write(&src, concat!(
            "struct Box:\n",
            "    s: str\n",
            "    lit: str\n",
            "    m: map[str, str]\n",
            "    child: Box?\n",
            "    weak inner: Box\n",
            "    weak ext: Box\n\n",
            "fn make_ext() -> Box:\n",
            "    return Box(s: \"x\" + \"y\", lit: \"ext\", m: {\"a\": \"b\"}, child: none, inner: none, ext: none)\n\n",
            "fn make_graph(ext: Box) -> Box:\n",
            "    let ms = \"he\" + \"llo\"\n",
            "    let mk = \"k\" + \"1\"\n",
            "    let mv = \"v\" + \"1\"\n",
            "    let a = Box(s: ms, lit: \"lit\", m: {mk: mv}, child: none, inner: none, ext: none)\n",
            "    let c = Box(s: ms, lit: \"lit\", m: {\"p\": \"q\"}, child: none, inner: a, ext: ext)\n",
            "    a.child = c\n",
            "    return a\n\n",
            "fn main():\n",
            "    let e = make_ext()\n",
            "    let g = make_graph(e)\n",
            "    let g2 = copy(g)\n",
        )).unwrap();
        let (prog, files, ..) = ruster::modules::load(&src).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        ruster::types::check(&prog).unwrap();
        let mut m = ruster::lower::lower(&prog, &files, true, codegen::Target::Linux);
        m.funcs.retain(|f| f.name != "u_main");
        // The hand-written main below calls runtime functions the source's own main never reaches.
        let mut all = module(vec![]);
        ruster::runtime::add_runtime(&mut all, true, codegen::Target::Linux, false, false);
        let have: Vec<String> = m.funcs.iter().map(|f| f.name.clone()).collect();
        m.funcs.extend(all.funcs.into_iter().filter(|f| !have.contains(&f.name)));

        let mut f = FnBuilder::new("u_main", 0);
        let (zero, c32, stub, ext, orig, copy) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(zero, 0));
        f.push(Const(c32, 32));
        f.push(AddrFunc(stub, "copy#Struct(0)".into()));
        f.push(Call(Some(ext), "u_make_ext".into(), vec![]));
        f.push(Call(None, "rt_inc".into(), vec![ext]));
        f.push(Call(Some(orig), "u_make_graph".into(), vec![ext]));
        let (w0, wc_before) = (f.vreg(), f.vreg());
        f.push(Load(w0, ext, 8));
        f.push(Bin(ruster::ir::BinOp::Shr, wc_before, w0, c32));
        f.push(Call(Some(copy), "rt_send_copy".into(), vec![orig, stub]));
        let (w1, wc_after) = (f.vreg(), f.vreg());
        f.push(Load(w1, ext, 8));
        f.push(Bin(ruster::ir::BinOp::Shr, wc_after, w1, c32));

        let (s1, s2, l1, l2) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Load(s1, orig, 16));
        f.push(Load(s2, copy, 16));
        f.push(Load(l1, orig, 24));
        f.push(Load(l2, copy, 24));

        let (opt, kid2, s3, inner, ext_f) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Load(opt, copy, 40));
        f.push(Load(kid2, opt, 24));
        f.push(Load(s3, kid2, 16));
        f.push(Load(inner, kid2, 48));
        f.push(Load(ext_f, kid2, 56));

        let (m1, m2, keys1, keys2, buf1, buf2, k1, k2, slot1, slot2, v1, v2) = (
            f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(),
            f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(),
        );
        f.push(Load(m1, orig, 32));
        f.push(Load(m2, copy, 32));
        f.push(Call(Some(keys1), "rt_map_keys".into(), vec![m1]));
        f.push(Call(Some(keys2), "rt_map_keys".into(), vec![m2]));
        f.push(Load(buf1, keys1, 32));
        f.push(Load(buf2, keys2, 32));
        f.push(Load(k1, buf1, 0));
        f.push(Load(k2, buf2, 0));
        f.push(Call(Some(slot1), "rt_map_slot".into(), vec![m1, k1]));
        f.push(Call(Some(slot2), "rt_map_slot".into(), vec![m2, k2]));
        f.push(Load(v1, slot1, 0));
        f.push(Load(v2, slot2, 0));

        let cmp_print = |f: &mut FnBuilder, cond, a, b| {
            let r = f.vreg();
            f.push(Cmp(cond, r, a, b));
            f.push(Call(None, "rt_print_int".into(), vec![r]));
        };
        let (eq_s, eq_k, eq_v) = (f.vreg(), f.vreg(), f.vreg());
        cmp_print(&mut f, Cond::E, wc_before, wc_after);
        cmp_print(&mut f, Cond::Ne, s1, s2);
        f.push(Call(Some(eq_s), "rt_str_eq".into(), vec![s1, s2]));
        f.push(Call(None, "rt_print_int".into(), vec![eq_s]));
        cmp_print(&mut f, Cond::E, l1, l2);
        cmp_print(&mut f, Cond::E, s2, s3);
        cmp_print(&mut f, Cond::E, inner, copy);
        cmp_print(&mut f, Cond::E, ext_f, zero);
        cmp_print(&mut f, Cond::Ne, k1, k2);
        f.push(Call(Some(eq_k), "rt_str_eq".into(), vec![k1, k2]));
        f.push(Call(None, "rt_print_int".into(), vec![eq_k]));
        cmp_print(&mut f, Cond::Ne, v1, v2);
        f.push(Call(Some(eq_v), "rt_str_eq".into(), vec![v1, v2]));
        f.push(Call(None, "rt_print_int".into(), vec![eq_v]));

        for v in [keys1, keys2, copy, orig, ext] {
            f.push(Call(None, "rt_dec".into(), vec![v]));
        }
        f.push(Ret(None));
        m.funcs.push(f.finish());

        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), "1\n".repeat(11));
    }

    #[test]
    fn atomics_and_32bit_ops() {
        let mut m = module(vec![]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        let mut f = FnBuilder::new("u_main", 0);
        let (pg, buf) = (f.vreg(), f.vreg());
        f.push(Const(pg, 4096));
        f.push(Call(Some(buf), "os_alloc".into(), vec![pg]));

        let (m1, val42, big_val) = (f.vreg(), f.vreg(), f.vreg());
        f.push(Const(m1, -1));
        f.push(Const(val42, 42));
        f.push(Const(big_val, 0x1234_5678_0000_0005));
        f.push(Store(buf, 0, m1));
        f.push(Store32(buf, 0, val42));
        let (r1, r_hi) = (f.vreg(), f.vreg());
        f.push(Load32(r1, buf, 0));
        f.push(Load32(r_hi, buf, 4));
        f.push(Store32(buf, 8, big_val));
        let r_big = f.vreg();
        f.push(Load32(r_big, buf, 8));

        let (c8, c16, c24, c28, c32) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(c8, 8));
        f.push(Const(c16, 16));
        f.push(Const(c24, 24));
        f.push(Const(c28, 28));
        f.push(Const(c32, 32));
        let (p16, p24, p32) = (f.vreg(), f.vreg(), f.vreg());
        f.push(Bin(ruster::ir::BinOp::Add, p16, buf, c16));
        f.push(Bin(ruster::ir::BinOp::Add, p24, buf, c24));
        f.push(Bin(ruster::ir::BinOp::Add, p32, buf, c32));

        let (k10, k7, old64, cur64) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(k10, 10));
        f.push(Const(k7, 7));
        f.push(Store(buf, 16, k10));
        f.push(AtomicAdd64(old64, p16, k7));
        f.push(Load(cur64, buf, 16));

        let (hi32, k3, old32, cur32, top32) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(hi32, 0x1111_2222_0000_0005));
        f.push(Const(k3, 3));
        f.push(Store(buf, 24, hi32));
        f.push(AtomicAdd32(old32, p24, k3));
        f.push(Load32(cur32, buf, 24));
        f.push(Load32(top32, buf, 28));

        let (k9, k99, k77, cas_miss, after_miss, cas_hit, after_hit, xchg_old, after_xchg) = (
            f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(),
        );
        f.push(Const(k9, 9));
        f.push(Const(k99, 99));
        f.push(Const(k77, 77));
        f.push(Store32(buf, 32, k10));
        f.push(AtomicCas32(cas_miss, p32, k9, k99));
        f.push(Load32(after_miss, buf, 32));
        f.push(AtomicCas32(cas_hit, p32, k10, k99));
        f.push(Load32(after_hit, buf, 32));
        f.push(AtomicXchg32(xchg_old, p32, k77));
        f.push(Load32(after_xchg, buf, 32));

        let want_vals = [
            (r1, 42i64),
            (r_hi, 0xffff_ffff),
            (r_big, 5),
            (old64, 10),
            (cur64, 17),
            (old32, 5),
            (cur32, 8),
            (top32, 0x1111_2222),
            (cas_miss, 10),
            (after_miss, 10),
            (cas_hit, 10),
            (after_hit, 99),
            (xchg_old, 99),
            (after_xchg, 77),
        ];
        for (got, want) in want_vals {
            let (wk, eq) = (f.vreg(), f.vreg());
            f.push(Const(wk, want));
            f.push(Cmp(Cond::E, eq, got, wk));
            f.push(Call(None, "rt_print_int".into(), vec![eq]));
        }
        let unused = f.vreg();
        f.push(Call(Some(unused), "os_free".into(), vec![buf, pg]));
        f.push(Ret(None));
        m.funcs.push(f.finish());
        ruster::runtime::add_runtime(&mut m, true, codegen::Target::Linux, false, false);
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), "1\n".repeat(want_vals.len()));
    }

    #[test]
    fn tls_fs0_and_linux_clone() {
        let mut child = FnBuilder::new("child_entry", 1);
        let arg = child.param(0);
        let (my_tls, magic, k12345, ok, one, c8, c16, k42, p_res, old) = (
            child.vreg(), child.vreg(), child.vreg(), child.vreg(), child.vreg(),
            child.vreg(), child.vreg(), child.vreg(), child.vreg(), child.vreg(),
        );
        child.push(TlsFs0(my_tls));
        child.push(Load(magic, my_tls, 8));
        child.push(Const(k12345, 12345));
        child.push(Cmp(Cond::E, ok, magic, k12345));
        child.push(Store(arg, 16, ok));
        child.push(Const(one, 1));
        child.push(Const(c8, 8));
        child.push(Const(c16, 16));
        child.push(Const(k42, 42));
        child.push(Bin(ruster::ir::BinOp::Add, p_res, arg, c8));
        child.push(AtomicAdd64(old, p_res, k42));
        child.push(Ret(None));
        let mut child = child.finish();
        child.abi = ruster::ir::Abi::SysV;

        let mut f = FnBuilder::new("u_main", 0);
        let (pg, stk_sz, tls, ctls, cstack, shared) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(pg, 4096));
        f.push(Const(stk_sz, 65536));
        f.push(Call(Some(tls), "os_alloc".into(), vec![pg]));
        f.push(Call(Some(ctls), "os_alloc".into(), vec![pg]));
        f.push(Call(Some(cstack), "os_alloc".into(), vec![stk_sz]));
        f.push(Call(Some(shared), "os_alloc".into(), vec![pg]));

        let (k12345, k999, nr_prctl, arch_set_fs, r_prctl, t0) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(k12345, 12345));
        f.push(Const(k999, 999));
        f.push(Store(tls, 0, tls));
        f.push(Store(tls, 8, k999));
        f.push(Store(ctls, 0, ctls));
        f.push(Store(ctls, 8, k12345));
        f.push(Const(nr_prctl, 158));
        f.push(Const(arch_set_fs, 0x1002));
        f.push(Syscall(r_prctl, vec![nr_prctl, arch_set_fs, tls]));
        f.push(TlsFs0(t0));

        let (flags, stack_top, entry, tid) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Const(flags, 0x0039_0f00));
        f.push(Bin(ruster::ir::BinOp::Add, stack_top, cstack, stk_sz));
        f.push(AddrFunc(entry, "child_entry".into()));
        f.push(LinuxClone(tid, flags, stack_top, shared, ctls, entry, shared));

        let (wait_head, wait_body, wait_done, val, nr_futex, op_wait, zero, fw) = (
            f.block(), f.block(), f.block(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(),
        );
        f.push(Const(nr_futex, 202));
        f.push(Const(op_wait, 0));
        f.push(Const(zero, 0));
        f.push(Jump(wait_head));
        f.switch_to(wait_head);
        f.push(Load32(val, shared, 0));
        f.push(Branch(val, wait_body, wait_done));
        f.switch_to(wait_body);
        f.push(Syscall(fw, vec![nr_futex, shared, op_wait, val, zero, zero, zero]));
        f.push(Jump(wait_head));
        f.switch_to(wait_done);

        let (t1, res, cok, k42, k1) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(TlsFs0(t1));
        f.push(Load(res, shared, 8));
        f.push(Load(cok, shared, 16));
        f.push(Const(k42, 42));
        f.push(Const(k1, 1));
        for (a, b) in [(t0, tls), (t1, tls), (res, k42), (cok, k1)] {
            let eq = f.vreg();
            f.push(Cmp(Cond::E, eq, a, b));
            f.push(Call(None, "rt_print_int".into(), vec![eq]));
        }
        for (p, sz) in [(tls, pg), (ctls, pg), (cstack, stk_sz), (shared, pg)] {
            let u = f.vreg();
            f.push(Call(Some(u), "os_free".into(), vec![p, sz]));
        }
        f.push(Ret(None));

        let mut m = module(vec![child, f.finish()]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        ruster::runtime::add_runtime(&mut m, true, codegen::Target::Linux, false, false);
        let (code, out, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), "1\n".repeat(4));
    }

    fn threaded_linux_program(gui: bool, workers: i64) -> Vec<u8> {
        // shared block offsets: [0] mutex, [8] barrier_cv, [16] counter, [24] ready_count,
        // [32] go_flag, [40] atomic_drop_count, [48] atomic_obj, [56] worker_ok_count,
        // [64] done_count, [72] done_cv.
        let mut ad = FnBuilder::new("atomic_drop", 1);
        let (p, sh, c40, addr40, one, old) = (ad.param(0), ad.vreg(), ad.vreg(), ad.vreg(), ad.vreg(), ad.vreg());
        ad.push(Load(sh, p, 24));
        ad.push(Const(c40, 40));
        ad.push(Bin(BinOp::Add, addr40, sh, c40));
        ad.push(Const(one, 1));
        ad.push(AtomicAdd64(old, addr40, one));
        ad.push(Ret(None));

        let mut w = FnBuilder::new("worker", 1);
        let sh = w.param(0);
        let kv = |f: &mut FnBuilder, n: i64| { let v = f.vreg(); f.push(Const(v, n)); v };
        let (zero, one, c4, c8, c56, c72, nw) = (
            kv(&mut w, 0), kv(&mut w, 1), kv(&mut w, 4), kv(&mut w, 8), kv(&mut w, 56), kv(&mut w, 72), kv(&mut w, workers),
        );
        // Check TLS_IS_MAIN == 0 on worker
        let (tls, ism, is_w, aok, unused) = (w.vreg(), w.vreg(), w.vreg(), w.vreg(), w.vreg());
        w.push(Call(Some(tls), "os_tls_get".into(), vec![]));
        w.push(Load(ism, tls, 8));
        w.push(Cmp(Cond::E, is_w, ism, zero));
        w.push(Bin(BinOp::Add, aok, sh, c56));
        w.push(AtomicAdd64(unused, aok, is_w));

        // Condvar barrier
        let (bcv, dcv) = (w.vreg(), w.vreg());
        w.push(Bin(BinOp::Add, bcv, sh, c8));
        w.push(Bin(BinOp::Add, dcv, sh, c72));
        w.push(Call(None, "os_mutex_lock".into(), vec![sh]));
        let (rc, rc1, all) = (w.vreg(), w.vreg(), w.vreg());
        w.push(Load(rc, sh, 24));
        w.push(Bin(BinOp::Add, rc1, rc, one));
        w.push(Store(sh, 24, rc1));
        w.push(Cmp(Cond::E, all, rc1, nw));
        let (sig_main, whelp, wwait, wdone) = (w.block(), w.block(), w.block(), w.block());
        w.push(Branch(all, sig_main, whelp));
        w.switch_to(sig_main);
        w.push(Call(None, "os_cond_signal".into(), vec![dcv]));
        w.push(Jump(whelp));
        w.switch_to(whelp);
        let go = w.vreg();
        w.push(Load(go, sh, 32));
        w.push(Branch(go, wdone, wwait));
        w.switch_to(wwait);
        w.push(Call(None, "os_cond_wait".into(), vec![bcv, sh]));
        w.push(Jump(whelp));
        w.switch_to(wdone);
        w.push(Call(None, "os_mutex_unlock".into(), vec![sh]));

        // 200 mutex-protected counter increments
        let (i, lim200) = (w.vreg(), kv(&mut w, 200));
        w.push(Copy(i, zero));
        let (lh1, lb1, ld1) = (w.block(), w.block(), w.block());
        w.push(Jump(lh1));
        w.switch_to(lh1);
        let more1 = w.vreg();
        w.push(Cmp(Cond::L, more1, i, lim200));
        w.push(Branch(more1, lb1, ld1));
        w.switch_to(lb1);
        w.push(Call(None, "os_mutex_lock".into(), vec![sh]));
        let (cnt, cnt1) = (w.vreg(), w.vreg());
        w.push(Load(cnt, sh, 16));
        w.push(Bin(BinOp::Add, cnt1, cnt, one));
        w.push(Store(sh, 16, cnt1));
        w.push(Call(None, "os_mutex_unlock".into(), vec![sh]));
        w.push(Bin(BinOp::Add, i, i, one));
        w.push(Jump(lh1));
        w.switch_to(ld1);

        // 50 concurrent list/str/int_to_str/float_to_str alloc+free cycles
        let (j, lim50, bits) = (w.vreg(), kv(&mut w, 50), kv(&mut w, (1.5f64).to_bits() as i64));
        w.push(Copy(j, zero));
        let (lh2, lb2, ld2) = (w.block(), w.block(), w.block());
        w.push(Jump(lh2));
        w.switch_to(lh2);
        let more2 = w.vreg();
        w.push(Cmp(Cond::L, more2, j, lim50));
        w.push(Branch(more2, lb2, ld2));
        w.switch_to(lb2);
        let (lst, s1, s2, s3) = (w.vreg(), w.vreg(), w.vreg(), w.vreg());
        w.push(Call(Some(lst), "rt_list_new".into(), vec![c4, one]));
        w.push(Call(Some(s1), "rt_int_to_str".into(), vec![j]));
        w.push(Call(Some(s2), "rt_float_to_str".into(), vec![bits]));
        w.push(Call(Some(s3), "rt_str_concat".into(), vec![s1, s2]));
        w.push(Call(None, "rt_list_push".into(), vec![lst, s3]));
        w.push(Call(None, "rt_dec".into(), vec![s1]));
        w.push(Call(None, "rt_dec".into(), vec![s2]));
        w.push(Call(None, "rt_dec".into(), vec![lst]));
        w.push(Bin(BinOp::Add, j, j, one));
        w.push(Jump(lh2));
        w.switch_to(ld2);

        // 100 ATOMIC_OBJ rt_inc/rt_dec cycles + release worker's shared reference
        let (aobj, k_a, lim100) = (w.vreg(), w.vreg(), kv(&mut w, 100));
        w.push(Load(aobj, sh, 48));
        w.push(Copy(k_a, zero));
        let (lh3, lb3, ld3) = (w.block(), w.block(), w.block());
        w.push(Jump(lh3));
        w.switch_to(lh3);
        let more3 = w.vreg();
        w.push(Cmp(Cond::L, more3, k_a, lim100));
        w.push(Branch(more3, lb3, ld3));
        w.switch_to(lb3);
        w.push(Call(None, "rt_inc".into(), vec![aobj]));
        w.push(Call(None, "rt_dec".into(), vec![aobj]));
        w.push(Bin(BinOp::Add, k_a, k_a, one));
        w.push(Jump(lh3));
        w.switch_to(ld3);
        w.push(Call(None, "rt_dec".into(), vec![aobj]));

        // Concurrent stdout print + done signal
        w.push(Call(None, "rt_print_int".into(), vec![one]));
        w.push(Call(None, "os_mutex_lock".into(), vec![sh]));
        let (dc, dc1) = (w.vreg(), w.vreg());
        w.push(Load(dc, sh, 64));
        w.push(Bin(BinOp::Add, dc1, dc, one));
        w.push(Store(sh, 64, dc1));
        w.push(Call(None, "os_cond_signal".into(), vec![dcv]));
        w.push(Call(None, "os_mutex_unlock".into(), vec![sh]));
        w.push(Ret(None));

        let mut f = FnBuilder::new("u_main", 0);
        let (pg, c32, m2, one_m, c8m, c72m, nwm) = (
            kv(&mut f, 4096), kv(&mut f, 32), kv(&mut f, -2), kv(&mut f, 1), kv(&mut f, 8), kv(&mut f, 72), kv(&mut f, workers),
        );
        let shared = f.vreg();
        f.push(Call(Some(shared), "os_alloc".into(), vec![pg]));
        let (ao, dfn) = (f.vreg(), f.vreg());
        f.push(Call(Some(ao), "rt_mem_alloc".into(), vec![c32]));
        f.push(AddrFunc(dfn, "atomic_drop".into()));
        f.push(Store(ao, 0, m2));
        f.push(Store(ao, 8, dfn));
        f.push(Store(ao, 16, one_m));
        f.push(Store(ao, 24, shared));
        f.push(Store(shared, 48, ao));
        for _ in 0..workers {
            f.push(Call(None, "rt_inc".into(), vec![ao]));
        }
        let wfn = f.vreg();
        f.push(AddrFunc(wfn, "worker".into()));
        let mut handles = vec![];
        for _ in 0..workers {
            let h = f.vreg();
            f.push(Call(Some(h), "os_thread_spawn".into(), vec![wfn, shared]));
            handles.push(h);
        }
        let (bcv_m, dcv_m) = (f.vreg(), f.vreg());
        f.push(Bin(BinOp::Add, bcv_m, shared, c8m));
        f.push(Bin(BinOp::Add, dcv_m, shared, c72m));
        f.push(Call(None, "os_mutex_lock".into(), vec![shared]));
        let (bh, bw, bd) = (f.block(), f.block(), f.block());
        f.push(Jump(bh));
        f.switch_to(bh);
        let (rcm, waitm) = (f.vreg(), f.vreg());
        f.push(Load(rcm, shared, 24));
        f.push(Cmp(Cond::L, waitm, rcm, nwm));
        f.push(Branch(waitm, bw, bd));
        f.switch_to(bw);
        f.push(Call(None, "os_cond_wait".into(), vec![dcv_m, shared]));
        f.push(Jump(bh));
        f.switch_to(bd);
        f.push(Store(shared, 32, one_m));
        f.push(Call(None, "os_cond_broadcast".into(), vec![bcv_m]));
        f.push(Call(None, "os_mutex_unlock".into(), vec![shared]));

        let half = handles.len() / 2;
        for &h in &handles[half..] {
            f.push(Call(None, "os_thread_detach".into(), vec![h]));
        }
        for &h in &handles[..half] {
            f.push(Call(None, "os_thread_join".into(), vec![h]));
        }
        f.push(Call(None, "rt_dec".into(), vec![ao]));
        f.push(Call(None, "os_mutex_lock".into(), vec![shared]));
        let (dh, dw, dd) = (f.block(), f.block(), f.block());
        f.push(Jump(dh));
        f.switch_to(dh);
        let (dcm, waitd) = (f.vreg(), f.vreg());
        f.push(Load(dcm, shared, 64));
        f.push(Cmp(Cond::L, waitd, dcm, nwm));
        f.push(Branch(waitd, dw, dd));
        f.switch_to(dw);
        f.push(Call(None, "os_cond_wait".into(), vec![dcv_m, shared]));
        f.push(Jump(dh));
        f.switch_to(dd);
        f.push(Call(None, "os_mutex_unlock".into(), vec![shared]));

        let (mtls, mism, wok, cnt, dcnt, ufree) = (f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg());
        f.push(Call(Some(mtls), "os_tls_get".into(), vec![]));
        f.push(Load(mism, mtls, 8));
        f.push(Load(wok, shared, 56));
        f.push(Load(cnt, shared, 16));
        f.push(Load(dcnt, shared, 40));
        for v in [mism, wok, cnt, dcnt] {
            f.push(Call(None, "rt_print_int".into(), vec![v]));
        }
        f.push(Call(None, "rt_threads_wait_all".into(), vec![]));
        f.push(Call(Some(ufree), "os_free".into(), vec![shared, pg]));
        f.push(Ret(None));

        let mut m = module(vec![ad.finish(), w.finish(), f.finish()]);
        m.rodata.push(("file_names".into(), ruster::runtime::lp(b"t.rus")));
        ruster::runtime::add_runtime(&mut m, true, codegen::Target::Linux, gui, true);
        if gui {
            ruster::ir::retain_reachable(&mut m, "_start");
        }
        codegen::compile_image(&m, "_start", codegen::Target::Linux, gui)
    }

    #[test]
    fn threaded_runtime_linux_static() {
        let (code, out, err) = run_elf(threaded_linux_program(false, 4));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), "1\n1\n1\n1\n1\n4\n800\n1\n");
    }

    #[test]
    fn threaded_runtime_linux_dynamic() {
        let bin = threaded_linux_program(true, 2);
        let (libs, syms) = super::dyn_elf_tests::parse_dyn_elf(&bin);
        assert!(libs.contains(&"libc.so.6".to_string()), "libs: {libs:?}");
        for req in ["pthread_key_create", "pthread_getspecific", "pthread_setspecific", "pthread_create", "pthread_join", "pthread_detach"] {
            assert!(syms.contains(&req.to_string()), "missing {req} in {syms:?}");
        }
        let (code, out, err) = run_elf(bin);
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(String::from_utf8_lossy(&out), "1\n1\n1\n2\n400\n1\n");
    }
}

/// Windows output: no Windows here, so each `.exe` is checked by a strict PE walk in Rust and by `objdump`.
mod pe_tests {
    use ruster::codegen::{self, Target};
    use ruster::ir::{FnBuilder, Inst::*, Module};
    use std::process::Command;

    const BASE: u64 = 0x40_0000;
    fn u16at(b: &[u8], o: usize) -> u16 { u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) }
    fn u32at(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
    fn u64at(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }
    fn align(v: u32, a: u32) -> u32 { (v + a - 1) & !(a - 1) }

    struct Section { name: String, rva: u32, vsize: u32, raw_size: u32, raw_ptr: u32, chars: u32 }

    /// `manifest`: the RT_MANIFEST resource a GUI image (subsystem 2) carries in `.rsrc`.
    struct Pe { bin: Vec<u8>, entry: u32, subsystem: u16, sections: Vec<Section>, imports: Vec<(String, Vec<(String, u32)>)>, manifest: Option<Vec<u8>> }

    impl Pe {
        fn section(&self, name: &str) -> &Section { self.sections.iter().find(|s| s.name == name).unwrap() }
        /// File offset of `len` bytes at `rva`; they must lie inside one section's file bytes.
        fn off(&self, rva: u32, len: u32) -> usize {
            let s = self.sections.iter().find(|s| rva >= s.rva && rva + len <= s.rva + s.vsize)
                .unwrap_or_else(|| panic!("rva {rva:#x}+{len} is in no section"));
            assert!(rva + len <= s.rva + s.raw_size, "rva {rva:#x} is in {}'s zero fill", s.name);
            (s.raw_ptr + rva - s.rva) as usize
        }
        fn cstr(&self, rva: u32) -> String {
            let o = self.off(rva, 1);
            let n = self.bin[o..].iter().position(|&c| c == 0).expect("unterminated string");
            self.off(rva, n as u32 + 1);
            String::from_utf8(self.bin[o..o + n].to_vec()).unwrap()
        }
        /// rva that the rip-relative disp32 at code offset `at` of .text points to.
        fn rip_target(&self, at: usize) -> u32 {
            let t = self.section(".text");
            let disp = u32at(&self.bin, t.raw_ptr as usize + at) as i32;
            (t.rva as i64 + at as i64 + 4 + disp as i64) as u32
        }
    }

    /// Parse `bin` as a PE32+ console or GUI image, asserting the header fields and invariants the Windows loader relies on.
    fn parse(bin: Vec<u8>) -> Pe {
        assert_eq!(&bin[0..2], b"MZ");
        let pe = u32at(&bin, 0x3c) as usize;
        assert!(pe >= 0x40 && pe % 8 == 0);
        assert_eq!(&bin[pe..pe + 4], b"PE\0\0");
        let c = pe + 4;
        assert_eq!(u16at(&bin, c), 0x8664, "machine");
        let nsec = u16at(&bin, c + 2) as usize;
        assert_eq!(u32at(&bin, c + 8), 0, "symbol table");
        assert_eq!(u16at(&bin, c + 16), 240, "SizeOfOptionalHeader");
        assert_eq!(u16at(&bin, c + 18), 0x23, "RELOCS_STRIPPED | EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE");
        let o = c + 20;
        assert_eq!(u16at(&bin, o), 0x20b, "PE32+");
        let entry = u32at(&bin, o + 16);
        assert_eq!(u64at(&bin, o + 24), BASE, "ImageBase");
        assert_eq!((u32at(&bin, o + 32), u32at(&bin, o + 36)), (0x1000, 0x200), "alignments");
        assert_eq!(u16at(&bin, o + 40), 6, "MajorOperatingSystemVersion");
        assert_eq!(u16at(&bin, o + 48), 6, "MajorSubsystemVersion");
        let (size_of_image, size_of_headers) = (u32at(&bin, o + 56), u32at(&bin, o + 60));
        assert_eq!(u32at(&bin, o + 64), 0, "CheckSum");
        let subsystem = u16at(&bin, o + 68);
        assert!(subsystem == 3 || subsystem == 2, "console or GUI subsystem: {subsystem}");
        let dllch = u16at(&bin, o + 70);
        assert_eq!(dllch & 0x40, 0, "no DYNAMIC_BASE: there are no relocations");
        assert_eq!(dllch & 0x100, 0x100, "NX_COMPAT");
        assert_eq!(dllch & 0x8000, 0x8000, "TERMINAL_SERVER_AWARE");
        assert_eq!((u64at(&bin, o + 72), u64at(&bin, o + 80)), (8 << 20, 64 << 10), "stack reserve/commit");
        assert_eq!(u32at(&bin, o + 108), 16, "NumberOfRvaAndSizes");
        let dir = |i: usize| (u32at(&bin, o + 112 + 8 * i), u32at(&bin, o + 116 + 8 * i));
        for i in [0, 3, 4, 5, 6, 9, 10, 11, 13, 14, 15] { assert_eq!(dir(i), (0, 0), "data directory {i}"); }
        assert_eq!(dir(2) == (0, 0), subsystem == 3, "a resource directory exactly in GUI images");
        let sh = o + 240;
        assert_eq!(size_of_headers, align(sh as u32 + 40 * nsec as u32, 0x200), "SizeOfHeaders");
        let mut sections: Vec<Section> = vec![];
        let mut next_rva = align(size_of_headers, 0x1000);
        for i in 0..nsec {
            let s = sh + 40 * i;
            let name = String::from_utf8(bin[s..s + 8].iter().take_while(|&&c| c != 0).copied().collect()).unwrap();
            let sec = Section { name, vsize: u32at(&bin, s + 8), rva: u32at(&bin, s + 12), raw_size: u32at(&bin, s + 16),
                raw_ptr: u32at(&bin, s + 20), chars: u32at(&bin, s + 36) };
            assert!(sec.vsize > 0, "{}: empty", sec.name);
            assert_eq!(sec.rva, next_rva, "{}: sections follow each other page by page", sec.name);
            assert_eq!((sec.raw_size % 0x200, sec.raw_ptr % 0x200), (0, 0), "{}: file alignment", sec.name);
            assert!(sec.raw_size == 0 || sec.raw_ptr >= size_of_headers, "{}", sec.name);
            assert!(sec.raw_size == 0 || sec.raw_size >= sec.vsize, "{}: initialized bytes are all in the file", sec.name);
            assert!((sec.raw_ptr + sec.raw_size) as usize <= bin.len(), "{}: past end of file", sec.name);
            if let Some(p) = sections.last() { assert!(sec.raw_size == 0 || sec.raw_ptr >= p.raw_ptr + p.raw_size); }
            next_rva = align(sec.rva + sec.vsize, 0x1000);
            sections.push(sec);
        }
        assert_eq!(size_of_image, next_rva, "SizeOfImage");
        let ((idir, isize), (iat, iat_size), rsrc) = (dir(1), dir(12), dir(2));
        let mut pe = Pe { bin, entry, subsystem, sections, imports: vec![], manifest: None };
        let t = pe.section(".text");
        assert!(entry >= t.rva && entry < t.rva + t.vsize, "entry in .text");
        // Import directory: descriptors up to an all-zero one; per DLL an ILT and an IAT, equal and zero-terminated.
        pe.off(idir, isize);
        pe.off(iat, iat_size);
        let mut imports = vec![];
        for d in 0.. {
            let at = pe.off(idir + 20 * d, 20);
            let desc: Vec<u32> = (0..5).map(|k| u32at(&pe.bin, at + 4 * k)).collect();
            if desc.iter().all(|&v| v == 0) {
                assert_eq!(isize, 20 * (d + 1), "import directory size");
                break;
            }
            let (ilt, name, first) = (desc[0], desc[3], desc[4]);
            assert!(ilt != 0 && first >= iat && first < iat + iat_size);
            assert_eq!(ilt % 8, 0, "ILT 8-aligned");
            let mut syms = vec![];
            for k in 0.. {
                let (l, a) = (u64at(&pe.bin, pe.off(ilt + 8 * k, 8)), u64at(&pe.bin, pe.off(first + 8 * k, 8)));
                assert_eq!(l, a, "IAT on disk mirrors the ILT");
                if l == 0 { break; }
                assert!(first + 8 * k + 8 <= iat + iat_size, "IAT slot inside the IAT directory");
                assert_eq!(l >> 31, 0, "import by name");
                assert_eq!(l % 2, 0, "hint/name entry 2-aligned");
                syms.push((pe.cstr(l as u32 + 2), first + 8 * k));
            }
            imports.push((pe.cstr(name), syms));
        }
        pe.imports = imports;
        if subsystem == 2 { pe.manifest = Some(manifest(&pe, rsrc)); }
        pe
    }

    /// Walk the resource directory (type -> name -> language, one entry each) to the RT_MANIFEST (24) resource
    /// with id 1 (CREATEPROCESS_MANIFEST_RESOURCE_ID), language en-US, and return its bytes.
    fn manifest(pe: &Pe, (rva, size): (u32, u32)) -> Vec<u8> {
        let s = pe.section(".rsrc");
        assert_eq!((rva, s.chars), (s.rva, 0x4000_0040), ".rsrc: the resource directory, INITIALIZED_DATA | READ");
        let base = pe.off(rva, size);
        let b = &pe.bin;
        // IMAGE_RESOURCE_DIRECTORY (16 bytes, no named entries, one id entry) and its entry: (id, offset)
        let entry = |dir: u32, id: u32| {
            assert!(dir + 24 <= size, "directory at {dir} inside the resource data");
            let d = base + dir as usize;
            assert_eq!((u16at(b, d + 12), u16at(b, d + 14)), (0, 1), "named and id entries of the directory at {dir}");
            assert_eq!(u32at(b, d + 16), id, "entry id");
            u32at(b, d + 20)
        };
        let names = entry(0, 24);
        assert_ne!(names & 0x8000_0000, 0, "type entry points at a subdirectory");
        let langs = entry(names & 0x7fff_ffff, 1);
        assert_ne!(langs & 0x8000_0000, 0, "name entry points at a subdirectory");
        let leaf = entry(langs & 0x7fff_ffff, 0x409);
        assert_eq!(leaf & 0x8000_0000, 0, "language entry points at a data entry");
        assert!(leaf + 16 <= size);
        let d = base + leaf as usize; // IMAGE_RESOURCE_DATA_ENTRY: OffsetToData is an RVA
        let (data, len) = (u32at(b, d), u32at(b, d + 4));
        assert!(data >= rva && data + len <= rva + size, "manifest inside the resource directory's range");
        b[pe.off(data, len)..][..len as usize].to_vec()
    }

    fn tmp_exe(name: &str, bin: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("ruster_pe_{}_{}", std::process::id(), name));
        std::fs::write(&p, bin).unwrap();
        p
    }

    fn objdump(flag: &str, path: &std::path::Path) -> String {
        let r = Command::new("objdump").arg(flag).arg(path).output().expect("objdump");
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap()
    }

    /// Flags line under section `n` in `objdump -x`'s section table.
    fn section_flags(x: &str, n: &str) -> String {
        let mut l = x.lines().skip_while(|l| *l != "Sections:");
        l.find(|l| l.split_whitespace().nth(1) == Some(n)).unwrap_or_else(|| panic!("no {n} in {x}"));
        l.next().unwrap().trim().to_string()
    }

    fn slot(pe: &Pe, sym: &str) -> u32 {
        pe.imports.iter().flat_map(|(_, s)| s).find(|(n, _)| n == sym).unwrap_or_else(|| panic!("{sym} not imported")).1
    }

    /// `_start` (not the first function) calls ExitProcess(42) through the IAT.
    #[test]
    fn exit42_exe() {
        let mut pad = FnBuilder::new("pad", 0);
        pad.push(Ret(None));
        let mut s = FnBuilder::new("_start", 0);
        let v = s.vreg();
        s.push(Const(v, 42));
        s.push(CallImport(None, "kernel32.dll", "ExitProcess", vec![v]));
        s.push(Trap);
        let m = Module { funcs: vec![pad.finish(), s.finish()], rodata: vec![], rodata_funcs: vec![], data: vec![] };
        let c = codegen::generate(&m, codegen::Mode::Opt);
        let bin = codegen::compile(&m, "_start", Target::Windows);
        let pe = parse(bin.clone());
        let names: Vec<&str> = pe.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, [".text", ".rdata"], "no data: no .data section");
        assert_eq!(pe.entry, 0x1000 + c.func_off["_start"] as u32);
        assert_eq!(pe.imports, [("kernel32.dll".to_string(), vec![("ExitProcess".to_string(), slot(&pe, "ExitProcess"))])]);
        assert_eq!(pe.rip_target(c.imports[0].0), slot(&pe, "ExitProcess"));

        let path = tmp_exe("exit42.exe", &bin);
        let x = objdump("-x", &path);
        let d = objdump("-d", &path);
        let _ = std::fs::remove_file(&path);
        assert!(x.contains("file format pei-x86-64"), "{x}");
        assert!(x.contains("Subsystem\t\t00000003\t(Windows CUI)"), "{x}");
        assert!(x.contains(&format!("start address 0x{:016x}", BASE + pe.entry as u64)), "{x}");
        assert!(x.contains("\tDLL Name: kernel32.dll\n") && x.contains("  ExitProcess\n"), "{x}");
        assert_eq!(section_flags(&x, ".text"), "CONTENTS, ALLOC, LOAD, READONLY, CODE", "{x}");
        assert_eq!(section_flags(&x, ".rdata"), "CONTENTS, ALLOC, LOAD, READONLY, DATA", "{x}");
        // from the entry on, the import call through ExitProcess's IAT slot
        let disp = pe.rip_target(c.imports[0].0) - (0x1000 + c.imports[0].0 as u32 + 4);
        let call = format!("call   *0x{disp:x}(%rip)        # 0x{:x}", BASE + slot(&pe, "ExitProcess") as u64);
        let entry = format!("{:x}:", BASE + pe.entry as u64);
        let mut from_entry = d.lines().skip_while(|l| l.trim_start().split('\t').next() != Some(entry.as_str()));
        assert!(from_entry.any(|l| l.ends_with(&call)), "{call} not after the entry in {d}");
    }

    /// SetConsoleOutputCP(65001), WriteFile(GetStdHandle(-11), "hi\n", 3, &written, 0), ExitProcess(0): rodata and data symbols,
    /// a 5-argument import call and an absolute function address in rodata (rodata_funcs).
    #[test]
    fn hello_exe() {
        let mut f = FnBuilder::new("f", 0);
        f.push(Ret(None));
        let mut s = FnBuilder::new("_start", 0);
        let (k, h, p, n, w, z, clo) = (s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg());
        s.push(Const(k, 65001));
        s.push(CallImport(None, "kernel32.dll", "SetConsoleOutputCP", vec![k]));
        s.push(Const(k, -11));
        s.push(CallImport(Some(h), "kernel32.dll", "GetStdHandle", vec![k]));
        s.push(AddrData(p, "msg".into()));
        s.push(Const(n, 3));
        s.push(AddrData(w, "written".into()));
        s.push(Const(z, 0));
        s.push(CallImport(None, "kernel32.dll", "WriteFile", vec![h, p, n, w, z]));
        s.push(AddrData(clo, "clo".into()));
        s.push(Store(w, 0, clo)); // an address nobody reads would be dropped
        s.push(CallImport(None, "kernel32.dll", "ExitProcess", vec![z]));
        s.push(Trap);
        let m = Module {
            funcs: vec![f.finish(), s.finish()],
            rodata: vec![("pad".into(), b"xyz".to_vec()), ("msg".into(), b"hi\n".to_vec()), ("clo".into(), vec![0xee; 16])],
            rodata_funcs: vec![("clo".into(), 8, "f".into())],
            data: vec![("x".into(), 3), ("written".into(), 8)],
        };
        let c = codegen::generate(&m, codegen::Mode::Opt);
        let bin = codegen::compile(&m, "_start", Target::Windows);
        let pe = parse(bin.clone());
        let names: Vec<&str> = pe.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, [".text", ".rdata", ".data"]);
        let (t, r, dsec) = (pe.section(".text"), pe.section(".rdata"), pe.section(".data"));
        assert_eq!((t.chars, r.chars, dsec.chars), (0x6000_0020, 0x4000_0040, 0xc000_0080), "section flags");
        assert_eq!((dsec.raw_size, dsec.raw_ptr, dsec.vsize), (0, 0, 16), ".data is zero fill");
        assert_eq!(pe.entry, 0x1000 + c.func_off["_start"] as u32);
        let syms: Vec<&str> = pe.imports[0].1.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!((pe.imports.len(), pe.imports[0].0.as_str(), syms), (1, "kernel32.dll", vec!["SetConsoleOutputCP", "GetStdHandle", "WriteFile", "ExitProcess"]));
        for &(at, _, sym) in &c.imports { assert_eq!(pe.rip_target(at), slot(&pe, sym), "{sym}"); }
        let target = |name: &str| pe.rip_target(c.data.iter().find(|(_, n)| n == name).unwrap().0);
        assert_eq!(&pe.bin[pe.off(target("msg"), 3)..][..3], b"hi\n");
        assert_eq!(target("msg") % 16, 0, "rodata items 16-aligned");
        assert_eq!(target("written"), dsec.rva + 8, "data items 8-aligned");
        let cl = pe.off(target("clo"), 16);
        assert_eq!(u64at(&pe.bin, cl + 8), BASE + 0x1000 + c.func_off["f"] as u64, "absolute address of f");
        assert_eq!(&pe.bin[cl..cl + 8], [0xee; 8]);

        let path = tmp_exe("hello.exe", &bin);
        let x = objdump("-x", &path);
        let _ = std::fs::remove_file(&path);
        assert!(x.contains("file format pei-x86-64") && x.contains("Subsystem\t\t00000003"), "{x}");
        for sym in ["SetConsoleOutputCP", "GetStdHandle", "WriteFile", "ExitProcess"] { assert!(x.contains(&format!("  {sym}\n")), "{x}"); }
        assert_eq!(section_flags(&x, ".data"), "ALLOC", "{x}");
    }

    /// Several DLLs: each gets its own zero-terminated ILT/IAT run, and `layout` agrees with `write`.
    #[test]
    fn two_dlls() {
        use ruster::pe;
        let imports = [("a.dll", vec!["x", "yy"]), ("bb.dll", vec!["z"])];
        let rodata = [7u8; 5];
        let pe = parse(pe::write(&[0x90, 0xc3], &rodata, 1, 1, &imports, false));
        let l = pe::layout(2, rodata.len(), &imports);
        let got: Vec<(&str, Vec<(&str, u32)>)> =
            pe.imports.iter().map(|(d, s)| (d.as_str(), s.iter().map(|(n, r)| (n.as_str(), *r)).collect())).collect();
        assert_eq!(got, [("a.dll", vec![("x", l.iat[0][0]), ("yy", l.iat[0][1])]), ("bb.dll", vec![("z", l.iat[1][0])])]);
        assert_eq!((l.rodata_rva % 16, &pe.bin[pe.off(l.rodata_rva, 5)..][..5]), (0, &rodata[..]));
        assert_eq!((pe.section(".data").rva, pe.entry), (l.data_rva, 0x1001));
    }

    /// A GUI image: subsystem 2 and a `.rsrc` section after the others whose directory leads to the manifest;
    /// everything else as in the console image.
    #[test]
    fn gui_image() {
        use ruster::pe;
        let imports = [("user32.dll", vec!["MessageBoxW"])];
        for data in [0, 24] {
            let console = pe::write(&[0x90, 0xc3], &[7; 5], data, 1, &imports, false);
            let gui = parse(pe::write(&[0x90, 0xc3], &[7; 5], data, 1, &imports, true));
            assert_eq!((gui.subsystem, gui.manifest.as_deref()), (2, Some(pe::MANIFEST)));
            let names: Vec<&str> = gui.sections.iter().map(|s| s.name.as_str()).collect();
            assert_eq!(names.last(), Some(&".rsrc"));
            let console = parse(console);
            assert_eq!((console.subsystem, console.manifest, console.imports), (3, None, gui.imports.clone()));
            let path = tmp_exe(&format!("gui{data}.exe"), &gui.bin);
            let x = objdump("-x", &path);
            let _ = std::fs::remove_file(&path);
            assert!(x.contains("Subsystem\t\t00000002\t(Windows GUI)"), "{x}");
            assert_eq!(section_flags(&x, ".rsrc"), "CONTENTS, ALLOC, LOAD, READONLY, DATA", "{x}");
            // objdump's own resource walk: type 24 -> id 1 -> language 0x409 -> the manifest's RVA and size
            let leaf = format!("Leaf: Addr: 0x{:06x}, Size: 0x{:06x}, Codepage: 0", gui.section(".rsrc").rva + 0x58, pe::MANIFEST.len());
            for want in ["Entry: ID: 0x000018, Value: 0x80000018", "Entry: ID: 0x000001, Value: 0x80000030", "Entry: ID: 0x000409, Value: 0x000048", &leaf] {
                assert!(x.contains(want), "{want} not in {x}");
            }
        }
        let m = std::str::from_utf8(pe::MANIFEST).unwrap();
        for want in [r#"name="Microsoft.Windows.Common-Controls""#, r#"version="6.0.0.0""#, r#"processorArchitecture="*""#,
            r#"publicKeyToken="6595b64144ccf1df""#, ">PerMonitorV2</dpiAwareness>", ">true/pm</dpiAware>"] {
            assert!(m.contains(want), "manifest lacks {want}: {m}");
        }
    }

    /// Instructions of `objdump -d` output (continuation lines holding only bytes dropped).
    fn insns(d: &str) -> Vec<&str> { d.lines().filter_map(|l| l.split('\t').nth(2)).collect() }

    /// Every `call *disp(%rip)` (an import call) comes right after `and $-16,%rsp`, `sub $n,%rsp` (n a multiple
    /// of 16, at least the 32 bytes of shadow space) and argument `mov`s, so rsp is 16-aligned at the call
    /// whatever rsp was on entry (Windows enters `_start` with rsp = 8 mod 16). Returns the number of import calls.
    fn import_calls_aligned(d: &str) -> usize {
        let ins = insns(d);
        let mut n = 0;
        for (i, x) in ins.iter().enumerate().filter(|(_, x)| x.starts_with("call   *") && x.contains("(%rip)")) {
            let at = ins[..i].iter().rposition(|y| *y == "and    $0xfffffffffffffff0,%rsp").unwrap_or_else(|| panic!("{x}: no realignment"));
            let sub = ins[at + 1].strip_prefix("sub    $0x").and_then(|y| y.strip_suffix(",%rsp")).unwrap_or_else(|| panic!("{x}: {}", ins[at + 1]));
            let sub = u64::from_str_radix(sub, 16).unwrap();
            assert!(sub % 16 == 0 && sub >= 32, "{x}: sub {sub}");
            assert!(ins[at + 2..i].iter().all(|y| y.starts_with("mov ") || y.starts_with("movabs ")), "{x}: {:?}", &ins[at + 2..i]);
            n += 1;
        }
        n
    }

    /// Every function of every Windows test program, window procedures and the exception handler among them: a register
    /// the caller counts on is saved before it is first written and restored right before each `ret`, nothing touches
    /// xmm6 and up, and only a function with a frame moves rsp for an import call.
    #[test]
    fn callee_saved_registers_survive() {
        use ruster::{ir::Abi, lower, modules, types};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let files = ["tools/winpack", "tests/ui", "tests/programs"].iter().flat_map(|d| std::fs::read_dir(root.join(d)).unwrap());
        let (mut win64, mut with_saves) = (std::collections::HashSet::new(), 0);
        for path in files.map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "rus")) {
            let Ok((mut prog, names, mut fixes, autofix, _)) = modules::load(&path) else { panic!("{}", path.display()) };
            types::check_with_autofix(&mut prog, &autofix, &mut fixes).unwrap_or_else(|(_, e)| panic!("{}: {}", path.display(), e.msg));
            let m = lower::lower(&prog, &names, true, Target::Windows);
            let c = codegen::generate(&m, codegen::Mode::Opt);
            let raw = tmp_exe(&format!("{}.bin", path.file_stem().unwrap().to_string_lossy()), &c.code);
            let r = Command::new("objdump").args(["-D", "-b", "binary", "-mi386:x86-64"]).arg(&raw).output().unwrap();
            let _ = std::fs::remove_file(&raw);
            let text = String::from_utf8(r.stdout).unwrap();
            let ins: Vec<(usize, &str)> = text.lines().filter_map(|l| {
                let mut f = l.split('\t');
                let at = usize::from_str_radix(f.next()?.trim().strip_suffix(':')?, 16).ok()?;
                f.nth(1).map(|i| (at, i))
            }).collect();
            for (k, f) in m.funcs.iter().enumerate() {
                let start = c.func_off[&f.name];
                let end = m.funcs.get(k + 1).map_or(c.code.len(), |n| c.func_off[&n.name]);
                let body: Vec<&str> = ins.iter().filter(|(at, _)| (start..end).contains(at)).map(|(_, i)| *i).collect();
                let has = |s: &str| body.iter().any(|i| i.contains(s));
                assert!((6..16).all(|x| !has(&format!("%xmm{x}"))), "{}: xmm6 or up", f.name);
                let imports = body.iter().any(|i| i.starts_with("call   *") && i.contains("(%rip)"));
                assert!(!imports || body[..2] == ["push   %rbp", "mov    %rsp,%rbp"], "{}: import call without a frame", f.name);
                let mut kept = vec![["%rbx", "%ebx", "%bl"], ["%r12", "%r12d", "%r12b"], ["%r13", "%r13d", "%r13b"], ["%r14", "%r14d", "%r14b"], ["%r15", "%r15d", "%r15b"]];
                if f.abi == Abi::Win64 {
                    win64.insert(f.name.clone());
                    kept.extend([["%rsi", "%esi", "%sil"], ["%rdi", "%edi", "%dil"]]);
                }
                for [r, d, b] in kept {
                    let writes = |i: &str| match i.split(' ').next().unwrap() {
                        "cmp" | "test" | "push" | "idiv" | "call" => false,
                        "imul" if !i.contains(',') => false,
                        _ => [r, d, b].contains(&i.rsplit([',', ' ']).next().unwrap()),
                    };
                    let Some(first) = body.iter().position(|i| writes(i)) else {
                        // a Win64 function calls internal ones, which may write rsi and rdi
                        assert!(!["%rsi", "%rdi"].contains(&r) || !has("call "), "{}: {r} not saved", f.name);
                        continue;
                    };
                    let save = body.iter().position(|i| i.starts_with(&format!("mov    {r},-0x")) && i.ends_with("(%rbp)"));
                    assert!(save.is_some_and(|s| s < first), "{}: {r} is written but not saved: {body:?}", f.name);
                    let slot = body[save.unwrap()].split(',').nth(1).unwrap();
                    let restore = format!("mov    {slot},{r}");
                    for ret in (0..body.len()).filter(|&i| body[i].starts_with("ret")) {
                        assert_eq!(body[ret - 1].trim(), "leave", "{}", f.name);
                        let restores = body[..ret - 1].iter().rev().take_while(|i| i.starts_with("mov    -0x") && i.contains("(%rbp),%r"));
                        assert!(restores.into_iter().any(|i| *i == restore), "{}: {r} not restored", f.name);
                    }
                    // nothing else is stored where the register is kept
                    assert_eq!(body.iter().filter(|i| i.ends_with(&format!(",{slot}"))).count(), 1, "{}: {slot}", f.name);
                    with_saves += 1;
                }
            }
        }
        for name in ["ui_wndproc", "os_overflow_handler", "os_win_trampoline"] {
            assert!(win64.contains(name), "{name} not checked: {win64:?}");
        }
        assert!(with_saves > 1000, "only {with_saves}");
    }

    fn build_windows(p: &std::path::Path) -> Vec<u8> { build_windows_with(p, &[]) }

    fn build_windows_with(p: &std::path::Path, flags: &[&str]) -> Vec<u8> {
        let out = super::unique_out(p).with_extension("exe");
        let args = [&["build", "--target", "windows", p.to_str().unwrap(), "-o", out.to_str().unwrap()], flags].concat();
        let r = super::ruster(&args);
        assert_eq!(r.status.code(), Some(0), "{}: {}", p.display(), String::from_utf8_lossy(&r.stderr));
        let bin = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        bin
    }

    /// `ruster build --target windows` on every test program: a well-formed PE (strict walk and `objdump -x`),
    /// kernel32 imports only (and the one DLL that `random` and `os` need), every import call 16-aligned.
    #[test]
    fn programs_build_for_windows() {
        for p in super::rus_files("programs").into_iter().chain(super::rus_files("panics")) {
            let bin = build_windows(&p);
            let pe = parse(bin.clone());
            let src = std::fs::read_to_string(&p).unwrap();
            let extra = |d: &str| (d == "bcrypt.dll" && src.contains("use random")) || (d == "shell32.dll" && src.contains("use os"));
            assert!(pe.imports.iter().all(|(d, _)| d == "kernel32.dll" || extra(d)), "{}: {:?}", p.display(), pe.imports);
            assert_eq!(pe.subsystem, 3, "{}: console programs stay console programs", p.display());
            let path = tmp_exe(&format!("{}.exe", p.file_stem().unwrap().to_string_lossy()), &bin);
            let (x, d) = (objdump("-x", &path), objdump("-d", &path));
            let _ = std::fs::remove_file(&path);
            assert!(x.contains("file format pei-x86-64"), "{}: {x}", p.display());
            assert!(import_calls_aligned(&d) > 0, "{}", p.display());
        }
    }

    /// `ui` programs (the plan's example, every widget method, copy() of ui objects, the Windows pack's ui self-tests) build as GUI images with
    /// the manifest, window code from user32 and every import call aligned.
    #[test]
    fn ui_programs_build_as_gui_images() {
        // `use ui` alone makes a GUI program, whatever code it reaches
        let dir = std::env::temp_dir().join(format!("ruster_uionly_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ui_only.rus"), "use ui\n\nfn main():\n    print(1)\n").unwrap();
        let pe = parse(build_windows(&dir.join("ui_only.rus")));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((pe.subsystem, pe.manifest.as_deref()), (2, Some(ruster::pe::MANIFEST)), "ui_only.rus");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let self_tests = ["ui_click.rus", "ui_reentry.rus", "ui_closed.rus", "ui_text.rus", "ui_layout.rus", "ui_widgets.rus", "ui_timer.rus", "ui_close_focus.rus"].map(|n| root.join("tools/winpack").join(n));
        for p in ["example.rus", "notes.rus", "copy.rus"].map(|n| root.join("tests/ui").join(n)).into_iter().chain(self_tests) {
            let name = p.file_name().unwrap().to_str().unwrap();
            let pe = parse(build_windows_with(&p, &["--leak-check"])); // as the Windows test pack builds them
            assert_eq!((pe.subsystem, pe.manifest.as_deref()), (2, Some(ruster::pe::MANIFEST)), "{name}");
            let user32 = &pe.imports.iter().find(|(d, _)| d == "user32.dll").unwrap_or_else(|| panic!("{name}: no user32")).1;
            let window = ["RegisterClassExW", "CreateWindowExW", "AdjustWindowRectExForDpi", "SetWindowLongPtrW", "GetWindowLongPtrW",
                "DefWindowProcW", "PostQuitMessage", "DestroyWindow", "MessageBoxW", "PeekMessageW", "GetDpiForWindow",
                "SystemParametersInfoForDpi", "SetWindowPos", "GetClientRect", "SetFocus", "GetFocus", "DrawTextW", "ReleaseDC"];
            // copy.rus never calls run() and makes no widgets; text() and set_text where they are used
            let run = ["ShowWindow", "GetMessageW", "GetNextDlgTabItem", "TranslateMessage", "DispatchMessageW", "SendMessageW"].into_iter().filter(|_| name != "copy.rus");
            let text = ["GetWindowTextLengthW", "GetWindowTextW"].into_iter().filter(|_| !["copy.rus", "ui_layout.rus"].contains(&name));
            let set_text = ["SetWindowTextW"].into_iter().filter(|_| !["copy.rus", "example.rus", "ui_closed.rus"].contains(&name));
            for sym in window.into_iter().chain(run).chain(text).chain(set_text) {
                assert!(user32.iter().any(|(n, _)| n == sym), "{name} lacks {sym}: {user32:?}");
            }
            let gdi32 = &pe.imports.iter().find(|(d, _)| d == "gdi32.dll").unwrap_or_else(|| panic!("{name}: no gdi32")).1;
            for sym in ["CreateFontIndirectW", "DeleteObject"] { // the widgets' font
                assert!(gdi32.iter().any(|(n, _)| n == sym), "{name} lacks {sym}: {gdi32:?}");
            }
            let kernel32 = &pe.imports.iter().find(|(d, _)| d == "kernel32.dll").unwrap().1;
            assert!(kernel32.iter().any(|(n, _)| n == "MultiByteToWideChar"), "{name}: strings to UTF-16");
            let path = tmp_exe(name, &pe.bin);
            let (x, d) = (objdump("-x", &path), objdump("-d", &path));
            let _ = std::fs::remove_file(&path);
            assert!(x.contains("Subsystem\t\t00000002\t(Windows GUI)"), "{x}");
            assert!(import_calls_aligned(&d) > 0, "{name}");
        }
    }

    /// The pack's canvas programs build as GUI images; ui_canvas.rus, which uses every canvas method, imports the
    /// painting and drawing functions, each from the DLL that exports it (a wrong DLL only fails when Windows loads it).
    #[test]
    fn canvas_programs_import_drawing_functions() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for name in ["ui_canvas.rus", "ui_draw_outside.rus", "canvas_demo.rus", "ui_panic_in_click.rus", "ui_panic_in_draw.rus"] {
            let pe = parse(build_windows_with(&root.join("tools/winpack").join(name), &["--leak-check"]));
            assert_eq!((pe.subsystem, pe.manifest.as_deref()), (2, Some(ruster::pe::MANIFEST)), "{name}");
            if name != "ui_canvas.rus" { continue }
            let plain = parse(build_windows(&root.join("tools/winpack").join(name)));
            assert!(!plain.imports.iter().flat_map(|(_, s)| s).any(|(n, _)| n == "GetGuiResources"), "counted without --leak-check");
            let syms = |dll: &str| pe.imports.iter().find(|(d, _)| d == dll).map(|(_, s)| s.clone()).unwrap_or_default();
            let wanted = [("user32.dll", &["BeginPaint", "EndPaint", "InvalidateRect", "FillRect", "GetClientRect", "PostMessageW",
                "GetGuiResources"][..]), // the GDI count: built with --leak-check
                ("gdi32.dll", &["CreatePen", "CreateSolidBrush", "SelectObject", "DeleteObject", "MoveToEx", "LineTo", "Rectangle",
                    "SetBkMode", "SetTextColor", "TextOutW", "GetStockObject"][..]),
                ("kernel32.dll", &["lstrlenW"][..])];
            for (dll, want) in wanted {
                let have = syms(dll);
                for sym in want {
                    assert!(have.iter().any(|(n, _)| n == sym), "{name} lacks {dll}!{sym}: {have:?}");
                }
            }
        }
    }

    /// The widgets demo uses every kind of widget: menus, timers, dialogs, mouse, keys and circles come from these DLLs.
    #[test]
    fn widgets_demo_imports() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let pe = parse(build_windows(&root.join("tools/winpack/widgets_demo.rus")));
        for (dll, want) in [("user32.dll", &["CreateMenu", "CreatePopupMenu", "AppendMenuW", "SetMenu", "SetTimer", "EnableWindow", "SetCapture",
                "GetCapture", "ReleaseCapture", "GetKeyState", "MapVirtualKeyW", "ScreenToClient", "GetMessagePos", "PostMessageW"][..]),
            ("comdlg32.dll", &["GetSaveFileNameW", "CommDlgExtendedError"]), ("gdi32.dll", &["Ellipse"]),
            ("kernel32.dll", &["GetCurrentDirectoryW", "SetCurrentDirectoryW", "lstrcpynW"])] {
            let have = &pe.imports.iter().find(|(d, _)| d == dll).unwrap_or_else(|| panic!("no {dll}")).1;
            for sym in want { assert!(have.iter().any(|(n, _)| n == sym), "{dll}!{sym}: {have:?}"); }
        }
    }

    fn import_names(p: &str) -> Vec<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(p);
        let mut v: Vec<String> = parse(build_windows(&path)).imports.into_iter().flat_map(|(_, s)| s).map(|(n, _)| n).collect();
        v.sort();
        v
    }

    /// hello imports what printing needs plus the start-up set (console code page, stack guarantee, overflow
    /// handler, exit); file functions only come with `fs`.
    #[test]
    fn hello_imports_only_what_it_needs() {
        // VirtualFree: string drops (rt_dec -> rt_mem_free) are reachable, allocation is not;
        // TerminateProcess: the overflow handler's exit
        let want = ["AddVectoredExceptionHandler", "ExitProcess", "GetLastError", "GetStdHandle", "SetConsoleCP", "SetConsoleOutputCP",
            "SetThreadStackGuarantee", "TerminateProcess", "VirtualFree", "WriteFile"];
        assert_eq!(import_names("hello.rus"), want);
        let files = import_names("files.rus");
        for s in ["CreateFileW", "GetFileAttributesW", "ReadFile", "CloseHandle", "VirtualAlloc", "VirtualFree"] {
            assert!(files.contains(&s.to_string()), "files.rus lacks {s}: {files:?}");
        }
        // io.read_line: console stdin through ReadConsoleW + UTF-8 conversion, pipes and files through ReadFile
        let io = import_names("nul_path.rus");
        for s in ["GetConsoleMode", "ReadConsoleW", "WideCharToMultiByte", "ReadFile"] {
            assert!(io.contains(&s.to_string()), "nul_path.rus lacks {s}: {io:?}");
        }
    }

    /// Each function of `time`, `random` and `os` brings its own imports and no others, each from the DLL that exports it.
    #[test]
    fn std_modules_import_only_what_they_call() {
        let dir = std::env::temp_dir().join(format!("ruster_stdimp_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (module, call, want) in [
            ("time", "print(time.now())", &["kernel32.dll!GetSystemTimePreciseAsFileTime"][..]),
            ("time", "print(time.ticks())", &["kernel32.dll!QueryPerformanceCounter", "kernel32.dll!QueryPerformanceFrequency"]),
            ("time", "time.sleep(1)", &["kernel32.dll!Sleep"]),
            ("random", "print(random.int(1, 6))", &["bcrypt.dll!BCryptGenRandom", "kernel32.dll!QueryPerformanceCounter"]),
            ("random", "print(random.float())", &["bcrypt.dll!BCryptGenRandom", "kernel32.dll!QueryPerformanceCounter"]),
            ("random", "random.seed(1)", &[]),
            ("os", "print(os.args().len())", &["kernel32.dll!GetCommandLineW", "kernel32.dll!LocalFree", "kernel32.dll!WideCharToMultiByte", "shell32.dll!CommandLineToArgvW"]),
            ("os", "print(os.env(\"A\").unwrap().len())", &["kernel32.dll!GetEnvironmentVariableW", "kernel32.dll!WideCharToMultiByte"]),
            ("os", "os.exit(1)", &[]),
            ("fs", "fs.append(\"a\", \"b\").unwrap()", &["kernel32.dll!CloseHandle", "kernel32.dll!CreateFileW", "kernel32.dll!GetFileAttributesW"]),
            ("fs", "fs.delete(\"a\").unwrap()", &["kernel32.dll!DeleteFileW", "kernel32.dll!GetFileAttributesW", "kernel32.dll!RemoveDirectoryW"]),
            ("fs", "fs.make_dir(\"a\").unwrap()", &["kernel32.dll!CreateDirectoryW", "kernel32.dll!GetFileAttributesW"]),
            ("fs", "print(fs.is_dir(\"a\"))", &["kernel32.dll!GetFileAttributesW"]),
            ("fs", "fs.rename(\"a\", \"b\").unwrap()", &["kernel32.dll!GetFileAttributesW", "kernel32.dll!MoveFileExW"]),
            ("io", "io.write(\"a\")", &[]),
            ("math", "print(math.sin(1.0), math.pow(2.0, 3.0), math.asin(1.0), math.floor(1.0))", &[]),
            ("fs", "fs.list(\"a\").unwrap()", &["kernel32.dll!FindClose", "kernel32.dll!FindFirstFileW", "kernel32.dll!FindNextFileW", "kernel32.dll!GetFileAttributesW", "kernel32.dll!WideCharToMultiByte"]),
        ] {
            let imports = |src: String| -> std::collections::BTreeSet<String> {
                std::fs::write(dir.join("main.rus"), src).unwrap();
                parse(build_windows(&dir.join("main.rus"))).imports.into_iter().flat_map(|(d, s)| s.into_iter().map(move |(n, _)| format!("{d}!{n}"))).collect()
            };
            // the program without the call has everything else it needs: memory, printing numbers
            let base = "fn main():\n    print([1.5, 2.0].len())\n    print(1.5)\n";
            let plain = imports(base.into());
            let with = imports(format!("use {module}\n\n{base}    {call}\n"));
            assert_eq!(with.difference(&plain).map(String::as_str).collect::<Vec<_>>(), want, "{call}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        // all of them in a window program with a thread
        let pe = parse(build_windows_with(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/std.rus"), &["--leak-check"]));
        assert_eq!(pe.subsystem, 2);
        for dll in ["bcrypt.dll", "shell32.dll"] { assert!(pe.imports.iter().any(|(d, _)| d == dll), "{dll}: {:?}", pe.imports); }
        let path = tmp_exe("ui_std.exe", &pe.bin);
        let d = objdump("-d", &path);
        let _ = std::fs::remove_file(&path);
        assert!(import_calls_aligned(&d) > 0);
    }

    #[test]
    fn run_windows_target_is_refused_here() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs/hello.rus");
        let r = super::ruster(&["run", "--target", "windows", p.to_str().unwrap()]);
        assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stderr).as_ref()), (Some(1), "cannot run a Windows program here; use build\n"));
    }

    /// Without `-o`, a Windows build writes `<stem>.exe` next to the source.
    #[test]
    fn windows_output_name() {
        let dir = std::env::temp_dir().join(format!("ruster_winname_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("prog.rus");
        std::fs::write(&src, "fn main():\n    print(1)\n").unwrap();
        let r = super::ruster(&["build", "--target", "windows", src.to_str().unwrap()]);
        let exe = std::fs::read(dir.join("prog.exe"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.status.code(), Some(0), "{}", String::from_utf8_lossy(&r.stderr));
        parse(exe.expect("prog.exe written"));
    }

    #[test]
    fn threaded_windows_pe() {
        for gui in [false, true] {
            let mut w = FnBuilder::new("win_worker", 1);
            w.push(Ret(None));
            let mut f = FnBuilder::new("u_main", 0);
            let (fn_ptr, zero, lock, cv, r, t, h, line) = (
                f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(), f.vreg(),
            );
            f.push(Const(zero, 0));
            f.push(AddrData(lock, "io_stdout_lock".into()));
            f.push(AddrData(cv, "active_cond".into()));
            f.push(AddrFunc(fn_ptr, "win_worker".into()));
            f.push(Call(Some(h), "os_thread_spawn".into(), vec![fn_ptr, zero]));
            f.push(Call(None, "os_thread_join".into(), vec![h]));
            f.push(Call(None, "os_thread_detach".into(), vec![h]));
            f.push(Call(None, "os_mutex_lock".into(), vec![lock]));
            f.push(Call(None, "os_cond_wait".into(), vec![cv, lock]));
            f.push(Call(None, "os_cond_signal".into(), vec![cv]));
            f.push(Call(None, "os_cond_broadcast".into(), vec![cv]));
            f.push(Call(None, "os_mutex_unlock".into(), vec![lock]));
            f.push(Call(Some(t), "os_tls_get".into(), vec![]));
            f.push(Call(None, "rt_print_int".into(), vec![zero]));
            f.push(Call(Some(r), "rt_io_read_line".into(), vec![]));
            if gui {
                let (s, win) = (f.vreg(), f.vreg());
                f.push(AddrData(s, "imm_str".into()));
                f.push(Const(line, 1));
                f.push(Call(Some(win), "rt_ui_window".into(), vec![s, line, line, line]));
                f.push(Call(None, "rt_ui_alert".into(), vec![s, line]));
            }
            f.push(Ret(None));

            let imm_str = [(-1i64).to_le_bytes().as_slice(), &[0; 8], &ruster::runtime::lp(b"x")].concat();
            let mut m = Module {
                funcs: vec![w.finish(), f.finish()],
                rodata: vec![
                    ("file_names".into(), ruster::runtime::lp(b"t.rus")),
                    ("imm_str".into(), imm_str),
                ],
                rodata_funcs: vec![],
                data: vec![],
            };
            ruster::runtime::add_runtime(&mut m, true, Target::Windows, gui, true);
            ruster::ir::retain_reachable(&mut m, "_start");
            let bin = codegen::compile_image(&m, "_start", Target::Windows, gui);
            let pe = parse(bin.clone());
            assert_eq!(pe.subsystem, if gui { 2 } else { 3 });
            let k32 = &pe.imports.iter().find(|(d, _)| d == "kernel32.dll").unwrap().1;
            for sym in [
                "CreateThread", "WaitForSingleObject", "CloseHandle",
                "TlsAlloc", "TlsGetValue", "TlsSetValue",
                "AcquireSRWLockExclusive", "ReleaseSRWLockExclusive",
                "SleepConditionVariableSRW", "WakeConditionVariable", "WakeAllConditionVariable",
                "SetThreadStackGuarantee",
            ] {
                assert!(k32.iter().any(|(n, _)| n == sym), "gui={gui} lacks kernel32!{sym}: {k32:?}");
            }
            let path = tmp_exe(&format!("thr_{gui}.exe"), &bin);
            let (x, d) = (objdump("-x", &path), objdump("-d", &path));
            let _ = std::fs::remove_file(&path);
            assert!(x.contains("file format pei-x86-64"), "{x}");
            assert!(import_calls_aligned(&d) > 0, "gui={gui}");
        }
        // Non-threaded Windows binary must NOT import any thread/TLS/SRWLOCK/CV APIs.
        let hello = import_names("hello.rus");
        for sym in ["CreateThread", "TlsAlloc", "AcquireSRWLockExclusive", "SleepConditionVariableSRW"] {
            assert!(!hello.contains(&sym.to_string()), "non-threaded hello imported {sym}: {hello:?}");
        }
    }

    #[test]
    fn threaded_ruster_programs_windows_pe() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let req_k32 = [
            "CreateThread", "WaitForSingleObject", "CloseHandle",
            "TlsAlloc", "TlsGetValue", "TlsSetValue",
            "AcquireSRWLockExclusive", "ReleaseSRWLockExclusive",
            "SleepConditionVariableSRW", "WakeConditionVariable", "WakeAllConditionVariable",
            "SetThreadStackGuarantee",
        ];
        for (rel, subsystem) in [
            ("tests/programs/threads_channels.rus", 3u16),
            ("tools/winpack/ui_threads.rus", 2u16),
        ] {
            let p = root.join(rel);
            let bin = build_windows_with(&p, &["--leak-check"]);
            let pe = parse(bin.clone());
            assert_eq!(pe.subsystem, subsystem, "{rel}");
            let k32 = &pe.imports.iter().find(|(d, _)| d == "kernel32.dll").unwrap().1;
            for sym in req_k32 {
                assert!(k32.iter().any(|(n, _)| n == sym), "{rel}: missing kernel32!{sym}: {k32:?}");
            }
            if subsystem == 3 {
                assert!(pe.imports.iter().all(|(d, _)| d == "kernel32.dll"), "{rel}: {:?}", pe.imports);
            } else {
                let u32 = &pe.imports.iter().find(|(d, _)| d == "user32.dll").unwrap().1;
                assert!(u32.iter().any(|(n, _)| n == "CreateWindowExW"), "{rel}: {u32:?}");
            }
            let path = tmp_exe(&format!("m6_{subsystem}.exe"), &bin);
            let (x, d) = (objdump("-x", &path), objdump("-d", &path));
            let _ = std::fs::remove_file(&path);
            assert!(x.contains("file format pei-x86-64"), "{rel}: {x}");
            assert!(import_calls_aligned(&d) > 0, "{rel}");
        }
    }

    /// Run by tools/winpack.sh on the pack it has just built (folder in RUSTER_PACK): each test in tests.csv has its
    /// files, no test program is missing from the list, every .exe is a valid image with the right subsystem.
    #[test]
    #[ignore]
    fn windows_pack_is_complete() {
        let pack = std::path::PathBuf::from(std::env::var("RUSTER_PACK").expect("RUSTER_PACK: the pack's folder"));
        let tests = pack.join("files/tests");
        let csv = std::fs::read_to_string(pack.join("files/tests.csv")).unwrap();
        let rows: Vec<Vec<&str>> = csv.lines().skip(1).map(|l| l.trim_matches('"').split("\",\"").collect()).collect();
        for r in &rows {
            let [kind, name, want, times] = r[..] else { panic!("bad row {r:?}") };
            assert!(times.parse::<u32>().unwrap() > 0, "{name}");
            assert!(tests.join(format!("{name}.exe")).is_file(), "{name}.exe");
            assert!(pack.join(format!("files/src/{name}.rus")).is_file() || pack.join(format!("files/src/{name}/main.rus")).is_file(), "{name}: source");
            match kind {
                "prog" => assert!(tests.join(format!("{name}.expected")).is_file(), "{name}.expected"),
                "panic" | "uipanic" => assert!(!want.is_empty(), "{name}: no panic text"),
                "ui" => {}
                _ => panic!("{name}: unknown kind {kind}"),
            }
        }
        for dir in ["programs", "panics"] {
            for p in super::rus_files(dir) {
                let name = if p.ends_with("main.rus") { p.parent().unwrap() } else { &p }.file_stem().unwrap().to_str().unwrap();
                assert!(rows.iter().any(|r| r[1] == name), "{name} is not in tests.csv");
                assert_eq!(p.with_extension("stdin").is_file(), tests.join(format!("{name}.stdin")).is_file(), "{name}.stdin");
            }
        }
        let mut exes = 0;
        for dir in [&tests, &pack.join("by-hand")] {
            for p in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "exe")) {
                let name = p.file_stem().unwrap().to_str().unwrap();
                println!("{name}"); // shown if the walk fails
                let gui = name.starts_with("ui_") || ["notes_window", "canvas_demo", "widgets_demo"].contains(&name);
                assert_eq!(parse(std::fs::read(&p).unwrap()).subsystem, if gui { 2 } else { 3 }, "{name}: subsystem");
                exes += 1;
            }
        }
        assert_eq!(exes, rows.len() + 6, "programs outside tests.csv: big_output, count_input and four by hand");
    }
}

/// The pack's autofix source: right output, the listed fixes on stderr and an untouched file, with LF and CRLF lines.
#[test]
fn winpack_autofix() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/winpack");
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap();
    for (tag, src) in [("winpack_fix", read("autofix.rus")), ("winpack_fix_crlf", read("autofix.rus").replace('\n', "\r\n"))] {
        let tmp = temp_project(tag, &[("autofix.rus", &src)]);
        let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["run", "autofix.rus"]).current_dir(&tmp).output().unwrap();
        let after = std::fs::read_to_string(tmp.join("autofix.rus")).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(String::from_utf8_lossy(&r.stderr), read("autofix.fixes"), "{tag}");
        assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stdout).as_ref()), (Some(0), read("autofix.expected").as_str()), "{tag}");
        assert_eq!(after, src, "{tag}");
    }
}

/// The pack's other console programs, piped into each other: 100,000 lines arrive complete.
#[test]
fn winpack_big_output_through_a_pipe() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/winpack");
    let tmp = temp_project("winpack_big", &[]);
    for n in ["big_output", "count_input"] {
        let b = ruster(&["build", src.join(format!("{n}.rus")).to_str().unwrap(), "-o", tmp.join(n).to_str().unwrap(), "--leak-check"]);
        assert_eq!(b.status.code(), Some(0), "{n}: {}", String::from_utf8_lossy(&b.stderr));
    }
    let r = Command::new("sh").args(["-c", "./big_output | timeout 60 ./count_input"]).current_dir(&tmp).output().unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stdout).as_ref()), (Some(0), "100000 lines, 3688890 bytes\n"));
}

/// The pack's expected output of its compiler test, and win_files.rus.
#[test]
fn winpack_expected_files() {
    for n in ["tour", "win_files"] {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tools/winpack/{n}.rus"));
        assert_eq!(run_program(&p, ""), (0, std::fs::read_to_string(p.with_extension("expected")).unwrap(), String::new()), "{n}");
    }
}

/// A source without `.rus` and no `-o` must not be overwritten by the binary.
#[test]
fn build_without_rus_suffix_is_refused() {
    let src = std::env::temp_dir().join(format!("ruster_noext_{}", std::process::id()));
    let text = "fn main():\n    print(1)\n";
    std::fs::write(&src, text).unwrap();
    let r = ruster(&["build", src.to_str().unwrap()]);
    let after = std::fs::read_to_string(&src);
    let _ = std::fs::remove_file(&src);
    assert_eq!(r.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&r.stderr).contains("expected a .rus file (or pass -o)"));
    assert_eq!(after.unwrap(), text);
}

/// Fresh temp folder `tag` holding `files` (name, text).
fn temp_project(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ruster_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (n, t) in files {
        std::fs::write(dir.join(n), t).unwrap();
    }
    dir
}

/// `ruster run x.rus -o <bare name>` runs the file it just wrote in the current folder, not a PATH lookup.
#[test]
fn run_with_bare_output_name() {
    let dir = temp_project("runbare", &[("h.rus", "fn main():\n    print(7)\n")]);
    let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["run", "h.rus", "-o", "hbin"]).current_dir(&dir).output().unwrap();
    let kept = dir.join("hbin").is_file();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stdout).as_ref(), String::from_utf8_lossy(&r.stderr).as_ref()), (Some(0), "7\n", ""));
    assert!(kept, "-o output is kept");
}

/// Windows papercuts: a UTF-8 BOM at the start of a source or module file is ignored, and `.RUS` counts as `.rus`.
#[test]
fn bom_and_upper_case_extension() {
    let dir = temp_project("bom", &[("Main.RUS", "\u{feff}use m\n\nfn main():\n    print(m.f())\n"), ("m.rus", "\u{feff}fn f() -> int:\n    return 5\n")]);
    let b = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["build", "Main.RUS"]).current_dir(&dir).output().unwrap();
    assert_eq!((b.status.code(), String::from_utf8_lossy(&b.stderr).as_ref()), (Some(0), ""));
    let r = exec_retry(&dir.join("Main"), None);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&r.stdout), "5\n");
}

/// Very deep expressions must not overflow the compiler's own stack.
#[test]
fn deeply_nested_source_compiles() {
    let src = std::env::temp_dir().join(format!("ruster_deep_{}.rus", std::process::id()));
    let n = 5000;
    let text = format!("fn main():\n    print({}1{})\n", "(".repeat(n), ")".repeat(n));
    std::fs::write(&src, text).unwrap();
    let (code, err) = compile(&src);
    let _ = std::fs::remove_file(&src);
    assert_eq!((code, err.as_str()), (0, ""));
}

/// Write `files` (name, text) into a fresh temp folder and compile its `main.rus`; returns (folder, exit code, stderr).
fn compile_project(tag: &str, files: &[(&str, &str)]) -> (PathBuf, i32, String) {
    let dir = temp_project(&format!("proj_{tag}"), files);
    let (code, err) = compile(&dir.join("main.rus"));
    let _ = std::fs::remove_dir_all(&dir);
    (dir, code, err)
}

/// A compile error inside a module names the module's file.
#[test]
fn module_error_names_module_file() {
    let (dir, code, err) = compile_project("moderr", &[
        ("main.rus", "use bad\n\nfn main():\n    bad.f()\n"),
        ("bad.rus", "fn f():\n    let x: int = \"s\"\n"),
    ]);
    let want = format!("{}:2:", dir.join("bad.rus").display());
    assert_eq!(code, 1, "{err}");
    assert!(err.starts_with(&want) && err.contains("error: expected int, found str"), "{err:?} vs {want:?}");
    // a parse error too
    let (dir, code, err) = compile_project("modparse", &[("main.rus", "use bad\n\nfn main():\n    print(1)\n"), ("bad.rus", "fn f(:\n")]);
    assert_eq!(code, 1, "{err}");
    assert!(err.starts_with(&format!("{}:1:", dir.join("bad.rus").display())), "{err:?}");
}

/// A module's own `use`s are private: the importer must `use` a module itself to name it.
#[test]
fn module_uses_are_private() {
    let (_, code, err) = compile_project("modpriv", &[
        ("main.rus", "use a\n\nfn main():\n    print(b.f())\n"),
        ("a.rus", "use b\n\nfn g() -> int:\n    return b.f()\n"),
        ("b.rus", "fn f() -> int:\n    return 1\n"),
    ]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("unknown name 'b'"), "{err:?}");
}

mod dyn_elf_tests {
    use ruster::codegen::{self, Target};
    use ruster::ir::{Abi, FnBuilder, Inst::*, Module, V};
    use ruster::x86::Cond;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::Command;

    fn u16at(b: &[u8], o: usize) -> u16 { u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) }
    fn u32at(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
    fn u64at(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }
    fn i64at(b: &[u8], o: usize) -> i64 { i64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }

    #[derive(Clone, Debug)]
    struct Phdr { ty: u32, flags: u32, off: u64, va: u64, filesz: u64, memsz: u64 }

    fn va_to_off(loads: &[Phdr], va: u64, len: u64) -> usize {
        let seg = loads.iter().find(|p| va >= p.va && va + len <= p.va + p.filesz)
            .unwrap_or_else(|| panic!("va {va:#x}+{len} not in file bytes of any PT_LOAD"));
        (seg.off + va - seg.va) as usize
    }

    fn cstr_at(b: &[u8], off: usize) -> String {
        let end = b[off..].iter().position(|&c| c == 0).expect("unterminated cstr");
        String::from_utf8(b[off..off + end].to_vec()).unwrap()
    }

    /// Strictly validate dynamic ET_EXEC ELF64 structure and return `(needed_libs, rela_syms)`.
    pub(super) fn parse_dyn_elf(bin: &[u8]) -> (Vec<String>, Vec<String>) {
        assert!(bin.len() >= 64);
        assert_eq!(&bin[0..16], &[0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(u16at(bin, 16), 2, "e_type must be ET_EXEC");
        assert_eq!(u16at(bin, 18), 62, "e_machine must be EM_X86_64");
        let e_entry = u64at(bin, 24);
        assert!(e_entry < (1u64 << 32), "entry {e_entry:#x} must stay below 4 GiB");
        let e_phoff = u64at(bin, 32) as usize;
        let e_phentsize = u16at(bin, 54) as usize;
        let e_phnum = u16at(bin, 56) as usize;
        assert_eq!(e_phentsize, 56);
        let mut phdrs = Vec::with_capacity(e_phnum);
        for i in 0..e_phnum {
            let o = e_phoff + i * 56;
            phdrs.push(Phdr {
                ty: u32at(bin, o),
                flags: u32at(bin, o + 4),
                off: u64at(bin, o + 8),
                va: u64at(bin, o + 16),
                filesz: u64at(bin, o + 32),
                memsz: u64at(bin, o + 40),
            });
        }
        assert!(phdrs.iter().any(|p| p.ty == 6), "missing PT_PHDR");
        let interp = phdrs.iter().find(|p| p.ty == 3).expect("missing PT_INTERP");
        assert_eq!(&bin[interp.off as usize..(interp.off + interp.filesz) as usize], b"/lib64/ld-linux-x86-64.so.2\0");
        let loads: Vec<Phdr> = phdrs.iter().filter(|p| p.ty == 1).cloned().collect();
        assert_eq!(loads.len(), 3, "expected 3 PT_LOAD segments (R, RX, RW)");
        assert_eq!(loads.iter().map(|p| p.flags).collect::<Vec<_>>(), vec![4, 5, 6]);
        for p in &loads {
            assert_eq!(p.off % 4096, p.va % 4096, "PT_LOAD misalignment");
        }
        assert!(e_entry >= loads[1].va && e_entry < loads[1].va + loads[1].memsz, "e_entry outside RX PT_LOAD");
        let gnu_stack = phdrs.iter().find(|p| p.ty == 0x6474e551).expect("missing PT_GNU_STACK");
        assert_eq!(gnu_stack.flags, 6, "PT_GNU_STACK must be RW (non-executable)");
        let dyn_ph = phdrs.iter().find(|p| p.ty == 2).expect("missing PT_DYNAMIC");

        let (mut needed_offs, mut hash_va, mut strtab_va, mut symtab_va, mut rela_va) = (vec![], None, None, None, None);
        let (mut relasz, mut strsz) = (0u64, 0u64);
        let mut o = dyn_ph.off as usize;
        let end = o + dyn_ph.filesz as usize;
        let mut saw_null = false;
        while o + 16 <= end {
            let tag = i64at(bin, o);
            let val = u64at(bin, o + 8);
            o += 16;
            match tag {
                0 => { saw_null = true; break; }
                1 => needed_offs.push(val),
                4 => hash_va = Some(val),
                5 => strtab_va = Some(val),
                6 => symtab_va = Some(val),
                7 => rela_va = Some(val),
                8 => relasz = val,
                9 => assert_eq!(val, 24, "DT_RELAENT"),
                10 => strsz = val,
                11 => assert_eq!(val, 24, "DT_SYMENT"),
                _ => {}
            }
        }
        assert!(saw_null, "missing DT_NULL");
        let _hash_off = va_to_off(&loads, hash_va.expect("missing DT_HASH"), 8);
        let strtab_off = va_to_off(&loads, strtab_va.expect("missing DT_STRTAB"), strsz);
        let symtab_va = symtab_va.expect("missing DT_SYMTAB");
        let rela_va = rela_va.expect("missing DT_RELA");
        let rela_off = va_to_off(&loads, rela_va, relasz);

        let needed_libs = needed_offs.into_iter().map(|no| {
            assert!(no < strsz);
            cstr_at(bin, strtab_off + no as usize)
        }).collect();

        let rw = &loads[2];
        let mut rela_syms = vec![];
        for i in 0..(relasz as usize / 24) {
            let ro = rela_off + i * 24;
            let r_offset = u64at(bin, ro);
            let r_info = u64at(bin, ro + 8);
            assert!(r_offset >= rw.va && r_offset + 8 <= rw.va + rw.filesz, "GOT slot {r_offset:#x} outside RW PT_LOAD");
            assert_eq!(r_info & 0xffff_ffff, 6, "expected R_X86_64_GLOB_DAT");
            let sym_idx = (r_info >> 32) as u64;
            let sym_off = va_to_off(&loads, symtab_va + sym_idx * 24, 24);
            let st_name = u32at(bin, sym_off) as u64;
            assert!(st_name < strsz);
            rela_syms.push(cstr_at(bin, strtab_off + st_name as usize));
        }
        (needed_libs, rela_syms)
    }

    fn tmp_bin(tag: &str, bin: &[u8]) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("ruster_dyn_{}_{}_{}", tag, std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::write(&p, bin).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn k(f: &mut FnBuilder, v: i64) -> V { let r = f.vreg(); f.push(Const(r, v)); r }

    #[test]
    fn dyn_elf_exit_42() {
        let mut s = FnBuilder::new("_start", 0);
        let (c42, z) = (k(&mut s, 42), k(&mut s, 0));
        s.push(CallSysV(None, "libc.so.6", "exit", vec![c42], vec![]));
        s.push(Ret(Some(z)));
        let mut s = s.finish();
        s.abi = Abi::SysV;
        let m = Module { funcs: vec![s], rodata: vec![], rodata_funcs: vec![], data: vec![] };
        let bin = codegen::compile_image(&m, "_start", Target::Linux, true);
        let (libs, syms) = parse_dyn_elf(&bin);
        assert_eq!(libs, vec!["libc.so.6"]);
        assert!(syms.contains(&"__libc_start_main".to_string()), "{syms:?}");
        assert!(syms.contains(&"exit".to_string()), "{syms:?}");

        let path = tmp_bin("exit42", &bin);
        let re = Command::new("readelf").args(["-l", "-d"]).arg(&path).output().unwrap();
        let ldd = Command::new("ldd").arg(&path).output().unwrap();
        let run = super::exec_retry(&path, None);
        let _ = std::fs::remove_file(&path);

        let re_out = String::from_utf8_lossy(&re.stdout);
        assert_eq!(re.status.code(), Some(0), "readelf stderr: {}", String::from_utf8_lossy(&re.stderr));
        assert!(re_out.contains("INTERP") && re_out.contains("/lib64/ld-linux-x86-64.so.2") && re_out.contains("libc.so.6"), "{re_out}");
        let ldd_out = String::from_utf8_lossy(&ldd.stdout);
        assert_eq!(ldd.status.code(), Some(0), "ldd stderr: {}", String::from_utf8_lossy(&ldd.stderr));
        assert!(ldd_out.contains("libc.so.6"), "{ldd_out}");
        assert_eq!(run.status.code(), Some(42));
        assert!(run.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&run.stderr));
    }

    #[test]
    fn dyn_elf_snprintf_floats_and_qsort_callback() {
        let mut cmp = FnBuilder::new("cmp_i64", 2);
        let (a, b, x, y) = (cmp.param(0), cmp.param(1), cmp.vreg(), cmp.vreg());
        cmp.push(Load(x, a, 0));
        cmp.push(Load(y, b, 0));
        let (lt_blk, not_lt, gt_blk, eq_blk) = (cmp.block(), cmp.block(), cmp.block(), cmp.block());
        let (c_lt, c_gt) = (cmp.vreg(), cmp.vreg());
        cmp.push(Cmp(Cond::L, c_lt, x, y));
        cmp.push(Branch(c_lt, lt_blk, not_lt));
        cmp.switch_to(lt_blk);
        let m1 = k(&mut cmp, -1);
        cmp.push(Ret(Some(m1)));
        cmp.switch_to(not_lt);
        cmp.push(Cmp(Cond::G, c_gt, x, y));
        cmp.push(Branch(c_gt, gt_blk, eq_blk));
        cmp.switch_to(gt_blk);
        let p1 = k(&mut cmp, 1);
        cmp.push(Ret(Some(p1)));
        cmp.switch_to(eq_blk);
        let z = k(&mut cmp, 0);
        cmp.push(Ret(Some(z)));
        let mut cmp = cmp.finish();
        cmp.abi = Abi::SysV;

        let mut s = FnBuilder::new("_start", 0);
        let (buf, arr, fmt1, fmt2, cmp_fn) = (s.vreg(), s.vreg(), s.vreg(), s.vreg(), s.vreg());
        s.push(AddrData(buf, "buf".into()));
        s.push(AddrData(arr, "arr".into()));
        s.push(AddrData(fmt1, "fmt1".into()));
        s.push(AddrData(fmt2, "fmt2".into()));
        s.push(AddrFunc(cmp_fn, "cmp_i64".into()));
        let (k0, k1, k5, k8, k64, mask) = (k(&mut s, 0), k(&mut s, 1), k(&mut s, 5), k(&mut s, 8), k(&mut s, 64), k(&mut s, 0xffff_ffff));
        let (k7, k10, k20, k30) = (k(&mut s, 7), k(&mut s, 10), k(&mut s, 20), k(&mut s, 30));
        let (f3_25, f1_5, fn2_5) = (
            k(&mut s, 3.25f64.to_bits() as i64),
            k(&mut s, 1.5f64.to_bits() as i64),
            k(&mut s, (-2.5f64).to_bits() as i64),
        );
        let (n1_raw, n1, wr1) = (s.vreg(), s.vreg(), s.vreg());
        s.push(CallSysV(Some(n1_raw), "libc.so.6", "snprintf", vec![buf, k64, fmt1, k7, k10, k20, k30], vec![f3_25, f1_5, fn2_5]));
        s.push(Bin(ruster::ir::BinOp::And, n1, n1_raw, mask));
        s.push(Syscall(wr1, vec![k1, k1, buf, n1]));

        for (i, v) in [42i64, -5, 17, 0, 9].into_iter().enumerate() {
            let kv = k(&mut s, v);
            s.push(Store(arr, (i * 8) as i32, kv));
        }
        s.push(CallSysV(None, "libc.so.6", "qsort", vec![arr, k5, k8, cmp_fn], vec![]));
        let vs: Vec<V> = (0..5).map(|i| { let v = s.vreg(); s.push(Load(v, arr, (i * 8) as i32)); v }).collect();
        let (n2_raw, n2, wr2) = (s.vreg(), s.vreg(), s.vreg());
        s.push(CallSysV(Some(n2_raw), "libc.so.6", "snprintf", vec![buf, k64, fmt2, vs[0], vs[1], vs[2], vs[3], vs[4]], vec![]));
        s.push(Bin(ruster::ir::BinOp::And, n2, n2_raw, mask));
        s.push(Syscall(wr2, vec![k1, k1, buf, n2]));
        s.push(CallSysV(None, "libc.so.6", "exit", vec![k0], vec![]));
        s.push(Ret(Some(k0)));
        let mut s = s.finish();
        s.abi = Abi::SysV;

        let m = Module {
            funcs: vec![cmp, s],
            rodata: vec![
                ("fmt1".into(), b"%ld %.2f %.1f %.1f %ld %ld %ld\n\0".to_vec()),
                ("fmt2".into(), b"%ld %ld %ld %ld %ld\n\0".to_vec()),
            ],
            rodata_funcs: vec![],
            data: vec![("buf".into(), 64), ("arr".into(), 40)],
        };
        let bin = codegen::compile_image(&m, "_start", Target::Linux, true);
        let (libs, syms) = parse_dyn_elf(&bin);
        assert_eq!(libs, vec!["libc.so.6"]);
        for name in ["snprintf", "qsort", "exit", "__libc_start_main"] {
            assert!(syms.contains(&name.to_string()), "{syms:?}");
        }

        let path = tmp_bin("snprintf_qsort", &bin);
        let run = super::exec_retry(&path, None);
        let _ = std::fs::remove_file(&path);
        assert_eq!(run.status.code(), Some(0));
        assert!(run.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "7 3.25 1.5 -2.5 10 20 30\n-5 0 9 17 42\n");
    }
}

mod linux_ui_tests {
    use ruster::codegen::{self, Target};
    use ruster::ir::{Abi, FnBuilder, Inst::*, Module, V};
    use ruster::x86::Cond;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::Mutex;

    static XVFB_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("ruster_gtk_{}_{}_{}", tag, std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn build_linux_ui(src: &Path, leak_check: bool) -> Vec<u8> {
        let out = super::unique_out(src);
        let mut args = vec!["build", "--target", "linux", src.to_str().unwrap(), "-o", out.to_str().unwrap()];
        if leak_check { args.push("--leak-check"); }
        let r = super::ruster(&args);
        assert_eq!(r.status.code(), Some(0), "{}: {}", src.display(), String::from_utf8_lossy(&r.stderr));
        let bin = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        bin
    }

    fn run_xvfb(bin: &[u8], dir: &Path) -> Output { run_xvfb_with(bin, dir, "") }

    /// Runs the program under xvfb while the shell script `input` uses it.
    fn run_xvfb_with(bin: &[u8], dir: &Path, input: &str) -> Output {
        let app = dir.join("app");
        let err_path = dir.join("__stderr.txt");
        std::fs::write(&app, bin).unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _guard = XVFB_LOCK.lock().unwrap();
        let mut out = Command::new("xvfb-run")
            .args(["-a", "sh", "-c", &format!("(:; {input}) & timeout 60 ./app 2>__stderr.txt; echo $? >__code.txt")])
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        if let Ok(err) = std::fs::read(&err_path) {
            out.stderr = err;
            let _ = std::fs::remove_file(&err_path);
        }
        // The program's own exit code: xvfb-run now and then fails to delete its temp folder and exits 5 instead.
        let code_path = dir.join("__code.txt");
        if let Ok(code) = std::fs::read_to_string(&code_path) {
            out.status = std::os::unix::process::ExitStatusExt::from_raw(code.trim().parse::<i32>().unwrap() << 8);
            let _ = std::fs::remove_file(&code_path);
        }
        out
    }

    fn run_winpack_self_test(name: &str) -> (Output, String) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/winpack").join(format!("{name}.rus"));
        let bin = build_linux_ui(&src, true);
        let dir = temp_dir(name);
        if name == "ui_images" {
            for file in ["ui_images.png", "ui_images.jpg"] { std::fs::copy(src.with_file_name(file), dir.join(file)).unwrap(); }
        }
        let out = run_xvfb(&bin, &dir);
        let txt = std::fs::read_to_string(dir.join(format!("{name}.txt"))).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        (out, txt)
    }

    #[test]
    fn linux_ui_click() {
        let (out, txt) = run_winpack_self_test("ui_click");
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(txt, "ok");
    }

    #[test]
    fn linux_ui_reentry() {
        let (out, txt) = run_winpack_self_test("ui_reentry");
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(txt, "ok");
    }

    #[test]
    fn linux_ui_text() {
        let (out, txt) = run_winpack_self_test("ui_text");
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(txt, "ok");
    }

    #[test]
    fn linux_ui_closed() {
        let (out, _) = run_winpack_self_test("ui_closed");
        assert_eq!(out.status.code(), Some(101), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("the window is closed"));
    }

    #[test]
    fn linux_ui_panic_in_click() {
        let (out, _) = run_winpack_self_test("ui_panic_in_click");
        assert_eq!(out.status.code(), Some(101), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("index out of bounds"));
    }

    /// The self-tests of the milestone 9 widgets, layout and timers.
    #[test]
    fn linux_ui_widget_self_tests() {
        for name in ["ui_layout", "ui_widgets", "ui_timer", "ui_close_focus", "ui_sizes", "ui_timers2", "ui_text_canvas", "ui_images"] {
            let (out, txt) = run_winpack_self_test(name);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!((out.status.code(), &*err, &*txt), (Some(0), "", "ok"), "{name}");
        }
        for (name, want) in [
            ("ui_closed_row", "the window is closed"),
            ("ui_panic_select", "index out of bounds"),
            ("ui_panic_timer", "timer needs at least 1 ms"),
            ("ui_panic_set_ms", "timer needs at least 1 ms"),
            ("ui_panic_choose", "choose needs at least one option"),
        ] {
            let (out, _) = run_winpack_self_test(name);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(101), "{name}: {err}");
            assert!(err.contains(want), "{name}: {err}");
        }
    }

    /// Real mouse and key events: clicks and drags on a canvas, typing, on_key beside text, a list, a checkbox and a
    /// button, Tab between them. Needs xdotool.
    #[test]
    fn linux_ui_real_input() {
        if Command::new("xdotool").arg("version").output().is_err() {
            eprintln!("skipped: no xdotool");
            return;
        }
        let bin = build_linux_ui(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/input.rus"), true);
        let dir = temp_dir("input");
        // The canvas starts 8 px from the corner of the window. No window manager runs here to give the window the focus.
        let out = run_xvfb_with(&bin, &dir, "w=$(xdotool search --sync --onlyvisible --name '^ui_input$' | tail -1)
            sleep 0.5; xdotool windowfocus --sync $w; sleep 0.3
            xdotool mousemove 28 28 sleep 0.1 mousedown 1 sleep 0.1 mousemove 38 48 sleep 0.1 mouseup 1 sleep 0.1 mousemove 50 50 sleep 0.1 click 3 sleep 0.1
            xdotool mousemove 58 58 sleep 0.1 mousedown 1 sleep 0.1 mousemove 458 28 sleep 0.1 mouseup 1 sleep 0.1 mousemove 50 50 sleep 0.1
            xdotool key --delay 80 w Down mousemove 200 118 click 1 sleep 0.1 key --delay 80 a Return F5 ctrl+s ctrl+c ctrl+Left Tab Down Return x Tab space Return Tab space Return Left Tab y Tab space Escape");
        let txt = std::fs::read_to_string(dir.join("ui_input.txt")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        let want = "click 20 20; drag 30 40; release 30 40; click 50 50; drag 450 20; release 450 20; key w; key Down; change a; enter a; key F5; key Ctrl+S; key Ctrl+Left; key Down; select 0; key Enter; open 0; key x; \
            key  ; check true; key Enter; button; button; key Left; beside; key Escape; ";
        assert_eq!((out.status.code(), &*String::from_utf8_lossy(&out.stderr), &*txt), (Some(0), "", want));
    }

    /// The keyboard goes where focus() says, the key that did it does not; the cursor stands behind what set_text wrote;
    /// a text box reports what the user types once, and its handler may change it; "no" to the question keeps the window.
    #[test]
    fn linux_ui_focus_and_close() {
        if Command::new("xdotool").arg("version").output().is_err() {
            eprintln!("skipped: no xdotool");
            return;
        }
        let bin = build_linux_ui(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/focus.rus"), true);
        let dir = temp_dir("focus");
        let out = run_xvfb_with(&bin, &dir, "w=$(xdotool search --sync --onlyvisible --name '^ui_focus$' | tail -1)
            sleep 0.5; xdotool windowfocus --sync $w; sleep 0.3
            xdotool key --delay 80 c F1 x F2 ctrl+a y exclam F3 space k z Escape
            q=$(xdotool search --sync --onlyvisible --name '^ui_focus$' | grep -v $w | tail -1)
            xdotool windowfocus $q sleep 0.3 key alt+n sleep 0.5; xdotool windowfocus $w sleep 0.3 key F4 sleep 0.3 key Escape");
        let txt = std::fs::read_to_string(dir.join("ui_focus.txt")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        let want = "key F1; key F2; text y; text y!; text by code; key F3; click; key k; key Escape; close? false; \
            key F4; xz abc by code; key Escape; close? true; ";
        assert_eq!((out.status.code(), &*String::from_utf8_lossy(&out.stderr), &*txt), (Some(0), "", want));
    }

    /// The answers of ui.choose: Enter takes the first button, Tab goes on, a click, and `none` for Escape.
    #[test]
    fn linux_ui_choose() {
        if Command::new("xdotool").arg("version").output().is_err() {
            eprintln!("skipped: no xdotool");
            return;
        }
        let bin = build_linux_ui(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/choose.rus"), true);
        let dir = temp_dir("choose");
        // ask <xdotool commands for the dialog, which has the title of the window>
        let out = run_xvfb_with(&bin, &dir, "w=$(xdotool search --sync --onlyvisible --name '^ui_choose$' | tail -1)
            ask() {
                xdotool windowfocus --sync $w sleep 0.2 key F1
                q=; while [ -z \"$q\" ]; do q=$(xdotool search --onlyvisible --name '^ui_choose$' | grep -v $w | tail -1); done
                xdotool windowfocus $q sleep 0.3 \"$@\" sleep 0.3
            }
            sleep 0.5; ask key Return; ask key Tab key Return; ask key Escape; ask mousemove 250 138 click 1
            xdotool windowfocus --sync $w sleep 0.2 key Escape");
        let txt = std::fs::read_to_string(dir.join("ui_choose.txt")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((out.status.code(), &*String::from_utf8_lossy(&out.stderr), &*txt), (Some(0), "", "0 1 none 2 "));
    }

    /// A picture in the right place and colours, its transparent part shows what is below, and the pen keeps its colour.
    #[test]
    fn linux_ui_image_pixels() {
        if Command::new("import").arg("-version").output().is_err() || Command::new("xdotool").arg("version").output().is_err() {
            eprintln!("skipped: no import (ImageMagick) or xdotool");
            return;
        }
        let dir = temp_dir("image_pixels");
        let src = dir.join("pixels.rus");
        std::fs::write(&src, "use ui\n\nfn show(img: ui.Image):\n    let win = ui.window(\"pixels\", 316, 116)\n    let cv = win.canvas()\n    cv.on_draw(fn():\n        \
            cv.color(0, 200, 0)\n        cv.fill_rect(0, 0, 300, 100)\n        cv.image(img, 10, 20)\n        cv.image_scaled(img, 100, 0, 150, 100)\n        \
            cv.fill_rect(260, 0, 40, 100)\n    )\n    win.on_key(fn(key: str): win.close())\n    win.run()\n\n\
            fn main():\n    match ui.load_image(\"ui_images.png\"):\n        ok img: show(img)\n        err e: print(e)\n").unwrap();
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/winpack/ui_images.png"), dir.join("ui_images.png")).unwrap();
        let bin = build_linux_ui(&src, true);
        let out = run_xvfb_with(&bin, &dir, "w=$(xdotool search --sync --onlyvisible --name '^pixels$' | tail -1)
            sleep 0.5; import -window root -crop 316x116+0+0 +repage -depth 8 rgb:screen; xdotool windowfocus --sync $w key x");
        let pixels = std::fs::read(dir.join("screen")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((out.status.code(), &*String::from_utf8_lossy(&out.stderr), pixels.len()), (Some(0), "", 316 * 116 * 3));
        let at = |x: usize, y: usize| { let i = ((y + 8) * 316 + x + 8) * 3; [pixels[i], pixels[i + 1], pixels[i + 2]] }; // the canvas starts at 8, 8
        let (red, green) = ([220, 30, 30], [0, 200, 0]);
        for (x, y, want) in [
            (9, 30, green), (17, 21, red), (39, 39, red), (40, 39, green), (25, 30, green), // 1 pixel = 1 unit
            (99, 50, green), (140, 5, red), (175, 50, green), (249, 99, red), (251, 50, green), (280, 50, green), // 5 times as large
        ] {
            assert_eq!(at(x, y), want, "at {x}, {y}");
        }
    }

    /// Without a text box or input nothing has the focus at first, as on Windows: Space goes to on_key, not to the button.
    #[test]
    fn linux_ui_no_focus_at_first() {
        if Command::new("xdotool").arg("version").output().is_err() {
            eprintln!("skipped: no xdotool");
            return;
        }
        let dir = temp_dir("no_focus");
        let src = dir.join("no_focus.rus");
        std::fs::write(&src, "use ui\n\nfn main():\n    let win = ui.window(\"no_focus\", 200, 100)\n    let b = win.button(\"b\")\n    var log = \"\"\n    \
            b.on_click(fn(): log += \"button \")\n    win.on_key(fn(key: str):\n        log += \"<\" + key + \"> \"\n        \
            if key == \"Escape\":\n            win.close()\n    )\n    win.run()\n    print(log)\n").unwrap();
        let bin = build_linux_ui(&src, true);
        let out = run_xvfb_with(&bin, &dir, "w=$(xdotool search --sync --onlyvisible --name '^no_focus$' | tail -1)
            sleep 0.5; xdotool windowfocus --sync $w; sleep 0.3; xdotool key --delay 80 space Tab space Escape");
        let _ = std::fs::remove_dir_all(&dir);
        let text = String::from_utf8_lossy(&out.stdout); // the end of the X server may add a line
        assert_eq!((out.status.code(), text.lines().next()), (Some(0), Some("< > button <Escape> ")));
    }

    /// A timer closes the window while a dialog waits: the dialog goes away and gives the answer of a closed one.
    #[test]
    fn linux_ui_dialogs_end_with_the_window() {
        for ask in ["ui.ask(\"?\").to_str()", "picked(ui.choose(\"?\", [\"a\", \"b\"]))", "show(ui.open_file())", "show(ui.save_file(\"x\"))"] {
            let dir = temp_dir("dialog_closed");
            let src = dir.join("dialog.rus");
            std::fs::write(&src, format!("use ui\n\nfn show(p: str?) -> str:\n    if let s = p:\n        return s\n    return \"false\"\n\n\
                fn picked(i: int?) -> str:\n    if let n = i:\n        return n.to_str()\n    return \"false\"\n\n\
                fn main():\n    let win = ui.window(\"a\", 300, 200)\n    let b = win.button(\"b\")\n    var n = 0\n    \
                win.every(1000, fn(): win.close())\n    b.on_click(fn():\n        n += 1\n        print({ask})\n    )\n    \
                win.every(50, fn():\n        if n == 0:\n            b.click()\n    )\n    win.run()\n    print(\"end\")\n")).unwrap();
            let bin = build_linux_ui(&src, true);
            let out = run_xvfb(&bin, &dir); // stderr: the file dialogs may complain that no settings service runs
            let _ = std::fs::remove_dir_all(&dir);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!((out.status.code(), &*String::from_utf8_lossy(&out.stdout)), (Some(0), "false\nend\n"), "{ask}: {err}");
        }
    }

    #[test]
    fn linux_ui_second_window_panics() {
        let dir = temp_dir("second_win");
        let src = dir.join("two.rus");
        std::fs::write(&src, "use ui\n\nfn main():\n    let w1 = ui.window(\"a\", 200, 100)\n    let w2 = ui.window(\"b\", 200, 100)\n").unwrap();
        let bin = build_linux_ui(&src, true);
        let out = run_xvfb(&bin, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.status.code(), Some(101), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("only one window is supported"));
    }

    #[test]
    fn linux_ui_set_title_and_unclosed_drop() {
        let dir = temp_dir("unclosed_drop");
        let src = dir.join("unclosed.rus");
        std::fs::write(&src, "use ui\n\nfn main():\n    let win = ui.window(\"a\", 300, 200)\n    win.set_title(\"b\")\n    let tb = win.textbox()\n    let btn = win.button(\"OK\")\n    tb.set_text(\"hi\")\n").unwrap();
        let bin = build_linux_ui(&src, true);
        let out = run_xvfb(&bin, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn k(f: &mut FnBuilder, v: i64) -> V { let r = f.vreg(); f.push(Const(r, v)); r }

    fn immortal_str(bytes: &[u8]) -> Vec<u8> {
        let mut b = [(-1i64).to_le_bytes(), [0; 8]].concat();
        b.extend(ruster::runtime::lp(bytes));
        b
    }

    #[test]
    fn linux_ui_alert_live() {
        let mut dismiss = FnBuilder::new("dismiss_alert", 1);
        let skip = dismiss.param(0);
        let lst = dismiss.vreg();
        dismiss.push(CallSysV(Some(lst), "libgtk-3.so.0", "gtk_window_list_toplevels", vec![], vec![]));
        let (cur, zero, resp_ok) = (dismiss.vreg(), k(&mut dismiss, 0), k(&mut dismiss, -5));
        dismiss.push(Copy(cur, lst));
        let (head, body, hit, next_b, done) = (dismiss.block(), dismiss.block(), dismiss.block(), dismiss.block(), dismiss.block());
        dismiss.push(Jump(head));
        dismiss.switch_to(head);
        let has = dismiss.vreg();
        dismiss.push(Cmp(Cond::Ne, has, cur, zero));
        dismiss.push(Branch(has, body, done));
        dismiss.switch_to(body);
        let (w, nxt) = (dismiss.vreg(), dismiss.vreg());
        dismiss.push(Load(w, cur, 0));
        dismiss.push(Load(nxt, cur, 8));
        let same = dismiss.vreg();
        dismiss.push(Cmp(Cond::E, same, w, skip));
        dismiss.push(Branch(same, next_b, hit));
        dismiss.switch_to(hit);
        dismiss.push(CallSysV(None, "libgtk-3.so.0", "gtk_dialog_response", vec![w, resp_ok], vec![]));
        dismiss.push(Jump(done));
        dismiss.switch_to(next_b);
        dismiss.push(Copy(cur, nxt));
        dismiss.push(Jump(head));
        dismiss.switch_to(done);
        dismiss.push(CallSysV(None, "libglib-2.0.so.0", "g_list_free", vec![lst], vec![]));
        dismiss.push(Ret(Some(zero)));
        let mut dismiss = dismiss.finish();
        dismiss.abi = Abi::SysV;

        let mut u = FnBuilder::new("u_main", 0);
        let (cb, zero, loc, s1, s2, title) = (u.vreg(), k(&mut u, 0), k(&mut u, 1), u.vreg(), u.vreg(), u.vreg());
        let (w200, h150) = (k(&mut u, 200), k(&mut u, 150));
        u.push(AddrFunc(cb, "dismiss_alert".into()));
        u.push(AddrData(s1, "alert_s1".into()));
        u.push(AddrData(s2, "alert_s2".into()));
        u.push(AddrData(title, "alert_title".into()));
        u.push(CallSysV(None, "libglib-2.0.so.0", "g_idle_add", vec![cb, zero], vec![]));
        u.push(Call(None, "rt_ui_alert".into(), vec![s1, loc]));
        let win = u.vreg();
        u.push(Call(Some(win), "rt_ui_window".into(), vec![title, w200, h150, loc]));
        let gw = u.vreg();
        u.push(Load(gw, win, 16));
        u.push(CallSysV(None, "libglib-2.0.so.0", "g_idle_add", vec![cb, gw], vec![]));
        u.push(Call(None, "rt_ui_alert".into(), vec![s2, loc]));
        u.push(Call(None, "rt_ui_close".into(), vec![win, loc]));
        u.push(Call(None, "rt_dec".into(), vec![win]));
        u.push(Ret(None));

        let mut m = Module {
            funcs: vec![dismiss, u.finish()],
            rodata: vec![
                ("file_names".into(), ruster::runtime::lp(b"alert_test.rus")),
                ("alert_s1".into(), immortal_str(b"Hello 100% %s %n")),
                ("alert_s2".into(), immortal_str(b"With parent")),
                ("alert_title".into(), immortal_str(b"Parent")),
            ],
            rodata_funcs: vec![],
            data: vec![],
        };
        ruster::runtime::add_runtime(&mut m, true, Target::Linux, true, false);
        ruster::ir::retain_reachable(&mut m, "_start");
        let bin = codegen::compile_image(&m, "_start", Target::Linux, true);
        let dir = temp_dir("alert_live");
        let out = run_xvfb(&bin, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn linux_ui_canvas() {
        let (out, txt) = run_winpack_self_test("ui_canvas");
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(txt, "ok");
    }

    #[test]
    fn linux_ui_draw_outside() {
        let (out, _) = run_winpack_self_test("ui_draw_outside");
        assert_eq!(out.status.code(), Some(101), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("draw outside on_draw"));
    }

    #[test]
    fn linux_ui_panic_in_draw() {
        let (out, _) = run_winpack_self_test("ui_panic_in_draw");
        assert_eq!(out.status.code(), Some(101), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("index out of bounds"));
    }

    #[test]
    fn linux_ui_copy() {
        let dir = temp_dir("copy");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/copy.rus");
        let bin = build_linux_ui(&src, true);
        let out = run_xvfb(&bin, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn linux_ui_builds_and_elf_checks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = temp_dir("elf_checks");
        for rel in [
            "tools/winpack/notes_window.rus",
            "tools/winpack/canvas_demo.rus",
            "tests/ui/example.rus",
            "tests/ui/notes.rus",
        ] {
            let p = root.join(rel);
            let name = p.file_name().unwrap().to_str().unwrap();
            let bin = build_linux_ui(&p, true);
            let (libs, _) = super::dyn_elf_tests::parse_dyn_elf(&bin);
            for lib in &libs {
                assert!(lib.contains(".so."), "{name}: non-versioned library {lib:?}");
            }
            for req in ["libc.so.6", "libgtk-3.so.0", "libgobject-2.0.so.0", "libglib-2.0.so.0"] {
                assert!(libs.iter().any(|l| l == req), "{name}: missing {req} in {libs:?}");
            }
            if matches!(name, "canvas_demo.rus" | "notes.rus") {
                for req in ["libcairo.so.2", "libpango-1.0.so.0", "libpangocairo-1.0.so.0"] {
                    assert!(libs.iter().any(|l| l == req), "{name}: missing {req} in {libs:?}");
                }
            } else {
                for un in ["libcairo.so.2", "libpango-1.0.so.0", "libpangocairo-1.0.so.0"] {
                    assert!(!libs.iter().any(|l| l == un), "{name}: unexpected {un} in {libs:?}");
                }
            }
            let tmp = dir.join(name);
            std::fs::write(&tmp, &bin).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            let re = Command::new("readelf").args(["-l", "-d"]).arg(&tmp).output().unwrap();
            let ldd = Command::new("ldd").arg(&tmp).output().unwrap();
            let _ = std::fs::remove_file(&tmp);
            let re_out = String::from_utf8_lossy(&re.stdout);
            assert_eq!(re.status.code(), Some(0), "{name}: readelf stderr {}", String::from_utf8_lossy(&re.stderr));
            assert!(re_out.contains("libgtk-3.so.0") && re_out.contains("libc.so.6"), "{name}: {re_out}");
            let ldd_out = String::from_utf8_lossy(&ldd.stdout);
            assert_eq!(ldd.status.code(), Some(0), "{name}: ldd stderr {}", String::from_utf8_lossy(&ldd.stderr));
            assert!(ldd_out.contains("libgtk-3.so.0") && ldd_out.contains("libc.so.6"), "{name}: {ldd_out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linux_ui_without_display() {
        let dir = temp_dir("no_display");
        let no_win = dir.join("no_win.rus");
        std::fs::write(&no_win, "use ui\n\nfn main():\n    print(1)\n").unwrap();
        let bin = build_linux_ui(&no_win, true);
        let (libs, _) = super::dyn_elf_tests::parse_dyn_elf(&bin);
        assert_eq!(libs, vec!["libc.so.6"]);
        let app1 = dir.join("app1");
        std::fs::write(&app1, &bin).unwrap();
        std::fs::set_permissions(&app1, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(&app1)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n");
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

        let with_win = dir.join("with_win.rus");
        std::fs::write(&with_win, "use ui\n\nfn main():\n    let w = ui.window(\"a\", 100, 100)\n").unwrap();
        let bin2 = build_linux_ui(&with_win, true);
        let app2 = dir.join("app2");
        std::fs::write(&app2, &bin2).unwrap();
        std::fs::set_permissions(&app2, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out2 = Command::new(&app2)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out2.status.code(), Some(101), "stderr: {}", String::from_utf8_lossy(&out2.stderr));
        assert!(String::from_utf8_lossy(&out2.stderr).contains("cannot create the window"));
    }

    #[test]
    fn linux_ui_leak_check_reports_unclosed_cycle() {
        let dir = temp_dir("leak_cycle");
        let src = dir.join("leak.rus");
        std::fs::write(&src, "use ui\n\nfn main():\n    let win = ui.window(\"leak\", 200, 100)\n    let b = win.button(\"Close\")\n    b.on_click(fn():\n        win.close()\n    )\n").unwrap();
        let bin = build_linux_ui(&src, true);
        let out = run_xvfb(&bin, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.status.code(), Some(102), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("leak:"), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn linux_ui_threads() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/winpack/ui_threads.rus");
        let bin = build_linux_ui(&src, true);
        let (libs, _) = super::dyn_elf_tests::parse_dyn_elf(&bin);
        assert!(libs.iter().any(|l| l == "libc.so.6"), "{libs:?}");
        assert!(libs.iter().any(|l| l == "libgtk-3.so.0"), "{libs:?}");
        let (out, txt) = run_winpack_self_test("ui_threads");
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(txt, "ok");
    }

    /// A worker panics while the main thread paints in run(): one message, exit code 101.
    /// `time`, `random` and `os` in a window program with a thread; `os.exit` from a handler is no leak.
    #[test]
    fn linux_ui_std_modules() {
        let dir = temp_dir("std");
        let app = dir.join("app");
        std::fs::write(&app, build_linux_ui(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui/std.rus"), true)).unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (args, want, code) in [("'a b' ''", "a b|\ntrue\nżółw\ntrue\n", "0"), ("x exit", "x|exit\ntrue\nżółw\nexit\n", "5")] {
            let _guard = XVFB_LOCK.lock().unwrap();
            let out = Command::new("xvfb-run").args(["-a", "sh", "-c", &format!("./app {args} 2>err.txt; echo $? >code.txt")])
                .current_dir(&dir).env("RUSTER_TEST", "żółw").stdin(Stdio::null()).output().unwrap();
            let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap();
            assert_eq!((String::from_utf8_lossy(&out.stdout).as_ref(), read("err.txt").as_str(), read("code.txt").trim()), (want, "", code), "{args}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linux_ui_panic_in_worker() {
        let (out, _) = run_winpack_self_test("ui_panic_in_worker");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "stderr: {err}");
        assert!(err.ends_with(":13: index out of bounds\n") && err.matches("panic at").count() == 1, "stderr: {err}");
    }

    #[test]
    fn linux_ui_off_main_thread_panics() {
        let dir = temp_dir("ui_off_main");
        for (name, body) in [
            ("win_bg", "use ui\n\nfn main():\n    let t = spawn(fn():\n        let w = ui.window(\"bad\", 100, 100)\n    )\n    t.join()\n"),
            ("alert_bg", "use ui\n\nfn main():\n    let t = spawn(fn():\n        ui.alert(\"bad\")\n    )\n    t.join()\n"),
        ] {
            let src = dir.join(format!("{name}.rus"));
            std::fs::write(&src, body).unwrap();
            let bin = build_linux_ui(&src, true);
            let out = run_xvfb(&bin, &dir);
            assert_eq!(out.status.code(), Some(101), "{name}: stderr {}", String::from_utf8_lossy(&out.stderr));
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("ui can only be used on the main thread"),
                "{name}: stderr {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn thread_channel_smoke() {
    let dir = std::env::temp_dir().join(format!("ruster_m6_smoke_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("smoke.rus");
    std::fs::write(
        &src,
        r#"fn bg():
    print("top")

fn main():
    let ch: channel[int] = channel()
    let sch: channel[str] = channel()
    match ch.try_recv():
        some _: print("unexpected")
        none: print("empty")
    let data = [10, 20, 30]
    let t = spawn(fn():
        var sum = 0
        for x in data:
            sum += x
        ch.send(sum)
        ch.send(sum + 1)
        ch.close()
        let msg = "hi " + "thread"
        sch.send(msg)
        sch.close()
    )
    data.push(999)
    while true:
        match ch.recv():
            some n: print(n)
            none: break
    while true:
        match sch.recv():
            some s: print(s)
            none: break
    t.join()
    t.join()
    let t2 = spawn(bg)
    t2.join()
"#,
    )
    .unwrap();
    let (code, out, err) = run_program(&src, "");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(err, "");
    assert_eq!(out, "empty\n60\n61\nhi thread\ntop\n");
}

// Typos of keywords, container types and modules, and of enum and struct names with a payload (parser and loader).

const TYPO_BASE: &str = r#"use help
use fs

struct Node:
    v: int
    weak parent: Node

enum Shape:
    Circle(r: int)
    Empty

fn half(n: int) -> int!:
    if n % 2 == 1:
        return error("odd")
    return n / 2

fn both(n: int) -> int!:
    let a = try half(n)
    let b = try (half(a))
    return (a + b)

fn neg() -> int:
    return -1

fn each(xs: list[int], f: fn(int) -> int) -> list[int]:
    let out: list[int] = []
    for x in xs:
        out.push(f(x))
    return out

fn main():
    var n = 0
    const_ok()
    while true:
        n += 1
        if n == 2:
            continue
        elif n > 4 and not (n == 9) or n == 100:
            break
        else:
            print(n)
    while (n < 7):
        n += 1
    let m: map[str, int] = {"a": 1}
    let c: channel[int] = channel()
    print(m.len())
    let s = Shape.Circle(r: 3)
    match s:
        Circle(r): print(r)
        Empty: print("e")
    match both(8):
        ok v: print(v)
        err e: print(e.message)
    let q = each([1, 2], fn(x: int) -> int:
        let y = x * 2
        return y
    )
    print(q[1])
    print(each([1, 2], fn(x: int) -> int: return x + 1).len())
    let root = Node(v: 1, parent: none)
    let kid = Node(v: 2, parent: root)
    if let p = kid.parent:
        print(p.v + neg())
    match help.Color.Mix(r: 4):
        Red: print("red")
        Mix(z): print(z + help.two())
    let pt: help.Pt = help.Pt(x: 3)
    print(pt.x)
    if (n == 7):
        return

fn const_ok():
    let k = 5
    if not true:
        print(k)
"#;

/// (text in TYPO_BASE, the same with a typo, what the typo is fixed to)
const TYPOS: &[(&str, &str, &str)] = &[
    ("fn neg", "def neg", "fn"),
    ("struct Node", "class Node", "struct"),
    ("enum Shape", "enmu Shape", "enum"),
    ("use help", "import help", "use"),
    ("use help", "use hlep", "help"),
    ("use fs", "use fss", "fs"),
    ("var n = 0", "vra n = 0", "var"),
    ("var n = 0", "mut n = 0", "var"),
    ("let k = 5", "const k = 5", "let"),
    ("let k = 5", "val k = 5", "let"),
    ("let k = 5", "lte k = 5", "let"),
    ("while true", "whlie true", "while"),
    ("while (n", "whiel (n", "while"),
    ("elif n", "elseif n", "elif"),
    ("        else:", "        esle:", "else"),
    ("continue", "contineu", "continue"),
    ("break", "braek", "break"),
    ("if n % 2", "fi n % 2", "if"),
    ("if (n ==", "fi (n ==", "if"),
    ("for x in", "fro x in", "for"),
    ("x in xs", "x ni xs", "in"),
    ("4 and not", "4 adn not", "and"),
    ("and not (n", "and nto (n", "not"),
    ("9) or n", "9) ro n", "or"),
    ("if not true", "if nto true", "not"),
    ("match s:", "switch s:", "match"),
    ("match s:", "swich s:", "match"),
    ("try half", "tyr half", "try"),
    ("try (half", "tyr (half", "try"),
    ("return (a + b)", "reutrn (a + b)", "return"),
    ("return (a + b)", "ret (a + b)", "return"),
    ("return (a + b)", "ret(a + b)", "return"),
    ("return -1", "reutrn -1", "return"),
    ("return n / 2", "ret n / 2", "return"),
    ("        return\n", "        retrun\n", "return"),
    ("weak parent", "waek parent", "weak"),
    ("ok v:", "okk v:", "ok"),
    ("err e:", "er e:", "err"),
    ("out: list[int]", "out: vec[int]", "list"),
    ("m: map[", "m: dict[", "map"),
    ("c: channel[", "c: chan[", "channel"),
    ("xs: list[", "xs: lsit[", "list"),
    ("fn(x: int) -> int:\n", "func(x: int) -> int:\n", "fn"),
    ("fn(x: int) -> int: r", "fun(x: int) -> int: r", "fn"),
    ("f: fn(int)", "f: func(int)", "fn"),
    ("= Shape.Circle(", "= Shpae.Circle(", "Shape"),
    ("help.Color.Mix(", "help.Colro.Mix(", "Color"),
    ("= Node(v: 2", "= node(v: 2", "Node"),
    ("pt: help.Pt", "pt: hepl.Pt", "help"),
    ("= help.Pt(", "= hlep.Pt(", "help"),
    ("match help.Color", "match halp.Color", "help"),
    ("if let p", "if lte p", "let"),
    ("fn half", "fnn half", "fn"),
];

/// Legal names that look like keyword typos.
const TYPO_LIKE_NAMES: &str = r#"enum E:
    retrun
    braek
    def(ret: int)

struct S:
    val: int
    def: int

fn ret(n: int):
    print(n)

fn braek() -> int:
    return 7

fn fun(x: int) -> int:
    return x + 1

fn main():
    let def = 1
    var val = 2
    val = 3
    val += 1
    ret(5)
    ret (6)
    let count = 1
    let record = 2
    let string = 3
    let size = 4
    count
    val
    print(count + record + string + size + val + def)
    let contineu = fn(nto: int) -> bool: return nto > 2
    if contineu (3) and contineu(4):
        print("ok")
    val -1
    let xs = [1, 2]
    let retrun = xs
    retrun [1]
    retrun
    print(braek())
    let m = {fun(1):
        2, fun(4): fun(5)}
    print(m[2])
    let s = S(val: 1, def: 2)
    print(s.val + s.def)
    let e = E.def(ret: 9)
    match e:
        retrun: print("r")
        braek: print("b")
        def(ret): print(ret)
    let ff: list[fn(int) -> int] = [fun, fn(x: int) -> int: return fun(x)]
    for fro in ff:
        print(fro(1))
    let autofix = 1
    print(autofix)
"#;

const TYPO_HELP: (&str, &str) =
    ("help.rus", "enum Color:\n    Red\n    Mix(r: int)\nfn two() -> int:\n    return 2\nstruct Pt:\n    x: int\n");

/// Build the first of the files `(name, text)` in a fresh folder; returns (exit code, stderr, output file).
fn build_files(dir: &str, files: &[(&str, &str)]) -> (i32, String, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("ruster_m7_{dir}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let r = Command::new(env!("CARGO_BIN_EXE_ruster"))
        .args(["build", files[0].0, "-o", "out", "--target", "linux"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let bin = std::fs::read(dir.join("out")).unwrap_or_default();
    for (name, text) in files {
        assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), *text, "{name} was modified");
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(r.stdout.is_empty());
    (r.status.code().unwrap_or(-1), String::from_utf8(r.stderr).unwrap(), bin)
}

/// The error `err` ends with the suggestion `to` and says that `from` is the wrong word.
fn suggests(err: &str, from: &str, to: &str) -> bool {
    let named = [format!("'{from}'"), format!("`{from}`"), format!(".{from}'")].iter().any(|n| err.contains(n));
    named && (err.ends_with(&format!("(did you mean '{to}'?)\n")) || err.ends_with(&format!("(did you mean '{to}' instead of '{from}'?)\n")))
}

#[test]
fn each_typo_is_suggested_or_fixed() {
    let fixed_base = format!("use autofix\n{TYPO_BASE}");
    let (code, err, want) = build_files("typo", &[("main.rus", &fixed_base), TYPO_HELP]);
    assert_eq!((code, err.as_str()), (0, ""));
    let mut all = fixed_base.clone();
    for (good, typo, to) in TYPOS {
        let at = TYPO_BASE.find(good).unwrap();
        let src = TYPO_BASE.replacen(good, typo, 1);
        // the typo is the first word of `typo` that `good` does not have
        let words = |s: &str| s.split(|c: char| !c.is_ascii_alphanumeric()).map(str::to_string).collect::<Vec<_>>();
        let from = words(typo).into_iter().find(|w| !words(good).contains(w)).unwrap();
        let (code, err, _) = build_files("typo", &[("main.rus", &src), TYPO_HELP]);
        assert_eq!(code, 1, "{typo}");
        assert!(suggests(&err, &from, to), "{typo}: {err}");

        let (code, err, bin) = build_files("typo", &[("main.rus", &format!("use autofix\n{src}")), TYPO_HELP]);
        assert_eq!(code, 0, "{typo}: {err}");
        assert!(bin == want, "{typo}: other program");
        let at = at + typo.find(&from).unwrap();
        let line = src[..at].matches('\n').count() + 2;
        let col = at - src[..at].rfind('\n').map_or(0, |n| n + 1) + 1;
        assert_eq!(err, format!("main.rus:{line}:{col}: fixed '{from}' -> '{to}'\n"), "{typo}");
        all = all.replacen(good, typo, 1);
    }
    let (code, err, bin) = build_files("typo", &[("main.rus", &all), TYPO_HELP]);
    assert_eq!(code, 0, "{err}");
    assert!(bin == want && err.lines().count() > 35, "{err}");
    let pos: Vec<Vec<u32>> = err.lines().map(|l| l.split(':').skip(1).take(2).map(|n| n.parse().unwrap()).collect()).collect();
    assert!(pos.is_sorted(), "{err}");
}

#[test]
fn typo_like_names_are_left_alone() {
    let with = |head: &str| build_files("typo_names", &[("main.rus", &format!("{head}\n{TYPO_LIKE_NAMES}"))]);
    let (off, on) = (with("#"), with("use autofix"));
    assert_eq!((off.0, off.1.as_str()), (0, ""));
    assert!(off == on, "{}", on.1);
}

#[test]
fn typo_errors() {
    for (src, want) in [
        // fixes are printed before a later error, whose column is that of the source
        ("use autofix\nfn main():\n    whlie true adn 5 + \"a\" == 3:\n        braek\n",
         "main.rus:3:5: fixed 'whlie' -> 'while'\nmain.rus:3:16: fixed 'adn' -> 'and'\nmain.rus:4:9: fixed 'braek' -> 'break'\nmain.rus:3:24: error: expected int, found str\n"),
        ("use autofix\nfn main():\n    vra x = 1\n    print x\n",
         "main.rus:3:5: fixed 'vra' -> 'var'\nmain.rus:4:11: error: expected end of line, found `x`\n"),
        ("use autofix\nfn main():\n    import fs\n",
         "main.rus:3:5: fixed 'import' -> 'use'\nmain.rus:3:5: error: use must be at the top of the file\n"),
        // `use autofix` counts for its own file only
        ("use autofix\nuse mod\ndef main():\n    print(mod.inc(1))\n",
         "main.rus:3:1: fixed 'def' -> 'fn'\nmod.rus:1:1: error: expected `fn`, `struct` or `enum`, found `def` (did you mean 'fn'?)\n"),
        // ties
        ("use iu\nfn main():\n    print(1)\n", "main.rus:1:1: error: cannot find module 'iu' (looked for iu.rus) (did you mean 'io' or 'ui'?)\n"),
        ("use autofix\nuse iu\nfn main():\n    print(1)\n", "main.rus:2:5: error: ambiguous typo 'iu': could be 'io' or 'ui'\n"),
        ("fn main():\n    let brek1 = 1\n    while true:\n        brek\n", "main.rus:4:9: error: unknown name 'brek' (did you mean 'break' or 'brek1'?)\n"),
        // no guess: an undeclared call, two names that are no declaration, declared names
        ("use autofix\nfn main():\n    get(5)\n", "main.rus:3:5: error: unknown function 'get'\n"),
        ("fn main():\n    count total\n", "main.rus:2:11: error: expected end of line, found `total`\n"),
        ("use autofix\nfn main():\n    let mut = 3\n    mut x = 4\n", "main.rus:4:9: error: expected end of line, found `x`\n"),
        ("use autofix\nfn switch(n: int):\n    print(n)\nfn main():\n    swich 4\n", "main.rus:5:11: error: expected end of line, found `4`\n"),
        ("use autofx\nfn main():\n    print(1)\n", "main.rus:1:1: error: cannot find module 'autofx' (looked for autofx.rus) (did you mean 'autofix'?)\n"),
    ] {
        let (code, err, _) = build_files("typo_err", &[("main.rus", src), ("mod.rus", "def inc(n: int) -> int:\n    ret n + 1\n")]);
        assert_eq!((code, err.as_str()), (1, want), "{src}");
    }
}

/// Semantic autofix in the type checker, without the `use autofix` line: `flags[i]` turns it on for file i.
mod semantic_autofix {
    use super::{exec_retry, temp_project, unique_out};
    use ruster::codegen::{self, Target};

    /// Check the project `files` (first = entry); returns the fixes as `file:line:col: from -> to`, and the
    /// (exit code, stdout, stderr) of the program run with leak check, or the error as `file:line:col: msg`.
    fn fix(files: &[(&str, &str)], flags: &[bool]) -> (Vec<String>, Result<(i32, String, String), String>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = temp_project(&format!("semfix{}", N.fetch_add(1, Ordering::SeqCst)), files);
        let (mut prog, names, ..) = ruster::modules::load(&dir.join(files[0].0)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let mut fixes = vec![];
        let r = ruster::types::check_with_autofix(&mut prog, flags, &mut fixes);
        let fixes = fixes.iter().map(|f| format!("{}:{}:{}: {} -> {}", f.file, f.line, f.col, f.from, f.to)).collect();
        if let Err((i, e)) = r {
            return (fixes, Err(format!("{}:{}:{}: {}", i, e.line, e.col, e.msg)));
        }
        let out = unique_out(std::path::Path::new("semfix"));
        std::fs::write(&out, codegen::compile(&ruster::lower::lower(&prog, &names, true, Target::Linux), "_start", Target::Linux)).unwrap();
        std::fs::set_permissions(&out, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let r = exec_retry(&out, None);
        let _ = std::fs::remove_file(&out);
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (fixes, Ok((r.status.code().unwrap_or(-1), text(&r.stdout), text(&r.stderr))))
    }

    /// `src` fixed with autofix makes `fixes` and prints `out`.
    #[track_caller]
    fn runs(src: &str, fixes: &[&str], out: &str) {
        let (f, r) = fix(&[("main.rus", src)], &[true]);
        assert_eq!(r, Ok((0, out.to_string(), String::new())), "fixes {f:?}");
        assert_eq!(f, fixes);
    }

    /// With and without autofix, `src` fails with an error ending in `want.0` / `want.1`.
    #[track_caller]
    fn fails(src: &str, plain: &str, fixed: &str) {
        for (on, want) in [(false, plain), (true, fixed)] {
            let (f, r) = fix(&[("main.rus", src)], &[on]);
            let e = r.unwrap_err();
            assert!(e.ends_with(want), "autofix {on}: {e:?} lacks {want:?}");
            assert!(on || f.is_empty(), "{f:?}");
        }
    }

    /// Declarations the snippets below use; `$` is the body of main.
    fn in_main(body: &str) -> String {
        let decls = "struct User:\n    name: str\n    age: int\n\nenum Shape:\n    Circle(radius: int)\n    Empty\n\nfn greet(n: str):\n    print(n)\n\nfn boom() -> !:\n    return error(\"b\")\n";
        let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
        format!("{decls}fn main():\n    let u = User(name: \"Ada\", age: 3)\n    let count = 5\n{body}")
    }

    /// One wrong word per case: the plain error with its suggestion, the fix, and what the fixed program prints.
    #[test]
    fn every_kind_of_name() {
        for (body, error, fixed, out) in [
            ("print(cuont)", "17:11: unknown name 'cuont' (did you mean 'count'?)", "17:11: cuont -> count", "5\n"),
            ("print(True)", "17:11: unknown name 'True' (did you mean 'true'?)", "17:11: True -> true", "true\n"),
            ("print(flase)", "17:11: unknown name 'flase' (did you mean 'false'?)", "17:11: flase -> false", "false\n"),
            ("let o: int? = nil\nmatch o:\n    some x: print(x)\n    none: print(0)", "17:19: unknown name 'nil' (did you mean 'none'?)", "17:19: nil -> none", "0\n"),
            ("println(1)", "17:5: unknown function 'println' (did you mean 'print'?)", "17:5: println -> print", "1\n"),
            ("pritn(1)", "17:5: unknown function 'pritn' (did you mean 'print'?)", "17:5: pritn -> print", "1\n"),
            ("greeet(\"x\")", "17:5: unknown function 'greeet' (did you mean 'greet'?)", "17:5: greeet -> greet", "x\n"),
            ("let hello = fn(): print(8)\nhelo()", "18:5: unknown function 'helo' (did you mean 'hello'?)", "18:5: helo -> hello", "8\n"),
            ("let f: fn(str) = gret\nf(\"y\")", "17:22: unknown name 'gret' (did you mean 'greet'?)", "17:22: gret -> greet", "y\n"),
            ("print(u.nmae)", "17:11: struct 'User' has no field 'nmae' (did you mean 'name'?)", "17:11: nmae -> name", "Ada\n"),
            ("u.agee += 1\nprint(u.age)", "17:5: struct 'User' has no field 'agee' (did you mean 'age'?)", "17:5: agee -> age", "4\n"),
            ("var total = 1\ntotla += 2\nprint(total)", "18:5: unknown name 'totla' (did you mean 'total'?)", "18:5: totla -> total", "3\n"),
            ("print(Usr(name: \"B\", age: 1).name)", "17:11: unknown struct 'Usr' (did you mean 'User'?)", "17:11: Usr -> User", "B\n"),
            ("print(User(name: \"B\", aeg: 7).age)", "17:32: struct 'User' has no field 'aeg' (did you mean 'age'?)", "17:32: aeg -> age", "7\n"),
            ("match Shape.Cicrle(radius: 4):\n    Circle(r): print(r)\n    Empty: print(0)", "17:11: enum 'Shape' has no variant 'Cicrle' (did you mean 'Circle'?)", "17:11: Cicrle -> Circle", "4\n"),
            ("match Shape.Circle(raduis: 4):\n    Circle(r): print(r)\n    Empty: print(0)", "17:32: variant 'Circle' has no field 'raduis' (did you mean 'radius'?)", "17:32: raduis -> radius", "4\n"),
            // exhaustive only once the arm is fixed
            ("match Shape.Circle(radius: 4):\n    Cicrle(r): print(r)\n    Empty: print(0)", "18:9: enum 'Shape' has no variant 'Cicrle' (did you mean 'Circle'?)", "18:9: Cicrle -> Circle", "4\n"),
            ("match Shpae.Empty:\n    Circle(r): print(r)\n    Empty: print(0)", "17:11: unknown name 'Shpae' (did you mean 'Shape'?)", "17:11: Shpae -> Shape", "0\n"),
            ("let o: int? = 6\nmatch o:\n    smoe(x): print(x)\n    none: print(0)", "19:9: int? has no variant 'smoe' (did you mean 'some'?)", "19:9: smoe -> some", "6\n"),
            ("let o: int? = none\nmatch o:\n    some x: print(x)\n    null: print(0)", "20:9: int? has no variant 'null' (did you mean 'none'?)", "20:9: null -> none", "0\n"),
            ("match boom():\n    ok: print(1)\n    err e: print(e.mesage)", "19:22: error has no field 'mesage' (did you mean 'message'?)", "19:22: mesage -> message", "b\n"),
            ("let x: string = \"s\"\nprint(x)", "17:5: unknown type 'string' (did you mean 'str'?)", "17:5: string -> str", "s\n"),
            ("let x: map[str, list[Usre]] = {\"a\": [u]}\nprint(x[\"a\"][0].age)", "17:5: unknown type 'Usre' (did you mean 'User'?)", "17:5: Usre -> User", "3\n"),
            ("let f = fn(x: i64) -> int: return x\nprint(f(2))", "17:13: unknown type 'i64' (did you mean 'int'?)", "17:13: i64 -> int", "2\n"),
            ("print([1, 2].length())", "17:11: no method 'length' on list[int] (did you mean 'len'?)", "17:11: length -> len", "2\n"),
            ("print(count.to_string())", "17:11: no method 'to_string' on int (did you mean 'to_str'?)", "17:11: to_string -> to_str", "5\n"),
            ("let m = {\"a\": 1}\nprint(m.has(\"a\"))", "18:11: no method 'has' on map[str, int] (did you mean 'contains'?)", "18:11: has -> contains", "true\n"),
            ("let t = spawn(fn(): print(1))\nt.jion()", "18:5: no method 'jion' on thread (did you mean 'join'?)", "18:5: jion -> join", "1\n"),
            // the literal's first element or entry is checked twice
            ("print([cuont, 1][0])", "17:12: unknown name 'cuont' (did you mean 'count'?)", "17:12: cuont -> count", "5\n"),
            ("print({1: cuont}[1])", "17:15: unknown name 'cuont' (did you mean 'count'?)", "17:15: cuont -> count", "5\n"),
            // `nodes`, not a tie with `none`, where no optional is expected
            ("let nodes = 4\nprint(node)", "18:11: unknown name 'node' (did you mean 'nodes'?)", "18:11: node -> nodes", "4\n"),
            // nor with `true` before a `.`
            ("let trees = [1]\nprint(tree.len())", "18:11: unknown name 'tree' (did you mean 'trees'?)", "18:11: tree -> trees", "1\n"),
            // captured by a closure, also through a nested one
            ("let f = fn(): print(cuont)\nf()", "17:25: unknown name 'cuont' (did you mean 'count'?)", "17:25: cuont -> count", "5\n"),
            ("var total = 1\nlet f = fn():\n    let g = fn():\n        totla += 1\n    g()\nf()\nprint(total)", "20:13: unknown name 'totla' (did you mean 'total'?)", "20:13: totla -> total", "2\n"),
        ] {
            let src = in_main(body);
            assert_eq!(fix(&[("main.rus", &src)], &[false]), (vec![], Err(format!("0:{error}"))), "{body}");
            let (f, r) = fix(&[("main.rus", &src)], &[true]);
            assert_eq!(r, Ok((0, out.to_string(), String::new())), "{body}: fixes {f:?}");
            assert_eq!(f, [format!("0:{fixed}")], "{body}");
        }
    }

    #[test]
    fn signatures_and_declarations() {
        runs(
            "struct Pt:\n    n: string\n    next: Ptt?\n\nenum E:\n    A(v: Boolean)\n\nfn f(a: integer, b: integer) -> E?:\n    return E.A(v: a == b)\n\nfn main():\n    let p = Pt(n: \"n\", next: none)\n    print(p.n)\n    match f(1, 1).unwrap():\n        A(v): print(v)\n",
            // both params of f report the position of f; `modules::locate` tells them apart
            &["0:1:1: string -> str", "0:1:1: Ptt -> Pt", "0:5:1: Boolean -> bool", "0:8:1: integer -> int", "0:8:1: integer -> int"],
            "n\ntrue\n",
        );
    }

    /// Two different names wrong in one chain that shares one position.
    #[test]
    fn fields_of_different_structs() {
        runs(
            "struct A:\n    name: str\n\nstruct B:\n    game: A\n\nfn main():\n    let x = B(game: A(name: \"q\"))\n    print(x.gmae.nmae)\n",
            &["0:9:11: gmae -> game", "0:9:11: nmae -> name"],
            "q\n",
        );
    }

    #[test]
    fn declared_names_win() {
        runs(
            "struct String:\n    v: int\n\nfn println(x: int):\n    print(x + 1)\n\nfn show(s: String):\n    print(s.v)\n\nfn main():\n    let True = 1\n    let nil = 2\n    print(True)\n    println(nil)\n    show(String(v: 9))\n",
            &[],
            "1\n3\n9\n",
        );
        // a declared `println` is itself, not another word for `print`: a typo of it is no tie
        runs(
            "struct String:\n    v: int\n\nfn println(x: int):\n    print(x + 1)\n\nfn show(s: Strng):\n    print(s.v)\n\nfn main():\n    let True = 1\n    print(Treu)\n    prinln(2)\n    show(String(v: 9))\n",
            &["0:7:1: Strng -> String", "0:12:11: Treu -> True", "0:13:5: prinln -> println"],
            "1\n3\n9\n",
        );
    }

    #[test]
    fn ties_and_far_words() {
        fails(&in_main("let count1 = 1\nlet count2 = 2\nprint(count3)"), "19:11: unknown name 'count3' (did you mean 'count', 'count1' or 'count2'?)", "19:11: ambiguous typo 'count3': could be 'count', 'count1' or 'count2'");
        let two = "struct S:\n    left1: int\n    left2: int\n\nfn main():\n    print(S(left1: 1, left2: 2).left3)\n";
        fails(two, "struct 'S' has no field 'left3' (did you mean 'left1' or 'left2'?)", "6:11: ambiguous typo 'left3': could be 'left1' or 'left2'");
        for (body, e) in [
            ("print(y)", "unknown name 'y'"),
            ("print(whatever)", "unknown name 'whatever'"),
            // only what fits the position is offered
            ("cuont()", "unknown function 'cuont'"),
            ("let greet = 1\ngreeet(\"x\")", "unknown function 'greeet'"),
            ("spawn(gret)", "unknown name 'gret'"),
            ("let n: int = gret", "unknown name 'gret'"),
            ("let v = User(name: \"B\", nmae: \"C\")", "struct 'User' has no field 'nmae'"),
            ("match Shape.Empty:\n    Circle(r): print(r)\n    Cicrle(r): print(r)\n    Empty: print(0)", "enum 'Shape' has no variant 'Cicrle'"),
            ("if true:\n    let inner = 1\nprint(iner)", "unknown name 'iner'"),
            ("let m: map[str, int?] = {}\nm.gte(\"a\")", "no method 'gte' on map[str, int?]"),
        ] {
            fails(&in_main(body), e, e);
        }
    }

    /// The rules hold for the fixed names, and the fixes before an error are reported.
    #[test]
    fn errors_after_a_fix() {
        let (f, r) = fix(&[("main.rus", &in_main("var total = 1\nspawn(fn(): print(totla))"))], &[true]);
        assert_eq!(f, ["0:18:23: totla -> total"]);
        assert_eq!(r.unwrap_err(), "0:18:11: spawn closure cannot capture var 'total'");
        let (f, r) = fix(&[("main.rus", &in_main("println(cuont)\nlet s: str = 1"))], &[true]);
        assert_eq!(f, ["0:17:5: println -> print", "0:17:13: cuont -> count"]);
        assert_eq!(r.unwrap_err(), "0:18:18: expected str, found int");
    }

    #[test]
    fn modules_and_their_own_flag() {
        let helpers = "struct Point:\n    x: int\n\nenum Color:\n    Red\n    Green\n\nfn greet(p: Point) -> int:\n    return p.x\n\nfn twice(p: Point) -> int:\n    return greeet(p) + greet(p)\n";
        let main = "use helpers\nuse fs\n\nfn show(c: helpers.Colour):\n    match c:\n        Red: print(\"r\")\n        Gren: print(\"g\")\n\nfn main():\n    let p = helpers.Piont(x: 3)\n    print(helpers.greeet(p))\n    print(helprs.twice(p))\n    show(helpers.Colr.Green)\n    show(helprs.Color.Red)\n    print(fs.exist(\"no_such_file\"))\n    let g = helpers.gret\n    print(g(p))\n";
        let files = [("main.rus", main), ("helpers.rus", helpers)];
        let fixes = [
            "0:4:1: helpers.Colour -> helpers.Color", "0:7:9: Gren -> Green", "0:10:13: helpers.Piont -> helpers.Point",
            "0:11:11: helpers.greeet -> helpers.greet", "0:12:11: helprs -> helpers", "0:13:10: helpers.Colr -> helpers.Color",
            "0:14:10: helprs -> helpers", "0:15:11: fs.exist -> fs.exists", "0:16:13: helpers.gret -> helpers.greet",
        ];
        let (f, r) = fix(&files, &[true, true]);
        assert_eq!(r, Ok((0, "3\n6\ng\nr\nfalse\n3\n".into(), String::new())), "{f:?}");
        assert_eq!(f[..9], fixes);
        assert_eq!(f[9..], ["1:12:12: greeet -> greet"]);
        // only the entry opted in
        let (f, r) = fix(&files, &[true, false]);
        assert_eq!(f, fixes);
        assert_eq!(r.unwrap_err(), "1:12:12: unknown function 'greeet' (did you mean 'greet'?)");
        // only the module did
        let (f, r) = fix(&files, &[false, true]);
        assert!(f.is_empty());
        assert_eq!(r.unwrap_err(), "0:4:1: unknown type 'helpers.Colour' (did you mean 'helpers.Color'?)");
        // the item part alone decides: 1-letter names are never guessed, and other modules' items are not offered
        let (_, r) = fix(&[("main.rus", "use a\n\nfn main():\n    a.f()\n"), ("a.rus", "fn g():\n    print(1)\n")], &[true]);
        assert_eq!(r.unwrap_err(), "0:4:5: unknown function 'a.f'");
        let (_, r) = fix(&[("main.rus", "use a\n\nfn main():\n    greeet()\n"), ("a.rus", "fn greet():\n    print(1)\n")], &[true]);
        assert_eq!(r.unwrap_err(), "0:4:5: unknown function 'greeet'");
    }

    #[test]
    fn many_fixes_stay_fast() {
        let mut src: String = (0..500).map(|i| format!("fn f{i:04}x():\n    println({i})\n    println(True)\n\n")).collect();
        src += "fn main():\n    print(1)\n";
        let (f, r) = fix(&[("main.rus", &src)], &[true]);
        assert_eq!(f.len(), 1500);
        assert_eq!(r, Ok((0, "1\n".into(), String::new())));
    }
}

/// Keyword typos (parser) and name typos (checker) of one file and its module: printed in source order, and the
/// program is the one without typos. A module without `use autofix` stays as it is.
#[test]
fn keyword_and_name_typos_together() {
    let good = "use autofix\nuse ui\nuse shapes\n\nfn main():\n    let win = ui.window(\"t\", 200, 100)\n    let b = win.button(\"x\")\n    b.on_click(fn():\n        print(shapes.area(shapes.Shape.Square(side: 3)))\n    )\n    b.click()\n    win.close()\n";
    let typo = "use autofix\nimport ui\nuse shaps\n\ndef main():\n    val win = ui.windw(\"t\", 200, 100)\n    let b = win.buton(\"x\")\n    b.on_clik(func():\n        println(shapes.aera(shapes.Shpe.Square(sied: 3)))\n    )\n    b.clikc()\n    wni.close()\n";
    let module = "use autofix\nenum Shape:\n    Square(side: int)\n    Empty\nfn area(s: Shape) -> int:\n    match s:\n        Square(n): return n * n\n        Empty: return 0\n";
    let module_typo = "use autofix\nenmu Shape:\n    Square(side: int)\n    Empty\nfn area(s: Shape) -> int:\n    match s:\n        Sqaure(n): ret n * n\n        Empty: return 0\n";
    let (code, err, want) = build_files("mixed", &[("main.rus", good), ("shapes.rus", module)]);
    assert_eq!((code, err.as_str()), (0, ""));
    let (code, err, bin) = build_files("mixed", &[("main.rus", typo), ("shapes.rus", module_typo)]);
    assert_eq!(code, 0, "{err}");
    assert!(bin == want);
    for l in err.lines() {
        // every line points at the word it names
        let p: Vec<&str> = l.splitn(4, ':').collect();
        let text = if p[0] == "main.rus" { typo } else { module_typo };
        let at = &text.lines().nth(p[1].parse::<usize>().unwrap() - 1).unwrap()[p[2].parse::<usize>().unwrap() - 1..];
        assert!(at.starts_with(p[3].split('\'').nth(1).unwrap()), "{l}");
    }
    let words: Vec<&str> = err.lines().map(|l| l.split("fixed ").nth(1).unwrap()).collect();
    assert_eq!(words, [
        "'import' -> 'use'", "'shaps' -> 'shapes'", "'def' -> 'fn'", "'val' -> 'let'", "'ui.windw' -> 'ui.window'",
        "'buton' -> 'button'", "'on_clik' -> 'on_click'", "'func' -> 'fn'", "'println' -> 'print'",
        "'shapes.aera' -> 'shapes.area'", "'Shpe' -> 'Shape'", "'sied' -> 'side'", "'clikc' -> 'click'", "'wni' -> 'win'",
        "'enmu' -> 'enum'", "'Sqaure' -> 'Square'", "'ret' -> 'return'",
    ]);
    let (code, err, _) = build_files("mixed", &[("main.rus", typo), ("shapes.rus", &module.replace("use autofix", "").replace("Square(n)", "Sqaure(n)"))]);
    assert_eq!(code, 1);
    assert!(err.contains("main.rus:6:5: fixed 'val' -> 'let'\n"), "{err}");
    assert!(err.ends_with("shapes.rus:7:9: error: enum 'shapes.Shape' has no variant 'Sqaure' (did you mean 'Square'?)\n"), "{err}");
}

/// The checker's fixes are printed at the word itself, one line each, though the AST has no position for it.
#[test]
fn fixes_of_types_and_members_have_their_own_position() {
    let src = r#"use autofix
struct P:
    name: int
    string: string
    nam2: string
fn f(string: string, b: string) -> string:
    return b
fn g(p: P) -> P:
    return p
fn main():
    let p = P(name: (1), string: "a", nam2: "b")
    print(g(p).nmae + g(P(nmae: ((3)), string: "", nam2: "")).nmae)
    let k: map[string, list[string]] = {"a": ["b"]}
    print((k.get("a").unwrap()).lenght())
    print([p.name].lenght() + [p.nmae].lenght())
"#;
    let (code, err, _) = build_files("fix_pos", &[("tr.rus", src)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(err.lines().collect::<Vec<_>>(), [
        "tr.rus:4:13: fixed 'string' -> 'str'",
        "tr.rus:5:11: fixed 'string' -> 'str'",
        "tr.rus:6:14: fixed 'string' -> 'str'",
        "tr.rus:6:25: fixed 'string' -> 'str'",
        "tr.rus:6:36: fixed 'string' -> 'str'",
        "tr.rus:12:16: fixed 'nmae' -> 'name'",
        "tr.rus:12:27: fixed 'nmae' -> 'name'",
        "tr.rus:12:63: fixed 'nmae' -> 'name'",
        "tr.rus:13:16: fixed 'string' -> 'str'",
        "tr.rus:13:29: fixed 'string' -> 'str'",
        "tr.rus:14:33: fixed 'lenght' -> 'len'",
        "tr.rus:15:20: fixed 'lenght' -> 'len'",
        "tr.rus:15:34: fixed 'nmae' -> 'name'",
        "tr.rus:15:40: fixed 'lenght' -> 'len'",
    ]);
}

/// Typos in and around literal match arms and `for c in text`: fixed to the same program, or suggested.
#[test]
fn typos_with_literal_arms() {
    let good = r#"use autofix
fn kind(n: int) -> str:
    match n:
        1: return "one"
        -5: return "minus"
        2:
            if n > 1:
                return "two"
        _: return "other"
    return "?"
fn count(w: str) -> int:
    var n = 0
    for c in w:
        match c:
            "a": continue
            "z": break
            _: n += 1
    return n
fn bit(x: bool) -> int:
    match x:
        true: return 1
        false: return 0
fn main():
    print(kind(2))
    print(count("cabz") * bit(true))
"#;
    let (code, err, want) = build_files("literal_arms", &[("main.rus", good)]);
    assert_eq!((code, err.as_str()), (0, ""));
    let mut all = good.to_string();
    for (ok, typo, from, to) in [
        ("match n:", "switch n:", "switch", "match"),
        ("1: return", "1: retrun", "retrun", "return"),
        ("-5: return", "-5: ret", "ret", "return"),
        ("if n > 1", "fi n > 1", "fi", "if"),
        ("for c in w", "fro c in w", "fro", "for"),
        ("match c:", "swich c:", "swich", "match"),
        ("continue", "contineu", "contineu", "continue"),
        ("\"z\": break", "\"z\": braek", "braek", "break"),
        ("match x:", "switch x:", "switch", "match"),
        ("true: return", "True: return", "True", "true"),
        ("false: return", "flase: return", "flase", "false"),
    ] {
        let (code, err, bin) = build_files("literal_arms", &[("main.rus", &good.replacen(ok, typo, 1))]);
        assert!(code == 0 && err.ends_with(&format!(": fixed '{from}' -> '{to}'\n")) && bin == want, "{typo}: {err}");
        let (code, err, _) = build_files("literal_arms", &[("main.rus", &good.replacen(ok, typo, 1).replace("use autofix", ""))]);
        assert!(code == 1 && suggests(&err, from, to), "{typo}: {err}");
        all = all.replacen(ok, typo, 1);
    }
    let (code, err, bin) = build_files("literal_arms", &[("main.rus", &all)]);
    assert!(code == 0 && err.lines().count() == 11 && bin == want, "{err}");
}

/// The example of the milestone 7 plan.
#[test]
fn plan_autofix_example_runs() {
    let dir = temp_project("m7_example", &[("main.rus", r#"use autofix

struct User:
    name: string

def greet(u: User):
    switch u.nmae:
        "Ada": println("hi")
        _:
            let flag = True
            let empty: str? = nil
            print(flag)

fn main():
    greet(User(name: "Ada"))
    greet(User(name: "Bob"))
"#)]);
    let r = run_program(&dir.join("main.rus"), "");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(r, (0, "hi\ntrue\n".into(), String::new()));
}

/// One thread allocates, another frees: the freed blocks must find their way back, so 60-120 MB of messages fit in a
/// 40 MB address space (of which 8 MB is the worker's stack).
#[test]
fn thread_memory_goes_back_to_the_allocating_thread() {
    let head = "fn big() -> str:\n    var s = \"\"\n    for i in 0..390:\n        s = s + \"0123456789\"\n    return s\n\n";
    for (tag, body, want) in [
        (
            "main_allocates",
            r#"fn main():
    let ch: channel[str] = channel()
    let ack: channel[int] = channel()
    let t = spawn(fn():
        while true:
            match ch.recv():
                some s: ack.send(s.len())
                none: break
    )
    let s = big()
    var total = 0
    for i in 0..30000:
        ch.send(s)
        total += ack.recv().unwrap()
    ch.close()
    t.join()
    print(total)
"#,
            "117000000\n",
        ),
        (
            "worker_allocates",
            r#"fn main():
    let jobs: channel[int] = channel()
    let res: channel[str] = channel()
    let t = spawn(fn():
        let s = big()
        while true:
            match jobs.recv():
                some j: res.send(s)
                none: break
    )
    var total = 0
    for i in 0..30000:
        jobs.send(i)
        total += res.recv().unwrap().len()
    jobs.close()
    t.join()
    print(total)
"#,
            "117000000\n",
        ),
        (
            "spawn_captures",
            r#"fn main():
    let s = big()
    let ch: channel[int] = channel()
    var total = 0
    for i in 0..15000:
        let t = spawn(fn():
            ch.send(s.len())
        )
        t.join()
        total += ch.recv().unwrap()
    print(total)
"#,
            "58500000\n",
        ),
    ] {
        let dir = temp_project(tag, &[("main.rus", &format!("{head}{body}"))]);
        let bin = dir.join("main.bin");
        let b = ruster(&["build", dir.join("main.rus").to_str().unwrap(), "-o", bin.to_str().unwrap(), "--leak-check"]);
        assert_eq!(b.status.code(), Some(0), "{tag}: {}", String::from_utf8_lossy(&b.stderr));
        let r = Command::new("sh").args(["-c", "ulimit -v 40960; exec timeout 60 \"$0\""]).arg(&bin).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stderr).as_ref()), (Some(0), ""), "{tag}");
        assert_eq!(String::from_utf8_lossy(&r.stdout), want, "{tag}");
    }
}

/// Threads that fail together: one whole message, whichever thread wins, and exit code 101.
#[test]
fn threads_failing_together_print_one_message() {
    let src = r#"fn rec(n: int) -> int:
    return rec(n + 1) + 1

fn main():
    let go: channel[int] = channel()
    for i in 0..8:
        spawn(fn():
            go.recv()
            print(rec(0))
        )
        spawn(fn():
            go.recv()
            rec_then_panic(20000)
        )
    go.close()

fn rec_then_panic(n: int) -> int:
    if n == 0:
        let l = [1]
        return l[7]
    return rec_then_panic(n - 1) + 1
"#;
    let dir = temp_project("fail_together", &[("main.rus", src)]);
    let bin = dir.join("main.bin");
    let b = ruster(&["build", dir.join("main.rus").to_str().unwrap(), "-o", bin.to_str().unwrap()]);
    assert_eq!(b.status.code(), Some(0), "{}", String::from_utf8_lossy(&b.stderr));
    for _ in 0..60 {
        let r = Command::new("timeout").arg("20").arg(&bin).output().unwrap();
        let err = String::from_utf8_lossy(&r.stderr).into_owned();
        assert_eq!(r.status.code(), Some(101), "{err}");
        let one = err == "panic: stack overflow\n"
            || (err.starts_with("panic at ") && err.ends_with("main.rus:20: index out of bounds\n") && err.matches("panic").count() == 1);
        assert!(one, "{err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The stack runs out inside a panic, on the thread that already owns the panic lock: still reported, no hang.
#[test]
fn stack_overflow_inside_a_panic_does_not_hang() {
    use ruster::{codegen, ir::{FnBuilder, Inst::*, Module}, runtime};
    let mut rec = FnBuilder::new("rec", 0);
    rec.push(Call(None, "rec".into(), vec![]));
    rec.push(Ret(None));
    let mut main = FnBuilder::new("u_main", 0);
    main.push(Call(None, "rt_panic_enter".into(), vec![])); // as rt_panic and rt_oom start
    main.push(Call(None, "rt_panic_enter".into(), vec![])); // out of memory inside the panic
    main.push(Call(None, "rec".into(), vec![]));
    main.push(Ret(None));
    let mut m = Module { funcs: vec![rec.finish(), main.finish()], rodata: vec![("file_names".into(), runtime::lp(b"t.rus"))], rodata_funcs: vec![], data: vec![] };
    runtime::add_runtime(&mut m, false, codegen::Target::Linux, false, true);
    let dir = temp_project("overflow_in_panic", &[]);
    let bin = dir.join("main.bin");
    std::fs::write(&bin, codegen::compile(&m, "_start", codegen::Target::Linux)).unwrap();
    // `sh` reads the file, so a copy made by `cat` has no writer left over from this process
    let r = Command::new("sh").args(["-c", "cat \"$0\" > \"$0.x\" && chmod +x \"$0.x\" && exec timeout 20 \"$0.x\""]).arg(&bin).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stderr).as_ref()), (Some(101), "panic: stack overflow\n"));
}

/// Printing into a non-blocking pipe with a slow reader: short writes and a full pipe lose nothing.
#[test]
fn print_into_a_full_non_blocking_pipe_loses_nothing() {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
    }
    let src = "fn main():\n    for i in 0..100000:\n        print(i)\n    var s = \"0123456789\"\n    for i in 0..15:\n        s = s + s\n    print(s)\n";
    let want: String = (0..100000).map(|i| format!("{i}\n")).collect::<String>() + &"0123456789".repeat(1 << 15) + "\n";
    let threaded = format!("fn idle():\n    print(\"idle\")\n\n{}    spawn(idle).join()\n", src);
    for (tag, src, want) in [("slow_pipe", src, want.clone()), ("slow_pipe_threads", &threaded, want + "idle\n")] {
        let dir = temp_project(tag, &[("main.rus", src)]);
        let bin = dir.join("main.bin");
        let b = ruster(&["build", dir.join("main.rus").to_str().unwrap(), "-o", bin.to_str().unwrap()]);
        assert_eq!(b.status.code(), Some(0), "{}", String::from_utf8_lossy(&b.stderr));
        let (mut rx, tx) = std::io::pipe().unwrap();
        assert_eq!(unsafe { fcntl(tx.as_raw_fd(), 4, 0o4000) }, 0); // F_SETFL, O_NONBLOCK
        let mut child = Command::new(&bin).stdout(tx).spawn().unwrap();
        let (mut got, mut buf) = (Vec::<u8>::new(), [0u8; 8192]);
        loop {
            let n = rx.read(&mut buf).unwrap();
            if n == 0 { break }
            got.extend(&buf[..n]);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let code = child.wait().unwrap().code();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, Some(0), "{tag}");
        assert!(got == want.as_bytes(), "{tag}: {} of {} bytes", got.len(), want.len());
    }
}

/// Nested literals without a declared type are checked once per level, not twice.
#[test]
fn nested_literals_check_fast() {
    let n = 200;
    let lists = format!("{}1{}", "[".repeat(n), "]".repeat(n));
    let maps = format!("{}1{}", "{1: ".repeat(n), "}".repeat(n));
    let index = format!("{}1{}", "[".repeat(n), "][0]".repeat(n));
    let src = format!("fn main():\n    let a = {lists}\n    let b = {maps}\n    print({index})\n");
    let (code, err, _) = build_files("nested_literals", &[("main.rus", &src)]);
    assert_eq!((code, err.as_str()), (0, ""));
}

/// Source nested deeper than the compiler's stack allows is an ordinary error, and what is just below the limit builds.
#[test]
fn too_deep_nesting_is_an_error() {
    let shape = |n: usize, open: &str, mid: &str, close: &str| format!("{}{mid}{}", open.repeat(n), close.repeat(n));
    let print = |e: String| format!("fn main():\n    print({e})\n");
    for (name, make) in [
        ("brackets", &(|n| print(shape(n, "(", "1", ")"))) as &dyn Fn(usize) -> String),
        ("calls", &|n| format!("fn f(x: int) -> int:\n    return x\n{}", print(shape(n, "f(", "1", ")")))),
        ("minus", &|n| print(shape(n, "-", "1", ""))),
        ("not", &|n| print(shape(n, "not ", "true", ""))),
        ("sum", &|n| print(shape(n, "", "1", " + 1"))),
        ("methods", &|n| print(shape(n, "", "\"a\"", ".slice(0, 1)"))),
        ("type", &|n| format!("fn f(x: {}):\n    print(1)\nfn main():\n    print(1)\n", shape(n, "list[", "int", "]"))),
        ("blocks", &|n| format!("fn main():\n{}{}print(1)\n", (1..=n).map(|k| format!("{}if true:\n", " ".repeat(k))).collect::<String>(), " ".repeat(n + 1))),
    ] {
        let (code, err, _) = build_files("deep", &[("main.rus", &make(5900))]);
        assert_eq!((code, err.as_str()), (0, ""), "{name}");
        if name == "blocks" { continue } // 100000 lines, each longer than the one before
        for head in ["", "use autofix\n"] {
            let (code, err, _) = build_files("deep", &[("main.rus", &(head.to_string() + &make(100_000)))]);
            assert_eq!(code, 1, "{name}: {err}");
            assert!(err.starts_with("main.rus:") && err.ends_with(": error: nested too deeply (more than 6000 levels)\n"), "{name}: {err}");
        }
    }
}

/// Calls of other languages' built-ins (never "fixed" to a function of a similar name), and `+` of text and another type, name the Ruster way after the usual error.
#[test]
fn beginner_hints() {
    for (body, want) in [
        ("print(len([1]))", "3:11: error: unknown function 'len' (write 'x.len()')"),
        ("print(str(1))", "3:11: error: unknown function 'str' (write 'x.to_str()')"),
        ("print(int(\"1\"))", "3:11: error: unknown function 'int' (write 'x.to_int()')"),
        ("let s = input()", "3:13: error: unknown function 'input' (write 'io.read_line()', with 'use io' at the top)"),
        ("for i in range(3):\n        print(i)", "3:14: error: unknown function 'range' (write 'for i in 0..n')"),
        ("for i in range(1, 3):\n        print(i)", "3:14: error: unknown function 'range' (write 'for i in 0..n')"),
        ("print(\"n = \" + 5)", "3:20: error: expected str, found int (use '.to_str()' to make it text)"),
        ("print(\"n = \" + 5.5 + \"!\")", "3:20: error: expected str, found float (use '.to_str()' to make it text)"),
        ("print(\"n = \" + true)", "3:20: error: expected str, found bool (use '.to_str()' to make it text)"),
        ("var s = \"n\"\n    s += 5", "4:10: error: expected str, found int (use '.to_str()' to make it text)"),
        ("[\"b\"].sort_by(fn(a: str, b: str): return a < b)", "3:19: error: sort_by needs a function with a bool result (write 'fn(a: str, b: str) -> bool: ...')"),
        ("match 5:\n        1: print(1)\n        else: print(2)", "5:9: error: expected a name, found `else` (write '_:' for all other values)"),
        // no hint: nothing to convert, or another operator
        ("print(\"n = \" + [5])", "3:20: error: expected str, found list[int] (use '.to_str()' to make it text)"),
        ("print(\"5\" == 5)", "3:18: error: expected str, found int"),
        ("print(5 + \"a\")", "3:15: error: expected int, found str"),
        // the usual suggestion stays
        ("let lens = fn(): print(1)\n    len()", "4:5: error: unknown function 'len' (did you mean 'lens'?) (write 'x.len()')"),
    ] {
        for head in ["use fs", "use autofix"] {
            let src = format!("{head}\nfn main():\n    {body}\n");
            let (code, err, _) = build_files("hints", &[("main.rus", &src)]);
            assert_eq!((code, err), (1, format!("main.rus:{want}\n")), "{src}");
        }
    }
    // a declared `len` is just a function
    let (code, err, _) = build_files("hints", &[("main.rus", "fn len(x: int) -> int:\n    return x\nfn main():\n    print(len(1))\n")]);
    assert_eq!((code, err.as_str()), (0, ""));
}

/// Typos whose fix could change what the program does are errors with a suggestion, also with `use autofix`.
#[test]
fn unsafe_fixes_are_only_suggested() {
    for (body, want) in [
        // trims one end only; returns a new list; undoes
        ("print(\" a\".triml())", "3:11: error: no method 'triml' on str (did you mean 'trim'?)"),
        ("[2, 1].revert()", "3:5: error: no method 'revert' on list[int] (did you mean 'reverse'?)"),
        // a forgotten `let`: the fix would overwrite `names`
        ("var names = [\"x\"]\n    name = [\"n\"]\n    name.push(\"q\")", "4:5: error: unknown name 'name' (did you mean 'names'?)"),
        // the closest variable is a `let`
        ("let count = 5\n    var counts = 1\n    cuont = 9", "5:5: error: unknown name 'cuont' (did you mean 'count'?)"),
        // the digits differ; a one-letter name
        ("let w = [1]\n    let w1 = w\n    print(w2.len())", "5:11: error: unknown name 'w2' (did you mean 'w' or 'w1'?)"),
        ("let root = [1]\n    print(root2.len())", "4:11: error: unknown name 'root2' (did you mean 'root'?)"),
        ("let j = 1\n    print(jj)", "4:11: error: unknown name 'jj' (did you mean 'j'?)"),
        // undeclared variables that look like literals
        ("while tree: break", "3:11: error: unknown name 'tree' (did you mean 'true'?)"),
        ("let x: int? = one", "3:19: error: unknown name 'one' (did you mean 'none'?)"),
        // words with another meaning
        ("print(true xor true)", "3:16: error: expected `)`, found `xor` (did you mean 'or'?)"),
        ("print(true nand true)", "3:16: error: expected `)`, found `nand` (did you mean 'and'?)"),
        ("print([1].top())", "3:11: error: no method 'top' on list[int] (did you mean 'pop'?)"),
        ("print(\"abc\".substr(1, 1))", "3:11: error: no method 'substr' on str (did you mean 'slice'?)"),
        ("eprintln(\"x\")", "3:5: error: unknown function 'eprintln' (did you mean 'print'?)"),
        ("retry", "3:5: error: unknown name 'retry' (did you mean 'return'?)"),
        // `main` is no function to call
        ("min()", "3:5: error: expected 2 arguments, found 0"),
        ("mian()", "3:5: error: unknown function 'mian'"),
    ] {
        for head in ["# plain", "use autofix"] {
            let src = format!("{head}\nfn main():\n    {body}\n");
            let (code, mut err, _) = build_files("unsafe", &[("main.rus", &src)]);
            if head == "use autofix" { err = err.replace("ambiguous typo 'w2': could be 'w' or 'w1'", "unknown name 'w2' (did you mean 'w' or 'w1'?)"); }
            assert_eq!((code, err), (1, format!("main.rus:{want}\n")), "{src}");
        }
    }
    for head in ["", "use autofix\n"] {
        for (src, want) in [
            ("fn mian():\n    print(1)\n", " (did you mean 'main' instead of 'mian'?)"),
            ("fn mian(n: int):\n    print(n)\n", ""),
            ("fn mian():\n    print(1)\nfn mainn():\n    print(1)\n", ""),
        ] {
            let (code, err, _) = build_files("mian", &[("main.rus", &format!("{head}{src}"))]);
            assert_eq!((code, err), (1, format!("main.rus:1:1: error: missing fn main{want}\n")), "{src}");
        }
    }
}

/// Without autofix a word that looks like a keyword does not hide an earlier error, and its own error keeps the hint.
#[test]
fn keyword_hints_wait_for_earlier_errors() {
    for (body, want) in [
        ("let x: int = \"s\"\n    print(x)\n    braek", "2:18: error: expected int, found str"),
        ("braek\n    let x: int = \"s\"", "2:5: error: unknown name 'braek' (did you mean 'break'?)"),
        ("print(cuont)\n    retrun\n    braek", "2:11: error: unknown name 'cuont'"),
        ("let ok1 = true\n    if nto (ok1): print(1)", "3:8: error: unknown function 'nto' (did you mean 'not'?)"),
    ] {
        let (code, err, _) = build_files("hint_order", &[("main.rus", &format!("fn main():\n    {body}\n"))]);
        assert_eq!((code, err), (1, format!("main.rus:{want}\n")), "{body}");
    }
    // each file has its own hint
    let files = [("main.rus", "use other\nfn main():\n    print(other.f())\n"), ("other.rus", "fn f() -> int:\n    braek\n    return 1\n")];
    assert_eq!(build_files("hint_order", &files).1, "other.rus:2:5: error: unknown name 'braek' (did you mean 'break'?)\n");
    // with autofix a blocked word waits too, and later words are fixed
    let src = "use autofix\nfn main():\n    let x: int = \"s\"\n    retry\n    while true: braek\n";
    assert_eq!(build_files("hint_order", &[("main.rus", src)]).1, "main.rus:5:17: fixed 'braek' -> 'break'\nmain.rus:3:18: error: expected int, found str\n");
}

/// `print` of several values from many threads: every line arrives whole.
#[test]
fn printed_values_of_many_threads_stay_on_their_line() {
    let src = "fn work(id: int):\n    for i in 0..200:\n        print(\"thread\", id, \"line\", i, i.to_float() / 2.0, true)\n\nfn main():\n    let ts: list[thread] = []\n    for id in 0..8:\n        ts.push(spawn(fn(): work(id)))\n    for t in ts:\n        t.join()\n";
    let dir = temp_project("print_threads", &[("main.rus", src)]);
    let (code, out, err) = run_program(&dir.join("main.rus"), "");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((code, err.as_str()), (0, ""));
    let mut got: Vec<&str> = out.lines().collect();
    let mut want: Vec<String> = (0..8).flat_map(|t| (0..200).map(move |i| format!("thread {t} line {i} {:?} true", i as f64 / 2.0))).collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
}

/// New everyday names: offered where they fit, fixed only when the word means the same.
#[test]
fn everyday_names_in_the_typo_fixer() {
    // (statement, error without autofix, word -> fix or "" if it stays an error with autofix)
    for (body, want, to) in [
        ("print(mni(1, 2))", "3:11: error: unknown function 'mni' (did you mean 'min'?)", "min"),
        ("print(asb(-1))", "3:11: error: unknown function 'asb' (did you mean 'abs'?)", "abs"),
        // functions you may have forgotten to write
        ("print(mid(1, 2))", "3:11: error: unknown function 'mid' (did you mean 'min'?)", ""),
        ("print(tax(1, 2))", "3:11: error: unknown function 'tax' (did you mean 'max'?)", ""),
        ("print(fabs(1.5))", "3:11: error: unknown function 'fabs' (did you mean 'abs'?)", ""),
        ("print(mx(1))", "3:11: error: unknown function 'mx'", ""), // not with one value
        ("let mins = 5\n    print(min)", "4:11: error: unknown name 'min' (did you mean 'mins'?)", ""),
        // aliases with the same meaning
        ("print(\" a \".strip())", "3:11: error: no method 'strip' on str (did you mean 'trim'?)", "trim"),
        ("print(\"a\".startswith(\"a\"))", "3:11: error: no method 'startswith' on str (did you mean 'starts_with'?)", "starts_with"),
        ("print(\"a\".endsWith(\"a\"))", "3:11: error: no method 'endsWith' on str (did you mean 'ends_with'?)", "ends_with"),
        ("print(\"a\".toUpperCase())", "3:11: error: no method 'toUpperCase' on str (did you mean 'upper'?)", "upper"),
        ("print(\"a\".to_lower())", "3:11: error: no method 'to_lower' on str (did you mean 'lower'?)", "lower"),
        ("print(\"a\".replaceAll(\"a\", \"b\"))", "3:11: error: no method 'replaceAll' on str (did you mean 'replace'?)", "replace"),
        ("print(\"1\".to_f().unwrap())", "3:11: error: no method 'to_f' on str (did you mean 'to_float'?)", "to_float"),
        ("print(\"1\".parse_float().unwrap())", "3:11: error: no method 'parse_float' on str (did you mean 'to_float'?)", "to_float"),
        ("let xs = [2, 1]\n    xs.srot()", "4:5: error: no method 'srot' on list[int] (did you mean 'sort'?)", "sort"),
        ("let xs = [2, 1]\n    xs.revers()", "4:5: error: no method 'revers' on list[int] (did you mean 'reverse'?)", "reverse"),
        ("let xs = [2, 1]\n    xs.isnert(0, 3)", "4:5: error: no method 'isnert' on list[int] (did you mean 'insert'?)", "insert"),
        ("let xs = [2, 1]\n    xs.remvoe(0)", "4:5: error: no method 'remvoe' on list[int] (did you mean 'remove'?)", "remove"),
        ("let m = {1: 2}\n    m.delete(1)", "4:5: error: no method 'delete' on map[int, int] (did you mean 'remove'?)", "remove"),
        // near, but something else: one end only, a question, a new list, room for more, by value
        ("print(\" a \".lstrip())", "3:11: error: no method 'lstrip' on str (did you mean 'trim'?)", ""),
        ("print(\" a \".rtrim())", "3:11: error: no method 'rtrim' on str (did you mean 'trim'?)", ""),
        ("print(\"a\".isupper())", "3:11: error: no method 'isupper' on str (did you mean 'upper'?)", ""),
        ("print(\"a\".islower())", "3:11: error: no method 'islower' on str (did you mean 'lower'?)", ""),
        ("print(\"a\".is_upper())", "3:11: error: no method 'is_upper' on str (did you mean 'upper'?)", ""),
        ("print(\"a\".isLowerCase())", "3:11: error: no method 'isLowerCase' on str (did you mean 'lower'?)", ""),
        ("printf(\"%d\", 5)", "3:5: error: unknown function 'printf' (did you mean 'print'?)", ""),
        ("let xs = [2, 1]\n    xs.sorted()", "4:5: error: no method 'sorted' on list[int] (did you mean 'sort'?)", ""),
        ("let xs = [2, 1]\n    xs.reversed()", "4:5: error: no method 'reversed' on list[int] (did you mean 'reverse'?)", ""),
        ("let xs = [2, 1]\n    xs.reserve()", "4:5: error: no method 'reserve' on list[int] (did you mean 'reverse'?)", ""),
        ("let xs = [2, 1]\n    xs.delete(1)", "4:5: error: no method 'delete' on list[int] (did you mean 'remove'?)", ""),
        ("let xs = [2, 1]\n    xs.del(1)", "4:5: error: no method 'del' on list[int] (did you mean 'remove'?)", ""),
        // functions of Python that are methods here
        ("print(float(\"1\"))", "3:11: error: unknown function 'float' (write 'x.to_float()')", ""),
        ("let xs = sorted([2, 1])", "3:14: error: unknown function 'sorted' (write 'xs.sort()', which sorts the list itself)", ""),
        ("let xs = reversed([2, 1])", "3:14: error: unknown function 'reversed' (write 'xs.reverse()', which turns the list itself around)", ""),
    ] {
        let build = |head: &str| build_files("everyday", &[("main.rus", &format!("{head}\nfn main():\n    {body}\n"))]);
        let (code, err, _) = build("# plain");
        assert_eq!((code, err), (1, format!("main.rus:{want}\n")), "{body}");
        let (code, err, _) = build("use autofix");
        if to.is_empty() {
            assert_eq!((code, err), (1, format!("main.rus:{want}\n")), "{body}");
        } else {
            assert!(code == 0 && err.ends_with(&format!("' -> '{to}'\n")) && err.lines().count() == 1, "{body}: {err}");
        }
    }
    // a function of the program keeps its name, and a typo of it is no typo of a built-in one
    let src = "use autofix\nfn mix(a: int, b: int) -> int:\n    return a + b\nfn main():\n    print(mix(1, 2), mixx(1, 2))\n";
    let (code, err, _) = build_files("everyday", &[("main.rus", src)]);
    assert_eq!((code, err.as_str()), (0, "main.rus:5:22: fixed 'mixx' -> 'mix'\n"));
    // typos of a program's own min, max and abs are typos like any other
    let src = "use autofix\nstruct R:\n    max: int\n    abs: int\nfn min(a: int, b: int) -> int:\n    return a + b\nfn main():\n    let max = fn(a: int, b: int) -> int: return a\n    print(maxx(1, 2))\n    print(minn(1, 2))\n    print(R(max: 1, abss: 2).mx)\n    let abs = 3\n    print(ab)\n";
    let (code, err, _) = build_files("everyday", &[("main.rus", src)]);
    let fixes = [("9:11", "maxx", "max"), ("10:11", "minn", "min"), ("11:21", "abss", "abs"), ("11:30", "mx", "max"), ("13:11", "ab", "abs")];
    assert_eq!((code, err), (0, fixes.map(|(at, from, to)| format!("main.rus:{at}: fixed '{from}' -> '{to}'\n")).concat()));
}

/// Runs `main.rus` of `files` with --leak-check: stdout, or the compile error.
fn project_output(tag: &str, entry: &str, files: &[(&str, &str)]) -> Result<String, String> {
    let dir = temp_project(tag, files);
    let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["run", entry, "--leak-check"]).current_dir(&dir).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let (out, err) = (String::from_utf8(r.stdout).unwrap(), String::from_utf8(r.stderr).unwrap());
    if r.status.code() == Some(0) && err.is_empty() { Ok(out) } else { Err(err) }
}

/// A file `time.rus` in the folder is what `use time` means, as before there was a std module of that name; the entry
/// file itself is not, and `fs`, `io` and `ui` are always the std modules.
#[test]
fn files_named_like_new_std_modules() {
    let own = ("time.rus", "fn now() -> str:\n    return \"mine\"\n\nfn main():\n    print(now())\n");
    let main = "use time\n\nfn main():\n    print(time.now())\n";
    assert_eq!(project_output("ownmod", "main.rus", &[("main.rus", main), own]).as_deref(), Ok("mine\n"));
    // the std functions are not mixed in, and the error says why
    let ticks = "use time\n\nfn main():\n    print(time.ticks())\n";
    assert_eq!(project_output("ownmod2", "main.rus", &[("main.rus", ticks), own]).unwrap_err(),
        "main.rus:4:11: error: unknown function 'time.ticks' (this is the file time.rus; rename it to use the std module)\n");
    let fixed = format!("use autofix\n{ticks}");
    assert_eq!(project_output("ownmod3", "main.rus", &[("main.rus", &fixed), own]).unwrap_err(),
        "main.rus:5:11: error: unknown function 'time.ticks' (this is the file time.rus; rename it to use the std module)\n");
    // a program saved as time.rus may use the std module
    let this = "use time\n\nfn main():\n    print(time.now() > 1.0)\n";
    assert_eq!(project_output("ownmod4", "time.rus", &[("time.rus", this)]).as_deref(), Ok("true\n"));
    // a file with only types counts
    let types = ("time.rus", "struct Span:\n    ms: int\n");
    let span = "use time\n\nfn main():\n    let s = time.Span(ms: 3)\n    print(s.ms)\n";
    assert_eq!(project_output("ownmod5", "main.rus", &[("main.rus", span), types]).as_deref(), Ok("3\n"));
    // a file next to the program that it does not `use` changes nothing
    let plain = "fn main():\n    let time = \"t\"\n    print(time.len())\n";
    assert_eq!(project_output("ownmod6", "main.rus", &[("main.rus", plain), own]).as_deref(), Ok("1\n"));
}

/// Names of the std modules and their functions are suggested and fixed.
#[test]
fn std_module_typos() {
    let fix = |tag: &str, src: &str| project_output(tag, "main.rus", &[("main.rus", src)]).unwrap_err();
    assert_eq!(fix("stdtypo1", "use autofix\nuse tmie\nfn main():\n    time.slepe(1)\n"),
        "main.rus:2:5: fixed 'tmie' -> 'time'\nmain.rus:4:5: fixed 'time.slepe' -> 'time.sleep'\n");
    assert_eq!(fix("stdtypo2", "use time\nfn main():\n    print(time.tick())\n"),
        "main.rus:3:11: error: unknown function 'time.tick' (did you mean 'time.ticks'?)\n");
    // not a use of the std module: the variable is meant
    assert_eq!(fix("stdtypo3", "fn main():\n    let times = [1]\n    print(time.len())\n"),
        "main.rus:3:11: error: unknown name 'time' (did you mean 'times'?)\n");
}

/// Without `random.seed` every run draws other numbers.
#[test]
fn unseeded_random_differs_between_runs() {
    let src = "use random\n\nfn main():\n    print(random.int(-9223372036854775808, 9223372036854775807))\n    print(random.float())\n";
    let runs = ["rnd1", "rnd2"].map(|tag| project_output(tag, "main.rus", &[("main.rus", src)]).unwrap());
    let (a, b): (Vec<&str>, Vec<&str>) = (runs[0].lines().collect(), runs[1].lines().collect());
    assert!(a.len() == 2 && b.len() == 2 && a[0] != b[0] && a[1] != b[1], "{runs:?}");
}

/// `os.args`, `os.env` and `os.exit`, through `ruster run x.rus -- ...`, static and with threads.
#[test]
fn args_env_and_exit_code() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/winpack/args.rus")).unwrap();
    // a string kept alive, so an exit that ran the leak check would report it
    let in_thread = src.replace("fn main():\n", "fn main():\n    let t = spawn(show)\n    t.join()\n    print(\"not reached\")\n\nfn show():\n    let kept = \"a\" + os.args().len().to_str()\n")
        .replace("os.exit(7)", "os.exit(7)\n    print(kept)");
    let dir = temp_project("osargs", &[("args.rus", &src), ("thread.rus", &in_thread)]);
    let args = ["a", "b c", "", "--leak-check", "-o", "--", "\"q\\\"", "zażółć"];
    let shown: String = args.iter().map(|a| format!("[{a}]\n")).collect();
    for file in ["args.rus", "thread.rus"] {
        let run = |env: &[(&str, &str)], args: &[&str]| {
            let mut c = Command::new(env!("CARGO_BIN_EXE_ruster"));
            c.args(["run", file, "--leak-check"]).args(args).current_dir(&dir).env_remove("RUSTER_TEST").envs(env.iter().copied());
            let r = c.output().unwrap();
            (r.status.code(), String::from_utf8(r.stdout).unwrap(), String::from_utf8(r.stderr).unwrap())
        };
        let env = [("RUSTER_TEST", "x=1 żółw"), ("RUSTER_TEST_2", "no"), ("RUSTER_EMPTY", "")];
        assert_eq!(run(&env, &[&["--"], &args[..]].concat()), (Some(7), format!("{shown}RUSTER_TEST=x=1 żółw\n0\n"), String::new()), "{file}");
        assert_eq!(run(&[], &[]), (Some(7), "RUSTER_TEST is not set\nRUSTER_EMPTY is not set\n".into(), String::new()), "{file}");
    }
    let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["build", "args.rus", "--", "a"]).current_dir(&dir).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(r.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&r.stderr).starts_with("usage: "));
}

/// The exit code is the low 8 bits on every system.
#[test]
fn exit_codes() {
    let dir = temp_project("exitcodes", &[]);
    for (code, want) in [("0", 0), ("3", 3), ("255", 255), ("256", 0), ("-1", 255)] {
        std::fs::write(dir.join("main.rus"), format!("use os\n\nfn main():\n    let x = [1]\n    os.exit({code})\n    print(x)\n").replace("print(x)", "print(x.len())")).unwrap();
        let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["run", "main.rus", "--leak-check"]).current_dir(&dir).output().unwrap();
        assert_eq!((r.status.code(), r.stdout.len(), r.stderr.len()), (Some(want), 0, 0), "{code}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `os` was fixed to `fs` before it was a module.
#[test]
fn use_os_is_not_a_typo() {
    let src = "use autofix\nuse os\n\nfn main():\n    print(os.args().len())\n";
    assert_eq!(project_output("useos", "main.rus", &[("main.rus", src)]).as_deref(), Ok("0\n"));
}

/// `fs.list` of an empty folder, of one that needs several system calls, and of ones that cannot be read; no folder stays open.
#[test]
fn list_folders() {
    let src = "use fs\nuse os\n\nfn count(p: str) -> int:\n    match fs.list(p):\n        ok v: return v.len()\n        err e: print(e.message)\n    return -1\n\nfn main():\n    let open = count(\"/proc/self/fd\")\n    let dir = os.args()[0]\n    print(count(dir + \"/empty\"))\n    print(fs.list(dir + \"/full/\").unwrap().join(\"/\"))\n    print(count(dir + \"/full/f1\"), count(\"/proc/none\"), count(\"/proc/self/fd\") == open)\n";
    let dir = temp_project("list_folders", &[("main.rus", src)]);
    for d in ["empty", "full", "full/sub"] { std::fs::create_dir(dir.join(d)).unwrap(); }
    let mut want: Vec<String> = (0..2000).map(|i| format!("f{i}")).chain([".hidden".into(), "ż".into(), "x".repeat(255)]).collect();
    for n in &want { std::fs::write(dir.join("full").join(n), "").unwrap(); }
    want.push("sub".into());
    want.sort();
    for threads in ["", "\nfn unused(t: thread):\n    t.join()\n"] {
        std::fs::write(dir.join("main.rus"), format!("{src}{threads}")).unwrap();
        let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["run", "main.rus", "--leak-check", "--", "."]).current_dir(&dir).output().unwrap();
        let out = format!("0\n{}\n./full/f1: not a directory\n/proc/none: file not found\n-1 -1 true\n", want.join("/"));
        assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stderr).as_ref()), (Some(0), ""));
        assert!(String::from_utf8_lossy(&r.stdout) == out, "{}", String::from_utf8_lossy(&r.stdout));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The guides in docs/ai: their code blocks are compiled and run, so that they cannot go stale unnoticed.
///
/// The comment `<!-- check: KIND -->` right before a `ruster` block says what it is:
/// - without one: a whole program. An `input` block after it is its stdin, an `output` block what it prints; without one,
///   it prints the texts of its comments `# -> text`, in this order.
/// - `body`: like that, but the lines go into `main`; `use`, `struct`, `enum` and `fn` at the left edge stay outside.
/// - `values`: like `body`, with lines `expression  # -> what print shows`, or `# -> panic: message`.
/// - `errors`: like `body`; every line (with the indented ones below it) that has `# error: message` is compiled alone, after
///   those without one. With `# fix: line` after the message it must compile with that line instead.
/// - `wrong`: a whole program with one line that ends in `# error: message`, `# panic: message` or `# leak`.
/// - `file NAME`: a file next to the program of the following block.
/// - `window`: a program with `win.run()`; the test closes the window after its first paint.
/// - `pending`: uses something this compiler does not have yet; not checked.
///
/// Messages must match exactly and at the right line. Other languages than those in `PLAIN` are an error.
mod ai_guides {
    use ruster::types::{Type, UiKind};
    use std::path::Path;
    use std::process::{Command, Stdio};

    const PLAIN: [&str; 6] = ["text", "sh", "python", "rust", "md", "asm"];

    fn guide(name: &str) -> String {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/ai").join(name)).unwrap()
    }

    struct Block { kind: String, line: usize, code: String, input: String, output: String }

    fn blocks(text: &str) -> Vec<Block> {
        let (mut v, mut kind): (Vec<Block>, _) = (vec![], None);
        let mut lines = text.lines().enumerate();
        while let Some((n, l)) = lines.next() {
            if let Some(k) = l.strip_prefix("<!-- check: ") {
                kind = Some(k.strip_suffix(" -->").unwrap_or_else(|| panic!("line {}: {l}", n + 1)).to_string());
                continue;
            }
            let Some(lang) = l.strip_prefix("```") else {
                assert!(kind.is_none(), "line {}: no block after the check comment", n + 1);
                continue;
            };
            let code: String = lines.by_ref().map(|(_, l)| l).take_while(|l| *l != "```").map(|l| format!("{l}\n")).collect();
            match lang {
                "ruster" => v.push(Block { kind: kind.take().unwrap_or_default(), line: n + 1, code, input: String::new(), output: String::new() }),
                "input" => v.last_mut().unwrap().input = code,
                "output" => v.last_mut().unwrap().output = code,
                _ => assert!(PLAIN.contains(&lang) && kind.is_none(), "line {}: ```{lang}", n + 1),
            }
        }
        v
    }

    /// A program with the statements `lines` in `main`: its text, and per line where it went.
    fn wrap(lines: &[&str]) -> (String, Vec<usize>) {
        let item = |l: &str| ["use ", "struct ", "enum ", "fn "].iter().any(|k| l.starts_with(k));
        let (mut top, mut outside) = (false, vec![]);
        for l in lines {
            if !l.starts_with(' ') && !l.is_empty() { top = item(l); }
            outside.push(top);
        }
        let head = outside.iter().filter(|o| **o).count();
        let (mut a, mut b, mut at) = (String::new(), "fn main():\n".to_string(), vec![]);
        for (l, o) in lines.iter().zip(&outside) {
            if *o { a += &format!("{l}\n"); at.push(a.lines().count()); } else { b += &format!("    {l}\n"); at.push(head + b.lines().count()); }
        }
        (a + &b, at)
    }

    /// (exit code, stdout, stderr) of `main.rus` with the content `src`, run with --leak-check in a folder with `files`.
    fn run(src: &str, input: &str, files: &[(String, String)]) -> (i32, String, String) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (n.as_str(), t.as_str())).chain([("main.rus", src), ("__in", input)]).collect();
        let dir = super::temp_project(&format!("guide{}", N.fetch_add(1, Ordering::SeqCst)), &files);
        let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["run", "main.rus", "--leak-check"]).current_dir(&dir)
            .stdin(std::fs::File::open(dir.join("__in")).unwrap()).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        (r.status.code().unwrap_or(-1), String::from_utf8(r.stdout).unwrap(), String::from_utf8(r.stderr).unwrap())
    }

    /// `src` must fail at line `line` as `comment` (`error: m`, `panic: m` or `leak`) says.
    fn must_fail(src: &str, line: usize, comment: &str, files: &[(String, String)], at: &str) {
        let (code, _, err) = run(src, "", files);
        let first = err.lines().next().unwrap_or_default();
        let ok = match comment.split_once(": ") {
            Some(("error", m)) => code == 1 && first.starts_with(&format!("main.rus:{line}:")) && first.split_once(" error: ").is_some_and(|(_, e)| e == m),
            Some(("panic", m)) => code == 101 && (first == format!("panic at main.rus:{line}: {m}") || first == format!("panic: {m}")),
            _ => comment == "leak" && code == 102 && first.starts_with("leak: "),
        };
        assert!(ok, "{at}: line {line} should give `{comment}`, but exit code {code} and:\n{err}\n{src}");
    }

    fn check(b: &Block, files: &[(String, String)], at: &str) {
        let same = |src: &str, want: &str| {
            let (code, out, err) = run(src, &b.input, files);
            assert_eq!((code, err.as_str()), (0, ""), "{at}\n{src}");
            assert_eq!(out, want, "{at}\n{src}");
        };
        let lines: Vec<&str> = b.code.lines().collect();
        match b.kind.as_str() {
            "" | "body" => {
                let said: String = lines.iter().filter_map(|l| l.split_once("# -> ")).map(|(_, r)| format!("{r}\n")).collect();
                let src = if b.kind.is_empty() { b.code.clone() } else { wrap(&lines).0 };
                same(&src, if b.output.is_empty() { &said } else { &b.output });
            }
            "values" => {
                let (mut good, mut want): (Vec<String>, _) = (vec![], String::new());
                for l in lines {
                    let Some((e, r)) = l.split_once("  # -> ") else { good.push(l.into()); continue };
                    let e = e.trim_end();
                    if r.starts_with("panic: ") {
                        let src: Vec<&str> = good.iter().map(String::as_str).filter(|l| !l.starts_with("print(")).chain([e]).collect();
                        let (src, at_line) = wrap(&src);
                        must_fail(&src, *at_line.last().unwrap(), r, files, at);
                        continue;
                    }
                    want += &format!("{r}\n");
                    good.push(format!("print({e})"));
                }
                same(&wrap(&good.iter().map(String::as_str).collect::<Vec<_>>()).0, &want);
            }
            "errors" => {
                let mut good: Vec<&str> = vec![];
                let starts: Vec<usize> = (0..lines.len()).filter(|&i| !lines[i].starts_with(' ')).chain([lines.len()]).collect();
                for part in starts.windows(2).map(|w| &lines[w[0]..w[1]]) {
                    let Some((k, l, m)) = part.iter().enumerate().find_map(|(k, l)| l.split_once("  # error: ").map(|(l, m)| (k, l, m))) else {
                        good.extend(part);
                        continue;
                    };
                    let (m, fix) = m.split_once("  # fix: ").map_or((m, None), |(m, f)| (m, Some(f)));
                    let (src, at_line) = wrap(&[&good, part].concat());
                    must_fail(&src, at_line[good.len() + k], &format!("error: {m}"), files, at);
                    if let Some(f) = fix {
                        let fixed = format!("{}{f}", &l[..l.len() - l.trim_start().len()]);
                        let mut part = part.to_vec();
                        part[k] = &fixed;
                        let src = wrap(&[&good[..], &part].concat()).0;
                        let (code, _, err) = run(&src, "", files);
                        assert_eq!((code, err.as_str()), (0, ""), "{at}: the fix\n{src}");
                    }
                }
            }
            "wrong" => {
                let (n, c) = lines.iter().enumerate()
                    .find_map(|(n, l)| ["  # error: ", "  # panic: ", "  # leak"].iter().find_map(|c| l.find(c).map(|i| (n + 1, &l[i + 4..]))))
                    .unwrap_or_else(|| panic!("{at}: no `# error:`, `# panic:` or `# leak`"));
                must_fail(&b.code, n, c, files, at);
            }
            k => panic!("{at}: unknown kind `{k}`"),
        }
    }

    #[test]
    fn blocks_do_what_the_guide_says() {
        let (mut jobs, mut windows, mut files) = (vec![], vec![], vec![]);
        let blocks = blocks(&guide("writing-ruster.md"));
        for b in &blocks {
            let at = format!("docs/ai/writing-ruster.md:{}", b.line);
            match (b.kind.strip_prefix("file "), b.kind.as_str()) {
                (Some(n), _) => files.push((n.to_string(), b.code.clone())),
                (_, "pending") => {}
                (_, "window") => windows.push((at, &b.code)),
                _ => jobs.push((b, std::mem::take(&mut files), at)),
            }
        }
        // every wrong block is reported, not only the first
        let bad: usize = std::thread::scope(|s| {
            let part = |k| jobs.iter().skip(k).step_by(4).filter(|(b, files, at)| std::panic::catch_unwind(|| check(b, files, at)).is_err()).count();
            let threads: Vec<_> = (0..4).map(|k| s.spawn(move || part(k))).collect();
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(bad, 0, "blocks that do not do what the guide says");
        // All windows on one virtual screen, whose number no parallel `xvfb-run -a` takes.
        let dir = super::temp_project("guide_windows", &[]);
        for (i, (at, code)) in windows.iter().enumerate() {
            let run = code.lines().find(|l| l.trim_end().ends_with(".run()") || l.contains(".run() ")).unwrap_or_else(|| panic!("{at}: no win.run()"));
            let win = run.trim().split('.').next().unwrap();
            let closing = format!("    let last_ = {win}.canvas()\n    last_.on_draw(fn(): {win}.close())\n{run}");
            std::fs::write(dir.join("w.rus"), code.replace(run, &closing)).unwrap();
            let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(["build", "w.rus", "--leak-check", "-o", &format!("w{i}")]).current_dir(&dir).output().unwrap();
            assert!(r.status.success(), "{at}: {}", String::from_utf8_lossy(&r.stderr));
        }
        let script = format!("for i in $(seq 0 {}); do timeout 20 ./w$i 2>&1 >/dev/null; echo \"$i $?\"; done >result.txt", windows.len() - 1);
        Command::new("xvfb-run").args(["-n", &(10000 + std::process::id() % 40000).to_string(), "sh", "-c", &script])
            .current_dir(&dir).stdin(Stdio::null()).output().unwrap();
        let got = std::fs::read_to_string(dir.join("result.txt")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let want: String = (0..windows.len()).map(|i| format!("{i} 0\n")).collect();
        assert_eq!(got, want, "window programs: {:?}", windows.iter().map(|w| &w.0).collect::<Vec<_>>());
    }

    fn show(t: &Type) -> String {
        match t {
            Type::List(e) => format!("list[{}]", show(e)),
            Type::Option(e) => format!("{}?", show(e)),
            Type::Result(e) if **e == Type::Void => "!".into(),
            Type::Result(e) => format!("{}!", show(e)),
            Type::Ui(k) => ruster::ui::type_name(*k).into(),
            Type::Fn(ps, r) => format!("fn{}", signature(ps, r)),
            Type::Int | Type::Float | Type::Bool | Type::Str => format!("{t:?}").to_lowercase(),
            t => panic!("write how the guide shows {t:?}"),
        }
    }

    fn signature(ps: &[Type], r: &Type) -> String {
        let ps: Vec<String> = ps.iter().map(show).collect();
        format!("({}){}", ps.join(", "), if *r == Type::Void { String::new() } else { format!(" -> {}", show(r)) })
    }

    /// Every keyword, built-in, method and module function is in the guide; those of modules with their exact signature.
    #[test]
    fn every_name_is_documented() {
        let text = guide("writing-ruster.md");
        // `fs.write(path: str, text: str) -> !` without the names of the parameters
        let mut bare = String::new();
        for l in text.lines() {
            let mut parts = l.split(": ").peekable();
            while let Some(p) = parts.next() {
                let word = p.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
                let param = parts.peek().is_some() && word.len() < p.len() && (word.ends_with('(') || word.ends_with(", "));
                bare += if param { word } else { p };
                if parts.peek().is_some() && !param { bare += ": " }
            }
            bare.push('\n');
        }
        // `f(int)` alone, not as the start of `f(int) -> str`
        let has = |s: &str, sig: &str| s.match_indices(sig).any(|(i, _)| {
            !s[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') && !s[i + sig.len()..].starts_with(" ->") && !s[i + sig.len()..].starts_with(['?', '!'])
        });
        for k in ruster::lexer::KEYWORDS { assert!(text.contains(&format!("`{k}`")), "keyword {k}"); }
        for (n, _) in ruster::types::NUMBER_FNS { assert!(text.contains(&format!("`{n}(")), "{n}"); }
        for f in ruster::fs::FNS.iter().chain(ruster::sys::FNS).chain(ruster::ui::FNS) {
            let (ps, r) = ruster::fs::signature(f).or_else(|| ruster::sys::signature(f)).or_else(|| ruster::ui::signature(f)).unwrap();
            let sig = format!("{f}{}", signature(&ps, &r));
            assert!(has(&bare, &sig), "`{sig}` is not in the guide");
        }
        // The methods of the other types, from the list behind the "did you mean" texts
        let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/types.rs")).unwrap();
        let list = src.split_once("\nfn methods(").unwrap().1.split_once("\n}").unwrap().0;
        for m in list.split('"').skip(1).step_by(2) { assert!(text.contains(&format!("`{m}(")), "method {m}"); }
        use UiKind::*;
        for k in [Window, TextBox, Button, Canvas, Box, Label, Input, CheckBox, ListBox, DropDown, Menu, Timer, Image] {
            let name = format!("`{}`", ruster::ui::type_name(k));
            let rows: String = bare.lines().filter(|l| l.starts_with("| `ui.") && l[2..].split(" | ").next().unwrap().contains(&name)).collect();
            for m in ruster::ui::METHODS {
                let Some((ps, r, _)) = ruster::ui::method(k, m) else { continue };
                let sig = format!("{m}{}", signature(&ps, &r));
                assert!(has(&rows, &sig), "`{sig}` of {name} is not in the guide");
            }
        }
    }

    /// `file.rs::name` in the guides names something that is in that file.
    #[test]
    fn named_code_exists() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        for (n, l) in guide("working-on-ruster.md").lines().enumerate() {
            for (i, _) in l.match_indices(".rs::") {
                let file = l[..i].rsplit(|c| !word(c)).next().unwrap();
                let name: String = l[i + 5..].chars().take_while(|c| word(*c)).collect();
                let src = ["src", "tests"].iter().find_map(|d| std::fs::read_to_string(root.join(d).join(format!("{file}.rs"))).ok());
                let src = src.unwrap_or_else(|| panic!("line {}: no file {file}.rs", n + 1));
                assert!(!name.is_empty() && src.split(|c| !word(c)).any(|w| w == name), "line {}: no `{name}` in {file}.rs", n + 1);
            }
        }
    }
}

/// `ruster check` says what `build` says, writes nothing and runs nothing.
#[test]
fn check_command() {
    let files = [
        ("good.rus", "use part\n\nfn main():\n    print(part.f(1))\n"),
        ("part.rus", "fn f(n: int) -> int:\n    return n + 1\n"),
        ("bad.rus", "fn main():\n    print(cuont)\n"),
        ("fixed.rus", "use autofix\n\nfn main():\n    println(\"hi\")\n"),
        ("fixed_bad.rus", "use autofix\n\nfn main():\n    println(\"hi\")\n    print(1 + \"a\")\n"),
    ];
    let dir = temp_project("check", &files);
    let run = |args: &[&str]| {
        let r = Command::new(env!("CARGO_BIN_EXE_ruster")).args(args).current_dir(&dir).output().unwrap();
        (r.status.code(), String::from_utf8(r.stdout).unwrap(), String::from_utf8(r.stderr).unwrap())
    };
    let fixed = "fixed.rus:4:5: fixed 'println' -> 'print'\n";
    assert_eq!(run(&["check", "good.rus"]), (Some(0), String::new(), String::new()));
    assert_eq!(run(&["check", "fixed.rus"]), (Some(0), String::new(), fixed.into()));
    for bad in ["bad.rus", "fixed_bad.rus", "none.rus"] {
        let r = run(&["check", bad]);
        assert_eq!((r.0, r.1.as_str()), (Some(1), ""), "{bad}");
        assert_eq!(r, run(&["build", bad]), "{bad}");
    }
    assert!(run(&["check", "bad.rus"]).2.starts_with("bad.rus:2:11: error: unknown name 'cuont'"));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), files.len(), "check wrote a file");
    for args in [&["check"][..], &["check", "good.rus", "-o", "x"], &["check", "good.rus", "--", "a"], &["check", "good.rus", "--leak-check"], &["check", "good.rus", "bad.rus"]] {
        let r = run(args);
        assert!(r.0 == Some(2) && r.2.starts_with("usage: "), "{args:?}: {r:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `x is y` of other languages means `==`: `is` must never become the operator `in`, only the `in` of a loop.
#[test]
fn is_does_not_become_in() {
    let src = "use autofix\nfn main():\n    let x = [1]\n    if 1 is x: print(1)\n";
    let (code, err, _) = build_files("is_in", &[("main.rus", src)]);
    assert_eq!((code, err.as_str()), (1, "main.rus:4:10: error: expected `:`, found `is`\n"));
    let src = "use autofix\nfn main():\n    for i in [1]: print(i is 1)\n";
    let (code, err, _) = build_files("is_in", &[("main.rus", src)]);
    assert!(code == 1 && !err.contains("fixed"), "{err}");
    let src = "use autofix\nfn main():\n    for f in [fn(s: str) -> bool: return s is \"abc\"]: print(f(\"a\"))\n";
    let (code, err, _) = build_files("is_in", &[("main.rus", src)]);
    assert!(code == 1 && !err.contains("fixed"), "{err}");
    let src = "use autofix\nfn main():\n    for i is [1]:\n        if i im [1]: print(i)\n";
    let (code, err, _) = build_files("is_in", &[("main.rus", src)]);
    assert_eq!((code, err.as_str()), (0, "main.rus:3:11: fixed 'is' -> 'in'\nmain.rus:4:14: fixed 'im' -> 'in'\n"));
}

/// `to_str` is on every value now: methods that make something else must not become it.
#[test]
fn other_conversions_do_not_become_to_str() {
    for m in ["to_set", "to_seq", "to_arr", "to_iter", "to_a"] {
        let src = format!("use autofix\nfn main():\n    print([1].{m}())\n");
        let (code, err, _) = build_files("to_str", &[("main.rus", &src)]);
        assert_eq!((code, err), (1, format!("main.rus:3:11: error: no method '{m}' on list[int] (did you mean 'to_str'?)\n")));
    }
    for m in ["to_s", "str", "to_srt", "tostr", "to_string", "toString", "to_strign"] {
        let src = format!("use autofix\nfn main():\n    print([1].{m}())\n");
        let (code, err, _) = build_files("to_str", &[("main.rus", &src)]);
        assert_eq!((code, err), (0, format!("main.rus:3:15: fixed '{m}' -> 'to_str'\n")));
    }
}

/// The programs of `examples/`, which the owner opens and changes, build for both targets; two of the console ones run.
#[test]
fn examples_build_and_run() {
    let files = rus_files("../examples");
    assert!(files.len() >= 9, "{files:?}");
    for (p, target) in files.iter().flat_map(|p| ["linux", "windows"].map(|t| (p, t))) {
        let out = unique_out(p);
        let r = ruster(&["build", "--target", target, p.to_str().unwrap(), "-o", out.to_str().unwrap()]);
        let _ = std::fs::remove_file(&out);
        assert_eq!((r.status.code(), String::from_utf8_lossy(&r.stderr)), (Some(0), "".into()), "{} {target}", p.display());
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (code, out, err) = run_program(&root.join("examples/guess.rus"), ""); // no input: it says good-bye
    assert!(code == 0 && out.contains("Bye! It was") && err.is_empty(), "{code} {out} {err}");
    let dir = temp_project("words", &[("text.txt", "One two, two\r\n(three) Three - THREE\n")]);
    let run = |arg: &str| {
        let out = unique_out(Path::new("word_count"));
        let r = Command::new(env!("CARGO_BIN_EXE_ruster"))
            .args(["run", "--leak-check", root.join("examples/word_count.rus").to_str().unwrap(), "-o", out.to_str().unwrap(), "--", arg])
            .current_dir(&dir).output().unwrap();
        let _ = std::fs::remove_file(&out);
        (r.status.code(), String::from_utf8(r.stdout).unwrap(), String::from_utf8(r.stderr).unwrap())
    };
    let want = "Lines:      2\nWords:      6\nCharacters: 35\n3 three\n2 two\n1 one\n";
    assert_eq!(run("text.txt"), (Some(0), want.into(), String::new()));
    assert_eq!(run("none.txt"), (Some(1), "That did not work: none.txt: file not found\n".into(), String::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Functions of `math` that other languages have: `sinh` is no typo of `sin`. And a file math.rus is what `use math` means.
#[test]
fn math_names() {
    for (body, want) in [
        ("math.sinh(1.0)", "4:11: error: unknown function 'math.sinh' (did you mean 'math.sin'?)"),
        ("math.sqr(2.0)", "4:11: error: unknown function 'math.sqr' (did you mean 'math.sqrt'?)"),
        ("math.cot(2.0)", "4:11: error: unknown function 'math.cot' (did you mean 'math.cos'?)"),
        ("math.log(2.0)", "4:11: error: unknown function 'math.log' (write 'math.ln(x)' or 'math.log10(x)')"),
        ("math.abs(2.0)", "4:11: error: unknown function 'math.abs' (write 'abs(x)')"),
        ("math.PI", "4:11: error: unknown name 'math.PI' (it is a function: write 'math.pi()')"),
        ("math.sin", "4:11: error: unknown name 'math.sin' (it is a function: write 'math.sin(...)')"),
        ("math.sin(1)", "4:20: error: expected float, found int"),
    ] {
        let src = format!("use autofix\nuse math\nfn main():\n    print({body})\n");
        let (code, err, _) = build_files("math_names", &[("main.rus", &src)]);
        assert!(code == 1 && err.ends_with(&format!("main.rus:{want}\n")), "{body}: {err}");
    }
    let own = ("math.rus", "fn sin(x: int) -> str:\n    return \"mine\"\n");
    assert_eq!(project_output("ownmath", "main.rus", &[("main.rus", "use math\n\nfn main():\n    print(math.sin(1))\n"), own]).as_deref(), Ok("mine\n"));
}

/// The list, map and str methods of milestone 10: habits of other languages get the way to write it here, and no fix
/// changes the meaning.
#[test]
fn new_methods_and_habits() {
    for (body, want) in [
        ("print([1].index(1))", "3:11: error: no method 'index' on list[int] (did you mean 'find'?)"),
        ("print([1].concat([2]))", "3:11: error: no method 'concat' on list[int] (write 'xs + ys' for a new list, or 'xs.extend(ys)')"),
        ("print([1].count())", "3:11: error: expected 1 argument, found 0 (write 'x.len()' for the length)"),
        ("print(\"a\".count())", "3:11: error: expected 1 argument, found 0 (write 'x.len()' for the length)"),
        ("print(sum([1]))", "3:11: error: unknown function 'sum' (write 'xs.sum()')"),
        ("print(\"ab\" * 3)", "3:11: error: cannot multiply str and int (write 's.repeat(n)')"),
        ("print([0] * 3)", "3:11: error: cannot multiply list[int] and int (write a loop with 'push')"),
        ("var xs = [1]\n    xs += [2]", "4:5: error: cannot apply compound assignment to list[int] (write 'xs.extend(ys)')"),
        ("for k in {1: 2}.items(): print(k)", "3:14: error: no method 'items' on map[int, int] (write 'for k in m:' and 'm[k]')"),
        ("print([1].is_empty())", "3:11: error: no method 'is_empty' on list[int] (write 'x.len() == 0')"),
        ("[1].clean()", "3:5: error: no method 'clean' on list[int] (did you mean 'clear'?)"),
        ("print([\"a\"].sum())", "3:11: error: cannot sum list[str]"),
        ("print([1] + [\"a\"])", "3:18: error: expected int, found str"),
        ("print([1] + 2)", "3:17: error: expected list[int], found int"),
        ("print({1: 2} + {1: 2})", "3:11: error: cannot add map[int, int]"),
        ("print([error(\"x\")].find(error(\"x\")))", "3:11: error: cannot search list[error]"),
        ("print({1: 2}.sum())", "3:11: error: no method 'sum' on map[int, int]"),
        ("[1].extend(2)", "3:16: error: expected list[int], found int"),
    ] {
        for head in ["# plain", "use autofix"] {
            let src = format!("{head}\nfn main():\n    {body}\n");
            let (code, err, _) = build_files("habits", &[("main.rus", &src)]);
            assert!(code == 1 && err.ends_with(&format!("main.rus:{want}\n")), "{body}: {err}");
        }
    }
    let src = "use autofix\n\nfn main():\n    let xs = [1]\n    xs.addAll([2])\n    xs.push_all([3])\n    xs.extned([4])\n    let m = {1: 2}\n    print(xs, m.valeus(), m.count(), m.size())\n";
    let (code, err, _) = build_files("habits2", &[("main.rus", src)]);
    assert_eq!((code, err.matches("fixed '").count()), (0, 6), "{err}");
}

/// `f"..."`: typos inside the braces are found and fixed at their real place, and the parts are checked like any code.
#[test]
fn fstrings_and_typos() {
    let main = "use autofix\nstruct P:\n    name: str\nfn greet(s: str) -> str: return s\nfn main():\n    let p = P(name: \"a\")\n    let count = 1\n";
    let src = format!("{main}    print(f\"ż{{cuont}} {{p.nmae.len()}} {{greeet(p.nmae)}}{{f\"{{nto (1 == cuont)}}\"}}\")\n");
    let (code, err, _) = build_files("fstr_fix", &[("main.rus", &src)]);
    assert_eq!((code, err.as_str()), (0, "main.rus:8:15: fixed 'cuont' -> 'count'\nmain.rus:8:25: fixed 'nmae' -> 'name'\nmain.rus:8:38: fixed 'greeet' -> 'greet'\n\
        main.rus:8:47: fixed 'nmae' -> 'name'\nmain.rus:8:57: fixed 'nto' -> 'not'\nmain.rus:8:67: fixed 'cuont' -> 'count'\n"));
    // These are errors, never fixes: a plain string keeps its braces, and other prefixes are only hints.
    for (line, want) in [
        ("print(\"{count}\")", ""),
        ("print(F\"{count}\")", "main.rus:8:11: error: unknown name 'F' (did you mean f\"...\"?)\n"),
        ("print($\"{count}\")", "main.rus:8:11: error: unexpected character '$' (did you mean f\"...\"?)\n"),
        ("print(f\"{p[\\\"a\\\"]}\")", "main.rus:8:16: error: unexpected character '\\' (quotes between { and } need no '\\')\n"),
    ] {
        let (code, err, _) = build_files("fstr_hint", &[("main.rus", &format!("{main}    {line}\n"))]);
        assert_eq!((code, err.as_str()), (!want.is_empty() as i32, want), "{line}");
    }
}

/// f-strings nest as deep as brackets do, and no deeper.
#[test]
fn deeply_nested_fstrings() {
    for (n, want) in [(5900, 0), (6100, 1)] {
        let src = format!("fn main():\n    print({}1{})\n", "f\"{".repeat(n), "}\"".repeat(n));
        let (code, err, _) = build_files("fstr_deep", &[("main.rus", &src)]);
        assert!(code == want && err.contains("nested too deeply") == (want == 1), "{n}: {code} {err}");
    }
}

/// A constant is its literal: the program is the same, byte for byte, as with the values written out.
#[test]
fn constants_are_their_literals() {
    let body = "fn f(k: int) -> int: return k * N\nfn main():\n    var i = N\n    while B and i < 20:\n        i += N\n    print(S + \"!\", f(i), X * 2.0, N - 1, S.len(), [N], i % N)\n    \
                let g = fn() -> str: return S\n    print(g(), f\"{N} {S}\")\n";
    let named = format!("let N = 7\nlet S: str = \"ab\"\nlet X = 1.5\nlet B = true\n{body}");
    let written = body.replace('N', "7").replace('S', "\"ab\"").replace('X', "1.5").replace('B', "true"); // no other capitals in it
    let (c1, e1, a) = build_files("const_a", &[("main.rus", &named)]);
    let (c2, e2, b) = build_files("const_b", &[("main.rus", &format!("\n\n\n\n{written}"))]);
    assert_eq!((c1, e1.as_str(), c2, e2.as_str()), (0, "", 0, ""));
    assert!(a == b);
}

#[test]
fn constants_and_typos() {
    let src = "use autofix\nuse m\nconst LIMIT = 5\nlte TOP: string = \"a\"\nfn main():\n    lte LIMIT = 6\n    print(LIMTI, f\"{TPO}\", m.LIMTI, m.NAEM.len())\n";
    let (code, err, _) = build_files("const_fix", &[("main.rus", src), ("m.rus", "let LIMIT = 1\nlet NAME = \"b\"\n")]);
    assert_eq!((code, err.as_str()), (0, "main.rus:3:1: fixed 'const' -> 'let'\nmain.rus:4:1: fixed 'lte' -> 'let'\nmain.rus:4:10: fixed 'string' -> 'str'\nmain.rus:6:5: fixed 'lte' -> 'let'\n\
        main.rus:7:11: fixed 'LIMTI' -> 'LIMIT'\nmain.rus:7:21: fixed 'TPO' -> 'TOP'\nmain.rus:7:28: fixed 'm.LIMTI' -> 'm.LIMIT'\nmain.rus:7:37: fixed 'm.NAEM' -> 'm.NAME'\n"));
    // an assignment to a name that is not there is never turned into one to a constant
    let (code, err, _) = build_files("const_set", &[("main.rus", "use autofix\nlet LIMIT = 5\nfn main():\n    LIMTI = 6\n")]);
    assert_eq!((code, err.as_str()), (1, "main.rus:4:5: error: unknown name 'LIMTI'\n"));
    // a file with only constants replaces the std module of its name
    let (code, err, _) = build_files("const_std", &[("main.rus", "use time\nfn main():\n    print(time.ZONE, time.now())\n"), ("time.rus", "let ZONE = 1\n")]);
    assert!(code == 1 && err.contains("unknown function 'time.now' (this is the file time.rus"), "{err}");
}
