use ruster::codegen::Target;
use ruster::{autofix::Fix, codegen, error::CompileError, lower, modules, types};
use std::process::exit;

/// The checked program and its file names, or an error and the file it is in.
fn front(file: &str) -> Result<(ruster::ast::Program, Vec<String>), (String, CompileError)> {
    let (mut prog, files, mut fixes, autofix, hints) = modules::load(std::path::Path::new(file)).map_err(|(files, fixes, i, e)| {
        print_fixes(&files, fixes);
        (files[i].clone(), e)
    })?;
    let loaded = fixes.len();
    let checked = types::check_with_autofix(&mut prog, &autofix, &mut fixes);
    modules::locate(&files, &mut fixes, loaded);
    print_fixes(&files, fixes);
    checked.map_err(|(i, e)| (files[i].clone(), modules::with_hint(hints, i, e)))?;
    Ok((prog, files))
}

fn print_fixes(files: &[String], mut fixes: Vec<Fix>) {
    fixes.sort_by_key(|f| (f.file, f.line, f.col));
    for f in fixes {
        eprintln!("{}:{}:{}: fixed '{}' -> '{}'", files[f.file], f.line, f.col, f.from, f.to);
    }
}

#[cfg(unix)]
fn chmod_exec(out: &str, target: Target) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match target {
        Target::Linux => std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o755)),
        Target::Windows => Ok(()),
    }
}
#[cfg(not(unix))]
fn chmod_exec(_: &str, _: Target) -> std::io::Result<()> { Ok(()) }

#[cfg(unix)]
fn signal_of(s: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    s.signal().unwrap_or(0)
}
#[cfg(not(unix))]
fn signal_of(_: &std::process::ExitStatus) -> i32 { 0 }

fn main() {
    // Deeply nested sources recurse deeply in the parser, the checker and lowering (see `MAX_DEPTH` in parser.rs).
    std::thread::Builder::new().stack_size(512 << 20).spawn(real_main).unwrap().join().unwrap();
}

fn real_main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || -> ! {
        eprintln!("usage: ruster build|run <file.rus> [-o <out>] [--leak-check] [--target windows|linux] [-- <arguments of the program>]\n       ruster check <file.rus>");
        exit(2)
    };
    let Some(cmd) = args.first().map(|c| c.as_str()).filter(|c| matches!(*c, "build" | "run" | "check")) else { usage() };
    let host = if cfg!(windows) { Target::Windows } else { Target::Linux };
    let (mut file, mut out, mut leak, mut target) = (None, None, false, host);
    let (mut it, mut rest) = (args[1..].iter(), vec![]);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--leak-check" => leak = true,
            "-o" => out = Some(it.next().unwrap_or_else(|| usage()).clone()),
            "--target" => target = match it.next().map(|t| t.as_str()) {
                Some("windows") => Target::Windows,
                Some("linux") => Target::Linux,
                _ => usage(),
            },
            "--" if cmd == "run" => rest = it.by_ref().collect(),
            "--" => usage(),
            f if file.is_none() => file = Some(f.to_string()),
            _ => usage(),
        }
    }
    let Some(file) = file else { usage() };
    if cmd == "check" && args.len() > 2 {
        usage() // it has no options
    }
    let run = cmd == "run";
    if run && target != host {
        eprintln!("cannot run a {} program here; use build", if target == Target::Windows { "Windows" } else { "Linux" });
        exit(1);
    }
    let (prog, files) = front(&file).unwrap_or_else(|(f, e)| {
        match e.line {
            0 => eprintln!("{}: {}", f, e.msg), // not about a position, e.g. an unreadable file
            _ => eprintln!("{}:{}:{}: error: {}", f, e.line, e.col, e.msg),
        }
        exit(1)
    });
    if cmd == "check" {
        return;
    }
    let bin = codegen::compile_image(&lower::lower(&prog, &files, leak, target), "_start", target, lower::uses_ui(&prog));
    let exe = if target == Target::Windows { ".exe" } else { "" };
    let keep = out.is_some();
    let out = match out {
        Some(o) => o,
        None if run => std::env::temp_dir().join(format!("ruster_run_{}{exe}", std::process::id())).to_string_lossy().into_owned(),
        // `.RUS` too: Windows file names are case-insensitive
        None => match file.len().checked_sub(4).filter(|&i| file.get(i..).is_some_and(|e| e.eq_ignore_ascii_case(".rus"))) {
            Some(i) => format!("{}{exe}", &file[..i]),
            None => {
                eprintln!("{}: expected a .rus file (or pass -o)", file);
                exit(1)
            }
        },
    };
    let write = std::fs::write(&out, bin).and_then(|_| chmod_exec(&out, target));
    if let Err(e) = write {
        eprintln!("{}: cannot write: {}", out, e);
        exit(1);
    }
    if run {
        // "./" keeps a bare `-o name` from being looked up on PATH; joining an absolute path keeps it as is
        let status = std::process::Command::new(std::path::Path::new(".").join(&out)).args(rest).status();
        if !keep {
            let _ = std::fs::remove_file(&out);
        }
        let status = status.unwrap_or_else(|e| {
            eprintln!("{}: cannot run: {}", out, e);
            exit(1)
        });
        exit(status.code().unwrap_or_else(|| 128 + signal_of(&status)));
    }
}
