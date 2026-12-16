#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Int,
    Float,
    Bool,
    Str,
    Void,
    List(Box<Type>),
    /// `map[K, V]`, K is int or str; runtime object in `map.rs`.
    Map(Box<Type>, Box<Type>),
    Struct(usize),
    Enum(usize),
    /// `T?`: a built-in enum, tag 0 = none, tag 1 = some (payload at `[24]`).
    Option(Box<Type>),
    /// `T!` (`!` when T is Void): a built-in enum, tag 0 = ok (payload at `[24]`, none for `!`),
    /// tag 1 = err (an `Error` at `[24]`).
    Result(Box<Type>),
    /// Built-in object made by `error(msg)`: `[16] message: str`.
    Error,
    /// A function value (closure object): params and return type (`Void` for none).
    Fn(Vec<Type>, Box<Type>),
    /// A `ui` widget object (runtime-made, reference counted).
    Ui(UiKind),
    /// A typed thread-safe queue `channel[T]`.
    Channel(Box<Type>),
    /// A handle returned by `spawn(...)`.
    Thread,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiKind { Window, TextBox, Button, Canvas }

impl Type {
    /// Heap (reference-counted) types.
    pub fn is_ref(&self) -> bool {
        matches!(self, Type::Str | Type::List(_) | Type::Map(..) | Type::Struct(_) | Type::Enum(_) | Type::Option(_) | Type::Result(_) | Type::Error | Type::Fn(..) | Type::Ui(_) | Type::Channel(_) | Type::Thread)
    }
}

use crate::ast::*;
use crate::error::{err, CompileError};
use std::collections::HashMap;

type R<T> = Result<T, CompileError>;

struct C<'a> {
    prog: &'a Program,
    structs: Vec<Vec<(String, Type)>>,
    /// Per enum: (variant, payload fields).
    enums: Vec<Vec<(String, Vec<(String, Type)>)>>,
    fns: HashMap<&'a str, (Vec<Type>, Type)>,
    /// Block scopes: name -> (type, mutable, declared by let).
    scopes: Vec<HashMap<String, (Type, bool, bool)>>,
    ret: Type,
    loops: usize,
    /// Source file of the declaration being checked: errors are reported in it.
    file: usize,
    /// `m.` while checking module `m`'s items, else empty.
    prefix: String,
}

/// Type-check `prog`, filling `Expr.ty` on every expression. An error comes with its file index.
pub fn check(prog: &Program) -> Result<(), (usize, CompileError)> {
    let mut c = C {
        prog, structs: vec![], enums: vec![], fns: HashMap::new(), scopes: vec![], ret: Type::Void, loops: 0,
        file: 0, prefix: String::new(),
    };
    decls(&mut c, prog).map_err(|e| (c.file, e))
}

/// `m.` for an item `m.name` of module `m`; empty for an entry-file item.
fn prefix_of(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(m, _)| format!("{m}."))
}

