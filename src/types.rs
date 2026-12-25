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
pub enum UiKind { Window, TextBox, Button, Canvas, Box, Label, Input, CheckBox, ListBox, DropDown, Menu, Timer, Image }

impl Type {
    /// Heap (reference-counted) types.
    pub fn is_ref(&self) -> bool {
        matches!(self, Type::Str | Type::List(_) | Type::Map(..) | Type::Struct(_) | Type::Enum(_) | Type::Option(_) | Type::Result(_) | Type::Error | Type::Fn(..) | Type::Ui(_) | Type::Channel(_) | Type::Thread)
    }
}

use crate::ast::*;
use crate::autofix::{self, Fix, Match, Place};
use crate::error::{err, CompileError};
use std::cell::RefCell;
use std::collections::HashMap;

/// Hint for another value that is added to a str.
const TO_TEXT: &str = " (use '.to_str()' to make it text)";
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
    /// Per file: whether it says `use autofix`.
    autofix: &'a [bool],
    /// The fix that ended this pass; shared with the checkers of closure bodies.
    edit: &'a RefCell<Option<Edit>>,
}

/// One autofix to make in the AST: the name (or match pattern) at address `key` becomes `to`.
struct Edit {
    key: usize,
    /// The declared name: `m.greet` where module `m` itself writes `greet`.
    to: String,
    /// `to` is no local variable, so before a `.` it is an enum or a module.
    item: bool,
    fix: Fix,
}

/// Names that would be valid somewhere: (as written there, as declared).
type Pool = Vec<(String, String)>;

/// Identity of an AST node within one pass, while nothing in the AST moves.
fn addr<T>(x: &T) -> usize {
    x as *const T as usize
}

/// Names that are written as they are declared.
fn plain<'n>(names: impl IntoIterator<Item = &'n str>) -> Pool {
    names.into_iter().map(|n| (n.to_string(), n.to_string())).collect()
}

/// Type-check `prog`, filling `Expr.ty` on every expression. An error comes with its file index.
pub fn check(prog: &Program) -> Result<(), (usize, CompileError)> {
    pass(prog, &[], &RefCell::new(None), &mut 0)
}

/// `check`, but typos in a file `i` with `autofix[i]` are fixed in `prog` instead of being errors.
/// The fixes made are added to `fixes`, also when a later error is returned.
pub fn check_with_autofix(prog: &mut Program, autofix: &[bool], fixes: &mut Vec<Fix>) -> Result<(), (usize, CompileError)> {
    // A pass ends at its first fix; the next one sees the fixed AST, so every rule holds for the fixed names too.
    let (edit, mut done) = (RefCell::new(None), 0);
    loop {
        let r = pass(prog, autofix, &edit, &mut done);
        let Some(e) = edit.take() else { return r };
        let fix = e.fix.clone();
        apply(prog, e);
        fixes.push(fix);
    }
}

/// One run over `prog`, up to the first error or fix. The first `done` functions were checked by earlier passes.
fn pass(prog: &Program, autofix: &[bool], edit: &RefCell<Option<Edit>>, done: &mut usize) -> Result<(), (usize, CompileError)> {
    let mut c = C {
        prog, structs: vec![], enums: vec![], fns: HashMap::new(), scopes: vec![], ret: Type::Void, loops: 0,
        file: 0, prefix: String::new(), autofix, edit,
    };
    decls(&mut c, prog, done).map_err(|e| (c.file, e))
}

fn apply(prog: &mut Program, e: Edit) {
    let enums = prog.enums.iter().map(|e| e.name.clone()).collect();
    let mut a = Apply { modules: prog.uses[e.fix.file].clone(), enums, e, hit: false };
    for t in prog.consts.iter_mut().filter_map(|c| c.ty.as_mut()) { a.ty(t); }
    for s in &mut prog.structs {
        for (_, t, _) in &mut s.fields { a.ty(t); }
    }
    for e in &mut prog.enums {
        for (_, t) in e.variants.iter_mut().flat_map(|(_, fs)| fs) { a.ty(t); }
    }
    for f in &mut prog.fns { a.callable(&mut f.params, &mut f.ret, &mut f.body); }
    assert!(a.hit, "autofix of '{}' found no node", a.e.fix.from);
}

/// Finds the node of an `Edit` and changes it.
struct Apply {
    e: Edit,
    enums: Vec<String>,
    /// Modules used by the edited file.
    modules: Vec<String>,
    hit: bool,
}

impl Apply {
    fn name(&mut self, n: &mut String) {
        if addr(n) == self.e.key {
            *n = self.e.to.clone();
            self.hit = true;
        }
    }

    fn ty(&mut self, t: &mut TypeExpr) {
        match t {
            TypeExpr::Name(n) => self.name(n),
            TypeExpr::List(e) | TypeExpr::Option(e) | TypeExpr::Result(e) | TypeExpr::Channel(e) => self.ty(e),
            TypeExpr::Map(k, v) => { self.ty(k); self.ty(v); }
            TypeExpr::Fn(ps, r) => {
                for p in ps { self.ty(p); }
                if let Some(r) = r { self.ty(r); }
            }
            TypeExpr::Void => {}
        }
    }

    fn callable(&mut self, params: &mut [(String, TypeExpr)], ret: &mut Option<TypeExpr>, body: &mut [Stmt]) {
        for (_, t) in params { self.ty(t); }
        if let Some(r) = ret { self.ty(r); }
        self.block(body);
    }

