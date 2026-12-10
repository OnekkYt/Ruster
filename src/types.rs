#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Int,
    Float,
    Bool,
    Str,
    Void,
    List(Box<Type>),
    Struct(usize),
}

impl Type {
    /// Heap (reference-counted) types.
    pub fn is_ref(&self) -> bool {
        matches!(self, Type::Str | Type::List(_) | Type::Struct(_))
    }
}

use crate::ast::*;
use crate::error::{err, CompileError};
use std::collections::HashMap;

type R<T> = Result<T, CompileError>;

struct C<'a> {
    prog: &'a Program,
    structs: Vec<Vec<(String, Type)>>,
    fns: HashMap<&'a str, (Vec<Type>, Type)>,
    /// Block scopes: name -> (type, mutable, declared by let).
    scopes: Vec<HashMap<String, (Type, bool, bool)>>,
    ret: Type,
    loops: usize,
}

/// Type-check `prog`, filling `Expr.ty` on every expression.
pub fn check(prog: &Program) -> R<()> {
    let mut c = C { prog, structs: vec![], fns: HashMap::new(), scopes: vec![], ret: Type::Void, loops: 0 };
    // Register all struct names first so fields may refer to any struct (via list or directly).
    for (i, s) in prog.structs.iter().enumerate() {
        if prog.structs[..i].iter().any(|o| o.name == s.name) {
            return err(s.line, s.col, format!("duplicate struct '{}'", s.name));
        }
    }
    for s in &prog.structs {
        let mut fs: Vec<(String, Type)> = vec![];
        for (n, t) in &s.fields {
            if fs.iter().any(|(m, _)| m == n) {
                return err(s.line, s.col, format!("duplicate field '{}' in struct '{}'", n, s.name));
            }
            fs.push((n.clone(), c.resolve(t, s.line, s.col)?));
        }
        c.structs.push(fs);
    }
    // A struct holding itself directly (not through a list) has no finite size.
    for (i, s) in prog.structs.iter().enumerate() {
        let mut seen = vec![false; prog.structs.len()];
        let mut stack = vec![i];
        while let Some(k) = stack.pop() {
            for (_, t) in &c.structs[k] {
                if let Type::Struct(j) = t {
                    if *j == i {
                        return err(s.line, s.col, format!("struct '{}' contains itself", s.name));
                    }
                    if !seen[*j] { seen[*j] = true; stack.push(*j); }
                }
            }
        }
    }
    for f in &prog.fns {
        if f.name == "print" {
            return err(f.line, f.col, "'print' is a built-in function");
        }
        if c.fns.contains_key(f.name.as_str()) {
            return err(f.line, f.col, format!("duplicate function '{}'", f.name));
        }
        if let Some(k) = (1..f.params.len()).find(|&k| f.params[..k].iter().any(|(n, _)| *n == f.params[k].0)) {
            return err(f.line, f.col, format!("duplicate parameter '{}'", f.params[k].0));
        }
        let ps = f.params.iter().map(|(_, t)| c.resolve(t, f.line, f.col)).collect::<R<Vec<_>>>()?;
        let ret = match &f.ret { Some(t) => c.resolve(t, f.line, f.col)?, None => Type::Void };
        c.fns.insert(&f.name, (ps, ret));
    }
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

/// The type an annotation names; Err(name) for an unknown struct name.
pub fn resolve(prog: &Program, t: &TypeExpr) -> Result<Type, String> {
    match t {
        TypeExpr::List(e) => Ok(Type::List(Box::new(resolve(prog, e)?))),
        TypeExpr::Name(n) => match n.as_str() {
            "int" => Ok(Type::Int),
            "float" => Ok(Type::Float),
            "bool" => Ok(Type::Bool),
            "str" => Ok(Type::Str),
            _ => prog.structs.iter().position(|s| &s.name == n).map(Type::Struct).ok_or_else(|| n.clone()),
        },
    }
}

fn terminates(b: &[Stmt]) -> bool {
    b.iter().any(|s| match &s.kind {
        StmtKind::Return(_) => true,
        StmtKind::If { branches, els: Some(e) } => branches.iter().all(|(_, b)| terminates(b)) && terminates(e),
        _ => false,
    })
}

impl<'a> C<'a> {
    fn resolve(&self, t: &TypeExpr, line: u32, col: u32) -> R<Type> {
        resolve(self.prog, t).or_else(|n| err(line, col, format!("unknown type '{}'", n)))
    }

    fn show(&self, t: &Type) -> String {
        match t {
            Type::Int => "int".into(),
            Type::Float => "float".into(),
            Type::Bool => "bool".into(),
            Type::Str => "str".into(),
            Type::Void => "void".into(),
            Type::List(e) => format!("list[{}]", self.show(e)),
            Type::Struct(i) => self.prog.structs[*i].name.clone(),
        }
    }

    fn want(&self, want: &Type, got: &Type, line: u32, col: u32) -> R<()> {
        if want == got { Ok(()) } else { err(line, col, format!("expected {}, found {}", self.show(want), self.show(got))) }
    }

    fn func(&mut self, f: &FnDecl) -> R<()> {
        let (ps, ret) = self.fns[f.name.as_str()].clone();
        self.ret = ret.clone();
        self.loops = 0;
        let mut scope = HashMap::new();
        for ((n, _), t) in f.params.iter().zip(ps) {
            scope.insert(n.clone(), (t, false, false));
        }
        self.scopes = vec![scope];
        self.block(&f.body)?;
        if ret != Type::Void && !terminates(&f.body) {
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
    fn loop_body(&mut self, var: &str, t: Type, b: &[Stmt]) -> R<()> {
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
                let decl = match ty { Some(t) => Some(self.resolve(t, s.line, s.col)?), None => None };
                let vt = self.expr(value, decl.as_ref())?;
                if let Some(d) = &decl { self.want(d, &vt, value.line, value.col)?; }
                if vt == Type::Void {
                    return err(value.line, value.col, "cannot bind a void value");
                }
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
                let vt = self.expr(value, Some(&tt))?;
                self.want(&tt, &vt, value.line, value.col)?;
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
                Type::List(e) => self.loop_body(var, *e, body)?,
                t => return err(iter.line, iter.col, format!("cannot iterate over {}", self.show(&t))),
            },
            StmtKind::ForRange { var, start, end, body } => {
                for e in [start, end] {
                    let t = self.expr(e, None)?;
                    self.want(&Type::Int, &t, e.line, e.col)?;
                }
                self.loop_body(var, Type::Int, body)?;
            }
            StmtKind::Return(v) => {
                let ret = self.ret.clone();
                match v {
                    Some(e) => {
                        let t = self.expr(e, Some(&ret))?;
                        self.want(&ret, &t, e.line, e.col)?;
                    }
                    None => self.want(&ret, &Type::Void, s.line, s.col)?,
                }
            }
            StmtKind::Break | StmtKind::Continue if self.loops == 0 => {
                let w = if matches!(s.kind, StmtKind::Break) { "break" } else { "continue" };
                return err(s.line, s.col, format!("{} outside loop", w));
            }
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Expr(e) => { self.expr(e, None)?; }
        }
        Ok(())
    }

    /// Check `args` against param types `ps`.
    fn args(&self, ps: &[Type], args: &[Expr], line: u32, col: u32) -> R<()> {
        if ps.len() != args.len() {
            return err(line, col, format!("expected {} argument(s), found {}", ps.len(), args.len()));
        }
        for (p, a) in ps.iter().zip(args) {
            let t = self.expr(a, Some(p))?;
            self.want(p, &t, a.line, a.col)?;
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
            ExprKind::Name(n) => match self.lookup(n) {
                Some((t, ..)) => t.clone(),
                None => return err(l, c, format!("unknown name '{}'", n)),
            },
            ExprKind::List(items) => {
                let want_elem = match expect { Some(Type::List(t)) => Some((**t).clone()), _ => None };
                let elem = match (items.first(), want_elem) {
                    (None, Some(t)) => t,
                    (None, None) => return err(l, c, "cannot infer type of empty list"),
                    (Some(f), w) => match w { Some(t) => t, None => self.expr(f, None)? },
                };
                if let (Type::Void, Some(f)) = (&elem, items.first()) {
                    return err(f.line, f.col, "cannot use a void value");
                }
                for it in items {
                    let t = self.expr(it, Some(&elem))?;
                    self.want(&elem, &t, it.line, it.col)?;
                }
                Type::List(Box::new(elem))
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
                if matches!((&ta, &tb), (Type::Int, Type::Float) | (Type::Float, Type::Int)) {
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
                        return err(l, c, format!("expected 1 argument(s), found {}", args.len()));
                    }
                    let t = self.expr(&args[0], None)?;
                    if !matches!(t, Type::Int | Type::Float | Type::Bool | Type::Str) {
                        return err(args[0].line, args[0].col, format!("cannot print {}", self.show(&t)));
                    }
                    Type::Void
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
                let decl = &self.structs[i];
                for (k, (f, v)) in fields.iter().enumerate() {
                    if fields[..k].iter().any(|(g, _)| g == f) {
                        return err(v.line, v.col, format!("duplicate field '{}'", f));
                    }
                    let Some((_, ft)) = decl.iter().find(|(g, _)| g == f) else {
                        return err(v.line, v.col, format!("struct '{}' has no field '{}'", name, f));
                    };
                    let t = self.expr(v, Some(ft))?;
                    self.want(ft, &t, v.line, v.col)?;
                }
                if let Some((f, _)) = decl.iter().find(|(f, _)| !fields.iter().any(|(g, _)| g == f)) {
                    return err(l, c, format!("missing field '{}'", f));
                }
                Type::Struct(i)
            }
            ExprKind::Field(x, f) => match self.expr(x, None)? {
                Type::Struct(i) => match self.structs[i].iter().find(|(g, _)| g == f) {
                    Some((_, t)) => t.clone(),
                    None => return err(l, c, format!("struct '{}' has no field '{}'", self.prog.structs[i].name, f)),
                },
                t => return err(l, c, format!("{} has no fields", self.show(&t))),
            },
            ExprKind::Index(x, i) => {
                let tx = self.expr(x, None)?;
                let ti = self.expr(i, None)?;
                self.want(&Type::Int, &ti, i.line, i.col)?;
                match tx {
                    Type::List(t) => *t,
                    Type::Str => return err(l, c, "cannot index str"),
                    t => return err(l, c, format!("cannot index {}", self.show(&t))),
                }
            }
            ExprKind::Method { recv, name, args } => {
                let tr = self.expr(recv, None)?;
                let m = name.as_str();
                match (&tr, m) {
                    (Type::List(_) | Type::Str, "len") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Int, "to_float") => { self.args(&[], args, l, c)?; Type::Float }
                    (Type::Float, "to_int") => { self.args(&[], args, l, c)?; Type::Int }
                    (Type::Float | Type::Int, "to_str") => { self.args(&[], args, l, c)?; Type::Str }
                    (Type::List(_), "pop") => { self.args(&[], args, l, c)?; match tr { Type::List(t) => *t, _ => unreachable!() } }
                    (Type::List(t), "push") => { self.args(&[(**t).clone()], args, l, c)?; Type::Void }
                    _ => return err(l, c, format!("no method '{}' on {}", name, self.show(&tr))),
                }
            }
        };
        self.done(e, t)
    }

    fn done(&self, e: &Expr, t: Type) -> R<Type> {
        *e.ty.borrow_mut() = Some(t.clone());
        Ok(t)
    }
}