fn decls<'a>(c: &mut C<'a>, prog: &'a Program) -> R<()> {
    // Register all struct names first so fields may refer to any struct (via list or directly).
    for (i, s) in prog.structs.iter().enumerate() {
        c.file = s.file;
        if prog.structs[..i].iter().any(|o| o.name == s.name) {
            return err(s.line, s.col, format!("duplicate struct '{}'", s.name));
        }
    }
    for s in &prog.structs {
        c.file = s.file;
        let mut fs: Vec<(String, Type)> = vec![];
        for (n, t, weak) in &s.fields {
            if fs.iter().any(|(m, _)| m == n) {
                return err(s.line, s.col, format!("duplicate field '{}' in struct '{}'", n, s.name));
            }
            let mut t = c.resolve(t, s.line, s.col)?;
            if *weak {
                if matches!(t, Type::Ui(_)) {
                    return err(s.line, s.col, "weak is not supported for ui types");
                }
                if matches!(t, Type::Channel(_)) {
                    return err(s.line, s.col, "weak is not supported for channel types");
                }
                if matches!(t, Type::Thread) {
                    return err(s.line, s.col, "weak is not supported for thread handles");
                }
                if !matches!(t, Type::Struct(_) | Type::Enum(_) | Type::List(_) | Type::Map(..) | Type::Fn(..)) {
                    return err(s.line, s.col, "weak needs a reference type");
                }
                t = Type::Option(Box::new(t)); // reads as `T?`; lowering stores the bare target or 0
            }
            fs.push((n.clone(), t));
        }
        c.structs.push(fs);
    }
    for (i, e) in prog.enums.iter().enumerate() {
        c.file = e.file;
        if prog.enums[..i].iter().any(|o| o.name == e.name) || prog.structs.iter().any(|o| o.name == e.name) {
            return err(e.line, e.col, format!("duplicate enum '{}'", e.name));
        }
        let short = &e.name[prefix_of(&e.name).len()..];
        if prog.uses[e.file].iter().any(|m| m == short) {
            return err(e.line, e.col, format!("'{}' is a module name", short)); // `Q.A` would be ambiguous
        }
    }
    for e in &prog.enums {
        c.file = e.file;
        let mut vs: Vec<(String, Vec<(String, Type)>)> = vec![];
        for (v, fields) in &e.variants {
            if vs.iter().any(|(w, _)| w == v) {
                return err(e.line, e.col, format!("duplicate variant '{}' in enum '{}'", v, e.name));
            }
            let mut fs: Vec<(String, Type)> = vec![];
            for (n, t) in fields {
                if fs.iter().any(|(m, _)| m == n) {
                    return err(e.line, e.col, format!("duplicate field '{}' in variant '{}'", n, v));
                }
                fs.push((n.clone(), c.resolve(t, e.line, e.col)?));
            }
            vs.push((v.clone(), fs));
        }
        c.enums.push(vs);
    }
    for (s, fs) in prog.structs.iter().zip(&c.structs) {
        c.file = s.file;
        for (_, ft) in fs {
            c.check_channels_in(ft, s.line, s.col)?;
        }
    }
    for (e, vs) in prog.enums.iter().zip(&c.enums) {
        c.file = e.file;
        for (_, fs) in vs {
            for (_, ft) in fs {
                c.check_channels_in(ft, e.line, e.col)?;
            }
        }
    }
    // A struct holding itself through struct fields alone (not a list or enum) can never be built.
    // Enum edges are not followed: a recursive enum can end in another variant.
    let ns = prog.structs.len();
    for i in 0..ns {
        let mut seen = vec![false; ns];
        let mut stack = vec![i];
        while let Some(k) = stack.pop() {
            for j in c.structs[k].iter().filter_map(|(_, t)| match t { Type::Struct(j) => Some(*j), _ => None }) {
                if j == i {
                    c.file = prog.structs[i].file;
                    return err(prog.structs[i].line, prog.structs[i].col, format!("struct '{}' contains itself", prog.structs[i].name));
                }
                if !seen[j] { seen[j] = true; stack.push(j); }
            }
        }
    }
    for f in &prog.fns {
        c.file = f.file;
        let short = &f.name[prefix_of(&f.name).len()..];
        if matches!(short, "print" | "error" | "copy" | "channel" | "spawn") {
            return err(f.line, f.col, format!("'{}' is a built-in function", short));
        }
        if c.fns.contains_key(f.name.as_str()) {
            return err(f.line, f.col, format!("duplicate function '{}'", f.name));
        }
        if let Some(n) = dup_param(&f.params) {
            return err(f.line, f.col, format!("duplicate parameter '{}'", n));
        }
        let ps = f.params.iter().map(|(_, t)| c.resolve_checked(t, f.line, f.col)).collect::<R<Vec<_>>>()?;
        let ret = match &f.ret { Some(t) => c.resolve_checked(t, f.line, f.col)?, None => Type::Void };
        c.fns.insert(&f.name, (ps, ret));
    }
    c.file = 0;
    match prog.fns.iter().find(|f| f.name == "main") {
        None => return err(1, 1, "missing fn main"),
        Some(f) if !f.params.is_empty() || f.ret.is_some() => {
            return err(f.line, f.col, "main must take no parameters and return nothing")
        }
        _ => {}
    }
    for f in &prog.fns {
        c.func(f)?;
    }
    Ok(())
}

/// The type an annotation names; Err(message) if it names none.
pub fn resolve(prog: &Program, t: &TypeExpr) -> Result<Type, String> {
    match t {
        TypeExpr::List(e) => Ok(Type::List(Box::new(resolve(prog, e)?))),
        TypeExpr::Map(k, v) => match resolve(prog, k)? {
            k @ (Type::Int | Type::Str) => Ok(Type::Map(Box::new(k), Box::new(resolve(prog, v)?))),
            _ => Err("map key must be int or str".into()),
        },
        TypeExpr::Channel(e) => match resolve(prog, e)? {
            Type::Option(_) | Type::Result(_) => Err("channel element cannot be an optional or result; wrap it in a struct or enum".into()),
            t => Ok(Type::Channel(Box::new(t))),
        },
        TypeExpr::Option(e) => match resolve(prog, e)? {
            Type::Option(_) => Err("nested optional".into()),
            Type::Result(_) => Err("nested result".into()),
            t => Ok(Type::Option(Box::new(t))),
        },
        // `T?!` stays valid.
        TypeExpr::Result(e) => match resolve(prog, e)? {
            Type::Result(_) => Err("nested result".into()),
            t => Ok(Type::Result(Box::new(t))),
        },
        TypeExpr::Void => Ok(Type::Void),
        TypeExpr::Fn(ps, r) => Ok(Type::Fn(
            ps.iter().map(|p| resolve(prog, p)).collect::<Result<_, _>>()?,
            Box::new(match r { Some(r) => resolve(prog, r)?, None => Type::Void }),
        )),
        TypeExpr::Name(n) => match n.as_str() {
            "int" => Ok(Type::Int),
            "float" => Ok(Type::Float),
            "bool" => Ok(Type::Bool),
            "str" => Ok(Type::Str),
            "error" => Ok(Type::Error),
            "thread" => Ok(Type::Thread),
            _ if let Some(t) = crate::ui::type_of(n) => Ok(t),
            _ => prog.structs.iter().position(|s| &s.name == n).map(Type::Struct)
                .or_else(|| prog.enums.iter().position(|e| &e.name == n).map(Type::Enum))
                .ok_or_else(|| format!("unknown type '{}'", n)),
        },
    }
}