    fn block(&mut self, b: &mut [Stmt]) {
        for s in b { self.stmt(s); }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Let { ty, value, .. } => {
                if let Some(t) = ty { self.ty(t); }
                self.expr(value);
            }
            StmtKind::Assign { target, value, .. } => { self.expr(target); self.expr(value); }
            StmtKind::If { branches, els } => {
                for (c, b) in branches { self.expr(c); self.block(b); }
                if let Some(b) = els { self.block(b); }
            }
            StmtKind::While { cond, body } => { self.expr(cond); self.block(body); }
            StmtKind::ForIn { iter, body, .. } => { self.expr(iter); self.block(body); }
            StmtKind::ForRange { start, end, body, .. } => { self.expr(start); self.expr(end); self.block(body); }
            StmtKind::Match { subject, arms } => {
                self.expr(subject);
                for a in arms {
                    if addr(&a.pat) == self.e.key {
                        let binds = pattern_parts(&a.pat).1.to_vec();
                        a.pat = match self.e.to.as_str() {
                            b @ ("true" | "false") if binds.is_empty() => Pattern::Lit(Expr { // keywords, so no enum has them
                                kind: ExprKind::Bool(b == "true"), line: a.line, col: a.col, ty: RefCell::new(None), wrap: RefCell::new(None),
                            }),
                            name => Pattern::Variant { name: name.into(), binds },
                        };
                        self.hit = true;
                    }
                    self.block(&mut a.body);
                }
            }
            StmtKind::IfLet { value, then, els, .. } => {
                self.expr(value);
                self.block(then);
                if let Some(b) = els { self.block(b); }
            }
            StmtKind::Return(Some(e)) | StmtKind::Expr(e) => self.expr(e),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Name(n) => {
                self.name(n);
                match n.as_str() { // keywords: only a fix makes these a name
                    "true" => e.kind = ExprKind::Bool(true),
                    "false" => e.kind = ExprKind::Bool(false),
                    "none" => e.kind = ExprKind::None,
                    _ => {}
                }
            }
            ExprKind::Call { name, args } => {
                self.name(name);
                for a in args { self.expr(a); }
            }
            ExprKind::StructLit { name, fields } => {
                self.name(name);
                for (f, v) in fields { self.name(f); self.expr(v); }
            }
            ExprKind::EnumLit { enum_name, variant, fields } => {
                self.name(enum_name);
                self.name(variant);
                for (f, v) in fields { self.name(f); self.expr(v); }
            }
            ExprKind::List(v) | ExprKind::FStr(v) => for x in v { self.expr(x) },
            ExprKind::MapLit(v) => for (k, x) in v { self.expr(k); self.expr(x); },
            ExprKind::Unary(_, x) | ExprKind::Try(x) => self.expr(x),
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => { self.expr(a); self.expr(b); }
            ExprKind::Field(x, f) => {
                self.name(f);
                if let Some(q) = self.item(x) {
                    e.kind = if self.enums.contains(&q) {
                        ExprKind::EnumLit { enum_name: q, variant: f.clone(), fields: vec![] }
                    } else {
                        ExprKind::Name(format!("{q}.{f}"))
                    };
                }
            }
            ExprKind::Method { recv, name, args } => {
                self.name(name);
                for a in args.iter_mut() { self.expr(a); }
                if let Some(q) = self.item(recv) {
                    e.kind = if self.enums.contains(&q) {
                        ExprKind::EnumLit { enum_name: q, variant: name.clone(), fields: vec![] }
                    } else {
                        ExprKind::Call { name: format!("{q}.{name}"), args: std::mem::take(args) }
                    };
                }
            }
            ExprKind::Closure { params, ret, body } => self.callable(params, ret, body),
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::None => {}
        }
    }

    /// Visit `x`, the part before a `.`; the enum or module it was just fixed to, if it was: the parser
    /// could not see `x.name` as one qualified name.
    fn item(&mut self, x: &mut Expr) -> Option<String> {
        let before = self.hit;
        self.expr(x);
        match &x.kind {
            ExprKind::Name(n) if self.hit && !before && self.e.item && (self.enums.contains(n) || self.modules.contains(n)) => Some(n.clone()),
            _ => None,
        }
    }
}

/// `m.` for an item `m.name` of module `m`; empty for an entry-file item.
fn prefix_of(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(m, _)| format!("{m}."))
}

fn decls<'a>(c: &mut C<'a>, prog: &'a Program, done: &mut usize) -> R<()> {
    // Register all struct names first so fields may refer to any struct (via list or directly).
    for (i, s) in prog.structs.iter().enumerate() {
        c.file = s.file;
        if prog.structs[..i].iter().any(|o| o.name == s.name) {
            return err(s.line, s.col, format!("duplicate struct '{}'", s.name));
        }
    }
    for s in &prog.structs {
        c.file = s.file;
        c.prefix = prefix_of(&s.name);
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
        c.prefix = prefix_of(&e.name);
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
    for (i, k) in prog.consts.iter().enumerate() {
        c.file = k.file;
        c.prefix = prefix_of(&k.name);
        let short = &k.name[c.prefix.len()..];
        let what = if BUILTINS.contains(&short) || NUMBER_FNS.iter().any(|(n, _)| *n == short) {
            "a built-in function"
        } else if prog.fns.iter().any(|f| f.name == k.name) {
            "a function name"
        } else if prog.structs.iter().any(|s| s.name == k.name) {
            "a struct name"
        } else if prog.enums.iter().any(|e| e.name == k.name) {
            "an enum name"
        } else if prog.uses[k.file].iter().any(|m| m == short) {
            "a module name"
        } else if short == "_" {
            return err(k.line, k.col, "'_' cannot be the name of a constant");
        } else if prog.consts[..i].iter().any(|o| o.name == k.name) {
            return err(k.line, k.col, format!("duplicate constant '{short}'"));
        } else {
            let t = c.expr(&k.value, None)?;
            if let Some(want) = &k.ty {
                let want = c.resolve(want, k.line, k.col)?;
                c.want(&want, &t, k.value.line, k.value.col)?;
            }
            continue;
        };
        return err(k.line, k.col, format!("'{short}' is {what}"));
    }
    for f in &prog.fns {
        c.file = f.file;
        c.prefix = prefix_of(&f.name);
        let short = &f.name[c.prefix.len()..];
        if BUILTINS.contains(&short) {
            return err(f.line, f.col, format!("'{}' is a built-in function", short));
        }
        if short == "_" {
            return err(f.line, f.col, "'_' cannot be a function name");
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
        None => {
            // Only suggested: which function starts the program is not for the compiler to guess.
            let mut near = prog.fns.iter().filter(|f| f.file == 0 && f.params.is_empty() && f.ret.is_none())
                .map(|f| (&f.name, autofix::best_match(&f.name, &["main"], &[]))).filter(|(_, m)| *m != Match::None);
            let hint = match (near.next(), near.next()) { (Some((n, m)), None) => autofix::suggest_instead(&m, n), _ => String::new() };
            return err(1, 1, format!("missing fn main{hint}"));
        }
        Some(f) if !f.params.is_empty() || f.ret.is_some() => {
            return err(f.line, f.col, "main must take no parameters and return nothing")
        }
        _ => {}
    }
    for f in &prog.fns[*done..] {
        c.func(f)?;
        *done += 1;
    }
    Ok(())
}

/// The type an annotation names; Err(message, the unknown name if that is why) if it names none.
pub fn resolve<'t>(prog: &Program, t: &'t TypeExpr) -> Result<Type, (String, Option<&'t String>)> {
    match t {
        TypeExpr::List(e) => Ok(Type::List(Box::new(resolve(prog, e)?))),
        TypeExpr::Map(k, v) => match resolve(prog, k)? {
            k @ (Type::Int | Type::Str) => Ok(Type::Map(Box::new(k), Box::new(resolve(prog, v)?))),
            _ => Err(("map key must be int or str".into(), None)),
        },
        TypeExpr::Channel(e) => match resolve(prog, e)? {
            Type::Option(_) | Type::Result(_) => Err(("channel element cannot be an optional or result; wrap it in a struct or enum".into(), None)),
            t => Ok(Type::Channel(Box::new(t))),
        },
        TypeExpr::Option(e) => match resolve(prog, e)? {
            Type::Option(_) => Err(("nested optional".into(), None)),
            Type::Result(_) => Err(("nested result".into(), None)),
            t => Ok(Type::Option(Box::new(t))),
        },
        // `T?!` stays valid.
        TypeExpr::Result(e) => match resolve(prog, e)? {
            Type::Result(_) => Err(("nested result".into(), None)),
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
                .ok_or_else(|| (format!("unknown type '{}'", n), Some(n))),
        },
    }
}

