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
    let status = std::process::Command::new(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(status.code(), Some(42));
}

use std::path::{Path, PathBuf};
use std::process::Command;

fn ruster(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ruster")).args(args).output().unwrap()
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
    // ETXTBSY: a forked child of a parallel test can briefly hold the fresh file open.
    let mut tries = 0;
    let r = loop {
        match Command::new(&out).output() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => break r.unwrap(),
        }
    };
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
        Ok(rd) => rd.map(|e| e.unwrap().path()).filter(|p| p.extension().map_or(false, |e| e == "rus")).collect(),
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
