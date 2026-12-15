//! Multi-file programs: the entry file plus every file it `use`s (transitively), merged into one Program.
//! Module `m`'s items are renamed `m.<item>`; the parser already qualifies `m.x` written by an importer.
use crate::ast::*;
use crate::error::CompileError;
use crate::codegen::Target;
use crate::lexer::{self, Token};
use crate::parser;
use std::collections::HashSet;
use std::path::Path;

/// Std modules: no file; the checker provides their functions.
pub const STD: &[&str] = &["fs", "io", "ui"];

/// Parse `entry` and each used file once (cycles allowed) and merge them. Returns the program and the
/// file names (index = `file` of a declaration; 0 = the entry), or a compile error and its file.
pub fn load(entry: &Path, target: Target) -> Result<(Program, Vec<String>), (String, CompileError)> {
    let dir = entry.parent().unwrap_or(Path::new(""));
    // Per file: module name ("" for the entry), path, tokens, uses.
    let (mut names, mut paths) = (vec![String::new()], vec![entry.to_string_lossy().into_owned()]);
    let mut files: Vec<(Vec<Token>, Vec<String>)> = vec![];
    while files.len() < paths.len() {
        let path = paths[files.len()].clone();
        let fail = |e: CompileError| (path.clone(), e);
        let src = std::fs::read_to_string(&path)
            .map_err(|e| fail(CompileError { line: 0, col: 0, msg: format!("cannot read: {e}") }))?;
        let toks = lexer::lex(src.strip_prefix('\u{feff}').unwrap_or(&src)).map_err(fail)?; // BOM from Windows editors
        let uses = parser::uses(&toks).map_err(fail)?;
        for (u, line, col) in &uses {
            if u == "ui" && target == Target::Linux {
                let msg = "ui is not available on Linux yet (milestone 5)".to_string();
                return Err(fail(CompileError { line: *line, col: *col, msg }));
            }
            if STD.contains(&u.as_str()) || names.contains(u) {
                continue;
            }
            let p = dir.join(format!("{u}.rus"));
            if !p.is_file() {
                let msg = format!("cannot find module '{}' (looked for {})", u, p.display());
                return Err(fail(CompileError { line: *line, col: *col, msg }));
            }
            names.push(u.clone());
            paths.push(p.to_string_lossy().into_owned());
        }
        files.push((toks, uses.into_iter().map(|(u, ..)| u).collect()));
    }
    let mut prog = Program { structs: vec![], enums: vec![], fns: vec![], uses: vec![] };
    for (k, (toks, uses)) in files.iter().enumerate() {
        let module_enums: Vec<String> = uses
            .iter()
            .filter_map(|u| names.iter().position(|n| n == u).map(|j| (u, j)))
            .flat_map(|(u, j)| parser::enum_names(&files[j].0).into_iter().map(move |e| format!("{u}.{e}")))
            .collect();
        let mut p = parser::parse(toks, &module_enums).map_err(|e| (paths[k].clone(), e))?;
        if k > 0 {
            qualify(&mut p, &names[k]);
        }
        for s in &mut p.structs { s.file = k; }
        for e in &mut p.enums { e.file = k; }
        for f in &mut p.fns { f.file = k; }
        prog.structs.append(&mut p.structs);
        prog.enums.append(&mut p.enums);
        prog.fns.append(&mut p.fns);
        prog.uses.push(uses.clone());
    }
    Ok((prog, paths))
}

/// Rename module `m`'s items to `m.<item>`, and its own references to them (unless a local shadows a fn).
fn qualify(p: &mut Program, m: &str) {
    let types = p.structs.iter().map(|s| s.name.clone()).chain(p.enums.iter().map(|e| e.name.clone())).collect();
    let fns = p.fns.iter().map(|f| f.name.clone()).collect();
    let mut q = Q { m, types, fns, scopes: vec![] };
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
    fns: HashSet<String>,
    /// Locals in scope, innermost last.
    scopes: Vec<HashSet<String>>,
}

impl Q<'_> {
    fn qualify(&self, n: &mut String) {
        *n = format!("{}.{}", self.m, n);
    }

    /// Qualify `n` if it names one of the module's fns and no local hides it.
    fn fn_ref(&self, n: &mut String) {
        if self.fns.contains(n) && !self.scopes.iter().any(|s| s.contains(n)) {
            self.qualify(n);
        }
    }

    fn ty(&self, t: &mut TypeExpr) {
        match t {
            TypeExpr::Name(n) => if self.types.contains(n) { self.qualify(n) },
            TypeExpr::List(e) | TypeExpr::Option(e) | TypeExpr::Result(e) => self.ty(e),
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
            ExprKind::Name(n) => self.fn_ref(n),
            ExprKind::Call { name, args } => {
                self.fn_ref(name);
                for a in args { self.expr(a); }
            }
            ExprKind::StructLit { name, fields } | ExprKind::EnumLit { enum_name: name, fields, .. } => {
                if self.types.contains(name) { self.qualify(name); }
                for (_, v) in fields { self.expr(v); }
            }
            ExprKind::List(v) => for x in v { self.expr(x) },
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