/// Variant name and binds of a non-wildcard pattern; `some x` / `none` name the optional's variants,
/// `ok v` / `err e` the result's.
pub fn pattern_parts(p: &Pattern) -> (&str, &[String]) {
    match p {
        Pattern::Variant { name, binds } => (name, binds),
        Pattern::Some(b) => ("some", std::slice::from_ref(b)),
        Pattern::None => ("none", &[]),
        Pattern::Ok(b) => ("ok", b.as_slice()),
        Pattern::Err(b) => ("err", std::slice::from_ref(b)),
        Pattern::Wildcard => unreachable!("wildcard has no variant"),
    }
}

fn dup_param(ps: &[(String, TypeExpr)]) -> Option<&str> {
    (1..ps.len()).find(|&k| ps[..k].iter().any(|(n, _)| *n == ps[k].0)).map(|k| ps[k].0.as_str())
}

/// The type of a `-> !` function's result.
fn ok_void() -> Type { Type::Result(Box::new(Type::Void)) }

/// What a `T?` or `T!` wraps; any other type as is.
fn payload(t: &Type) -> &Type {
    match t { Type::Option(t) | Type::Result(t) => t, t => t }
}

fn arg_count(want: usize, found: usize) -> String {
    format!("expected {} argument{}, found {}", want, if want == 1 { "" } else { "s" }, found)
}

fn terminates(b: &[Stmt]) -> bool {
    b.iter().any(|s| match &s.kind {
        StmtKind::Return(_) => true,
        StmtKind::If { branches, els: Some(e) } => branches.iter().all(|(_, b)| terminates(b)) && terminates(e),
        // The checker makes every match exhaustive.
        StmtKind::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| terminates(&a.body)),
        StmtKind::IfLet { then, els: Some(e), .. } => terminates(then) && terminates(e),
        _ => false,
    })
}

impl<'a> C<'a> {
    fn resolve(&self, t: &TypeExpr, line: u32, col: u32) -> R<Type> {
        resolve(self.prog, t).or_else(|m| err(line, col, m))
    }

    fn resolve_checked(&self, t: &TypeExpr, line: u32, col: u32) -> R<Type> {
        let ty = self.resolve(t, line, col)?;
        self.check_channels_in(&ty, line, col)?;
        Ok(ty)
    }

    fn check_sendable(&self, t: &Type, seen_s: &mut [bool], seen_e: &mut [bool], line: u32, col: u32) -> R<()> {
        match t {
            Type::Ui(_) => err(line, col, "ui types cannot be sent across threads"),
            Type::Fn(..) => err(line, col, "function values cannot be sent across threads"),
            Type::Thread => err(line, col, "thread handles cannot be sent across threads"),
            Type::List(e) | Type::Option(e) | Type::Result(e) | Type::Channel(e) => {
                self.check_sendable(e, seen_s, seen_e, line, col)
            }
            Type::Map(k, v) => {
                self.check_sendable(k, seen_s, seen_e, line, col)?;
                self.check_sendable(v, seen_s, seen_e, line, col)
            }
            Type::Struct(si) => {
                if !seen_s[*si] {
                    seen_s[*si] = true;
                    for (_, ft) in &self.structs[*si] {
                        self.check_sendable(ft, seen_s, seen_e, line, col)?;
                    }
                }
                Ok(())
            }
            Type::Enum(ei) => {
                if !seen_e[*ei] {
                    seen_e[*ei] = true;
                    for (_, fs) in &self.enums[*ei] {
                        for (_, ft) in fs {
                            self.check_sendable(ft, seen_s, seen_e, line, col)?;
                        }
                    }
                }
                Ok(())
            }
            Type::Int | Type::Float | Type::Bool | Type::Str | Type::Void | Type::Error => Ok(()),
        }
    }

    fn check_channels_in(&self, t: &Type, line: u32, col: u32) -> R<()> {
        match t {
            Type::Channel(e) => {
                let (mut seen_s, mut seen_e) = (vec![false; self.structs.len()], vec![false; self.enums.len()]);
                self.check_sendable(e, &mut seen_s, &mut seen_e, line, col)?;
                self.check_channels_in(e, line, col)
            }
            Type::List(e) | Type::Option(e) | Type::Result(e) => self.check_channels_in(e, line, col),
            Type::Map(k, v) => {
                self.check_channels_in(k, line, col)?;
                self.check_channels_in(v, line, col)
            }
            Type::Fn(ps, r) => {
                for p in ps { self.check_channels_in(p, line, col)?; }
                self.check_channels_in(r, line, col)
            }
            _ => Ok(()),
        }
    }

    fn show(&self, t: &Type) -> String {
        match t {
            Type::Int => "int".into(),
            Type::Float => "float".into(),
            Type::Bool => "bool".into(),
            Type::Str => "str".into(),
            Type::Void => "void".into(),
            Type::List(e) => format!("list[{}]", self.show(e)),
            Type::Map(k, v) => format!("map[{}, {}]", self.show(k), self.show(v)),
            Type::Channel(e) => format!("channel[{}]", self.show(e)),
            Type::Thread => "thread".into(),
            Type::Struct(i) => self.prog.structs[*i].name.clone(),
            Type::Enum(i) => self.prog.enums[*i].name.clone(),
            Type::Option(t) => format!("{}?", self.show(t)),
            Type::Result(t) if **t == Type::Void => "!".into(),
            Type::Result(t) => format!("{}!", self.show(t)),
            Type::Error => "error".into(),
            Type::Ui(k) => crate::ui::type_name(*k).into(),
            Type::Fn(ps, r) => {
                let ps: Vec<String> = ps.iter().map(|p| self.show(p)).collect();
                match &**r {
                    Type::Void => format!("fn({})", ps.join(", ")),
                    r => format!("fn({}) -> {}", ps.join(", "), self.show(r)),
                }
            }
        }
    }

