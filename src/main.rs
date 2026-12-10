use ruster::{codegen, error::CompileError, lexer, lower, parser, types};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::exit;

fn front(file: &str) -> Result<ruster::ast::Program, CompileError> {
    let src = std::fs::read_to_string(file).unwrap_or_else(|e| {
        eprintln!("{}: cannot read: {}", file, e);
        exit(1)
    });
    let prog = parser::parse(&lexer::lex(&src)?)?;
    types::check(&prog)?;
    Ok(prog)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || -> ! {
        eprintln!("usage: ruster build|run <file.rus> [-o <out>] [--leak-check]");
        exit(2)
    };
    let Some(cmd) = args.first().map(|c| c.as_str()).filter(|c| *c == "build" || *c == "run") else { usage() };
    let (mut file, mut out, mut leak) = (None, None, false);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--leak-check" => leak = true,
            "-o" => out = Some(it.next().unwrap_or_else(|| usage()).clone()),
            f if file.is_none() => file = Some(f.to_string()),
            _ => usage(),
        }
    }
    let Some(file) = file else { usage() };
    let prog = front(&file).unwrap_or_else(|e| {
        eprintln!("{}:{}:{}: error: {}", file, e.line, e.col, e.msg);
        exit(1)
    });
    let bin = codegen::compile(&lower::lower(&prog, &file, leak), "_start");
    let run = cmd == "run";
    let keep = out.is_some();
    let out = match out {
        Some(o) => o,
        None if run => std::env::temp_dir().join(format!("ruster_run_{}", std::process::id())).to_string_lossy().into_owned(),
        None => file.strip_suffix(".rus").unwrap_or(&file).to_string(),
    };
    let write = std::fs::write(&out, bin)
        .and_then(|_| std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)));
    if let Err(e) = write {
        eprintln!("{}: cannot write: {}", out, e);
        exit(1);
    }
    if run {
        let status = std::process::Command::new(&out).status();
        if !keep {
            let _ = std::fs::remove_file(&out);
        }
        let status = status.unwrap_or_else(|e| {
            eprintln!("{}: cannot run: {}", out, e);
            exit(1)
        });
        exit(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)));
    }
}
