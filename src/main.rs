use ruster::{error::CompileError, lexer, parser, types};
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
    let Some(cmd) = args.first().filter(|c| *c == "build" || *c == "run") else { usage() };
    let (mut file, mut out, mut _leak) = (None, None, false);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--leak-check" => _leak = true,
            "-o" => out = Some(it.next().unwrap_or_else(|| usage()).clone()),
            f if file.is_none() => file = Some(f.to_string()),
            _ => usage(),
        }
    }
    let Some(file) = file else { usage() };
    let _out = out.unwrap_or_else(|| file.strip_suffix(".rus").unwrap_or(&file).to_string());
    if let Err(e) = front(&file) {
        eprintln!("{}:{}:{}: error: {}", file, e.line, e.col, e.msg);
        exit(1);
    }
    let _ = cmd;
    eprintln!("code generation not implemented yet");
    exit(2);
}