    fn want(&self, want: &Type, got: &Type, line: u32, col: u32) -> R<()> {
        if want == got { Ok(()) } else { err(line, col, format!("expected {}, found {}", self.show(want), self.show(got))) }
    }

    /// Check `e` where a `want` is expected; a `T` given for a wrapper of `T` (`T?`, `T!`) and an `error`
    /// given for a `T!` (err) are marked for wrapping.
    fn coerce(&self, want: &Type, e: &Expr) -> R<()> {
        let t = self.expr(e, Some(want))?;
        let kind = match want {
            _ if t == Type::Void => None,
            Type::Option(inner) if **inner == t => Some(WrapKind::Some),
            Type::Result(inner) if **inner == t => Some(WrapKind::Ok),
            Type::Result(_) if t == Type::Error => Some(WrapKind::Err),
            _ => None,
        };
        *e.wrap.borrow_mut() = kind.map(|k| (k, want.clone()));
        if kind.is_some() { Ok(()) } else { self.want(want, &t, e.line, e.col) }
    }

    fn func(&mut self, f: &FnDecl) -> R<()> {
        let (ps, ret) = self.fns[f.name.as_str()].clone();
        self.file = f.file;
        self.prefix = prefix_of(&f.name);
        self.ret = ret.clone();
        self.loops = 0;
        let mut scope = HashMap::new();
        for ((n, _), t) in f.params.iter().zip(ps) {
            self.not_enum(n, f.line, f.col)?;
            scope.insert(n.clone(), (t, false, false));
        }
        self.scopes = vec![scope];
        self.block(&f.body)?;
        if ret != Type::Void && ret != ok_void() && !terminates(&f.body) {
            return err(f.line, f.col, "missing return");
        }
        Ok(())
    }

    fn block(&mut self, b: &[Stmt]) -> R<()> {
        self.scopes.push(HashMap::new());
        for s in b {
            self.stmt(s)?;
        }
        self.scopes.pop();
        Ok(())
    }

    /// Check `b` as a loop body with `var` (immutable) bound to `t`.
    fn loop_body(&mut self, var: &str, t: Type, b: &[Stmt], l: u32, c: u32) -> R<()> {
        self.not_enum(var, l, c)?;
        self.scopes.push(HashMap::from([(var.to_string(), (t, false, false))]));
        self.loops += 1;
        let r = self.block(b);
        self.loops -= 1;
        self.scopes.pop();
        r
    }

    fn lookup(&self, n: &str) -> Option<&(Type, bool, bool)> {
        self.scopes.iter().rev().find_map(|s| s.get(n))
    }

    fn stmt(&mut self, s: &Stmt) -> R<()> {
        match &s.kind {
            StmtKind::Let { mutable, name, ty, value } => {
                let vt = match ty {
                    Some(t) => {
                        let d = self.resolve_checked(t, s.line, s.col)?;
                        self.coerce(&d, value)?;
                        d
                    }
                    None => self.expr(value, None)?,
                };
                if vt == Type::Void {
                    return err(value.line, value.col, "cannot bind a void value");
                }
                self.not_enum(name, s.line, s.col)?;
                self.scopes.last_mut().unwrap().insert(name.clone(), (vt, *mutable, true));
            }
            StmtKind::Assign { target, op, value } => {
                if let ExprKind::Name(n) = &target.kind {
                    match self.lookup(n) {
                        Some((_, false, true)) => return err(s.line, s.col, format!("cannot assign to let variable '{}'", n)),
                        Some((_, false, false)) => return err(s.line, s.col, format!("cannot assign to '{}'", n)),
                        None => return err(target.line, target.col, format!("unknown name '{}'", n)),
                        _ => {}
                    }
                }
                let tt = self.expr(target, None)?;
                self.coerce(&tt, value)?;
                match op {
                    None => {}
                    Some(BinOp::Add) if matches!(tt, Type::Int | Type::Float | Type::Str) => {}
                    Some(BinOp::Sub) if matches!(tt, Type::Int | Type::Float) => {}
                    _ => return err(s.line, s.col, format!("cannot apply compound assignment to {}", self.show(&tt))),
                }
            }
            StmtKind::If { branches, els } => {
                for (c, b) in branches {
                    let t = self.expr(c, None)?;
                    self.want(&Type::Bool, &t, c.line, c.col)?;
                    self.block(b)?;
                }
                if let Some(b) = els { self.block(b)?; }
            }
            StmtKind::While { cond, body } => {
                let t = self.expr(cond, None)?;
                self.want(&Type::Bool, &t, cond.line, cond.col)?;
                self.loops += 1;
                let r = self.block(body);
                self.loops -= 1;
                r?;
            }
            StmtKind::ForIn { var, iter, body } => match self.expr(iter, None)? {
                Type::List(e) | Type::Map(e, _) => self.loop_body(var, *e, body, s.line, s.col)?,
                t => return err(iter.line, iter.col, format!("cannot iterate over {}", self.show(&t))),
            },
            StmtKind::ForRange { var, start, end, body } => {
                for e in [start, end] {
                    let t = self.expr(e, None)?;
                    self.want(&Type::Int, &t, e.line, e.col)?;
                }
                self.loop_body(var, Type::Int, body, s.line, s.col)?;
            }
            StmtKind::Match { subject, arms } => self.match_stmt(subject, arms, s)?,
            StmtKind::IfLet { name, value, then, els } => {
                let vt = self.expr(value, None)?;
                let Type::Option(t) = vt.clone() else {
                    return err(value.line, value.col, format!("expected an optional, found {}", self.show(&vt)));
                };
                self.not_enum(name, s.line, s.col)?;
                self.scopes.push(HashMap::from([(name.clone(), (*t, false, false))]));
                let r = self.block(then);
                self.scopes.pop();
                r?;
                if let Some(b) = els { self.block(b)?; }
            }
            StmtKind::Return(v) => {
                let ret = self.ret.clone();
                match v {
                    Some(e) => self.coerce(&ret, e)?,
                    None if ret == ok_void() => {}
                    None => self.want(&ret, &Type::Void, s.line, s.col)?,
                }
            }
            StmtKind::Break | StmtKind::Continue if self.loops == 0 => {
                let w = if matches!(s.kind, StmtKind::Break) { "break" } else { "continue" };
                return err(s.line, s.col, format!("{} outside loop", w));
            }
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Expr(e) => {
                if let Type::Result(_) = self.expr(e, None)? {
                    return err(e.line, e.col, "result is ignored (use try, match or unwrap)");
                }
            }
        }
        Ok(())
    }