/// `t` as it is written in the source; `short` leaves out the modules of the program's own types.
pub fn type_name(prog: &Program, t: &Type, short: bool) -> String {
    let show = |t: &Type| type_name(prog, t, short);
    let own = |n: &str| if short { n[prefix_of(n).len()..].to_string() } else { n.to_string() };
    match t {
        Type::Int => "int".into(),
        Type::Float => "float".into(),
        Type::Bool => "bool".into(),
        Type::Str => "str".into(),
        Type::Void => "void".into(),
        Type::List(e) => format!("list[{}]", show(e)),
        Type::Map(k, v) => format!("map[{}, {}]", show(k), show(v)),
        Type::Channel(e) => format!("channel[{}]", show(e)),
        Type::Thread => "thread".into(),
        Type::Struct(i) => own(&prog.structs[*i].name),
        Type::Enum(i) => own(&prog.enums[*i].name),
        Type::Option(t) => format!("{}?", show(t)),
        Type::Result(t) if **t == Type::Void => "!".into(),
        Type::Result(t) => format!("{}!", show(t)),
        Type::Error => "error".into(),
        Type::Ui(k) => crate::ui::type_name(*k).into(),
        Type::Fn(ps, r) => {
            let ps: Vec<String> = ps.iter().map(|p| show(p)).collect();
            match &**r {
                Type::Void => format!("fn({})", ps.join(", ")),
                r => format!("fn({}) -> {}", ps.join(", "), show(r)),
            }
        }
    }
}

/// Built-in functions whose names no function or constant may have.
const BUILTINS: &[&str] = &["print", "error", "copy", "channel", "spawn"];

/// Built-in functions on int or float, with their number of arguments; a function of the program with that name wins.
pub const NUMBER_FNS: &[(&str, usize)] = &[("min", 2), ("max", 2), ("abs", 1)];

/// Names of the methods a value of type `t` has, as `C::expr` accepts them.
fn methods(t: &Type) -> Vec<&'static str> {
    let mut all = match t {
        Type::List(e) => {
            let mut v = vec!["len", "pop", "push", "slice", "insert", "remove", "reverse", "sort_by", "extend", "clear", "find", "count"];
            if matches!(**e, Type::Int | Type::Float) { v.push("sum"); }
            if matches!(**e, Type::Int | Type::Float | Type::Str) { v.push("sort"); }
            v.push("contains");
            if **e == Type::Str { v.push("join"); }
            v
        }
        Type::Str => vec!["len", "slice", "contains", "find", "to_int", "to_float", "split", "upper", "lower", "trim", "replace", "starts_with", "ends_with", "repeat", "count"],
        Type::Int => vec!["to_float"],
        Type::Float => vec!["to_int", "to_fixed"],
        Type::Map(_, v) if matches!(**v, Type::Option(_) | Type::Result(_)) => vec!["len", "keys", "values", "contains", "remove", "clear"],
        Type::Map(..) => vec!["len", "keys", "values", "contains", "remove", "clear", "get"],
        Type::Ui(k) => crate::ui::METHODS.iter().copied().filter(|m| crate::ui::method(*k, m).is_some()).collect(),
        Type::Channel(_) => vec!["send", "recv", "try_recv", "close"],
        Type::Thread => vec!["join"],
        Type::Option(_) | Type::Result(_) => vec!["unwrap"],
        Type::Void => return vec![],
        _ => vec![],
    };
    all.push("to_str");
    all
}

/// Variant name and binds of a non-wildcard pattern; `some x` / `none` name the optional's variants,
/// `ok v` / `err e` the result's. `true` and `false` are named like variants, other literals have no name.
pub fn pattern_parts(p: &Pattern) -> (&str, &[String]) {
    match p {
        Pattern::Variant { name, binds } => (name, binds),
        Pattern::Some(b) => ("some", std::slice::from_ref(b)),
        Pattern::None => ("none", &[]),
        Pattern::Ok(b) => ("ok", b.as_slice()),
        Pattern::Err(b) => ("err", std::slice::from_ref(b)),
        Pattern::Lit(e) => (match e.kind { ExprKind::Bool(true) => "true", ExprKind::Bool(false) => "false", _ => "" }, &[]),
        Pattern::Wildcard => unreachable!("wildcard has no variant"),
    }
}

fn dup_param(ps: &[(String, TypeExpr)]) -> Option<&str> {
    (1..ps.len()).find(|&k| ps[..k].iter().any(|(n, _)| n != "_" && *n == ps[k].0)).map(|k| ps[k].0.as_str())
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
        StmtKind::While { cond: Expr { kind: ExprKind::Bool(true), .. }, body } => !breaks(body),
        _ => false,
    })
}

/// Whether `b`, a loop's body, has a `break` of that loop.
fn breaks(b: &[Stmt]) -> bool {
    b.iter().any(|s| match &s.kind {
        StmtKind::Break => true,
        StmtKind::If { branches, els } => branches.iter().any(|(_, b)| breaks(b)) || els.as_ref().is_some_and(|b| breaks(b)),
        StmtKind::Match { arms, .. } => arms.iter().any(|a| breaks(&a.body)),
        StmtKind::IfLet { then, els, .. } => breaks(then) || els.as_ref().is_some_and(|b| breaks(b)),
        _ => false,
    })
}

impl<'a> C<'a> {
    /// The error `msg` about the unknown `word`, with the closest names of `pool` as a suggestion. In a file with
    /// `use autofix` a single closest name becomes this pass's edit of node `key` (the error only ends the pass).
    fn unknown<T>(&self, key: usize, word: &str, pool: Pool, aliases: &[(&str, &str)], (line, col, place): (u32, u32, Place), msg: String) -> R<T> {
        let q = prefix_of(word);
        let shown: Vec<&str> = pool.iter().map(|(n, _)| n.as_str()).collect();
        // A declared `println` is itself, not another word for `print`.
        let aliases: Vec<_> = aliases.iter().copied().filter(|(a, _)| !shown.contains(a)).collect();
        // Only the part after `m.` can be wrong: the parser knows the module.
        let m = match autofix::best_match(&word[q.len()..], &shown, &aliases) {
            Match::Fix(n) => Match::Fix(format!("{q}{n}")),
            Match::Suggest(n) => Match::Suggest(format!("{q}{n}")),
            Match::Tie(v) => Match::Tie(v.iter().map(|n| format!("{q}{n}")).collect()),
            m => m,
        };
        if self.autofix.get(self.file) == Some(&true) {
            match &m {
                Match::Fix(n) => {
                    let to = pool.into_iter().find(|(w, _)| *w == n[q.len()..]).unwrap().1;
                    let fix = Fix { file: self.file, line, col, from: word.into(), to: n.clone(), place };
                    *self.edit.borrow_mut() = Some(Edit { key, item: self.lookup(&to).is_none(), to, fix });
                }
                Match::Tie(v) => return err(line, col, autofix::tie_error(word, v)),
                _ => {}
            }
        }
        err(line, col, msg + &autofix::suggest_suffix(&m))
    }

