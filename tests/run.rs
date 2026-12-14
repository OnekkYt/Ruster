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
/// `stdin`, if given, is a file piped to the program; otherwise stdin is empty.
fn exec_retry(path: &Path, stdin: Option<&Path>) -> std::process::Output {
    let mut tries = 0;
    loop {
        let mut cmd = Command::new(path);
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
    let r = ruster(&["build", path.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    let _ = std::fs::remove_file(&out);
    (r.status.code().unwrap_or(-1), String::from_utf8_lossy(&r.stderr).into_owned())
}

/// Compile and run `path` with `--leak-check`; returns (exit code, stdout, stderr).
fn run_program(path: &Path) -> (i32, String, String) {
    let out = unique_out(path);
    let b = ruster(&["build", path.to_str().unwrap(), "-o", out.to_str().unwrap(), "--leak-check"]);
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
    for p in rus_files("programs") {
        let (code, out, err) = run_program(&p);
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
    for p in rus_files("panics") {
        let want = header(&p, "panic").unwrap_or_else(|| panic!("{}: no # panic: header", p.display()));
        let (code, _, err) = run_program(&p);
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

    /// Linux stand-in for a DLL import: `CallImport` goes through an IAT slot in rodata to a hand-written
    /// Win64 stub. The stub dies (SIGILL) unless rsp was 16-aligned at the call, scribbles over its shadow
    /// space, then calls the Win64-ABI IR function `sum6` with rbx/rsi/rdi set and dies unless they survive.
    #[test]
    fn call_import_reaches_win64_function() {
        use ruster::ir::{Abi, BinOp::*};
        use ruster::x86::{Asm, Cond::Ne, Reg::*};
        const K: i64 = 0x5a5a_1234_5678_9abc;
        for nvregs in [1u32, 3, 513] {
            for nargs in [0usize, 4, 6] {
                for pad in [0usize, 1] {
                    // sum6(a..f) = 1a + 2b + ... + 6f; its syscall (getpid) writes rsi and rdi
                    let mut w = FnBuilder::new("sum6", 6);
                    let (acc, k, t, nr) = (w.vreg(), w.vreg(), w.vreg(), w.vreg());
                    w.push(Const(acc, 0));
                    for i in 0..6 {
                        w.push(Const(k, i as i64 + 1));
                        w.push(Bin(Mul, t, w.param(i), k));
                        w.push(Bin(Add, acc, acc, t));
                    }
                    w.push(Const(nr, 39));
                    w.push(Syscall(t, vec![nr, acc, acc, acc, acc, acc, acc]));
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
                    let c = codegen::generate(&module(vec![w, g.finish(), s.finish()]));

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
                    a.push(Rbx);
                    a.push(Rsi);
                    a.push(Rdi);
                    for r in [Rbx, Rsi, Rdi] { a.mov_ri(r, K); }
                    // args 6 then 5: at [rsp+40+24], [rsp+48+24] after the three pushes
                    a.load(Rax, Rsp, 72);
                    a.push(Rax);
                    a.load(Rax, Rsp, 72);
                    a.push(Rax);
                    a.sub_ri32(Rsp, 32);
                    let at = a.call_rel32();
                    a.patch_rel32(at, c.func_off["sum6"]);
                    a.add_ri32(Rsp, 48);
                    a.mov_ri(R10, K);
                    for r in [Rbx, Rsi, Rdi] {
                        a.cmp_rr(r, R10);
                        bad.push(a.jcc_rel32(Ne));
                    }
                    a.pop(Rdi);
                    a.pop(Rsi);
                    a.pop(Rbx);
                    a.ret();
                    for at in bad { a.patch_rel32(at, a.code.len()); }
                    a.ud2();

                    let iat = elf::rodata_vaddr(a.code.len());
                    for &(at, _, _) in &c.imports { a.patch_rel32(at, (iat - elf::CODE_VADDR) as usize); }
                    let bin = elf::write_static(&a.code, &(elf::CODE_VADDR + stub as u64).to_le_bytes(), 0, c.func_off["_start"]);
                    let want = if nargs == 6 { 21 } else { 1 };
                    assert_eq!(run_elf(bin).0, want, "nvregs {nvregs}, nargs {nargs}, pad {pad}");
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
        ruster::runtime::add_runtime(&mut m, leak_check);
        m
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
        ruster::runtime::add_runtime(&mut m, true);
        let (code, _, err) = run_elf(codegen::compile(&m, "_start", codegen::Target::Linux));
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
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
    let dir = std::env::temp_dir().join(format!("ruster_proj_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (n, t) in files {
        std::fs::write(dir.join(n), t).unwrap();
    }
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