    fn match_stmt(&mut self, subject: &Expr, arms: &[MatchArm], s: &Stmt) -> R<()> {
        let st = self.expr(subject, None)?;
        // An optional matches like an enum with variants `none` and `some(value)`.
        let (what, variants) = match &st {
            Type::Enum(ei) => (format!("enum '{}'", self.prog.enums[*ei].name), self.enums[*ei].clone()),
            Type::Option(t) => (self.show(&st), vec![("none".into(), vec![]), ("some".into(), vec![("value".into(), (**t).clone())])]),
            Type::Result(t) => {
                let ok = if **t == Type::Void { vec![] } else { vec![("value".into(), (**t).clone())] };
                (self.show(&st), vec![("ok".into(), ok), ("err".into(), vec![("error".into(), Type::Error)])])
            }
            _ => return err(subject.line, subject.col, format!("cannot match on {}", self.show(&st))),
        };
        let mut covered: Vec<&str> = vec![];
        let mut wild = false;
        for a in arms {
            if wild {
                return err(a.line, a.col, "'_' must be the last arm");
            }
            let binds: Vec<(String, (Type, bool, bool))> = match &a.pat {
                Pattern::Wildcard => {
                    wild = true;
                    vec![]
                }
                pat => {
                    let (name, binds) = pattern_parts(pat);
                    let Some((_, fields)) = variants.iter().find(|(v, _)| v == name) else {
                        return err(a.line, a.col, format!("{} has no variant '{}'", what, name));
                    };
                    if covered.contains(&name) {
                        return err(a.line, a.col, format!("duplicate arm for '{}'", name));
                    }
                    covered.push(name);
                    if binds.len() != fields.len() {
                        return err(a.line, a.col, format!("variant '{}' has {} fields", name, fields.len()));
                    }
                    for b in binds { self.not_enum(b, a.line, a.col)?; }
                    binds.iter().zip(fields).map(|(b, (_, t))| (b.clone(), (t.clone(), false, false))).collect()
                }
            };
            self.scopes.push(binds.into_iter().collect());
            let r = self.block(&a.body);
            self.scopes.pop();
            r?;
        }
        if !wild {
            if let Some((v, _)) = variants.iter().find(|(v, _)| !covered.contains(&v.as_str())) {
                return err(s.line, s.col, format!("match is missing '{}'", v));
            }
        }
        Ok(())
    }

    /// Check `name: value` fields of a struct literal or enum variant against `decl`; `what` names the owner.
    fn named_fields(&self, decl: &[(String, Type)], fields: &[(String, Expr)], what: &str, l: u32, c: u32) -> R<()> {
        for (k, (f, v)) in fields.iter().enumerate() {
            if fields[..k].iter().any(|(g, _)| g == f) {
                return err(v.line, v.col, format!("duplicate field '{}'", f));
            }
            let Some((_, ft)) = decl.iter().find(|(g, _)| g == f) else {
                return err(v.line, v.col, format!("{} has no field '{}'", what, f));
            };
            self.coerce(ft, v)?;
        }
        if let Some((f, _)) = decl.iter().find(|(f, _)| !fields.iter().any(|(g, _)| g == f)) {
            return err(l, c, format!("missing field '{}'", f));
        }
        Ok(())
    }

    /// Variables may not reuse the name of an enum or a used module of their file (`Name.x` would be ambiguous).
    fn not_enum(&self, n: &str, l: u32, c: u32) -> R<()> {
        let own = format!("{}{}", self.prefix, n);
        if self.prog.enums.iter().any(|e| e.name == own) {
            err(l, c, format!("'{}' is an enum name", n))
        } else if self.prog.uses[self.file].iter().any(|m| m == n) {
            err(l, c, format!("'{}' is a module name", n))
        } else {
            Ok(())
        }
    }