    /// Those of the declared `names` that this file can write in place of `word`: the items of module `m` for
    /// `m.word`, else the file's own.
    fn declared<'n>(&self, word: &str, names: impl IntoIterator<Item = &'n str>) -> Pool {
        let q = prefix_of(word);
        let q = if q.is_empty() { &self.prefix } else { &q };
        names.into_iter()
            .filter_map(|n| n.strip_prefix(q.as_str()).filter(|w| !w.contains('.')).map(|w| (w.to_string(), n.to_string())))
            .collect()
    }

    /// The visible variables, innermost first, that `ok(type, mutable)` accepts.
    fn locals(&self, ok: impl Fn(&Type, bool) -> bool) -> Pool {
        let mut all = HashMap::new();
        for (n, v) in self.scopes.iter().flatten() { all.insert(n.as_str(), v); } // inner scopes replace outer ones
        plain(all.into_iter().filter(|(n, (t, m, _))| *n != "_" && ok(t, *m)).map(|(n, _)| n))
    }

    /// The functions `word` could mean whose signature `ok` accepts, except those hidden by a variable.
    fn fn_pool(&self, word: &str, ok: impl Fn(&(Vec<Type>, Type)) -> bool) -> Pool {
        let mut p = self.declared(word, self.fns.iter().filter(|(_, s)| ok(s)).map(|(n, _)| *n));
        // Nobody means `main`: `min()` would start the program again.
        p.retain(|(w, _)| w != "main" && (word.contains('.') || self.lookup(w).is_none()));
        p
    }

    /// Error for the unknown name `n` used as a value. `base`: it stands before `.name`, where a module fits too,
    /// and an enum if `base` is `Some(true)`.
    fn unknown_name<T>(&self, e: &Expr, n: &String, expect: Option<&Type>, base: Option<bool>) -> R<T> {
        let mut pool = vec![];
        if let Some((ps, _)) = crate::sys::signature(&n.to_lowercase()).filter(|_| crate::sys::is_std(self.prog, &n.to_lowercase())) {
            let args = if ps.is_empty() { "" } else { "..." };
            return err(e.line, e.col, format!("unknown name '{n}' (it is a function: write '{}({args})')", n.to_lowercase()));
        }
        if !n.contains('.') {
            pool = self.locals(|_, _| true);
            let want = expect.map(payload).map(payload);
            let optional = matches!(expect, Some(Type::Option(_))) || matches!(expect, Some(Type::Result(t)) if matches!(**t, Type::Option(_)));
            pool.extend(plain(["true", "false", "none"].into_iter().filter(|k| {
                let fits = if *k == "none" { optional } else { base.is_none() && want.is_none_or(|t| *t == Type::Bool) };
                fits || autofix::EXPR_ALIASES.contains(&(n.as_str(), *k))
            })));
            if base.is_some() {
                pool.extend(plain(self.prog.uses[self.file].iter().map(|m| m.as_str()).filter(|m| *m != "autofix")));
            }
        }
        pool.extend(self.declared(n, self.prog.consts.iter().map(|c| c.name.as_str())).into_iter().filter(|(w, _)| n.contains('.') || self.lookup(w).is_none()));
        if base == Some(true) {
            pool.extend(self.declared(n, self.prog.enums.iter().map(|e| e.name.as_str())));
        }
        if base.is_none() && expect.map(payload).map(payload).is_none_or(|t| matches!(t, Type::Fn(..))) {
            pool.extend(self.fn_pool(n, |_| true));
        }
        self.unknown(addr(n), n, pool, autofix::EXPR_ALIASES, (e.line, e.col, Place::Here), format!("unknown name '{}'", n))
    }

    /// Type of `x` in `x.name`; `enums`: `x` could be meant as an enum.
    fn base(&self, x: &Expr, enums: bool) -> R<Type> {
        match &x.kind {
            ExprKind::Name(n) if self.lookup(n).is_none() && !self.fns.contains_key(n.as_str()) && self.prog.constant(n).is_none() => self.unknown_name(x, n, None, Some(enums)),
            _ => self.expr(x, None),
        }
    }

    fn resolve(&self, t: &TypeExpr, line: u32, col: u32) -> R<Type> {
        resolve(self.prog, t).or_else(|(m, unknown)| {
            let Some(n) = unknown else { return err(line, col, m) };
            let mut pool = if n.contains('.') { self.declared(n, crate::ui::TYPES.iter().copied()) } else { plain(["int", "float", "bool", "str", "error", "thread"]) };
            pool.extend(self.declared(n, self.prog.structs.iter().map(|s| s.name.as_str())));
            pool.extend(self.declared(n, self.prog.enums.iter().map(|e| e.name.as_str())));
            self.unknown(addr(n), n, pool, autofix::TYPE_ALIASES, (line, col, Place::Type), m)
        })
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

    /// Why `==` does not work on type `t`, as the end of an error message; `None` if it does.
    fn incomparable(&self, t: &Type) -> Option<String> {
        let (mut seen, mut todo) = (vec![t.clone()], vec![t.clone()]);
        while let Some(u) = todo.pop() {
            let parts: Vec<Type> = match &u {
                Type::Int | Type::Float | Type::Bool | Type::Str => vec![],
                Type::List(e) | Type::Map(_, e) | Type::Option(e) => vec![(**e).clone()],
                Type::Struct(i) => { // of a weak field only the target's identity counts
                    let weak = self.prog.structs[*i].fields.iter().map(|(.., w)| *w);
                    self.structs[*i].iter().zip(weak).filter(|(_, w)| !w).map(|((_, t), _)| t.clone()).collect()
                }
                Type::Enum(i) => self.enums[*i].iter().flat_map(|(_, fs)| fs).map(|(_, t)| t.clone()).collect(),
                _ => return Some(if u == *t { String::new() } else { format!(" (there is {} in it)", self.show(&u)) }),
            };
            for p in parts {
                if !seen.contains(&p) {
                    seen.push(p.clone());
                    todo.push(p);
                }
            }
        }
        None
    }

    /// Check `x` where it is looked for in a value of type `t`, at `line:col`.
    fn searched(&self, t: &Type, x: &Expr, line: u32, col: u32) -> R<Type> {
        let elem = match t {
            Type::List(e) => &**e,
            Type::Map(k, _) => &**k,
            Type::Str => t,
            _ => return err(line, col, format!("cannot search {}", self.show(t))),
        };
        if let Some(why) = self.incomparable(elem) {
            return err(line, col, format!("cannot search {}{why}", self.show(t)));
        }
        self.coerce(elem, x)?;
        Ok(Type::Bool)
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

    /// `n` as this file writes it: without the module's own `m.`.
    fn short<'n>(&self, n: &'n str) -> &'n str { n.strip_prefix(self.prefix.as_str()).unwrap_or(n) }

    fn show(&self, t: &Type) -> String { type_name(self.prog, t, false) }

    fn want(&self, want: &Type, got: &Type, line: u32, col: u32) -> R<()> {
        if want == got { Ok(()) } else { err(line, col, format!("expected {}, found {}", self.show(want), self.show(got))) }
    }

    /// Check `e` where a `want` is expected; a `T` given for a wrapper of `T` (`T?`, `T!`) and an `error`
    /// given for a `T!` (err) are marked for wrapping; a `T` given for `T?!` is wrapped twice.
    fn coerce(&self, want: &Type, e: &Expr) -> R<()> {
        let t = self.expr(e, Some(want))?;
        let kind = match want {
            _ if t == Type::Void => None,
            Type::Option(inner) if **inner == t => Some(WrapKind::Some),
            Type::Result(inner) if **inner == t => Some(WrapKind::Ok),
            Type::Result(_) if t == Type::Error => Some(WrapKind::Err),
            Type::Result(inner) if matches!(&**inner, Type::Option(i) if **i == t) => Some(WrapKind::OkSome),
            _ => None,
        };
        *e.wrap.borrow_mut() = kind.map(|k| (k, want.clone()));
        if kind.is_some() { Ok(()) } else { self.want(want, &t, e.line, e.col) }
    }

    /// Type of `e`, a literal's first element, which decides the type of the others: not wrapped, and checked only
    /// here (twice per level would double the work with every level of nesting).
    fn first(&self, e: &Expr) -> R<Type> {
        *e.wrap.borrow_mut() = None;
        self.expr(e, None)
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
        self.scopes.iter().rev().find_map(|s| s.get(n)).filter(|_| n != "_") // `_` throws the value away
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
                        None if self.prog.constant(n).is_some() => {
                            return err(s.line, s.col, format!("cannot assign to the constant '{}'", self.short(n)));
                        }
                        None => {
                            let (pool, at) = (self.locals(|_, _| true), (target.line, target.col, Place::Here));
                            let r = self.unknown(addr(n), n, pool, &[], at, format!("unknown name '{}'", n));
                            // Plain `=` may be a declaration without `let`, and a fix would overwrite another variable.
                            if op.is_none() { *self.edit.borrow_mut() = None; }
                            return r;
                        }
                        _ => {}
                    }
                }
                let tt = self.expr(target, None)?;
                self.coerce(&tt, value).map_err(|mut e| {
                    let other = value.ty.borrow().as_ref().is_some_and(|t| *t != Type::Void && e.msg == format!("expected str, found {}", self.show(t)));
                    if *op == Some(BinOp::Add) && other && (e.line, e.col) == (value.line, value.col) { e.msg += TO_TEXT; }
                    e
                })?;
                match op {
                    None => {}
                    Some(BinOp::Add) if matches!(tt, Type::Int | Type::Float | Type::Str) => {}
                    Some(BinOp::Sub | BinOp::Mul | BinOp::Div) if matches!(tt, Type::Int | Type::Float) => {}
                    Some(BinOp::Rem) if tt == Type::Int => {}
                    Some(BinOp::Add) if matches!(tt, Type::List(_)) => {
                        return err(s.line, s.col, format!("cannot apply compound assignment to {} (write 'xs.extend(ys)')", self.show(&tt)));
                    }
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
                Type::Str => self.loop_body(var, Type::Str, body, s.line, s.col)?, // one character at a time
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
            // Literal arms: only for a bool can they cover everything.
            Type::Bool => ("`true` or `false`".into(), vec![("true".into(), vec![]), ("false".into(), vec![])]),
            Type::Int => ("an int literal".into(), vec![]),
            Type::Str => ("a str literal".into(), vec![]),
            _ => return err(subject.line, subject.col, format!("cannot match on {}", self.show(&st))),
        };
        let literals = matches!(st, Type::Int | Type::Str | Type::Bool);
        let mut covered: Vec<String> = vec![];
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
                Pattern::Lit(e) => {
                    let t = self.expr(e, None)?;
                    if t != st {
                        let what = if literals { what } else { format!("a variant of {what}") };
                        let a_or_an = if t == Type::Int { "an" } else { "a" };
                        return err(a.line, a.col, format!("expected {what}, found {a_or_an} {}", self.show(&t)));
                    }
                    let value = match &e.kind { ExprKind::Int(n) => n.to_string(), ExprKind::Str(s) => s.clone(), _ => pattern_parts(&a.pat).0.into() };
                    if covered.contains(&value) {
                        return err(a.line, a.col, format!("duplicate arm for '{}'", value));
                    }
                    covered.push(value);
                    vec![]
                }
                pat => {
                    let (name, binds) = pattern_parts(pat);
                    let Some((_, fields)) = variants.iter().find(|(v, _)| v == name) else {
                        let used = |v: &str| arms.iter().any(|a| !matches!(a.pat, Pattern::Wildcard) && pattern_parts(&a.pat).0 == v);
                        let pool = plain(variants.iter().map(|(v, _)| v.as_str()).filter(|v| !used(v)));
                        if literals && self.prog.constant(&format!("{}{name}", self.prefix)).is_some() {
                            return err(a.line, a.col, format!("expected {what}, found '{name}' (a constant cannot be a match arm; use `if`)"));
                        }
                        let msg = if literals { format!("expected {what}, found '{name}'") } else { format!("{what} has no variant '{name}'") };
                        return self.unknown(addr(pat), name, pool, autofix::EXPR_ALIASES, (a.line, a.col, Place::Here), msg);
                    };
                    if covered.iter().any(|v| v == name) {
                        return err(a.line, a.col, format!("duplicate arm for '{}'", name));
                    }
                    covered.push(name.into());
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
            if let Some((v, _)) = variants.iter().find(|(v, _)| !covered.contains(v)) {
                return err(s.line, s.col, format!("match is missing '{}'", v));
            }
            if matches!(st, Type::Int | Type::Str) {
                return err(s.line, s.col, "match is missing '_' (add `_:` for all other values)");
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
                let pool = plain(decl.iter().map(|(g, _)| g.as_str()).filter(|g| !fields.iter().any(|(h, _)| h == g)));
                return self.unknown(addr(f), f, pool, &[], (v.line, v.col, Place::Field), format!("{} has no field '{}'", what, f));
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
            ExprKind::FStr(parts) => {
                for p in parts {
                    if self.expr(p, None)? == Type::Void {
                        return err(p.line, p.col, "cannot use a void value");
                    }
                }
                Type::Str
            }
            ExprKind::None => match expect {
                Some(t @ Type::Option(_)) => t.clone(),
                Some(Type::Result(t)) if matches!(**t, Type::Option(_)) => (**t).clone(),
                Some(t) => return err(l, c, format!("expected {}, found none", self.show(t))),
                None => return err(l, c, "cannot infer the type of none"),
            },
            ExprKind::Name(n) => match (self.lookup(n), self.fns.get(n.as_str())) {
                (Some((t, ..)), _) => t.clone(),
                (None, Some((ps, r))) => Type::Fn(ps.clone(), Box::new(r.clone())),
                (None, None) if let Some(k) = self.prog.constant(n) => self.expr(&k.value, None)?,
                (None, None) => return self.unknown_name(e, n, expect, None),
            },
            ExprKind::List(items) => {
                // The expected type passes through a wrap: `[]` where `list[int]?` is expected.
                let want_elem = match expect.map(payload).map(payload) { Some(Type::List(t)) => Some((**t).clone()), _ => None };
                let checked = want_elem.is_none() as usize;
                let elem = match (items.first(), want_elem) {
                    (_, Some(t)) => t,
                    (None, None) => return err(l, c, "cannot infer type of empty list"),
                    (Some(f), None) => self.first(f)?,
                };
                if let (Type::Void, Some(f)) = (&elem, items.first()) {
                    return err(f.line, f.col, "cannot use a void value");
                }
                for it in items.iter().skip(checked) {
                    self.coerce(&elem, it)?;
                }
                Type::List(Box::new(elem))
            }
            ExprKind::MapLit(items) => {
                // Like a list literal: the expected type (through a wrap) or the first entry decides.
                let (kt, vt, checked) = match (items.first(), expect.map(payload).map(payload)) {
                    (_, Some(Type::Map(k, v))) => ((**k).clone(), (**v).clone(), 0),
                    (None, _) => return err(l, c, "cannot infer type of empty map"),
                    (Some((k, v)), _) => (self.first(k)?, self.first(v)?, 1),
                };
                if !matches!(kt, Type::Int | Type::Str) {
                    return err(l, c, "map key must be int or str");
                }
                if let (Type::Void, Some((_, v))) = (&vt, items.first()) {
                    return err(v.line, v.col, "cannot use a void value");
                }
                for (k, v) in items.iter().skip(checked) {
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
            ExprKind::Binary(BinOp::In, a, b) => {
                let tb = self.expr(b, None)?;
                self.searched(&tb, a, b.line, b.col)?
            }
            ExprKind::Binary(op, a, b) => {
                // `none == x`: the other side tells the type of these
                let bare = matches!(&a.kind, ExprKind::None) || matches!(&a.kind, ExprKind::List(v) if v.is_empty()) || matches!(&a.kind, ExprKind::MapLit(v) if v.is_empty());
                let list = matches!(a.kind, ExprKind::List(_));
                let (ta, tb) = if bare && (matches!(op, BinOp::Eq | BinOp::Ne) || (list && *op == BinOp::Add)) {
                    let tb = self.expr(b, None)?;
                    (self.expr(a, Some(&tb))?, tb)
                } else {
                    let ta = self.expr(a, None)?;
                    let tb = self.expr(b, Some(&ta))?;
                    (ta, tb)
                };
                if (op, &tb) == (&BinOp::Mul, &Type::Int) && matches!(ta, Type::Str | Type::List(_)) {
                    let how = if ta == Type::Str { "'s.repeat(n)'" } else { "a loop with 'push'" };
                    return err(l, c, format!("cannot multiply {} and int (write {how})", self.show(&ta)));
                }
                let opt = matches!(ta, Type::Option(_)) || matches!(tb, Type::Option(_));
                if ta != tb && (opt || matches!((&ta, &tb), (Type::Int, Type::Float) | (Type::Float, Type::Int))) {
                    let verb = match op {
                        BinOp::Add => "add", BinOp::Sub => "subtract", BinOp::Mul => "multiply", BinOp::Div => "divide",
                        BinOp::Rem => "take the remainder of", BinOp::And | BinOp::Or => "combine", _ => "compare",
                    };
                    let hint = if (op, &ta) == (&BinOp::Add, &Type::Str) { TO_TEXT } else { "" };
                    return err(l, c, format!("cannot {} {} and {}{hint}", verb, self.show(&ta), self.show(&tb)));
                }
                if (op, &ta) == (&BinOp::Add, &Type::Str) && !matches!(tb, Type::Str | Type::Void) {
                    return err(b.line, b.col, format!("expected str, found {}{TO_TEXT}", self.show(&tb)));
                }
                self.want(&ta, &tb, b.line, b.col)?;
                match op {
                    BinOp::Add if matches!(ta, Type::Int | Type::Float | Type::Str | Type::List(_)) => ta,
                    BinOp::Add => return err(l, c, format!("cannot add {}", self.show(&ta))),
                    BinOp::Sub | BinOp::Mul | BinOp::Div if ta == Type::Float => ta,
                    BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                        self.want(&Type::Int, &ta, a.line, a.col)?;
                        Type::Int
                    }
                    BinOp::Eq | BinOp::Ne => {
                        // Whether there is a value takes no comparing.
                        let none = |e: &Expr| matches!(e.kind, ExprKind::None);
                        if let Some(why) = self.incomparable(&ta).filter(|_| !none(a) && !none(b)) {
                            return err(l, c, format!("cannot compare {}{why}", self.show(&ta)));
                        }
                        Type::Bool
                    }
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        if !matches!(ta, Type::Float | Type::Str) { self.want(&Type::Int, &ta, a.line, a.col)?; }
                        Type::Bool
                    }
                    BinOp::In => unreachable!("handled above"),
                    BinOp::And | BinOp::Or => {
                        self.want(&Type::Bool, &ta, a.line, a.col)?;
                        Type::Bool
                    }
                }
            }
            ExprKind::Call { name, args } => {
                if let Some((t, ..)) = self.lookup(name) { // hides a built-in of that name
                    let Type::Fn(ps, ret) = t.clone() else {
                        return err(l, c, format!("'{}' is not a function", name));
                    };
                    self.args(&ps, args, l, c)?;
                    *ret
                } else if self.prog.constant(name).is_some() {
                    return err(l, c, format!("'{}' is not a function", self.short(name)));
                } else if name == "print" {
                    for a in args {
                        let t = self.expr(a, None)?;
                        if t == Type::Void {
                            return err(a.line, a.col, "cannot print void");
                        }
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
                        ExprKind::Name(fn_name) if self.lookup(fn_name).is_none() && self.prog.constant(fn_name).is_none() => {
                            let Some((ps, ret)) = self.fns.get(fn_name.as_str()) else {
                                let pool = self.fn_pool(fn_name, |(ps, ret)| ps.is_empty() && *ret == Type::Void);
                                let at = (args[0].line, args[0].col, Place::Here);
                                return self.unknown(addr(fn_name), fn_name, pool, &[], at, format!("unknown name '{}'", fn_name));
                            };
                            if !ps.is_empty() || *ret != Type::Void {
                                return err(args[0].line, args[0].col, "spawn expects fn() with no parameters and no return value");
                            }
                            self.done(&args[0], Type::Fn(vec![], Box::new(Type::Void)))?;
                            Type::Thread
                        }
                        _ => return err(args[0].line, args[0].col, "spawn needs a fn(): ... closure or top-level function"),
                    }
                } else if NUMBER_FNS.iter().any(|(n, _)| n == name) && !self.fns.contains_key(name.as_str()) {
                    let want = NUMBER_FNS.iter().find(|(n, _)| n == name).unwrap().1;
                    if args.len() != want {
                        return err(l, c, arg_count(want, args.len()));
                    }
                    let ts = args.iter().map(|a| self.expr(a, None)).collect::<R<Vec<_>>>()?;
                    for (t, a) in ts.iter().zip(args) {
                        if !matches!(t, Type::Int | Type::Float) {
                            return err(a.line, a.col, format!("{} needs int or float, found {}", name, self.show(t)));
                        }
                        if *t != ts[0] {
                            return err(l, c, format!("cannot compare {} and {}", self.show(&ts[0]), self.show(t)));
                        }
                    }
                    ts[0].clone()
                } else if let Some((ps, ret)) = crate::fs::signature(name).or_else(|| crate::ui::signature(name))
                    .or_else(|| crate::sys::signature(name).filter(|_| crate::sys::is_std(self.prog, name))) {
                    self.args(&ps, args, l, c)?;
                    ret
                } else {
                    let Some((ps, ret)) = self.fns.get(name.as_str()) else {
                        // `m.Point()`: the parser cannot tell it from a call
                        if let Some(i) = self.prog.structs.iter().position(|s| args.is_empty() && &s.name == name) {
                            self.named_fields(&self.structs[i], &[], &format!("struct '{}'", name), l, c)?;
                        }
                        let mut pool = self.fn_pool(name, |_| true);
                        if name.contains('.') {
                            pool.extend(self.declared(name, crate::fs::FNS.iter().chain(crate::ui::FNS).copied()));
                            pool.extend(self.declared(name, crate::sys::FNS.iter().copied().filter(|n| crate::sys::is_std(self.prog, n))));
                        } else {
                            pool.extend(plain(BUILTINS.iter().copied()));
                            pool.extend(plain(NUMBER_FNS.iter().filter(|(_, n)| *n == args.len()).map(|(n, _)| *n)));
                            pool.extend(self.locals(|t, _| matches!(t, Type::Fn(..))));
                        }
                        let mut hint = autofix::CALL_HINTS.iter().find(|(n, _)| n == name).map_or(String::new(), |(_, h)| format!(" (write {h})"));
                        if crate::sys::signature(name).is_some() {
                            hint = format!(" (this is the file {}rus; rename it to use the std module)", prefix_of(name));
                        }
                        let r = self.unknown(addr(name), name, pool, autofix::BUILTIN_FN_ALIASES, (l, c, Place::Here), format!("unknown function '{}'", name));
                        // `mid(a, b)` may be a function still to be written, not the built-in `min`; `printf("%d", n)` has a format.
                        self.edit.borrow_mut().take_if(|e| {
                            let built_in = NUMBER_FNS.iter().any(|(n, _)| *n == e.to) && !self.fns.contains_key(e.to.as_str()) && self.lookup(&e.to).is_none();
                            (built_in && !autofix::swapped(name, &e.to)) || (name == "printf" && e.to == "print" && args.len() > 1)
                        });
                        return r.map_err(|e| CompileError { msg: e.msg + &hint, ..e });
                    };
                    self.args(ps, args, l, c)?;
                    ret.clone()
                }
            }
            ExprKind::StructLit { name, fields } => {
                let Some(i) = self.prog.structs.iter().position(|s| &s.name == name) else {
                    if self.prog.constant(name).is_some() {
                        return err(l, c, format!("'{}' is not a function", self.short(name))); // `LIMIT()` looks like a struct
                    }
                    let pool = self.declared(name, self.prog.structs.iter().map(|s| s.name.as_str()));
                    return self.unknown(addr(name), name, pool, &[], (l, c, Place::Here), format!("unknown struct '{}'", name));
                };
                self.named_fields(&self.structs[i], fields, &format!("struct '{}'", name), l, c)?;
                Type::Struct(i)
            }
            ExprKind::EnumLit { enum_name, variant, fields } => {
                let Some(i) = self.prog.enums.iter().position(|e| &e.name == enum_name) else {
                    return err(l, c, format!("unknown enum '{}'", enum_name));
                };
                let Some((_, decl)) = self.enums[i].iter().find(|(v, _)| v == variant) else {
                    let pool = plain(self.enums[i].iter().map(|(v, _)| v.as_str()));
                    return self.unknown(addr(variant), variant, pool, &[], (l, c, Place::Member), format!("enum '{}' has no variant '{}'", enum_name, variant));
                };
                self.named_fields(decl, fields, &format!("variant '{}'", variant), l, c)?;
                Type::Enum(i)
            }
            ExprKind::Field(x, f) => match self.base(x, true)? {
                Type::Struct(i) => match self.structs[i].iter().find(|(g, _)| g == f) {
                    Some((_, t)) => t.clone(),
                    None => {
                        let pool = plain(self.structs[i].iter().map(|(g, _)| g.as_str()));
                        return self.unknown(addr(f), f, pool, &[], (l, c, Place::Member), format!("struct '{}' has no field '{}'", self.prog.structs[i].name, f));
                    }
                },
                Type::Error if f == "message" => Type::Str,
                Type::Error => return self.unknown(addr(f), f, plain(["message"]), &[], (l, c, Place::Member), format!("error has no field '{}'", f)),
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
                    let std = crate::modules::STD.contains(&m.as_str());
                    // `time` may also be a typo of a variable
                    let std = std && (!crate::sys::MODULES.contains(&m.as_str()) || crate::sys::signature(&format!("{m}.{name}")).is_some());
                    if std && self.lookup(m).is_none() && self.prog.constant(m).is_none() {
                        return err(recv.line, recv.col, format!("'{}' is not imported (add 'use {}')", m, m));
                    }
                }
                let tr = self.base(recv, args.is_empty())?;
                let m = name.as_str();
                match (&tr, m) {
                    (Type::List(_) | Type::Str, "len") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Int, "to_float") => { self.args(&[], args, l, c)?; Type::Float }
                    (Type::Float, "to_int") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Float, "to_fixed") => { self.args(&[Type::Int], args, l, c)?; Type::Str }
                    (t, "to_str") if *t != Type::Void => { self.args(&[], args, l, c)?; Type::Str }
                    (Type::List(_), "pop") => { self.args(&[], args, l, c)?; match tr { Type::List(t) => *t, _ => unreachable!() } }
                    (Type::List(t), "push") => { self.args(&[(**t).clone()], args, l, c)?; Type::Void }
                    (Type::Str, "slice") => { self.args(&[Type::Int, Type::Int], args, l, c)?; Type::Str }
                    (Type::List(_) | Type::Str, "count") if args.is_empty() => {
                        return err(l, c, format!("{} (write 'x.len()' for the length)", arg_count(1, 0)));
                    }
                    (Type::List(_), "find" | "count") => {
                        let [x] = args.as_slice() else { return err(l, c, arg_count(1, args.len())) };
                        self.searched(&tr, x, l, c)?;
                        if m == "count" { Type::Int } else { Type::Option(Box::new(Type::Int)) }
                    }
                    (Type::List(_), "extend") => { self.args(&[tr.clone()], args, l, c)?; Type::Void }
                    (Type::List(_) | Type::Map(..), "clear") => { self.args(&[], args, l, c)?; Type::Void }
                    (Type::List(t), "sum") if matches!(**t, Type::Int | Type::Float) => { self.args(&[], args, l, c)?; (**t).clone() }
                    (Type::List(_), "sum") => return err(l, c, format!("cannot sum {}", self.show(&tr))),
                    (Type::Str, "count") => { self.args(&[Type::Str], args, l, c)?; Type::Int }
                    (Type::Str, "repeat") => { self.args(&[Type::Int], args, l, c)?; Type::Str }
                    (Type::Map(_, v), "values") => { self.args(&[], args, l, c)?; Type::List(v.clone()) }
                    (Type::Str, "find") => { self.args(&[Type::Str], args, l, c)?; Type::Option(Box::new(Type::Int)) }
                    (Type::Str, "to_int") => { self.args(&[], args, l, c)?; Type::Option(Box::new(Type::Int)) }
                    (Type::Str, "to_float") => { self.args(&[], args, l, c)?; Type::Option(Box::new(Type::Float)) }
                    (Type::Str, "upper" | "lower" | "trim") => { self.args(&[], args, l, c)?; Type::Str }
                    (Type::Str, "replace") => { self.args(&[Type::Str, Type::Str], args, l, c)?; Type::Str }
                    (Type::Str, "starts_with" | "ends_with") => { self.args(&[Type::Str], args, l, c)?; Type::Bool }
                    (Type::Str, "split") => { self.args(&[Type::Str], args, l, c)?; Type::List(Box::new(Type::Str)) }
                    (Type::List(t), "join") if **t == Type::Str => { self.args(&[Type::Str], args, l, c)?; Type::Str }
                    (Type::List(_), "join") => return err(l, c, "join needs list[str]"),
                    (Type::List(_), "reverse") => { self.args(&[], args, l, c)?; Type::Void }
                    (Type::List(t), "insert") => { self.args(&[Type::Int, (**t).clone()], args, l, c)?; Type::Void }
                    (Type::List(t), "remove") => { self.args(&[Type::Int], args, l, c)?; (**t).clone() }
                    (Type::List(t), "sort") if matches!(**t, Type::Int | Type::Float | Type::Str) => { self.args(&[], args, l, c)?; Type::Void }
                    (Type::List(_), "sort") => return err(l, c, format!("cannot sort {} (use sort_by)", self.show(&tr))),
                    (Type::List(t), "sort_by") => {
                        if let [Expr { kind: ExprKind::Closure { ret: None, .. }, line, col, .. }] = args.as_slice() {
                            let t = self.show(t);
                            return err(*line, *col, format!("sort_by needs a function with a bool result (write 'fn(a: {t}, b: {t}) -> bool: ...')"));
                        }
                        self.args(&[Type::Fn(vec![(**t).clone(), (**t).clone()], Box::new(Type::Bool))], args, l, c)?;
                        Type::Void
                    }
                    (Type::List(_), "slice") => { self.args(&[Type::Int, Type::Int], args, l, c)?; tr.clone() }
                    (Type::List(_) | Type::Map(..) | Type::Str, "contains") => match args.as_slice() {
                        [x] => self.searched(&tr, x, l, c)?,
                        _ => return err(l, c, arg_count(1, args.len())),
                    },
                    (Type::Map(..), "len") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Map(k, _), "keys") => { self.args(&[], args, l, c)?; Type::List(k.clone()) }
                    (Type::Map(k, _), "remove") => { self.args(&[(**k).clone()], args, l, c)?; Type::Bool }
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
                    _ => {
                        let (pool, msg) = (plain(methods(&tr)), format!("no method '{}' on {}", name, self.show(&tr)));
                        let r = self.unknown(addr(name), name, pool, autofix::METHOD_ALIASES, (l, c, Place::Member), msg);
                        // `xs.delete(3)` may mean the element 3, not the one at index 3: only a typo of `remove` itself is fixed.
                        if matches!(tr, Type::List(_)) && autofix::distance(m, "remove") > 2 {
                            self.edit.borrow_mut().take_if(|e| e.to == "remove");
                        }
                        // Every value has `to_str`, so `xs.to_set()`, `to_iter` or `to_a` must not become it.
                        if !["to_s", "str"].contains(&m) && autofix::distance(m, "to_str") > 1 && autofix::distance(m, "to_string") > 2 {
                            self.edit.borrow_mut().take_if(|e| e.to == "to_str");
                        }
                        let hint = autofix::METHOD_HINTS.iter().find(|(n, _)| *n == m && matches!(tr, Type::List(_) | Type::Map(..) | Type::Str));
                        return r.map_err(|e| CompileError { msg: e.msg + &hint.map_or(String::new(), |(_, h)| format!(" (write {h})")), ..e });
                    }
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
                    autofix: self.autofix, edit: self.edit,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `methods` lists exactly what `C::expr` accepts, and the std name lists what the signatures know.
    #[test]
    fn suggestion_pools_match_the_checker() {
        let b = |t| Box::new(t);
        let ex = |kind| Expr { kind, line: 1, col: 1, ty: RefCell::new(None), wrap: RefCell::new(None) };
        let prog = Program { consts: vec![], structs: vec![], enums: vec![], fns: vec![], uses: vec![vec![]] };
        let types = [
            Type::Int, Type::Float, Type::Bool, Type::Str, Type::Error, Type::Thread, Type::Channel(b(Type::Int)),
            Type::List(b(Type::Int)), Type::List(b(Type::Float)), Type::List(b(Type::Str)), Type::List(b(Type::Error)), Type::Option(b(Type::Int)), Type::Result(b(Type::Int)),
            Type::Map(b(Type::Str), b(Type::Int)), Type::Map(b(Type::Str), b(Type::Option(b(Type::Int)))),
            Type::Ui(UiKind::Window), Type::Ui(UiKind::TextBox), Type::Ui(UiKind::Button), Type::Ui(UiKind::Canvas),
            Type::Ui(UiKind::Box), Type::Ui(UiKind::Label), Type::Ui(UiKind::Input), Type::Ui(UiKind::CheckBox), Type::Ui(UiKind::ListBox),
            Type::Ui(UiKind::DropDown), Type::Ui(UiKind::Menu), Type::Ui(UiKind::Timer), Type::Ui(UiKind::Image),
        ];
        let all: std::collections::BTreeSet<&str> = types.iter().flat_map(methods).collect();
        for k in crate::ui::METHODS { assert!(all.contains(k), "no widget has method {k}"); }
        for t in &types {
            for m in &all {
                let edit = RefCell::new(None);
                let c = C {
                    prog: &prog, structs: vec![], enums: vec![], fns: HashMap::new(), ret: Type::Void, loops: 0, file: 0, prefix: String::new(),
                    scopes: vec![HashMap::from([("x".to_string(), (t.clone(), false, true))])], autofix: &[], edit: &edit,
                };
                let recv = Box::new(ex(ExprKind::Name("x".into())));
                let r = c.expr(&ex(ExprKind::Method { recv, name: m.to_string(), args: vec![] }), None);
                let known = r.as_ref().map_or_else(|e| e.msg.contains("argument"), |_| true);
                assert_eq!(known, methods(t).contains(m), "{t:?}.{m}: {r:?}");
            }
        }
        for f in crate::fs::FNS { assert!(crate::fs::signature(f).is_some(), "{f}"); }
        for f in crate::sys::FNS { assert!(crate::sys::signature(f).is_some(), "{f}"); }
        for f in crate::ui::FNS { assert!(crate::ui::signature(f).is_some(), "{f}"); }
        for t in crate::ui::TYPES { assert!(crate::ui::type_of(t).is_some(), "{t}"); }
    }
}
