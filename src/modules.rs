//! Multi-file programs: the entry file plus every file it `use`s (transitively), merged into one Program.
//! Module `m`'s items are renamed `m.<item>`; the parser already qualifies `m.x` written by an importer.
use crate::ast::*;
use crate::autofix::{best_match, has_use_autofix, suggest_suffix, tie_error, Fix, Match, Place};
use crate::error::CompileError;
use crate::lexer::{self, Tok, Token};
use crate::parser;
use std::collections::HashSet;
use std::path::Path;

/// Std modules: no file; the checker provides their functions. A file replaces those of `sys::MODULES`.
pub const STD: &[&str] = &["fs", "io", "ui", "time", "random", "os", "math"];

/// A failed `load`: the file names and fixes found so far, the index of the file with the error, and the error.
pub type LoadError = (Vec<String>, Vec<Fix>, usize, CompileError);

/// Per file: better texts for the checker's error at the same word (see `parser::parse`).
pub type Hints = Vec<(usize, CompileError)>;

/// The checker's error `e` in file `file`, with the text of the parser's hint about the same word if there is one.
pub fn with_hint(hints: Hints, file: usize, e: CompileError) -> CompileError {
    let about = |h: &CompileError| (h.line, h.col) == (e.line, e.col) && e.msg.starts_with(h.msg.split(" (").next().unwrap());
    hints.into_iter().find(|(f, h)| *f == file && about(h)).map_or(e.clone(), |(_, h)| h)
}

/// Parse `entry` and each used file once (cycles allowed) and merge them. Returns the program, the
/// file names (index = `file` of a declaration; 0 = the entry), the typos fixed, and per file whether it
/// has `use autofix`, and the parser's hints (file index, error) for `with_hint`.
pub fn load(entry: &Path) -> Result<(Program, Vec<String>, Vec<Fix>, Vec<bool>, Hints), LoadError> {
    let (mut paths, mut fixes, mut autofix, mut hints) = (vec![entry.to_string_lossy().into_owned()], vec![], vec![], vec![]);
    match load_all(entry, &mut paths, &mut fixes, &mut autofix, &mut hints) {
        Ok(prog) => Ok((prog, paths, fixes, autofix, hints)),
        Err((k, e)) => Err((paths, fixes, k, e)),
    }
}