    /// Check `args` against param types `ps`.
    fn args(&self, ps: &[Type], args: &[Expr], line: u32, col: u32) -> R<()> {
        if ps.len() != args.len() {
            return err(line, col, arg_count(ps.len(), args.len()));
        }
        for (p, a) in ps.iter().zip(args) {
            self.coerce(p, a)?;
        }
        Ok(())
    }

    fn expr(&self, e: &Expr, expect: Option<&Type>) -> R<Type> {
        let (l, c) = (e.line, e.col);
        let t = match &e.kind {
            ExprKind::Int(_) => Type::Int,
            ExprKind::Float(_) => Type::Float,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(_) => Type::Str,
            ExprKind::None => match expect {
                Some(t @ Type::Option(_)) => t.clone(),
                Some(Type::Result(t)) if matches!(**t, Type::Option(_)) => (**t).clone(),
                Some(t) => return err(l, c, format!("expected {}, found none", self.show(t))),
                None => return err(l, c, "cannot infer the type of none"),
            },
            ExprKind::Name(n) => match (self.lookup(n), self.fns.get(n.as_str())) {
                (Some((t, ..)), _) => t.clone(),
                (None, Some((ps, r))) => Type::Fn(ps.clone(), Box::new(r.clone())),
                (None, None) => return err(l, c, format!("unknown name '{}'", n)),
            },
            ExprKind::List(items) => {
                // The expected type passes through a wrap: `[]` where `list[int]?` is expected.
                let want_elem = match expect.map(payload).map(payload) { Some(Type::List(t)) => Some((**t).clone()), _ => None };
                let elem = match (items.first(), want_elem) {
                    (None, Some(t)) => t,
                    (None, None) => return err(l, c, "cannot infer type of empty list"),
                    (Some(f), w) => match w { Some(t) => t, None => self.expr(f, None)? },
                };
                if let (Type::Void, Some(f)) = (&elem, items.first()) {
                    return err(f.line, f.col, "cannot use a void value");
                }
                for it in items {
                    self.coerce(&elem, it)?;
                }
                Type::List(Box::new(elem))
            }
            ExprKind::MapLit(items) => {
                // Like a list literal: the expected type (through a wrap) or the first entry decides.
                let (kt, vt) = match (items.first(), expect.map(payload).map(payload)) {
                    (_, Some(Type::Map(k, v))) => ((**k).clone(), (**v).clone()),
                    (None, _) => return err(l, c, "cannot infer type of empty map"),
                    (Some((k, v)), _) => (self.expr(k, None)?, self.expr(v, None)?),
                };
                if !matches!(kt, Type::Int | Type::Str) {
                    return err(l, c, "map key must be int or str");
                }
                if let (Type::Void, Some((_, v))) = (&vt, items.first()) {
                    return err(v.line, v.col, "cannot use a void value");
                }
                for (k, v) in items {
                    self.coerce(&kt, k)?;
                    self.coerce(&vt, v)?;
                }
                Type::Map(Box::new(kt), Box::new(vt))
            }
            ExprKind::Unary(op, x) => {
                let want = if *op == UnOp::Neg { Type::Int } else { Type::Bool };
                let t = self.expr(x, None)?;
                if *op == UnOp::Neg && t == Type::Float { return self.done(e, t); }
                self.want(&want, &t, x.line, x.col)?;
                want
            }
            ExprKind::Binary(op, a, b) => {
                let ta = self.expr(a, None)?;
                let tb = self.expr(b, Some(&ta))?;
                let opt = matches!(ta, Type::Option(_)) || matches!(tb, Type::Option(_));
                if ta != tb && (opt || matches!((&ta, &tb), (Type::Int, Type::Float) | (Type::Float, Type::Int))) {
                    let verb = match op {
                        BinOp::Add => "add", BinOp::Sub => "subtract", BinOp::Mul => "multiply", BinOp::Div => "divide",
                        BinOp::Rem => "take the remainder of", BinOp::And | BinOp::Or => "combine", _ => "compare",
                    };
                    return err(l, c, format!("cannot {} {} and {}", verb, self.show(&ta), self.show(&tb)));
                }
                self.want(&ta, &tb, b.line, b.col)?;
                match op {
                    BinOp::Add if matches!(ta, Type::Int | Type::Float | Type::Str) => ta,
                    BinOp::Add => return err(l, c, format!("cannot add {}", self.show(&ta))),
                    BinOp::Sub | BinOp::Mul | BinOp::Div if ta == Type::Float => ta,
                    BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                        self.want(&Type::Int, &ta, a.line, a.col)?;
                        Type::Int
                    }
                    BinOp::Eq | BinOp::Ne => {
                        if !matches!(ta, Type::Int | Type::Float | Type::Bool | Type::Str) {
                            return err(l, c, format!("cannot compare {}", self.show(&ta)));
                        }
                        Type::Bool
                    }
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        if ta != Type::Float { self.want(&Type::Int, &ta, a.line, a.col)?; }
                        Type::Bool
                    }
                    BinOp::And | BinOp::Or => {
                        self.want(&Type::Bool, &ta, a.line, a.col)?;
                        Type::Bool
                    }
                }
            }
            ExprKind::Call { name, args } => {
                if name == "print" {
                    if args.len() != 1 {
                        return err(l, c, arg_count(1, args.len()));
                    }
                    let t = self.expr(&args[0], None)?;
                    if !matches!(t, Type::Int | Type::Float | Type::Bool | Type::Str) {
                        return err(args[0].line, args[0].col, format!("cannot print {}", self.show(&t)));
                    }
                    Type::Void
                } else if name == "error" {
                    self.args(&[Type::Str], args, l, c)?;
                    Type::Error
                } else if name == "copy" {
                    if args.len() != 1 {
                        return err(l, c, arg_count(1, args.len()));
                    }
                    match self.expr(&args[0], expect)? {
                        Type::Void => return err(args[0].line, args[0].col, "cannot use a void value"),
                        t => t,
                    }
                } else if name == "channel" {
                    if !args.is_empty() {
                        return err(l, c, arg_count(0, args.len()));
                    }
                    match expect.map(payload).map(payload) {
                        Some(t @ Type::Channel(_)) => {
                            self.check_channels_in(t, l, c)?;
                            t.clone()
                        }
                        _ => return err(l, c, "cannot infer the type of channel"),
                    }
                } else if name == "spawn" {
                    if args.len() != 1 {
                        return err(l, c, arg_count(1, args.len()));
                    }
                    match &args[0].kind {
                        ExprKind::Closure { params, ret, body } => {
                            if !params.is_empty() || ret.is_some() {
                                return err(args[0].line, args[0].col, "spawn expects fn() with no parameters and no return value");
                            }
                            self.expr(&args[0], None)?;
                            let (mut seen_s, mut seen_e) = (vec![false; self.structs.len()], vec![false; self.enums.len()]);
                            for n in crate::lower::scan_free(params, body) {
                                if let Some((cap_ty, mutable, _)) = self.lookup(&n) {
                                    if *mutable {
                                        return err(args[0].line, args[0].col, format!("spawn closure cannot capture var '{}'", n));
                                    }
                                    self.check_sendable(cap_ty, &mut seen_s, &mut seen_e, args[0].line, args[0].col)?;
                                }
                            }
                            Type::Thread
                        }
                        ExprKind::Name(fn_name) if self.lookup(fn_name).is_none() => {
                            let Some((ps, ret)) = self.fns.get(fn_name.as_str()) else {
                                return err(args[0].line, args[0].col, format!("unknown name '{}'", fn_name));
                            };
                            if !ps.is_empty() || *ret != Type::Void {
                                return err(args[0].line, args[0].col, "spawn expects fn() with no parameters and no return value");
                            }
                            self.done(&args[0], Type::Fn(vec![], Box::new(Type::Void)))?;
                            Type::Thread
                        }
                        _ => return err(args[0].line, args[0].col, "spawn needs a fn(): ... closure or top-level function"),
                    }
                } else if let Some((ps, ret)) = crate::fs::signature(name).or_else(|| crate::ui::signature(name)) {
                    self.args(&ps, args, l, c)?;
                    ret
                } else if let Some((t, ..)) = self.lookup(name) {
                    let Type::Fn(ps, ret) = t.clone() else {
                        return err(l, c, format!("'{}' is not a function", name));
                    };
                    self.args(&ps, args, l, c)?;
                    *ret
                } else {
                    let Some((ps, ret)) = self.fns.get(name.as_str()) else {
                        return err(l, c, format!("unknown function '{}'", name));
                    };
                    self.args(ps, args, l, c)?;
                    ret.clone()
                }
            }
            ExprKind::StructLit { name, fields } => {
                let Some(i) = self.prog.structs.iter().position(|s| &s.name == name) else {
                    return err(l, c, format!("unknown struct '{}'", name));
                };
                self.named_fields(&self.structs[i], fields, &format!("struct '{}'", name), l, c)?;
                Type::Struct(i)
            }
            ExprKind::EnumLit { enum_name, variant, fields } => {
                let Some(i) = self.prog.enums.iter().position(|e| &e.name == enum_name) else {
                    return err(l, c, format!("unknown enum '{}'", enum_name));
                };
                let Some((_, decl)) = self.enums[i].iter().find(|(v, _)| v == variant) else {
                    return err(l, c, format!("enum '{}' has no variant '{}'", enum_name, variant));
                };
                self.named_fields(decl, fields, &format!("variant '{}'", variant), l, c)?;
                Type::Enum(i)
            }
            ExprKind::Field(x, f) => match self.expr(x, None)? {
                Type::Struct(i) => match self.structs[i].iter().find(|(g, _)| g == f) {
                    Some((_, t)) => t.clone(),
                    None => return err(l, c, format!("struct '{}' has no field '{}'", self.prog.structs[i].name, f)),
                },
                Type::Error if f == "message" => Type::Str,
                Type::Error => return err(l, c, format!("error has no field '{}'", f)),
                t => return err(l, c, format!("{} has no fields", self.show(&t))),
            },
            ExprKind::Index(x, i) => {
                let tx = self.expr(x, None)?;
                if let Type::Map(k, v) = &tx {
                    self.coerce(k, i)?;
                    return self.done(e, (**v).clone());
                }
                let ti = self.expr(i, None)?;
                self.want(&Type::Int, &ti, i.line, i.col)?;
                match tx {
                    Type::List(t) => *t,
                    Type::Str => return err(l, c, "cannot index str"),
                    t => return err(l, c, format!("cannot index {}", self.show(&t))),
                }
            }
            ExprKind::Method { recv, name, args } => {
                if let ExprKind::Name(m) = &recv.kind {
                    if crate::modules::STD.contains(&m.as_str()) && self.lookup(m).is_none() {
                        return err(recv.line, recv.col, format!("'{}' is not imported (add 'use {}')", m, m));
                    }
                }
                let tr = self.expr(recv, None)?;
                let m = name.as_str();
                match (&tr, m) {
                    (Type::List(_) | Type::Str, "len") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Int, "to_float") => { self.args(&[], args, l, c)?; Type::Float }
                    (Type::Float, "to_int") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Float | Type::Int | Type::Bool, "to_str") => { self.args(&[], args, l, c)?; Type::Str }
                    (Type::List(_), "pop") => { self.args(&[], args, l, c)?; match tr { Type::List(t) => *t, _ => unreachable!() } }
                    (Type::List(t), "push") => { self.args(&[(**t).clone()], args, l, c)?; Type::Void }
                    (Type::Str, "slice") => { self.args(&[Type::Int, Type::Int], args, l, c)?; Type::Str }
                    (Type::Str, "contains") => { self.args(&[Type::Str], args, l, c)?; Type::Bool }
                    (Type::Str, "find") => { self.args(&[Type::Str], args, l, c)?; Type::Option(Box::new(Type::Int)) }
                    (Type::Str, "to_int") => { self.args(&[], args, l, c)?; Type::Option(Box::new(Type::Int)) }
                    (Type::Str, "split") => { self.args(&[Type::Str], args, l, c)?; Type::List(Box::new(Type::Str)) }
                    (Type::List(t), "join") if **t == Type::Str => { self.args(&[Type::Str], args, l, c)?; Type::Str }
                    (Type::List(_), "join") => return err(l, c, "join needs list[str]"),
                    (Type::List(_), "slice") => { self.args(&[Type::Int, Type::Int], args, l, c)?; tr.clone() }
                    (Type::List(t), "contains") if matches!(**t, Type::Int | Type::Bool | Type::Float | Type::Str) => {
                        self.args(&[(**t).clone()], args, l, c)?;
                        Type::Bool
                    }
                    (Type::List(_), "contains") => return err(l, c, format!("cannot search {}", self.show(&tr))),
                    (Type::Map(..), "len") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Map(k, _), "keys") => { self.args(&[], args, l, c)?; Type::List(k.clone()) }
                    (Type::Map(k, _), "contains" | "remove") => { self.args(&[(**k).clone()], args, l, c)?; Type::Bool }
                    (Type::Map(_, v), "get") if matches!(**v, Type::Option(_) | Type::Result(_)) => {
                        return err(l, c, format!("get on {} would nest an optional; use contains and [ ]", self.show(&tr)));
                    }
                    (Type::Map(k, v), "get") => { self.args(&[(**k).clone()], args, l, c)?; Type::Option(v.clone()) }
                    (Type::Ui(k), _) if crate::ui::method(*k, m).is_some() => {
                        let (ps, ret, _) = crate::ui::method(*k, m).unwrap();
                        self.args(&ps, args, l, c)?;
                        ret
                    }
                    (Type::Channel(t), "send") => { self.args(&[(**t).clone()], args, l, c)?; Type::Void }
                    (Type::Channel(t), "recv" | "try_recv") => { self.args(&[], args, l, c)?; Type::Option(t.clone()) }
                    (Type::Channel(_), "close") => { self.args(&[], args, l, c)?; Type::Void }
                    (Type::Thread, "join") => { self.args(&[], args, l, c)?; Type::Void }
                    (Type::Option(t) | Type::Result(t), "unwrap") => { self.args(&[], args, l, c)?; (**t).clone() }
                    _ => return err(l, c, format!("no method '{}' on {}", name, self.show(&tr))),
                }
            }
            ExprKind::Try(x) => {
                if !matches!(self.ret, Type::Result(_)) {
                    return err(l, c, "try needs a function that returns '!'");
                }
                match self.expr(x, None)? {
                    Type::Result(t) => *t,
                    t => return err(x.line, x.col, format!("expected a result, found {}", self.show(&t))),
                }
            }
            ExprKind::Closure { params, ret, body } => {
                if let Some(n) = dup_param(params) {
                    return err(l, c, format!("duplicate parameter '{}'", n));
                }
                let ps = params.iter().map(|(_, t)| self.resolve_checked(t, l, c)).collect::<R<Vec<_>>>()?;
                let rt = match ret { Some(t) => self.resolve_checked(t, l, c)?, None => Type::Void };
                let mut scope = HashMap::new();
                for ((n, _), t) in params.iter().zip(&ps) {
                    self.not_enum(n, l, c)?;
                    scope.insert(n.clone(), (t.clone(), false, false));
                }
                // The body sees the enclosing variables; `return`, `try` and loops are its own.
                let mut scopes = self.scopes.clone();
                scopes.push(scope);
                let mut sub = C {
                    prog: self.prog, structs: self.structs.clone(), enums: self.enums.clone(), fns: self.fns.clone(),
                    scopes, ret: rt.clone(), loops: 0, file: self.file, prefix: self.prefix.clone(),
                };
                sub.block(body)?;
                if rt != Type::Void && rt != ok_void() && !terminates(body) {
                    return err(l, c, "missing return");
                }
                Type::Fn(ps, Box::new(rt))
            }
        };
        self.done(e, t)
    }

    fn done(&self, e: &Expr, t: Type) -> R<Type> {
        *e.ty.borrow_mut() = Some(t.clone());
        Ok(t)
    }
}