fn load_all(
    entry: &Path, paths: &mut Vec<String>, fixes: &mut Vec<Fix>, autofix: &mut Vec<bool>, hints: &mut Hints,
) -> Result<Program, (usize, CompileError)> {
    let dir = entry.parent().unwrap_or(Path::new(""));
    // Per file: module name ("" for the entry), tokens, uses.
    let mut names = vec![String::new()];
    let mut files: Vec<(Vec<Token>, Vec<String>)> = vec![];
    while files.len() < paths.len() {
        let k = files.len();
        let fail = |e: CompileError| (k, e);
        let src = std::fs::read_to_string(&paths[k])
            .map_err(|e| fail(CompileError { line: 0, col: 0, msg: format!("cannot read: {e}") }))?;
        let src = src.strip_prefix('\u{feff}').unwrap_or(&src); // BOM from Windows editors
        let fix = has_use_autofix(src);
        autofix.push(fix);
        let mut toks = lexer::lex_with(src, fix).map_err(fail)?;
        if fix {
            fixes.extend(parser::fix_starters(&mut toks).into_iter().map(|f| Fix { file: k, ..f }));
        }
        let mut uses = parser::uses(&mut toks).map_err(fail)?;
        // `use time` is a file of that name if there is one, but in time.rus itself it is the std module.
        let this = std::fs::canonicalize(&paths[k]).ok();
        let is_std = |u: &String| {
            let p = dir.join(format!("{u}.rus"));
            let file = crate::sys::MODULES.contains(&u.as_str()) && p.is_file() && std::fs::canonicalize(&p).ok() != this;
            STD.contains(&u.as_str()) && !file
        };
        for (u, at) in &mut uses {
            if is_std(u) || names.contains(u) {
                continue;
            }
            let mut p = dir.join(format!("{u}.rus"));
            if !p.is_file() {
                let mods = module_names(dir, &paths[k]);
                let (line, col) = (toks[*at].line, toks[*at].col);
                match best_match(u, &mods.iter().map(String::as_str).collect::<Vec<_>>(), &[]) {
                    Match::Fix(to) if fix => {
                        fixes.push(Fix { file: k, line, col, from: std::mem::replace(u, to.clone()), to: to.clone(), place: Place::Here });
                        toks[*at].tok = Tok::Ident(to);
                    }
                    Match::Tie(opts) if fix => return Err(fail(CompileError { line, col, msg: tie_error(u, &opts) })),
                    m => {
                        let msg = format!("cannot find module '{}' (looked for {}){}", u, p.display(), suggest_suffix(&m));
                        return Err(fail(CompileError { line: toks[*at - 1].line, col: toks[*at - 1].col, msg }));
                    }
                }
                if u == "autofix" || is_std(u) || names.contains(u) {
                    continue;
                }
                p = dir.join(format!("{u}.rus"));
            }
            names.push(u.clone());
            paths.push(p.to_string_lossy().into_owned());
        }
        files.push((toks, uses.into_iter().map(|(u, _)| u).filter(|u| u != "autofix").collect()));
    }
    let mut prog = Program { consts: vec![], structs: vec![], enums: vec![], fns: vec![], uses: vec![] };
    for k in 0..files.len() {
        let module_enums: Vec<String> = files[k].1
            .iter()
            .filter_map(|u| names.iter().position(|n| n == u).map(|j| (u, j)))
            .flat_map(|(u, j)| parser::enum_names(&files[j].0).into_iter().map(move |e| format!("{u}.{e}")))
            .collect();
        let (p, fixed, hint) = parser::parse(&mut files[k].0, &module_enums, autofix[k]);
        hints.extend(hint.map(|h| (k, h)));
        fixes.extend(fixed.into_iter().map(|f| Fix { file: k, ..f }));
        let mut p = p.map_err(|e| (k, e))?;
        if k > 0 {
            qualify(&mut p, &names[k]);
        }
        for c in &mut p.consts { c.file = k; }
        for s in &mut p.structs { s.file = k; }
        for e in &mut p.enums { e.file = k; }
        for f in &mut p.fns { f.file = k; }
        prog.consts.append(&mut p.consts);
        prog.structs.append(&mut p.structs);
        prog.enums.append(&mut p.enums);
        prog.fns.append(&mut p.fns);
        prog.uses.push(files[k].1.clone());
    }
    Ok(prog)
}

/// Move each fix of the checker (those after the first `loaded`) to the word it changed in the source.
pub fn locate(paths: &[String], fixes: &mut [Fix], loaded: usize) {
    let mut toks: Vec<Option<Vec<Token>>> = vec![None; paths.len()];
    let mut used: HashSet<(usize, u32, u32)> = fixes[..loaded].iter().map(|f| (f.file, f.line, f.col)).collect();
    for f in &mut fixes[loaded..] {
        let toks = toks[f.file].get_or_insert_with(|| {
            let src = std::fs::read_to_string(&paths[f.file]).unwrap_or_default();
            lexer::lex_with(src.strip_prefix('\u{feff}').unwrap_or(&src), true).unwrap_or_default()
        });
        let at = toks.iter().position(|t| (t.line, t.col) == (f.line, f.col) && !matches!(t.tok, Tok::Indent | Tok::Dedent));
        if let Some(w) = at.and_then(|at| word_at(toks, at, f, |t| used.contains(&(f.file, t.line, t.col)))) {
            used.insert((f.file, toks[w].line, toks[w].col));
            // `m.word` is shown from its `m`.
            let w = if f.place == Place::Type && f.from.contains('.') { w - 2 } else { w };
            (f.line, f.col) = (toks[w].line, toks[w].col);
        }
    }
}

/// The token of the word `f` changed (the last part of `m.word`), seen from token `at`.
fn word_at(toks: &[Token], at: usize, f: &Fix, used: impl Fn(&Token) -> bool) -> Option<usize> {
    let op = |k: usize, ops: &[&str]| matches!(toks.get(k).map(|t| &t.tok), Some(Tok::Op(o)) if ops.contains(o));
    let word = f.from.rsplit('.').next().unwrap();
    let is_word = |k: &usize| matches!(&toks[*k].tok, Tok::Ident(n) if n == word);
    match f.place {
        Place::Here => Some(at),
        Place::Field => {
            // `name: (value)`: the value starts after the bracket
            let colon = (0..at).rev().find(|&k| !op(k, &["("]))?;
            colon.checked_sub(1).filter(is_word)
        }
        Place::Member => {
            // Not one inside brackets that open on the way: `f(p.name).name`.
            let (mut depth, mut low) = (0, 0);
            (at..toks.len()).find(|&k| {
                if op(k, &["(", "[", "{"]) { depth += 1 }
                if op(k, &[")", "]", "}"]) { depth -= 1 }
                low = low.min(depth);
                depth == low && is_word(&k) && op(k.wrapping_sub(1), &["."]) && !used(&toks[k])
            })
        }
        Place::Type => (at..toks.len()).find(|&k| {
            let before = k.wrapping_sub(if f.from.contains('.') { 3 } else { 1 });
            // `string: string`: the first is a name, unless `:` ends a `-> string:`
            let fits = op(before, &["->"]) || (op(before, &[":", "[", "(", ","]) && !op(k + 1, &[":"]));
            fits && is_word(&k) && !used(&toks[k])
        }),
    }
}

/// What `use` can name in a file at `path`: the std modules, `autofix`, and the other `.rus` files of `dir`.
fn module_names(dir: &Path, path: &str) -> Vec<String> {
    let mut v: Vec<String> = STD.iter().map(|s| s.to_string()).chain(["autofix".to_string()]).collect();
    let own = Path::new(path).file_name();
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_file() && p.extension().is_some_and(|x| x == "rus") && p.file_name() != own {
            v.extend(p.file_stem().and_then(|s| s.to_str()).map(str::to_string));
        }
    }
    v
}

/// Rename module `m`'s items to `m.<item>`, and its own references to them (unless a local shadows a fn or constant).
fn qualify(p: &mut Program, m: &str) {
    let types = p.structs.iter().map(|s| s.name.clone()).chain(p.enums.iter().map(|e| e.name.clone())).collect();
    let values = p.fns.iter().map(|f| f.name.clone()).chain(p.consts.iter().map(|c| c.name.clone())).collect();
    let mut q = Q { m, types, values, scopes: vec![] };
    for c in &mut p.consts {
        q.qualify(&mut c.name);
        if let Some(t) = &mut c.ty { q.ty(t); }
    }
    for s in &mut p.structs {
        q.qualify(&mut s.name);
        for (_, t, _) in &mut s.fields { q.ty(t); }
    }
    for e in &mut p.enums {
        q.qualify(&mut e.name);
        for (_, fs) in &mut e.variants {
            for (_, t) in fs { q.ty(t); }
        }
    }
    for f in &mut p.fns {
        q.qualify(&mut f.name);
        q.callable(&mut f.params, &mut f.ret, &mut f.body);
    }
}

struct Q<'a> {
    m: &'a str,
    types: HashSet<String>,
    /// Its fns and constants.
    values: HashSet<String>,
    /// Locals in scope, innermost last.
    scopes: Vec<HashSet<String>>,
}

impl Q<'_> {
    fn qualify(&self, n: &mut String) {
        *n = format!("{}.{}", self.m, n);
    }

    /// Qualify `n` if it names one of the module's fns or constants and no local hides it.
    fn value_ref(&self, n: &mut String) {
        if self.values.contains(n) && !self.scopes.iter().any(|s| s.contains(n)) {
            self.qualify(n);
        }
    }

    fn ty(&self, t: &mut TypeExpr) {
        match t {
            TypeExpr::Name(n) => if self.types.contains(n) { self.qualify(n) },
            TypeExpr::List(e) | TypeExpr::Option(e) | TypeExpr::Result(e) | TypeExpr::Channel(e) => self.ty(e),
            TypeExpr::Map(k, v) => { self.ty(k); self.ty(v); }
            TypeExpr::Fn(ps, r) => {
                for p in ps { self.ty(p); }
                if let Some(r) = r { self.ty(r); }
            }
            TypeExpr::Void => {}
        }
    }

    /// A fn or closure: its signature and its body with the params in scope.
    fn callable(&mut self, params: &mut [(String, TypeExpr)], ret: &mut Option<TypeExpr>, body: &mut [Stmt]) {
        for (_, t) in params.iter_mut() { self.ty(t); }
        if let Some(r) = ret { self.ty(r); }
        self.block(body, params.iter().map(|(n, _)| n.clone()).collect());
    }

    fn block(&mut self, b: &mut [Stmt], binds: HashSet<String>) {
        self.scopes.push(binds);
        for s in b { self.stmt(s); }
        self.scopes.pop();
    }

    fn stmt(&mut self, s: &mut Stmt) {
        let one = |n: &String| HashSet::from([n.clone()]);
        match &mut s.kind {
            StmtKind::Let { name, ty, value, .. } => {
                if let Some(t) = ty { self.ty(t); }
                self.expr(value);
                self.scopes.last_mut().unwrap().insert(name.clone());
            }
            StmtKind::Assign { target, value, .. } => { self.expr(target); self.expr(value); }
            StmtKind::If { branches, els } => {
                for (c, b) in branches { self.expr(c); self.block(b, HashSet::new()); }
                if let Some(b) = els { self.block(b, HashSet::new()); }
            }
            StmtKind::While { cond, body } => { self.expr(cond); self.block(body, HashSet::new()); }
            StmtKind::ForIn { var, iter, body } => { self.expr(iter); self.block(body, one(var)); }
            StmtKind::ForRange { var, start, end, body } => {
                self.expr(start);
                self.expr(end);
                self.block(body, one(var));
            }
            StmtKind::Match { subject, arms } => {
                self.expr(subject);
                for a in arms {
                    let binds = match &a.pat {
                        Pattern::Wildcard => HashSet::new(),
                        p => crate::types::pattern_parts(p).1.iter().cloned().collect(),
                    };
                    self.block(&mut a.body, binds);
                }
            }
            StmtKind::IfLet { name, value, then, els } => {
                self.expr(value);
                self.block(then, one(name));
                if let Some(b) = els { self.block(b, HashSet::new()); }
            }
            StmtKind::Return(Some(e)) | StmtKind::Expr(e) => self.expr(e),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Name(n) => self.value_ref(n),
            ExprKind::Call { name, args } => {
                self.value_ref(name);
                for a in args { self.expr(a); }
            }
            ExprKind::StructLit { name, fields } | ExprKind::EnumLit { enum_name: name, fields, .. } => {
                if self.types.contains(name) { self.qualify(name); }
                for (_, v) in fields { self.expr(v); }
            }
            ExprKind::List(v) | ExprKind::FStr(v) => for x in v { self.expr(x) },
            ExprKind::MapLit(v) => for (k, x) in v { self.expr(k); self.expr(x); },
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Try(x) => self.expr(x),
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => { self.expr(a); self.expr(b); }
            ExprKind::Method { recv, args, .. } => {
                self.expr(recv);
                for a in args { self.expr(a); }
            }
            ExprKind::Closure { params, ret, body } => self.callable(params, ret, body),
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::None => {}
        }
    }
}
