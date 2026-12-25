//! Typed AST -> IR. One IR function per user fn (`u_<name>`), one `Cx` per function being lowered.
use crate::ast::{BinOp as B, Expr, ExprKind, Pattern, Program, Stmt, StmtKind, TypeExpr, UnOp, WrapKind};
use crate::ir::{BinOp, BlockId, FCond, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, count_loop, elem_at, k, load, lp};
use crate::codegen::Target;
use crate::types::Type;
use crate::x86::Cond;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Whether the program has `use ui`: it gets the window runtime and is a GUI/dynamic image.
pub fn uses_ui(prog: &Program) -> bool { prog.uses.iter().flatten().any(|u| u == "ui") }

/// Whether the program uses threads or channels (`spawn`, `channel`, `thread`): enables TLS, locks, and thread/channel runtime.
pub fn uses_threads(prog: &Program) -> bool {
    prog.structs.iter().any(|s| s.fields.iter().any(|(_, t, _)| te_threads(t)))
        || prog.enums.iter().any(|e| e.variants.iter().any(|(_, fs)| fs.iter().any(|(_, t)| te_threads(t))))
        || prog.fns.iter().any(|f| {
            f.params.iter().any(|(_, t)| te_threads(t))
                || f.ret.as_ref().is_some_and(te_threads)
                || f.body.iter().any(stmt_threads)
        })
}

fn te_threads(t: &TypeExpr) -> bool {
    match t {
        TypeExpr::Channel(_) => true,
        TypeExpr::Name(n) => n == "thread",
        TypeExpr::List(e) | TypeExpr::Option(e) | TypeExpr::Result(e) => te_threads(e),
        TypeExpr::Map(k, v) => te_threads(k) || te_threads(v),
        TypeExpr::Fn(ps, r) => ps.iter().any(te_threads) || r.as_ref().is_some_and(|r| te_threads(r)),
        TypeExpr::Void => false,
    }
}

fn stmt_threads(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Let { ty, value, .. } => ty.as_ref().is_some_and(te_threads) || expr_threads(value),
        StmtKind::Assign { target, value, .. } => expr_threads(target) || expr_threads(value),
        StmtKind::If { branches, els } => {
            branches.iter().any(|(c, b)| expr_threads(c) || b.iter().any(stmt_threads))
                || els.as_ref().is_some_and(|b| b.iter().any(stmt_threads))
        }
        StmtKind::While { cond, body } => expr_threads(cond) || body.iter().any(stmt_threads),
        StmtKind::ForIn { iter, body, .. } => expr_threads(iter) || body.iter().any(stmt_threads),
        StmtKind::ForRange { start, end, body, .. } => {
            expr_threads(start) || expr_threads(end) || body.iter().any(stmt_threads)
        }
        StmtKind::Match { subject, arms } => {
            expr_threads(subject) || arms.iter().any(|a| a.body.iter().any(stmt_threads))
        }
        StmtKind::IfLet { value, then, els, .. } => {
            expr_threads(value)
                || then.iter().any(stmt_threads)
                || els.as_ref().is_some_and(|b| b.iter().any(stmt_threads))
        }
        StmtKind::Return(e) => e.as_ref().is_some_and(expr_threads),
        StmtKind::Expr(e) => expr_threads(e),
        StmtKind::Break | StmtKind::Continue => false,
    }
}

fn expr_threads(e: &Expr) -> bool {
    match &e.kind {
        // By type, as a local may be named `spawn`; a fn of this type has it in its signature.
        ExprKind::Call { args, .. } => matches!(ty(e), Type::Thread | Type::Channel(_)) || args.iter().any(expr_threads),
        ExprKind::Closure { params, ret, body } => {
            params.iter().any(|(_, t)| te_threads(t))
                || ret.as_ref().is_some_and(te_threads)
                || body.iter().any(stmt_threads)
        }
        ExprKind::List(xs) | ExprKind::FStr(xs) => xs.iter().any(expr_threads),
        ExprKind::MapLit(kvs) => kvs.iter().any(|(k, v)| expr_threads(k) || expr_threads(v)),
        ExprKind::StructLit { fields, .. } | ExprKind::EnumLit { fields, .. } => {
            fields.iter().any(|(_, v)| expr_threads(v))
        }
        ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Try(x) => expr_threads(x),
        ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => expr_threads(a) || expr_threads(b),
        ExprKind::Method { recv, args, .. } => expr_threads(recv) || args.iter().any(expr_threads),
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::None | ExprKind::Name(_) => false,
    }
}

/// `files`: source file names, indexed by a declaration's `file`; panics report them.
pub fn lower(prog: &Program, files: &[String], leak_check: bool, target: Target) -> Module {
    let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
    m.rodata.push(("file_names".into(), files.iter().flat_map(|f| lp(f.as_bytes())).collect()));
    for (n, s) in [
        ("msg_overflow", "integer overflow"),
        ("msg_divzero", "division by zero"),
        ("msg_float_range", "float out of range"),
        ("msg_unwrap_none", "unwrapped a missing value"),
        ("msg_key_missing", "key not found"),
    ] {
        m.rodata.push((n.into(), lp(s.as_bytes())));
    }
    for (si, sd) in prog.structs.iter().enumerate() {
        let offs = ref_fields(prog, si);
        if !offs.is_empty() { m.funcs.push(dec_fields(&format!("drop#{}", sd.name), &offs)); }
    }
    for (ei, ed) in prog.enums.iter().enumerate() {
        for (vi, (vn, fields)) in ed.variants.iter().enumerate() {
            if fields.is_empty() {
                // Immortal payload-less variant: rc = -1, drop = 0, tag.
                let b = [(-1i64).to_le_bytes(), [0; 8], (vi as i64).to_le_bytes()].concat();
                m.rodata.push((format!("enum#{}#{}", ed.name, vn), b));
            }
        }
        if enum_has_refs(prog, ei) {
            // Switch on the tag; like struct drops this only decs.
            let mut f = FnBuilder::new(&format!("drop_enum#{}", ed.name), 1);
            let p = f.param(0);
            let tag = f.vreg();
            f.push(Load(tag, p, 16));
            let end = f.block();
            for (vi, _) in ed.variants.iter().enumerate() {
                let offs = variant_ref_fields(prog, ei, vi);
                if offs.is_empty() { continue; }
                let (hit, next, k) = (f.block(), f.block(), f.vreg());
                let c = f.vreg();
                f.push(Const(k, vi as i64));
                f.push(Cmp(Cond::E, c, tag, k));
                f.push(Branch(c, hit, next));
                f.switch_to(hit);
                for off in offs {
                    let v = f.vreg();
                    f.push(Load(v, p, off));
                    f.push(Call(None, "rt_dec".into(), vec![v]));
                }
                f.push(Jump(end));
                f.switch_to(next);
            }
            f.push(Jump(end));
            f.switch_to(end);
            f.push(Ret(None));
            m.funcs.push(f.finish());
        }
    }
    let mut out = Out::default();
    for f in &prog.fns {
        let u = format!("u_{}", f.name);
        let func = Cx::new(prog, &mut out, &u, f.file as u32, 0, &f.params, &f.ret, &f.body).func(&f.body);
        m.funcs.push(func);
        // `f` used as a value: an immortal closure whose code ignores the closure arg and calls `f`.
        // Other symbols built from user names (`clo#f`, `drop#S`, `enum#E#V`, ...) use `#`, which no name contains: no clashes.
        let (n, wrapper, clo) = (f.params.len() as u32, format!("u_{}#clo", f.name), format!("clo#{}", f.name));
        let mut w = FnBuilder::new(&wrapper, n + 1);
        let args = (1..=n).map(|i| w.param(i)).collect();
        let r = f.ret.is_some().then(|| w.vreg());
        w.push(Call(r, u, args));
        w.push(Ret(r));
        m.funcs.push(w.finish());
        m.rodata.push((clo.clone(), [(-1i64).to_le_bytes(), [0; 8], [0; 8]].concat()));
        m.rodata_funcs.push((clo, 16, wrapper));
    }
    m.funcs.append(&mut out.funcs);
    // Immortal string objects: rc = -1, drop = 0, len, bytes.
    for (i, t) in out.lits.iter().enumerate() {
        let mut b = [(-1i64).to_le_bytes(), [0; 8]].concat();
        b.extend(lp(t.as_bytes()));
        m.rodata.push((format!("strlit_{i}"), b));
    }
    let threaded = uses_threads(prog);
    crate::runtime::add_runtime(&mut m, leak_check, target, uses_ui(prog), threaded);
    crate::everyday::add_everyday_runtime(&mut m);
    crate::show::add_show_runtime(&mut m);
    crate::equal::add_eq_runtime(&mut m);
    crate::sys::add_sys_runtime(&mut m, prog, target, threaded);
    crate::fs::add_fs_list(&mut m, target);
    crate::fs::add_fs_more(&mut m, target, threaded);
    // Keep only what the program can reach: smaller files, and only the imports it needs.
    crate::ir::retain_reachable(&mut m, "_start");
    crate::everyday::add_rodata(&mut m);
    m
}

/// Drop fn `name` that releases the refs at `offs`, each with its release fn (`rt_dec`, or `rt_weak_dec`
/// for a weak field). Only decs: the free loop in rt_dec drains whatever this queues, so nesting never recurses.
fn dec_fields(name: &str, offs: &[(i32, &str)]) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let p = f.param(0);
    for &(off, release) in offs {
        let v = f.vreg();
        f.push(Load(v, p, off));
        f.push(Call(None, release.into(), vec![v]));
    }
    f.push(Ret(None));
    f.finish()
}

/// Closure objects: header, `[16]` code address, then the box of captured variable i at `[24 + 8i]`.
/// A box is header + `[16]` the variable's value.
fn cap_off(i: usize) -> i32 { 24 + 8 * i as i32 }

/// Free-name scan of one function or closure body, nested closures included.
#[derive(Default)]
struct Scan {
    scopes: Vec<HashSet<String>>,
    /// Names used but not bound by the body: variables of enclosing functions (or top-level fn names).
    free: BTreeSet<String>,
    /// Names that closures nested in the body use from outside themselves: the body boxes its own
    /// variables of these names. (By name, not binding: an unrelated variable of the same name is
    /// boxed too, which costs a box and changes nothing.)
    captured: HashSet<String>,
}

fn scan(params: &[(String, TypeExpr)], body: &[Stmt]) -> Scan {
    let mut sc = Scan::default();
    sc.block(body, &params.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>());
    sc
}

pub(crate) fn scan_free(params: &[(String, TypeExpr)], body: &[Stmt]) -> BTreeSet<String> {
    scan(params, body).free
}

impl Scan {
    fn use_name(&mut self, n: &str) {
        if !self.scopes.iter().any(|s| s.contains(n)) { self.free.insert(n.to_string()); }
    }

    fn block(&mut self, b: &[Stmt], binds: &[&str]) {
        self.scopes.push(binds.iter().map(|n| n.to_string()).collect());
        for s in b { self.stmt(s); }
        self.scopes.pop();
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { name, value, .. } => {
                self.expr(value);
                self.scopes.last_mut().unwrap().insert(name.clone());
            }
            StmtKind::Assign { target, value, .. } => { self.expr(target); self.expr(value); }
            StmtKind::If { branches, els } => {
                for (c, b) in branches { self.expr(c); self.block(b, &[]); }
                if let Some(b) = els { self.block(b, &[]); }
            }
            StmtKind::While { cond, body } => { self.expr(cond); self.block(body, &[]); }
            StmtKind::ForIn { var, iter, body } => { self.expr(iter); self.block(body, &[var]); }
            StmtKind::ForRange { var, start, end, body } => {
                self.expr(start);
                self.expr(end);
                self.block(body, &[var]);
            }
            StmtKind::Match { subject, arms } => {
                self.expr(subject);
                for a in arms {
                    let binds: &[String] = if let Pattern::Wildcard = a.pat { &[] } else { crate::types::pattern_parts(&a.pat).1 };
                    self.block(&a.body, &binds.iter().map(|n| n.as_str()).collect::<Vec<_>>());
                }
            }
            StmtKind::IfLet { name, value, then, els } => {
                self.expr(value);
                self.block(then, &[name]);
                if let Some(b) = els { self.block(b, &[]); }
            }
            StmtKind::Return(Some(e)) | StmtKind::Expr(e) => self.expr(e),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::None => {}
            ExprKind::Name(n) => self.use_name(n),
            ExprKind::Call { name, args } => {
                self.use_name(name);
                for a in args { self.expr(a); }
            }
            ExprKind::Closure { params, body, .. } => {
                for n in scan(params, body).free {
                    self.use_name(&n);
                    self.captured.insert(n);
                }
            }
            ExprKind::List(xs) | ExprKind::FStr(xs) => for x in xs { self.expr(x) },
            ExprKind::MapLit(kvs) => for (k, v) in kvs { self.expr(k); self.expr(v) },
            ExprKind::StructLit { fields, .. } | ExprKind::EnumLit { fields, .. } => for (_, v) in fields { self.expr(v) },
            ExprKind::Unary(_, x) | ExprKind::Field(x, _) | ExprKind::Try(x) => self.expr(x),
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => { self.expr(a); self.expr(b); }
            ExprKind::Method { recv, args, .. } => {
                self.expr(recv);
                for a in args { self.expr(a); }
            }
        }
    }
}

/// What lowering the functions adds to the module besides them.
#[derive(Default)]
pub(crate) struct Out {
    /// Distinct string literals of the module; index i is rodata `strlit_<i>`.
    lits: Vec<String>,
    /// Closure bodies, their drop fns and the helpers made per type.
    pub(crate) funcs: Vec<Func>,
    /// Closures made so far; closure k is `closure#<k>`.
    closures: usize,
    /// Names of the helpers made per type so far, such as `copy#<type>` (their bodies are in `funcs`).
    pub(crate) made: HashSet<String>,
}

impl Out {
    /// The immortal string object for literal `t`: owning it needs no inc.
    pub(crate) fn lit(&mut self, f: &mut FnBuilder, t: &str) -> V {
        // shortcut: linear dedup; use a HashMap if programs grow thousands of literals.
        let i = self.lits.iter().position(|l| l == t).unwrap_or_else(|| {
            self.lits.push(t.to_string());
            self.lits.len() - 1
        });
        let v = f.vreg();
        f.push(AddrData(v, format!("strlit_{i}")));
        v
    }
}

/// Struct objects: header, then 8 bytes per field in declaration order.
fn field_off(prog: &Program, si: usize, field: &str) -> i32 {
    16 + 8 * prog.structs[si].fields.iter().position(|(n, ..)| n == field).expect("checker resolved field") as i32
}

/// Offsets of struct `si`'s ref fields with their release fn; non-empty means it gets a `drop#<Struct>` fn.
/// A weak field holds its bare target (or 0), released through the weak count.
fn ref_fields(prog: &Program, si: usize) -> Vec<(i32, &'static str)> {
    let fs = &prog.structs[si].fields;
    (0..fs.len())
        .filter(|&k| crate::types::resolve(prog, &fs[k].1).expect("checker resolved field types").is_ref())
        .map(|k| (16 + 8 * k as i32, if fs[k].2 { "rt_weak_dec" } else { "rt_dec" }))
        .collect()
}

/// Whether `x.name` is a weak field.
fn is_weak(prog: &Program, x: &Expr, name: &str) -> bool {
    matches!(ty(x), Type::Struct(si) if prog.structs[si].fields.iter().any(|(n, _, w)| n == name && *w))
}

/// Enum objects: header, `[16]` tag (variant index), then payload field i at `[24 + 8i]`.
pub(crate) fn payload_off(i: usize) -> i32 { 24 + 8 * i as i32 }

/// Offsets of the ref payload fields of variant `vi` of enum `ei`.
fn variant_ref_fields(prog: &Program, ei: usize, vi: usize) -> Vec<i32> {
    let fs = &prog.enums[ei].variants[vi].1;
    (0..fs.len())
        .filter(|&k| crate::types::resolve(prog, &fs[k].1).expect("checker resolved field types").is_ref())
        .map(|k| payload_off(k))
        .collect()
}

fn enum_has_refs(prog: &Program, ei: usize) -> bool {
    (0..prog.enums[ei].variants.len()).any(|vi| !variant_ref_fields(prog, ei, vi).is_empty())
}

/// Whether `copy(x)` duplicates values of type `t`: refs, but not immutable str, closures, UI widgets, channels, or threads.
fn deep_copied(t: &Type) -> bool {
    t.is_ref() && !matches!(t, Type::Str | Type::Fn(..) | Type::Ui(_) | Type::Channel(_) | Type::Thread)
}

/// Copy of borrowed value `v` of type `t` for a new object's slot (owned): plain values as they are,
/// closures shared, strings via `rt_copy_str` (shared locally, cloned across threads), and deep-copied
/// containers/aggregates via `copy#<t>` (which allocates an empty shell and pushes a fill item onto `ctx`).
fn copy_val(f: &mut FnBuilder, prog: &Program, out: &mut Out, t: &Type, v: V, ctx: V) -> V {
    if *t == Type::Str {
        return call(f, "rt_copy_str", vec![v, ctx]);
    }
    if !deep_copied(t) {
        if t.is_ref() { f.push(Call(None, "rt_inc".into(), vec![v])); }
        return v;
    }
    let name = copy_fn(prog, out, t);
    call(f, &name, vec![v, ctx])
}

/// New object of `size` bytes with `x`'s drop fn (not its weak count), recorded in `vis` as x's copy.
fn copy_alloc(f: &mut FnBuilder, x: V, vis: V, size: i64) -> V {
    let (w, mask, size) = (load(f, x, 8), k(f, 0xffff_ffff), k(f, size));
    let drop = f.vreg();
    f.push(Bin(BinOp::And, drop, w, mask));
    let n = call(f, "rt_alloc", vec![size, drop]);
    f.push(Call(None, "rt_map_insert".into(), vec![vis, x, n])); // before the fields: a cycle finds it
    n
}

fn push_fill(f: &mut FnBuilder, ctx: V, orig: V, copy: V, fill_name: &str) {
    let fill = f.vreg();
    f.push(AddrFunc(fill, fill_name.into()));
    f.push(Call(None, "rt_copy_push".into(), vec![ctx, orig, copy, fill]));
}

/// Name of `copy#<t>(x, ctx) -> copy` (generated on first use), which allocates a shell for `x` and
/// pushes `copy_fill#<t>` onto the worklist in `ctx` so arbitrary-depth graphs copy with O(1) stack.
fn copy_fn(prog: &Program, out: &mut Out, t: &Type) -> String {
    let name = format!("copy#{t:?}");
    if !out.made.insert(name.clone()) { return name; }
    let fill_name = format!("copy_fill#{t:?}");
    let mut f = FnBuilder::new(&name, 2);
    let (x, ctx) = (f.param(0), f.param(1));
    let (imm, mortal, seen, fresh) = (f.block(), f.block(), f.block(), f.block());
    let (rc, zero) = (load(&mut f, x, 0), k(&mut f, 0));
    let c = f.vreg();
    f.push(Cmp(Cond::L, c, rc, zero));
    f.push(Branch(c, imm, mortal));
    f.switch_to(imm);
    f.push(Ret(Some(x)));
    f.switch_to(mortal);
    let vis = load(&mut f, ctx, 0);
    let slot = call(&mut f, "rt_map_slot", vec![vis, x]);
    f.push(Branch(slot, seen, fresh));
    f.switch_to(seen);
    let n = load(&mut f, slot, 0);
    f.push(Call(None, "rt_inc".into(), vec![n]));
    f.push(Ret(Some(n)));
    f.switch_to(fresh);

    let mut ff = FnBuilder::new(&fill_name, 3);
    let (fx, fn_, fctx) = (ff.param(0), ff.param(1), ff.param(2));
    let resolve = |t| crate::types::resolve(prog, t).expect("checker resolved field types");
    let mut need_fill = true;
    match t {
        Type::List(et) => {
            let (len, refs) = (load(&mut f, x, 16), k(&mut f, et.is_ref() as i64));
            let n = call(&mut f, "rt_list_new", vec![len, refs]);
            f.push(Call(None, "rt_map_insert".into(), vec![vis, x, n]));
            let (push, done) = (f.block(), f.block());
            f.push(Branch(len, push, done));
            f.switch_to(push);
            push_fill(&mut f, ctx, x, n, &fill_name);
            f.push(Jump(done));
            f.switch_to(done);
            f.push(Ret(Some(n)));

            let flen = load(&mut ff, fx, 16);
            count_loop(&mut ff, flen, 1, |ff, i| {
                let a = elem_at(ff, fx, i);
                let e = load(ff, a, 0);
                let c = copy_val(ff, prog, out, et, e, fctx);
                ff.push(Call(None, "rt_list_push".into(), vec![fn_, c]));
            });
            ff.push(Ret(None));
        }
        Type::Map(kt, vt) => {
            let flags = load(&mut f, x, 16);
            let n = call(&mut f, "rt_map_new", vec![flags]);
            f.push(Call(None, "rt_map_insert".into(), vec![vis, x, n]));
            let len = load(&mut f, x, 24);
            let (push, done) = (f.block(), f.block());
            f.push(Branch(len, push, done));
            f.switch_to(push);
            push_fill(&mut f, ctx, x, n, &fill_name);
            f.push(Jump(done));
            f.switch_to(done);
            f.push(Ret(Some(n)));

            let keys = call(&mut ff, "rt_map_keys", vec![fx]); // in insertion order
            let klen = load(&mut ff, keys, 16);
            count_loop(&mut ff, klen, 1, |ff, i| {
                let a = elem_at(ff, keys, i);
                let key = load(ff, a, 0);
                let slot = call(ff, "rt_map_slot", vec![fx, key]);
                let v = load(ff, slot, 0);
                let kc = copy_val(ff, prog, out, kt, key, fctx);
                let vc = copy_val(ff, prog, out, vt, v, fctx);
                ff.push(Call(None, "rt_map_insert".into(), vec![fn_, kc, vc]));
            });
            ff.push(Call(None, "rt_dec".into(), vec![keys]));
            ff.push(Ret(None));
        }
        Type::Struct(_) | Type::Error => {
            let fields: Vec<(Type, bool)> = match t {
                Type::Struct(si) => prog.structs[*si].fields.iter().map(|(_, ft, w)| (resolve(ft), *w)).collect(),
                _ => vec![(Type::Str, false)], // the message
            };
            let n = copy_alloc(&mut f, x, vis, 16 + 8 * fields.len() as i64);
            need_fill = !fields.is_empty();
            if need_fill {
                push_fill(&mut f, ctx, x, n, &fill_name);
            }
            f.push(Ret(Some(n)));

            if need_fill {
                for (i, (ft, weak)) in fields.iter().enumerate() {
                    let off = 16 + 8 * i as i32;
                    let v = load(&mut ff, fx, off);
                    if *weak {
                        let o = k(&mut ff, off as i64);
                        let weaks = load(&mut ff, fctx, 16);
                        for w in [fn_, o, v] {
                            ff.push(Call(None, "rt_list_push".into(), vec![weaks, w]));
                        }
                    } else {
                        let c = copy_val(&mut ff, prog, out, ft, v, fctx);
                        ff.push(Store(fn_, off, c));
                    }
                }
                ff.push(Ret(None));
            }
        }
        _ => {
            // Tagged objects: per variant, the payload field types.
            let variants: Vec<Vec<Type>> = match t {
                Type::Enum(ei) => prog.enums[*ei].variants.iter().map(|(_, fs)| fs.iter().map(|(_, ft)| resolve(ft)).collect()).collect(),
                Type::Option(pt) => vec![vec![], vec![(**pt).clone()]],
                Type::Result(pt) if **pt == Type::Void => vec![vec![], vec![Type::Error]],
                Type::Result(pt) => vec![vec![(**pt).clone()], vec![Type::Error]],
                t => unreachable!("not deep-copied: {t:?}"),
            };
            let tag = load(&mut f, x, 16);
            need_fill = variants.iter().any(|fts| !fts.is_empty());
            for (vi, fts) in variants.iter().enumerate() {
                let (hit, next, kv) = (f.block(), f.block(), k(&mut f, vi as i64));
                let c = f.vreg();
                f.push(Cmp(Cond::E, c, tag, kv));
                f.push(Branch(c, hit, next));
                f.switch_to(hit);
                let n = copy_alloc(&mut f, x, vis, payload_off(fts.len()) as i64);
                f.push(Store(n, 16, tag));
                if !fts.is_empty() {
                    push_fill(&mut f, ctx, x, n, &fill_name);
                }
                f.push(Ret(Some(n)));
                f.switch_to(next);
            }
            f.push(Trap); // every tag is a variant: any other tag is a corrupt object

            if need_fill {
                let ftag = load(&mut ff, fx, 16);
                for (vi, fts) in variants.iter().enumerate() {
                    if fts.is_empty() { continue; }
                    let (hit, next, kv) = (ff.block(), ff.block(), k(&mut ff, vi as i64));
                    let c = ff.vreg();
                    ff.push(Cmp(Cond::E, c, ftag, kv));
                    ff.push(Branch(c, hit, next));
                    ff.switch_to(hit);
                    for (i, ft) in fts.iter().enumerate() {
                        let v = load(&mut ff, fx, payload_off(i));
                        let c = copy_val(&mut ff, prog, out, ft, v, fctx);
                        ff.push(Store(fn_, payload_off(i), c));
                    }
                    ff.push(Ret(None));
                    ff.switch_to(next);
                }
                ff.push(Trap);
            }
        }
    }
    out.funcs.push(f.finish());
    if need_fill {
        out.funcs.push(ff.finish());
    }
    name
}

const CHAR_END: &str = "str#char_end";

/// `str#char_end(s, i)` -> index after the UTF-8 character that starts at byte `i` of `s`; `i + 1` for a byte that
/// starts no valid character. Made only for programs that loop over a string, so others stay as they were.
fn char_end() -> Func {
    let mut f = FnBuilder::new(CHAR_END, 2);
    let (s, i) = (f.param(0), f.param(1));
    let (one, p) = (f.block(), bin(&mut f, BinOp::Add, s, i));
    let go_on = |f: &mut FnBuilder, bad: V| { // to the block `one` if `bad`
        let ok = f.block();
        f.push(Branch(bad, one, ok));
        f.switch_to(ok);
    };
    let (step, lead) = (k(&mut f, 1), f.vreg());
    let next = bin(&mut f, BinOp::Add, i, step);
    f.push(Load8(lead, p, 24));
    // 0xC2.. leads 2 bytes, 0xE0.. 3 and 0xF0..=0xF4 4
    let end = f.vreg();
    f.push(Copy(end, next));
    for from in [0xC2, 0xE0, 0xF0] {
        let from = k(&mut f, from);
        let more = cmp(&mut f, Cond::Ge, lead, from);
        f.push(Bin(BinOp::Add, end, end, more));
    }
    let single = cmp(&mut f, Cond::E, end, next);
    go_on(&mut f, single);
    let (max, len) = (k(&mut f, 0xF4), load(&mut f, s, 16));
    let (c1, c2) = (cmp(&mut f, Cond::G, lead, max), cmp(&mut f, Cond::G, end, len));
    let bad = bin(&mut f, BinOp::Or, c1, c2);
    go_on(&mut f, bad);
    // too long, surrogate and too large forms, by the first two bytes
    let (second, eight) = (f.vreg(), k(&mut f, 8));
    f.push(Load8(second, p, 25));
    let high = bin(&mut f, BinOp::Shl, lead, eight);
    let two = bin(&mut f, BinOp::Or, high, second);
    for (lo, hi) in [(0xE080, 0xE09F), (0xEDA0, 0xEDBF), (0xF080, 0xF08F), (0xF490, 0xF4BF)] {
        let (lo, hi) = (k(&mut f, lo), k(&mut f, hi));
        let (c1, c2) = (cmp(&mut f, Cond::Ge, two, lo), cmp(&mut f, Cond::Le, two, hi));
        let bad = bin(&mut f, BinOp::And, c1, c2);
        go_on(&mut f, bad);
    }
    // the other bytes are 10xxxxxx
    let n = bin(&mut f, BinOp::Sub, end, next);
    count_loop(&mut f, n, 1, |f, j| {
        let (q, b, mask, cont) = (bin(f, BinOp::Add, p, j), f.vreg(), k(f, 0xC0), k(f, 0x80));
        f.push(Load8(b, q, 25));
        let top = bin(f, BinOp::And, b, mask);
        let bad = cmp(f, Cond::Ne, top, cont);
        go_on(f, bad);
    });
    f.push(Ret(Some(end)));
    f.switch_to(one);
    f.push(Ret(Some(next)));
    f.finish()
}

fn struct_index(e: &Expr) -> usize {
    match ty(e) { Type::Struct(i) => i, t => unreachable!("struct expected, found {t:?}") }
}

/// ARC rule: every ref-typed expression yields an owned (+1) value; locals own theirs.
struct Cx<'a> {
    prog: &'a Program,
    f: FnBuilder,
    cur: BlockId,
    /// Innermost last.
    scopes: Vec<Scope>,
    /// (continue target, break target, scope depth outside the loop body), innermost last.
    loops: Vec<(BlockId, BlockId, usize)>,
    out: &'a mut Out,
    /// A `-> !` function: returning no value returns the immortal `res_ok_void`.
    ok_void: bool,
    /// Variables of these names live in boxes (see `Scan::captured`).
    captured: HashSet<String>,
    /// Variable slots that hold a box rather than the value.
    boxes: HashSet<V>,
    /// Source file index, for panic locations.
    file: u32,
}

#[derive(Default)]
struct Scope {
    /// name -> vreg holding the variable
    names: HashMap<String, V>,
    /// name -> type of the variable (used to isolate `spawn` captures)
    types: HashMap<String, Type>,
    /// vregs holding owned refs, released when the scope is left (shadowed ones included)
    owned: Vec<V>,
}

fn ty(e: &Expr) -> Type {
    e.ty.borrow().clone().expect("type checker fills Expr.ty")
}

/// Type of the value `e` lowers to: its wrapper type when the checker marked it for wrapping.
fn vty(e: &Expr) -> Type {
    e.wrap.borrow().clone().map_or_else(|| ty(e), |(_, t)| t)
}

impl<'a> Cx<'a> {
    /// Start IR function `name` for a body with `params`, after `extra` leading params (a closure's own object).
    fn new(prog: &'a Program, out: &'a mut Out, name: &str, file: u32, extra: u32, params: &[(String, TypeExpr)], ret: &Option<TypeExpr>, body: &[Stmt]) -> Cx<'a> {
        let f = FnBuilder::new(name, extra + params.len() as u32);
        let ok_void = matches!(ret, Some(TypeExpr::Result(t)) if **t == TypeExpr::Void);
        let captured = scan(params, body).captured;
        let mut cx = Cx { prog, f, cur: 0, scopes: vec![Scope::default()], loops: vec![], out, ok_void, captured, boxes: HashSet::new(), file };
        for (i, (n, t)) in params.iter().enumerate() {
            // Args are moved in: the callee owns its ref params.
            let pt = crate::types::resolve(prog, t).expect("checker resolved param types");
            let p = cx.f.param(extra + i as u32);
            cx.declare(n, p, pt);
        }
        cx
    }

    fn func(mut self, body: &[Stmt]) -> Func {
        self.block(body);
        self.ret(None); // void or `!` fall-off; other bodies end in `return` per the checker
        self.f.finish()
    }

    /// Release every scope's owned locals and return owned `v` (nothing: `ok` in a `-> !` function).
    fn ret(&mut self, v: Option<V>) {
        self.release_scopes(0);
        let v = match v {
            None if self.ok_void => {
                let o = self.f.vreg(); // immortal: owning it needs no inc
                self.push(AddrData(o, "res_ok_void".into()));
                Some(o)
            }
            v => v,
        };
        self.push(Ret(v));
    }

    // ---- emit helpers ----
    fn goto(&mut self, b: BlockId) { self.cur = b; self.f.switch_to(b); }
    fn push(&mut self, i: crate::ir::Inst) { self.f.push(i) }
    fn konst(&mut self, n: i64) -> V { let v = self.f.vreg(); self.push(Const(v, n)); v }
    fn bin(&mut self, op: BinOp, a: V, b: V) -> V { let v = self.f.vreg(); self.push(Bin(op, v, a, b)); v }
    fn cmp(&mut self, c: Cond, a: V, b: V) -> V { let v = self.f.vreg(); self.push(Cmp(c, v, a, b)); v }
    fn call(&mut self, name: &str, args: Vec<V>) -> V { let v = self.f.vreg(); self.push(Call(Some(v), name.into(), args)); v }
    fn inc(&mut self, v: V) { self.push(Call(None, "rt_inc".into(), vec![v])) }
    fn dec(&mut self, v: V) { self.push(Call(None, "rt_dec".into(), vec![v])) }

    /// Owned temporaries of an expression sit in the current scope's owned list from `hold` until
    /// `unhold(mark)`, so a `try` that returns while a later part is lowered releases them too.
    fn mark(&self) -> usize { self.scopes.last().unwrap().owned.len() }
    fn hold(&mut self, v: V) { self.scopes.last_mut().unwrap().owned.push(v) }
    fn unhold(&mut self, mark: usize) { self.scopes.last_mut().unwrap().owned.truncate(mark) }

    /// Lower `e`, holding the result if it is an owned ref.
    fn val_held(&mut self, e: &Expr) -> V {
        let v = self.val(e);
        if vty(e).is_ref() { self.hold(v); }
        v
    }

    /// Lower `es` left to right, each held until all are done.
    fn vals(&mut self, es: &[&Expr]) -> Vec<V> {
        let mark = self.mark();
        let vs = es.iter().map(|e| self.val_held(e)).collect();
        self.unhold(mark);
        vs
    }

    /// Call `rt_ui_*(args..., loc)`: args are borrowed, except a closure, which moves into the runtime.
    fn ui_call(&mut self, rt: &str, parts: &[&Expr], e: &Expr) -> Option<V> {
        let mut vs = self.vals(parts);
        let loc = self.loc(e.line);
        let dst = (ty(e) != Type::Void).then(|| self.f.vreg());
        let mut call_args = vs.clone();
        call_args.push(loc);
        self.push(Call(dst, rt.into(), call_args));
        for (v, p) in vs.drain(..).zip(parts) {
            if vty(p).is_ref() && !matches!(vty(p), Type::Fn(..)) { self.dec(v); }
        }
        dst
    }

    /// Call a runtime helper with borrowed args: the owned temps are released right after.
    fn call_rt(&mut self, name: &str, args: Vec<V>) -> V {
        let r = self.call(name, args.clone());
        for a in args { self.dec(a); }
        r
    }

    /// Release the owned locals of scopes[depth..] (leaving them by fall-through, return, break or continue).
    fn release_scopes(&mut self, depth: usize) {
        let owned: Vec<V> = self.scopes[depth..].iter().flat_map(|s| s.owned.clone()).collect();
        for v in owned { self.dec(v); }
    }

    /// Store owned `v` into variable slot `dst`, releasing the old value if it is a ref.
    fn store(&mut self, dst: V, v: V, is_ref: bool) {
        if self.boxes.contains(&dst) {
            let old = self.f.vreg();
            self.push(Load(old, dst, 16));
            self.push(Store(dst, 16, v));
            if is_ref { self.dec(old); }
            return;
        }
        if !is_ref { return self.push(Copy(dst, v)); }
        let old = self.f.vreg();
        self.push(Copy(old, dst));
        self.push(Copy(dst, v));
        self.dec(old);
    }

    /// Continue emitting in a fresh unreachable block (after return/break/continue).
    fn dead_block(&mut self) { let b = self.f.block(); self.goto(b); }

    /// Panic location of `line` in this function's file, as `rt_panic` takes it.
    fn loc(&mut self, line: u32) -> V {
        self.konst(((self.file as i64) << 32) | line as i64)
    }

    /// New block that panics with `msg` (a rodata symbol) at `line`; the current block is unchanged.
    fn panic_block(&mut self, msg: &str, line: u32) -> BlockId {
        let (saved, b) = (self.cur, self.f.block());
        self.goto(b);
        let (p, l) = (self.f.vreg(), self.loc(line));
        self.push(AddrData(p, msg.into()));
        self.push(Call(None, "rt_panic".into(), vec![p, l]));
        self.push(Jump(b)); // rt_panic never returns
        self.goto(saved);
        b
    }

    // ---- statements ----
    fn block(&mut self, b: &[Stmt]) {
        self.scopes.push(Scope::default());
        for s in b { self.stmt(s); }
        self.release_scopes(self.scopes.len() - 1);
        self.scopes.pop();
    }

    fn local(&self, n: &str) -> Option<V> {
        self.scopes.iter().rev().find_map(|s| s.names.get(n)).copied()
    }

    fn local_with_ty(&self, n: &str) -> Option<(V, Type)> {
        self.scopes.iter().rev().find_map(|s| {
            s.names.get(n).copied().map(|v| (v, s.types.get(n).cloned().expect("scope tracks local types")))
        })
    }

    fn lookup(&self, n: &str) -> V { self.local(n).expect("checker resolved name") }

    /// The value in box `slot`, borrowed.
    fn read_box(&mut self, slot: V) -> V {
        let v = self.f.vreg();
        self.push(Load(v, slot, 16));
        v
    }

    /// The variable in `slot`'s value: owned (inc'd) if it is a ref.
    fn read_var(&mut self, slot: V, is_ref: bool) -> V {
        let boxed = self.boxes.contains(&slot);
        if !boxed && !is_ref { return slot; }
        let v = self.f.vreg();
        self.push(if boxed { Load(v, slot, 16) } else { Copy(v, slot) });
        if is_ref { self.inc(v); }
        v
    }

    /// Bind `n` to `v`; a ref value's ownership moves to the variable. A variable that closures use
    /// gets a new box, which the scope owns.
    fn declare(&mut self, n: &str, v: V, t: Type) {
        let is_ref = t.is_ref();
        let slot = self.f.vreg();
        let owned = if self.captured.contains(n) {
            let (size, drop) = (self.konst(24), self.f.vreg());
            self.push(if is_ref { AddrFunc(drop, "rt_box_drop_ref".into()) } else { Const(drop, 0) });
            let b = self.call("rt_alloc", vec![size, drop]);
            self.push(Store(b, 16, v));
            self.push(Copy(slot, b));
            self.boxes.insert(slot);
            true
        } else {
            self.push(Copy(slot, v)); // own vreg: later assignments must not alias the source
            is_ref
        };
        let scope = self.scopes.last_mut().unwrap();
        scope.names.insert(n.into(), slot);
        scope.types.insert(n.into(), t);
        if owned { scope.owned.push(slot); }
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { name, value, .. } => {
                let v = self.val(value);
                self.declare(name, v, vty(value));
            }
            StmtKind::Assign { target, op, value } => {
                let t = ty(target);
                match &target.kind {
                    ExprKind::Name(n) => {
                        let dst = self.lookup(n);
                        // Unlike the 1 of `x += 1`, most values may run a closure that changes a boxed variable: read it first.
                        let plain = matches!(value.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Name(_));
                        let early = self.boxes.contains(&dst) && op.is_some() && !plain;
                        let v = if early {
                            let cur = self.read_box(dst);
                            self.compound(op.unwrap(), cur, value, &t, s.line)
                        } else {
                            let v = self.val(value);
                            let cur = if self.boxes.contains(&dst) { self.read_box(dst) } else { dst };
                            self.combine(*op, cur, v, &t, s.line) // the variable is borrowed as is
                        };
                        self.store(dst, v, t.is_ref());
                    }
                    ExprKind::Field(x, f) if is_weak(self.prog, x, f) => {
                        let mark = self.mark();
                        let v = self.val_held(value); // value first, like a plain field
                        let o = self.val(x);
                        self.unhold(mark);
                        let off = self.field_of(x, f);
                        self.weak_store(o, off, v);
                        self.dec(o);
                    }
                    ExprKind::Field(x, f) => {
                        let off = self.field_of(x, f);
                        let mark = self.mark();
                        let pv = if op.is_none() { Some(self.val_held(value)) } else { None }; // plain `=`: value first
                        let o = self.val_held(x); // base evaluated once
                        let v = match op {
                            None => pv.unwrap(),
                            Some(op) => {
                                let cur = self.f.vreg();
                                self.push(Load(cur, o, off));
                                self.compound(*op, cur, value, &t, s.line)
                            }
                        };
                        self.unhold(mark);
                        let old = self.f.vreg(); // what the field holds now: `value` may have replaced it
                        self.push(Load(old, o, off));
                        self.push(Store(o, off, v));
                        if t.is_ref() { self.dec(old); }
                        self.dec(o);
                    }
                    ExprKind::Index(x, i) if matches!(ty(x), Type::Map(..)) => {
                        let mark = self.mark();
                        let pv = if op.is_none() { Some(self.val_held(value)) } else { None }; // plain `=`: value first
                        let (m, k) = (self.val_held(x), self.val_held(i));
                        let v = match op {
                            None => pv.unwrap(),
                            Some(op) => {
                                let slot = self.map_slot(m, k, s.line); // compound reads first: a missing key panics
                                let cur = self.f.vreg();
                                self.push(Load(cur, slot, 0));
                                self.compound(*op, cur, value, &t, s.line)
                            }
                        };
                        self.unhold(mark);
                        self.map_store(m, k, v, &ty(x)); // looks the key up again: `value` may have changed the map
                        self.dec(m);
                    }
                    ExprKind::Index(x, i) => {
                        let mark = self.mark();
                        let pv = if op.is_none() { Some(self.val_held(value)) } else { None }; // plain `=`: value first
                        let (l, iv) = (self.val_held(x), self.val(i)); // base and index evaluated once
                        let line = self.loc(s.line);
                        let v = match op {
                            None => pv.unwrap(),
                            Some(op) => {
                                let cur = self.call("rt_list_get", vec![l, iv, line]);
                                self.compound(*op, cur, value, &t, s.line)
                            }
                        };
                        self.unhold(mark);
                        let old = self.call("rt_list_set", vec![l, iv, v, line]);
                        if t.is_ref() { self.dec(old); }
                        self.dec(l);
                    }
                    _ => unreachable!("parser accepts only name, field and index targets"),
                }
            }
            StmtKind::If { branches, els } => {
                let end = self.f.block();
                for (c, body) in branches {
                    let (then, next) = (self.f.block(), self.f.block());
                    let cv = self.val(c);
                    self.push(Branch(cv, then, next));
                    self.goto(then);
                    self.block(body);
                    self.push(Jump(end));
                    self.goto(next);
                }
                if let Some(b) = els { self.block(b); }
                self.push(Jump(end));
                self.goto(end);
            }
            StmtKind::While { cond, body } => {
                let (head, bod, end) = (self.f.block(), self.f.block(), self.f.block());
                self.push(Jump(head));
                self.goto(head);
                let c = self.val(cond);
                self.push(Branch(c, bod, end));
                self.goto(bod);
                self.loops.push((head, end, self.scopes.len()));
                self.block(body);
                self.loops.pop();
                self.push(Jump(head));
                self.goto(end);
            }
            StmtKind::ForRange { var, start, end, body } => {
                let (s0, hi0) = (self.val(start), self.val(end));
                let hi = self.f.vreg(); // the bound is evaluated once: copy, in case `end` names a variable
                self.push(Copy(hi, hi0));
                let i = self.f.vreg(); // the loop variable is immutable, so the counter doubles as it
                self.push(Copy(i, s0));
                let (head, bod, step, done) = (self.f.block(), self.f.block(), self.f.block(), self.f.block());
                self.push(Jump(head));
                self.goto(head);
                let c = self.cmp(Cond::L, i, hi);
                self.push(Branch(c, bod, done));
                self.goto(bod);
                self.scopes.push(Scope::default());
                self.declare(var, i, Type::Int); // a fresh binding per iteration (a fresh box if captured)
                self.loops.push((step, done, self.scopes.len() - 1));
                self.block(body);
                self.loops.pop();
                self.release_scopes(self.scopes.len() - 1);
                self.scopes.pop();
                self.push(Jump(step));
                self.goto(step);
                let one = self.konst(1);
                self.push(Bin(BinOp::Add, i, i, one)); // i < hi <= MAX, cannot overflow
                self.push(Jump(head));
                self.goto(done);
            }
            StmtKind::ForIn { var, iter, body } => {
                let text = ty(iter) == Type::Str;
                let (et, l) = match ty(iter) { // evaluated once; the hidden scope owns the list or string for the whole loop
                    Type::List(et) => (*et, self.val(iter)),
                    Type::Map(kt, _) => {
                        let m = self.val(iter);
                        (*kt, self.call_rt("rt_map_keys", vec![m])) // a snapshot: the body may change the map
                    }
                    Type::Str => (Type::Str, self.val(iter)),
                    t => unreachable!("checker allows for-in only over lists, maps and strings, found {t:?}"),
                };
                let elem_ref = et.is_ref();
                self.scopes.push(Scope { owned: vec![l], ..Scope::default() });
                let i = self.konst(0);
                let (head, bod, step, done) = (self.f.block(), self.f.block(), self.f.block(), self.f.block());
                self.push(Jump(head));
                self.goto(head);
                let n = self.call(if text { "rt_str_len" } else { "rt_list_len" }, vec![l]); // re-read: the body may shrink the list
                let c = self.cmp(Cond::L, i, n);
                self.push(Branch(c, bod, done));
                self.goto(bod);
                let line = self.loc(s.line);
                let (x, next) = if text {
                    if !self.out.funcs.iter().any(|f| f.name == CHAR_END) { self.out.funcs.push(char_end()); }
                    let e = self.call(CHAR_END, vec![l, i]);
                    (self.call("rt_str_slice", vec![l, i, e, line]), Some(e))
                } else {
                    let x = self.call("rt_list_get", vec![l, i, line]);
                    if elem_ref { self.inc(x); }
                    (x, None)
                };
                self.scopes.push(Scope::default());
                self.declare(var, x, et); // a fresh binding per iteration (a fresh box if captured)
                self.loops.push((step, done, self.scopes.len() - 1)); // break/continue also release x
                self.block(body);
                self.loops.pop();
                self.release_scopes(self.scopes.len() - 1);
                self.scopes.pop();
                self.push(Jump(step));
                self.goto(step);
                if let Some(e) = next {
                    self.push(Copy(i, e));
                } else {
                    let one = self.konst(1);
                    self.push(Bin(BinOp::Add, i, i, one)); // i < len, cannot overflow
                }
                self.push(Jump(head));
                self.goto(done);
                self.release_scopes(self.scopes.len() - 1);
                self.scopes.pop();
            }
            StmtKind::Match { subject, arms } => {
                let arms: Vec<(&Pattern, &[Stmt])> = arms.iter().map(|a| (&a.pat, &a.body[..])).collect();
                self.match_stmt(subject, &arms)
            }
            StmtKind::IfLet { name, value, then, els } => {
                let some = Pattern::Some(name.clone());
                self.match_stmt(value, &[(&some, then), (&Pattern::Wildcard, els.as_deref().unwrap_or_default())])
            }
            StmtKind::Return(v) => {
                let v = v.as_ref().and_then(|e| self.expr(e)); // owned (none for a void call); evaluated before the locals go
                self.ret(v);
                self.dead_block();
            }
            StmtKind::Break | StmtKind::Continue => {
                let (c, b, depth) = *self.loops.last().expect("checker rejects stray break/continue");
                self.release_scopes(depth);
                self.push(Jump(if matches!(s.kind, StmtKind::Break) { b } else { c }));
                self.dead_block();
            }
            StmtKind::Expr(e) => {
                if let Some(v) = self.expr(e) {
                    if ty(e).is_ref() { self.dec(v); }
                }
            }
        }
    }

    /// Works on ints, strings and bools (literal arms) and on any object with a tag at `[16]` and payload slots at
    /// `[24 + 8i]`: enums, optionals and results.
    fn match_stmt(&mut self, subject: &Expr, arms: &[(&Pattern, &[Stmt])]) {
        let st = ty(subject);
        let s = self.val(subject); // evaluated once; the hidden scope owns it until the match ends
        self.scopes.push(Scope { owned: if st.is_ref() { vec![s] } else { vec![] }, ..Scope::default() });
        let tag = if matches!(st, Type::Int | Type::Str | Type::Bool) {
            s
        } else {
            let tag = self.f.vreg();
            self.push(Load(tag, s, 16));
            tag
        };
        let end = self.f.block();
        for (pat, body) in arms {
            if let Pattern::Wildcard = pat {
                self.arm_body(s, &[], body);
                self.push(Jump(end));
                self.dead_block();
            } else if let Pattern::Lit(e) = pat {
                let k = self.val(e);
                let c = if st == Type::Str { self.call("rt_str_eq", vec![s, k]) } else { self.cmp(Cond::E, s, k) };
                let (hit, next) = (self.f.block(), self.f.block());
                self.push(Branch(c, hit, next));
                self.goto(hit);
                self.arm_body(s, &[], body);
                self.push(Jump(end));
                self.goto(next);
            } else {
                let (name, names) = crate::types::pattern_parts(pat);
                // Variant index and payload field types.
                let (vi, tys): (usize, Vec<Type>) = match &st {
                    Type::Enum(ei) => {
                        let vs = &self.prog.enums[*ei].variants;
                        let vi = vs.iter().position(|(v, _)| v == name).expect("checker resolved variant");
                        let tys = vs[vi].1.iter()
                            .map(|(_, t)| crate::types::resolve(self.prog, t).expect("checker resolved field types"))
                            .collect();
                        (vi, tys)
                    }
                    Type::Option(t) if name == "some" => (1, vec![(**t).clone()]),
                    Type::Option(_) => (0, vec![]),
                    Type::Result(t) if name == "ok" => (0, if **t == Type::Void { vec![] } else { vec![(**t).clone()] }),
                    Type::Result(_) => (1, vec![Type::Error]),
                    t => unreachable!("only enums, optionals and results have variants, found {t:?}"),
                };
                let k = self.konst(vi as i64);
                let c = self.cmp(Cond::E, tag, k);
                let (hit, next) = (self.f.block(), self.f.block());
                self.push(Branch(c, hit, next));
                self.goto(hit);
                let binds: Vec<(String, i32, Type)> = // name, payload offset, type
                    names.iter().enumerate().map(|(i, n)| (n.clone(), payload_off(i), tys[i].clone())).collect();
                self.arm_body(s, &binds, body);
                self.push(Jump(end));
                self.goto(next);
            }
        }
        self.push(Jump(end)); // exhaustive: only reached through the unreachable fall-through
        self.goto(end);
        self.release_scopes(self.scopes.len() - 1);
        self.scopes.pop();
    }

    /// Bind the payload slots (owned: refs are inc'd) in a fresh scope and run the arm body.
    fn arm_body(&mut self, s: V, binds: &[(String, i32, Type)], body: &[Stmt]) {
        self.scopes.push(Scope::default());
        for (n, off, t) in binds {
            let x = self.f.vreg();
            self.push(Load(x, s, *off));
            if t.is_ref() { self.inc(x); }
            self.declare(n, x, t.clone());
        }
        self.block(body);
        self.release_scopes(self.scopes.len() - 1);
        self.scopes.pop();
    }

    // ---- expressions ----
    /// Lower an expression that has a value.
    fn val(&mut self, e: &Expr) -> V { self.expr(e).expect("expression has a value") }

    /// Checked `+ - *` on ints; panics at `line` on overflow.
    fn arith(&mut self, op: B, a: V, b: V, line: u32) -> V {
        let (r, ovf) = (self.f.vreg(), self.panic_block("msg_overflow", line));
        self.push(match op {
            B::Add => AddO(r, a, b, ovf),
            B::Sub => SubO(r, a, b, ovf),
            _ => MulO(r, a, b, ovf),
        });
        r
    }

    fn fbin(&mut self, op: B, a: V, b: V) -> V {
        let r = self.f.vreg();
        let op = match op { B::Add => FOp::Add, B::Sub => FOp::Sub, B::Mul => FOp::Mul, _ => FOp::Div };
        self.push(FBin(op, r, a, b));
        r
    }

    /// New value for `target op= v`: `v` itself for plain `=`; `cur` (the old value) is borrowed, `v` owned.
    fn combine(&mut self, op: Option<B>, cur: V, v: V, t: &Type, line: u32) -> V {
        match op {
            None => v,
            Some(_) if *t == Type::Str => {
                let r = self.call("rt_str_concat", vec![cur, v]);
                self.dec(v);
                r
            }
            Some(op) if *t == Type::Float => self.fbin(op, cur, v),
            Some(op @ (B::Div | B::Rem)) => self.divide(op, cur, v, line),
            Some(op) => self.arith(op, cur, v, line),
        }
    }

    /// `cur op value` with `cur` (borrowed) read before `value` runs (Python order); a ref is held meanwhile,
    /// since `value` may replace it in its slot.
    fn compound(&mut self, op: B, cur: V, value: &Expr, t: &Type, line: u32) -> V {
        let mark = self.mark();
        if t.is_ref() {
            self.inc(cur);
            self.hold(cur);
        }
        let v = self.val(value);
        self.unhold(mark);
        let r = self.combine(Some(op), cur, v, t, line);
        if t.is_ref() { self.dec(cur); }
        r
    }

    fn divide(&mut self, op: B, a: V, b: V, line: u32) -> V {
        let (zero, neg1, min) = (self.konst(0), self.konst(-1), self.konst(i64::MIN));
        let (dz, ovf) = (self.panic_block("msg_divzero", line), self.panic_block("msg_overflow", line));
        let (ok1, ok2) = (self.f.block(), self.f.block());
        let z = self.cmp(Cond::E, b, zero);
        self.push(Branch(z, dz, ok1));
        self.goto(ok1);
        let (c1, c2) = (self.cmp(Cond::E, a, min), self.cmp(Cond::E, b, neg1));
        let c = self.bin(BinOp::And, c1, c2);
        self.push(Branch(c, ovf, ok2));
        self.goto(ok2);
        let r = self.f.vreg();
        self.push(if op == B::Div { Div(r, a, b) } else { Rem(r, a, b) });
        r
    }

    /// Lower `e`, then wrap it if the checker marked it (a `T` where `T?` or `T!` is expected, or an
    /// `error` where `T!` is).
    fn expr(&mut self, e: &Expr) -> Option<V> {
        let v = self.expr_unwrapped(e);
        let Some((kind, _)) = *e.wrap.borrow() else { return v };
        let mut v = v.expect("only values are wrapped");
        if kind == WrapKind::OkSome { v = self.wrapper(1, v, ty(e).is_ref()); }
        let (tag, payload_ref) = match kind {
            WrapKind::Some => (1, ty(e).is_ref()),
            WrapKind::Ok => (0, ty(e).is_ref()),
            WrapKind::OkSome => (0, true),
            WrapKind::Err => (1, true), // the payload is the error
        };
        Some(self.wrapper(tag, v, payload_ref))
    }

    /// New `some`/`ok`/`err` object with `tag`, holding owned `v` as its payload.
    fn wrapper(&mut self, tag: i64, v: V, payload_ref: bool) -> V {
        let (size, drop) = (self.konst(payload_off(1) as i64), self.f.vreg());
        if payload_ref {
            self.push(AddrFunc(drop, "rt_drop_payload".into()));
        } else {
            self.push(Const(drop, 0));
        }
        let o = self.call("rt_alloc", vec![size, drop]);
        let tag = self.konst(tag);
        self.push(Store(o, 16, tag));
        self.push(Store(o, payload_off(0), v)); // moved into the payload
        o
    }

    /// New closure object for `fn(params) -> ret: body`, holding the boxes of the variables it uses.
    fn closure(&mut self, params: &[(String, TypeExpr)], ret: &Option<TypeExpr>, body: &[Stmt]) -> V {
        // Free names that are not locals here are top-level fns: not captured.
        let caps: Vec<(String, V, Type)> = scan(params, body).free.into_iter().filter_map(|n| self.local_with_ty(&n).map(|(v, t)| (n, v, t))).collect();
        let name = format!("closure#{}", self.out.closures);
        self.out.closures += 1;
        let mut cx = Cx::new(self.prog, &mut *self.out, &name, self.file, 1, params, ret, body);
        let me = cx.f.param(0); // the closure object, borrowed by the call
        for (i, (n, _, t)) in caps.iter().enumerate() {
            let b = cx.f.vreg(); // borrowed: the closure object keeps the box alive
            cx.push(Load(b, me, cap_off(i)));
            cx.boxes.insert(b);
            cx.scopes[0].names.insert(n.clone(), b);
            cx.scopes[0].types.insert(n.clone(), t.clone());
        }
        let func = cx.func(body);
        self.out.funcs.push(func);
        let (size, drop) = (self.konst(cap_off(caps.len()) as i64), self.f.vreg());
        if caps.is_empty() {
            self.push(Const(drop, 0));
        } else {
            let offs: Vec<(i32, &str)> = (0..caps.len()).map(|i| (cap_off(i), "rt_dec")).collect();
            self.out.funcs.push(dec_fields(&format!("drop#{name}"), &offs));
            self.push(AddrFunc(drop, format!("drop#{name}")));
        }
        let o = self.call("rt_alloc", vec![size, drop]);
        let code = self.f.vreg();
        self.push(AddrFunc(code, name));
        self.push(Store(o, 16, code));
        for (i, (_, b, _)) in caps.iter().enumerate() {
            assert!(self.boxes.contains(b), "a captured variable lives in a box");
            self.inc(*b);
            self.push(Store(o, cap_off(i), *b));
        }
        // shortcut: a closure that captures a box holding itself (a recursive local closure) is a cycle and
        // leaks; fine for v1 (cycles leak, like other non-weak cycles), needs cycle collection to fix.
        o
    }

    /// Closure object for `spawn(fn(): ...)`: captures outer `let` bindings into fresh isolated boxes using one shared
    /// cross-thread `rt_copy_begin(1)` context so intra-spawn sharing and weak cycles stay connected across threads.
    fn spawn_closure(&mut self, params: &[(String, TypeExpr)], ret: &Option<TypeExpr>, body: &[Stmt]) -> V {
        let caps: Vec<(String, V, Type)> = scan(params, body).free.into_iter().filter_map(|n| self.local_with_ty(&n).map(|(v, t)| (n, v, t))).collect();
        let name = format!("closure#{}", self.out.closures);
        self.out.closures += 1;
        let mut cx = Cx::new(self.prog, &mut *self.out, &name, self.file, 1, params, ret, body);
        let me = cx.f.param(0);
        for (i, (n, _, t)) in caps.iter().enumerate() {
            let b = cx.f.vreg();
            cx.push(Load(b, me, cap_off(i)));
            cx.boxes.insert(b);
            cx.scopes[0].names.insert(n.clone(), b);
            cx.scopes[0].types.insert(n.clone(), t.clone());
        }
        let func = cx.func(body);
        self.out.funcs.push(func);
        let (size, drop) = (self.konst(cap_off(caps.len()) as i64), self.f.vreg());
        if caps.is_empty() {
            self.push(Const(drop, 0));
        } else {
            let offs: Vec<(i32, &str)> = (0..caps.len()).map(|i| (cap_off(i), "rt_dec")).collect();
            self.out.funcs.push(dec_fields(&format!("drop#{name}"), &offs));
            self.push(AddrFunc(drop, format!("drop#{name}")));
        }
        let o = self.call("rt_alloc", vec![size, drop]);
        let code = self.f.vreg();
        self.push(AddrFunc(code, name));
        self.push(Store(o, 16, code));
        let needs_ctx = caps.iter().any(|(_, _, t)| *t == Type::Str || deep_copied(t));
        let ctx = needs_ctx.then(|| {
            let one = self.konst(1);
            self.call("rt_copy_begin", vec![one])
        });
        for (i, (_, slot, cap_ty)) in caps.iter().enumerate() {
            let raw = if self.boxes.contains(slot) {
                let r = self.f.vreg();
                self.push(Load(r, *slot, 16));
                r
            } else {
                *slot
            };
            let copied = if let Some(ctx) = ctx {
                copy_val(&mut self.f, self.prog, self.out, cap_ty, raw, ctx)
            } else {
                if cap_ty.is_ref() { self.inc(raw); }
                raw
            };
            let (bsz, bdrop) = (self.konst(24), self.f.vreg());
            if cap_ty.is_ref() {
                self.push(AddrFunc(bdrop, "rt_box_drop_ref".into()));
            } else {
                self.push(Const(bdrop, 0));
            }
            let b = self.call("rt_alloc", vec![bsz, bdrop]);
            self.push(Store(b, 16, copied));
            self.push(Store(o, cap_off(i), b));
        }
        if let Some(ctx) = ctx {
            self.push(Call(None, "rt_copy_finish".into(), vec![ctx]));
        }
        o
    }

    /// Address of key `k`'s value in map `m` (both borrowed); panics `key not found` at `line`.
    fn map_slot(&mut self, m: V, k: V, line: u32) -> V {
        let slot = self.call("rt_map_slot", vec![m, k]);
        let (bad, ok) = (self.panic_block("msg_key_missing", line), self.f.block());
        self.push(Branch(slot, ok, bad));
        self.goto(ok);
        slot
    }

    /// Whether `x` is in the list, the str or the keys of map `c`, a value of type `t`; both are released.
    fn contains(&mut self, t: &Type, c: V, x: V) -> V {
        if let Type::List(et) = t {
            let kind = match **et { Type::Str => Some(1), Type::Float => Some(2), Type::Int | Type::Bool => Some(0), _ => None };
            let r = if let Some(kind) = kind {
                let kind = self.konst(kind);
                self.call("rt_list_contains", vec![c, x, kind])
            } else {
                let has = crate::equal::has_fn(self.prog, self.out, et);
                self.call(&has, vec![c, x])
            };
            if et.is_ref() { self.dec(x); }
            self.dec(c);
            return r;
        }
        let (r, is_ref) = if let Type::Map(kt, _) = t {
            let (slot, zero) = (self.call("rt_map_slot", vec![c, x]), self.konst(0));
            (self.cmp(Cond::Ne, slot, zero), kt.is_ref())
        } else {
            let (from, zero) = (self.konst(0), self.konst(0));
            let i = self.call("rt_str_find_from", vec![c, x, from]);
            (self.cmp(Cond::Ge, i, zero), true)
        };
        self.dec(c);
        if is_ref { self.dec(x); }
        r
    }

    /// `m[k] = v` on map `m` (borrowed, of type `mt`) with `k` and `v` owned: overwrite in place,
    /// releasing the old value and the spare key, or insert (both move in).
    fn map_store(&mut self, m: V, k: V, v: V, mt: &Type) {
        let Type::Map(kt, vt) = mt else { unreachable!("map expected, found {mt:?}") };
        let slot = self.call("rt_map_slot", vec![m, k]);
        let (hit, miss, end) = (self.f.block(), self.f.block(), self.f.block());
        self.push(Branch(slot, hit, miss));
        self.goto(hit);
        let old = self.f.vreg();
        self.push(Load(old, slot, 0));
        self.push(Store(slot, 0, v));
        if vt.is_ref() { self.dec(old); }
        if kt.is_ref() { self.dec(k); }
        self.push(Jump(end));
        self.goto(miss);
        self.push(Call(None, "rt_map_insert".into(), vec![m, k, v]));
        self.push(Jump(end));
        self.goto(end);
    }

    /// Move the payload of owned `some`/`ok` object `o` out (none for `!`), releasing `o`.
    fn take_payload(&mut self, o: V, t: &Type) -> Option<V> {
        if *t == Type::Void {
            self.dec(o);
            return None;
        }
        let v = self.f.vreg();
        self.push(Load(v, o, payload_off(0)));
        if t.is_ref() { self.inc(v); } // before the wrapper may go
        self.dec(o);
        Some(v)
    }

    /// Point weak field `off` of struct `o` (borrowed) at the target of optional `v` (owned, consumed).
    fn weak_store(&mut self, o: V, off: i32, v: V) {
        let (t, tag, has, end) = (self.konst(0), self.f.vreg(), self.f.block(), self.f.block());
        self.push(Load(tag, v, 16));
        self.push(Branch(tag, has, end));
        self.goto(has);
        self.push(Load(t, v, payload_off(0)));
        self.push(Jump(end));
        self.goto(end);
        let off = self.konst(off as i64);
        self.push(Call(None, "rt_weak_set".into(), vec![o, off, t]));
        self.dec(v);
    }

    /// Offset of field `name` of the struct or `error` that `x` evaluates to.
    fn field_of(&self, x: &Expr, name: &str) -> i32 {
        if ty(x) == Type::Error { 16 } else { field_off(self.prog, struct_index(x), name) }
    }

    /// The immortal string object for literal `t`.
    fn strlit(&mut self, t: &str) -> V {
        self.out.lit(&mut self.f, t)
    }

    /// New block that panics `called unwrap on an error: <message>` for the err object `o` at `line`.
    fn unwrap_err_block(&mut self, o: V, line: u32) -> BlockId {
        let (saved, b) = (self.cur, self.f.block());
        self.goto(b);
        let (er, m) = (self.f.vreg(), self.f.vreg());
        self.push(Load(er, o, payload_off(0)));
        self.push(Load(m, er, 16));
        let pre = self.strlit("called unwrap on an error: ");
        let s = self.call("rt_str_concat", vec![pre, m]);
        let (c16, l) = (self.konst(16), self.loc(line));
        let msg = self.bin(BinOp::Add, s, c16); // rt_panic takes the length-prefixed bytes
        self.push(Call(None, "rt_panic".into(), vec![msg, l]));
        self.push(Jump(b)); // rt_panic never returns
        self.goto(saved);
        b
    }

    /// The value of `e` as a str.
    fn text(&mut self, e: &Expr) -> V {
        match ty(e) {
            Type::Float => {
                let x = self.val(e);
                self.call("rt_float_to_str", vec![x])
            }
            Type::Int => {
                let n = self.val(e);
                self.call("rt_int_to_str", vec![n])
            }
            Type::Bool => {
                let (r, t, end) = (self.f.vreg(), self.f.block(), self.f.block());
                let (b, no) = (self.val(e), self.strlit("false"));
                self.push(Copy(r, no));
                self.push(Branch(b, t, end));
                self.goto(t);
                let yes = self.strlit("true");
                self.push(Copy(r, yes));
                self.push(Jump(end));
                self.goto(end);
                r
            }
            Type::Str => self.val(e),
            t => {
                let (v, text) = (self.val(e), crate::show::text_fn(self.prog, self.out, &t));
                self.call_rt(&text, vec![v])
            }
        }
    }

    /// The texts of `es`, each taken when it is its turn, with `sep` between them.
    fn join(&mut self, es: &[Expr], sep: &str) -> V {
        let (n, refs) = (self.konst(es.len() as i64), self.konst(1));
        let l = self.call("rt_list_new", vec![n, refs]);
        let mark = self.mark();
        self.hold(l);
        for e in es {
            let t = self.text(e);
            self.push(Call(None, "rt_list_push".into(), vec![l, t]));
        }
        self.unhold(mark);
        let sep = self.strlit(sep);
        self.call_rt("rt_list_join", vec![l, sep])
    }

    fn expr_unwrapped(&mut self, e: &Expr) -> Option<V> {
        Some(match &e.kind {
            ExprKind::Int(n) => self.konst(*n),
            ExprKind::Float(x) => self.konst(x.to_bits() as i64),
            ExprKind::Bool(b) => self.konst(*b as i64),
            ExprKind::None => {
                let v = self.f.vreg(); // the shared immortal none: owning it needs no inc
                self.push(AddrData(v, "opt_none".into()));
                v
            }
            ExprKind::Name(n) => match self.local(n) {
                Some(slot) => self.read_var(slot, ty(e).is_ref()), // a ref read is a new owner
                None if let Some(c) = self.prog.constant(n) => return self.expr_unwrapped(&c.value),
                None => {
                    let v = self.f.vreg(); // a top-level fn as a value: its immortal closure
                    self.push(AddrData(v, format!("clo#{n}")));
                    v
                }
            },
            ExprKind::Unary(UnOp::Not, x) => {
                let (v, zero) = (self.val(x), self.konst(0));
                self.cmp(Cond::E, v, zero)
            }
            ExprKind::Unary(UnOp::Neg, x) if ty(x) == Type::Float => {
                let (v, r) = (self.val(x), self.f.vreg());
                self.push(FNeg(r, v));
                r
            }
            ExprKind::Unary(UnOp::Neg, x) => {
                let (v, r, ovf) = (self.val(x), self.f.vreg(), self.panic_block("msg_overflow", e.line));
                self.push(NegO(r, v, ovf));
                r
            }
            ExprKind::Binary(op @ (B::And | B::Or), a, b) => {
                let (r, rhs, end) = (self.f.vreg(), self.f.block(), self.f.block());
                let l = self.val(a);
                self.push(Copy(r, l));
                self.push(if *op == B::And { Branch(l, rhs, end) } else { Branch(l, end, rhs) });
                self.goto(rhs);
                let rv = self.val(b);
                self.push(Copy(r, rv));
                self.push(Jump(end));
                self.goto(end);
                r
            }
            ExprKind::Binary(B::In, x, c) => {
                let v = self.vals(&[x, c]);
                self.contains(&ty(c), v[1], v[0])
            }
            ExprKind::Binary(op @ (B::Eq | B::Ne), a, b) if ty(a).is_ref() && ty(a) != Type::Str => {
                let is = |e: &Expr| matches!(e.kind, ExprKind::None);
                let r = if is(a) || is(b) { // only the tag counts, whatever is in the optional
                    let (o, tag, zero) = (self.val(if is(a) { b } else { a }), self.f.vreg(), self.konst(0));
                    self.push(Load(tag, o, 16));
                    self.dec(o);
                    self.cmp(Cond::E, tag, zero)
                } else {
                    let v = self.vals(&[a, b]);
                    let r = crate::equal::equal(&mut self.f, self.prog, self.out, &ty(a), v[0], v[1]);
                    for x in v { self.dec(x); }
                    r
                };
                if *op == B::Eq { return Some(r); }
                let zero = self.konst(0);
                self.cmp(Cond::E, r, zero)
            }
            ExprKind::Binary(_, a, b) if matches!(ty(a), Type::List(_)) => {
                let v = self.vals(&[a, b]);
                self.call_rt("rt_list_concat", v)
            }
            ExprKind::Binary(op, a, b) if ty(a) == Type::Str => {
                let v = self.vals(&[a, b]);
                let (x, y) = (v[0], v[1]);
                match op {
                    B::Add => self.call_rt("rt_str_concat", vec![x, y]),
                    B::Eq => self.call_rt("rt_str_eq", vec![x, y]),
                    B::Ne => {
                        let (eq, zero) = (self.call_rt("rt_str_eq", vec![x, y]), self.konst(0));
                        self.cmp(Cond::E, eq, zero)
                    }
                    B::Lt | B::Le | B::Gt | B::Ge => {
                        let (d, zero) = (self.call_rt("rt_str_cmp", vec![x, y]), self.konst(0));
                        let c = match op { B::Lt => Cond::L, B::Le => Cond::Le, B::Gt => Cond::G, _ => Cond::Ge };
                        self.cmp(c, d, zero)
                    }
                    _ => unreachable!("checker allows only + and comparisons on str"),
                }
            }
            ExprKind::Binary(op, a, b) if ty(a) == Type::Float => {
                let (x, y) = (self.val(a), self.val(b));
                let c = match op {
                    B::Eq => FCond::Eq, B::Ne => FCond::Ne, B::Lt => FCond::Lt,
                    B::Le => FCond::Le, B::Gt => FCond::Gt, B::Ge => FCond::Ge,
                    _ => return Some(self.fbin(*op, x, y)),
                };
                let r = self.f.vreg();
                self.push(FCmp(c, r, x, y));
                r
            }
            ExprKind::Binary(op, a, b) => {
                let (x, y) = (self.val(a), self.val(b));
                match op {
                    B::Add | B::Sub | B::Mul => self.arith(*op, x, y, e.line),
                    B::Div | B::Rem => self.divide(*op, x, y, e.line),
                    B::Eq => self.cmp(Cond::E, x, y),
                    B::Ne => self.cmp(Cond::Ne, x, y),
                    B::Lt => self.cmp(Cond::L, x, y),
                    B::Le => self.cmp(Cond::Le, x, y),
                    B::Gt => self.cmp(Cond::G, x, y),
                    B::Ge => self.cmp(Cond::Ge, x, y),
                    B::In | B::And | B::Or => unreachable!(),
                }
            }
            ExprKind::Call { name, args } if self.local(name).is_some() => {
                let slot = self.lookup(name);
                let mark = self.mark();
                let c = self.read_var(slot, true); // held for the call: the body may reassign the variable
                self.hold(c);
                let mut vs = self.vals(&args.iter().collect::<Vec<_>>());
                self.unhold(mark);
                let code = self.f.vreg();
                self.push(Load(code, c, 16));
                vs.insert(0, c); // borrowed by the call; the args move in
                let dst = (ty(e) != Type::Void).then(|| self.f.vreg());
                self.push(CallInd(dst, code, vs));
                self.dec(c);
                return dst;
            }
            ExprKind::Call { name, args } if name == "print" && args.len() != 1 => {
                let line = self.join(args, " ");
                self.push(Call(None, "rt_print_str".into(), vec![line]));
                self.dec(line);
                return None;
            }
            ExprKind::Call { name, args } if name == "print" => {
                let rt = match ty(&args[0]) {
                    Type::Int => "rt_print_int",
                    Type::Float => "rt_print_float",
                    Type::Bool => "rt_print_bool",
                    _ => "rt_print_str",
                };
                let a = if rt == "rt_print_str" { self.text(&args[0]) } else { self.val(&args[0]) };
                self.push(Call(None, rt.into(), vec![a]));
                if rt == "rt_print_str" { self.dec(a); }
                return None;
            }
            ExprKind::Call { name, args } if name == "error" => {
                let m = self.val(&args[0]); // moved into the error
                let (size, drop) = (self.konst(24), self.f.vreg());
                self.push(AddrFunc(drop, "rt_error_drop".into()));
                let o = self.call("rt_alloc", vec![size, drop]);
                self.push(Store(o, 16, m));
                o
            }
            ExprKind::Call { name, args } if name == "copy" => {
                let (t, x) = (ty(&args[0]), self.val(&args[0]));
                if !deep_copied(&t) { return Some(x); } // already owned
                let (name, code) = (copy_fn(self.prog, self.out, &t), self.f.vreg());
                self.push(AddrFunc(code, name));
                let r = self.call("rt_copy", vec![x, code]);
                self.dec(x);
                r
            }
            ExprKind::Call { name, .. } if name == "channel" => {
                let Type::Channel(et) = ty(e) else { unreachable!() };
                let is_ref = self.konst(et.is_ref() as i64);
                self.call("rt_chan_new", vec![is_ref])
            }
            ExprKind::Call { name, args } if name == "spawn" => {
                let clo = match &args[0].kind {
                    ExprKind::Closure { params, ret, body } => self.spawn_closure(params, ret, body),
                    ExprKind::Name(fn_name) => {
                        let c = self.f.vreg();
                        self.push(AddrData(c, format!("clo#{fn_name}")));
                        c
                    }
                    _ => unreachable!("checker allows only closure or top-level fn in spawn"),
                };
                let loc = self.loc(e.line);
                self.call("rt_spawn", vec![clo, loc])
            }
            ExprKind::Call { name, args } if crate::ui::signature(name).is_some() || crate::sys::is_std(self.prog, name) => {
                let rt = format!("rt_{}", name.replace('.', "_"));
                return self.ui_call(&rt, &args.iter().collect::<Vec<_>>(), e);
            }
            ExprKind::Method { recv, name, .. } if name == "to_str" => self.text(recv),
            ExprKind::Method { recv, name, args } if matches!(ty(recv), Type::Ui(_)) => {
                let Type::Ui(k) = ty(recv) else { unreachable!() };
                let rt = crate::ui::method(k, name).expect("checker resolved ui method").2;
                let mut parts = vec![&**recv];
                parts.extend(args);
                return self.ui_call(rt, &parts, e);
            }
            ExprKind::Call { name, args } if crate::fs::signature(name).is_some() => {
                let vs = self.vals(&args.iter().collect::<Vec<_>>());
                let rt = format!("rt_{}", name.replace('.', "_"));
                let r = (ty(e) != Type::Void).then(|| self.f.vreg());
                self.push(Call(r, rt, vs.clone()));
                for v in vs { self.dec(v); } // string args are borrowed by the runtime
                return r;
            }
            ExprKind::Closure { params, ret, body } => self.closure(params, ret, body),
            ExprKind::Call { name, args } if crate::types::NUMBER_FNS.iter().any(|(n, _)| n == name) && !self.prog.fns.iter().any(|f| f.name == *name) => {
                let (vs, r, float) = (self.vals(&args.iter().collect::<Vec<_>>()), self.f.vreg(), ty(e) == Type::Float);
                let a = vs[0];
                if name == "abs" && float {
                    let mask = self.konst(i64::MAX); // all but the sign bit
                    return Some(self.bin(BinOp::And, a, mask));
                }
                let (other, end) = (self.f.block(), self.f.block());
                self.push(Copy(r, a));
                if name == "abs" {
                    let (zero, ovf) = (self.konst(0), self.panic_block("msg_overflow", e.line));
                    let neg = self.cmp(Cond::L, a, zero);
                    self.push(Branch(neg, other, end));
                    self.goto(other);
                    self.push(NegO(r, a, ovf));
                } else {
                    let b = vs[1];
                    let c = if float {
                        let (c, nan) = (self.f.vreg(), self.f.vreg());
                        self.push(FCmp(if name == "min" { FCond::Lt } else { FCond::Gt }, c, b, a));
                        self.push(FCmp(FCond::Ne, nan, b, b));
                        self.bin(BinOp::Or, c, nan)
                    } else {
                        self.cmp(if name == "min" { Cond::L } else { Cond::G }, b, a)
                    };
                    self.push(Branch(c, other, end));
                    self.goto(other);
                    self.push(Copy(r, b));
                }
                self.push(Jump(end));
                self.goto(end);
                r
            }
            ExprKind::Call { name, args } => {
                let vs = self.vals(&args.iter().collect::<Vec<_>>());
                let dst = (ty(e) != Type::Void).then(|| self.f.vreg());
                self.push(Call(dst, format!("u_{name}"), vs));
                return dst;
            }
            ExprKind::Str(t) => self.strlit(t),
            ExprKind::FStr(parts) => self.join(parts, ""),
            ExprKind::Method { recv, name, .. } if ty(recv) == Type::Str && name == "len" => {
                let s = self.val(recv);
                self.call_rt("rt_str_len", vec![s])
            }
            ExprKind::Method { recv, name, .. } if ty(recv) == Type::Int && name == "to_float" => {
                let (n, r) = (self.val(recv), self.f.vreg());
                self.push(IntToF(r, n));
                r
            }
            ExprKind::Method { recv, name, .. } if ty(recv) == Type::Float && name == "to_int" => {
                let (x, r, bad) = (self.val(recv), self.f.vreg(), self.panic_block("msg_float_range", e.line));
                self.push(FToInt(r, x, bad));
                r
            }
            ExprKind::Method { recv, name, args } if ty(recv) == Type::Float && name == "to_fixed" => {
                let (x, n, line) = (self.val(recv), self.val(&args[0]), self.loc(e.line));
                self.call("rt_float_to_fixed", vec![x, n, line])
            }
            ExprKind::Method { recv, name, .. } if name == "unwrap" => {
                let (o, ok, tag) = (self.val(recv), self.f.block(), self.f.vreg());
                self.push(Load(tag, o, 16));
                if let Type::Option(_) = ty(recv) {
                    let bad = self.panic_block("msg_unwrap_none", e.line);
                    self.push(Branch(tag, ok, bad)); // some = 1
                } else {
                    let bad = self.unwrap_err_block(o, e.line);
                    self.push(Branch(tag, bad, ok)); // ok = 0
                }
                self.goto(ok);
                return self.take_payload(o, &ty(e));
            }
            ExprKind::Try(x) => {
                let (r, ok, bad, tag) = (self.val(x), self.f.block(), self.f.block(), self.f.vreg());
                self.push(Load(tag, r, 16));
                self.push(Branch(tag, bad, ok));
                self.goto(bad);
                self.ret(Some(r)); // an err object is laid out alike for every `T!`: it becomes ours as is
                self.goto(ok);
                return self.take_payload(r, &ty(e));
            }
            ExprKind::Method { recv, name, args } if name == "contains" => {
                let v = self.vals(&[&**recv, &args[0]]);
                self.contains(&ty(recv), v[0], v[1])
            }
            ExprKind::Method { recv, name, args } if matches!(ty(recv), Type::Map(..)) => {
                let Type::Map(_, vt) = ty(recv) else { unreachable!() };
                let mut parts = vec![&**recv];
                parts.extend(args);
                let vs = self.vals(&parts);
                let m = vs[0];
                let r = match name.as_str() {
                    "len" => self.call("rt_map_len", vec![m]),
                    "keys" => self.call("rt_map_keys", vec![m]),
                    "values" => self.call("rt_map_values", vec![m]),
                    "clear" => {
                        self.push(Call(None, "rt_map_clear".into(), vec![m]));
                        self.dec(m);
                        return None;
                    }
                    "remove" => self.call("rt_map_remove", vec![m, vs[1]]),
                    "get" => {
                        let slot = self.call("rt_map_slot", vec![m, vs[1]]);
                        let (r, hit, miss, end) = (self.f.vreg(), self.f.block(), self.f.block(), self.f.block());
                        self.push(Branch(slot, hit, miss));
                        self.goto(hit);
                        let v = self.f.vreg();
                        self.push(Load(v, slot, 0));
                        if vt.is_ref() { self.inc(v); }
                        let o = self.wrapper(1, v, vt.is_ref());
                        self.push(Copy(r, o));
                        self.push(Jump(end));
                        self.goto(miss);
                        self.push(AddrData(r, "opt_none".into())); // the shared immortal none
                        self.push(Jump(end));
                        self.goto(end);
                        r
                    }
                    _ => unreachable!("checker rejects other map methods"),
                };
                for (v, p) in vs.into_iter().zip(&parts) {
                    if vty(p).is_ref() { self.dec(v); } // args are borrowed by the helpers
                }
                return Some(r);
            }
            ExprKind::Method { recv, name, args } if ty(recv) == Type::Str => {
                let mut parts = vec![&**recv];
                parts.extend(args);
                let vs = self.vals(&parts);
                let line = self.loc(e.line);
                let r = match name.as_str() {
                    "slice" => self.call("rt_str_slice", vec![vs[0], vs[1], vs[2], line]),
                    "split" => self.call("rt_str_split", vec![vs[0], vs[1], line]),
                    "find" => self.call("rt_str_find", vs.clone()),
                    "count" => self.call("rt_str_count", vec![vs[0], vs[1], line]),
                    "repeat" => self.call("rt_str_repeat", vs.clone()),
                    "to_int" => self.call("rt_str_to_int", vs.clone()),
                    "to_float" => self.call("rt_str_to_float", vs.clone()),
                    "upper" => self.call("rt_str_upper", vs.clone()),
                    "lower" => self.call("rt_str_lower", vs.clone()),
                    "trim" => self.call("rt_str_trim", vs.clone()),
                    "replace" => self.call("rt_str_replace", vec![vs[0], vs[1], vs[2], line]),
                    "starts_with" => {
                        let from = self.konst(0);
                        self.call("rt_str_has_at", vec![vs[0], vs[1], from])
                    }
                    "ends_with" => {
                        let (ls, lt) = (self.call("rt_str_len", vec![vs[0]]), self.call("rt_str_len", vec![vs[1]]));
                        let from = self.bin(BinOp::Sub, ls, lt);
                        self.call("rt_str_has_at", vec![vs[0], vs[1], from])
                    }
                    _ => unreachable!("checker rejects other str methods"),
                };
                for (v, p) in vs.into_iter().zip(&parts) {
                    if vty(p).is_ref() { self.dec(v); } // args are borrowed by the helpers
                }
                return Some(r);
            }
            ExprKind::Method { recv, name, args } if matches!(ty(recv), Type::Channel(_)) => {
                let Type::Channel(et) = ty(recv) else { unreachable!() };
                let mut parts = vec![&**recv];
                parts.extend(args);
                let vs = self.vals(&parts);
                let ch = vs[0];
                let r = match name.as_str() {
                    "send" => {
                        let val = vs[1];
                        let sent = if *et == Type::Str {
                            let s = self.call("rt_clone_str", vec![val]);
                            self.dec(val);
                            s
                        } else if deep_copied(&et) {
                            let (cname, code) = (copy_fn(self.prog, self.out, &et), self.f.vreg());
                            self.push(AddrFunc(code, cname));
                            let c = self.call("rt_send_copy", vec![val, code]);
                            self.dec(val);
                            c
                        } else {
                            val
                        };
                        let loc = self.loc(e.line);
                        self.push(Call(None, "rt_chan_send".into(), vec![ch, sent, loc]));
                        None
                    }
                    "recv" => Some(self.call("rt_chan_recv", vec![ch])),
                    "try_recv" => Some(self.call("rt_chan_try_recv", vec![ch])),
                    "close" => {
                        self.push(Call(None, "rt_chan_close".into(), vec![ch]));
                        None
                    }
                    _ => unreachable!("checker rejects other channel methods"),
                };
                self.dec(ch);
                return r;
            }
            ExprKind::Method { recv, name, .. } if ty(recv) == Type::Thread => {
                let t = self.val(recv);
                if name == "join" {
                    self.push(Call(None, "rt_thread_join".into(), vec![t]));
                }
                self.dec(t);
                return None;
            }
            ExprKind::Method { recv, name, args } => {
                let mut parts = vec![&**recv];
                parts.extend(args);
                let vs = self.vals(&parts);
                let l = vs[0]; // a list: str/int/optional methods are matched above
                let r = match name.as_str() {
                    "join" => {
                        let r = self.call("rt_list_join", vec![l, vs[1]]);
                        self.dec(vs[1]);
                        Some(r)
                    }
                    "slice" => {
                        let line = self.loc(e.line);
                        Some(self.call("rt_list_slice", vec![l, vs[1], vs[2], line]))
                    }
                    "len" => Some(self.call("rt_list_len", vec![l])),
                    "pop" => {
                        let line = self.loc(e.line);
                        Some(self.call("rt_list_pop", vec![l, line])) // the element moves out to us
                    }
                    "push" => {
                        self.push(Call(None, "rt_list_push".into(), vec![l, vs[1]])); // the element moves in
                        None
                    }
                    "remove" => {
                        let line = self.loc(e.line);
                        Some(self.call("rt_list_remove", vec![l, vs[1], line])) // like pop
                    }
                    "insert" => {
                        let line = self.loc(e.line);
                        self.push(Call(None, "rt_list_insert".into(), vec![l, vs[1], vs[2], line])); // like push
                        None
                    }
                    "extend" => {
                        self.push(Call(None, "rt_list_extend".into(), vec![l, vs[1]]));
                        self.dec(vs[1]);
                        None
                    }
                    "clear" => {
                        self.push(Call(None, "rt_list_clear".into(), vec![l]));
                        None
                    }
                    "sum" => {
                        let line = self.loc(e.line);
                        Some(self.call(if ty(e) == Type::Float { "rt_list_sum_float" } else { "rt_list_sum" }, vec![l, line]))
                    }
                    "find" | "count" => {
                        let Type::List(et) = ty(recv) else { unreachable!() };
                        let search = crate::equal::search_fn(self.prog, self.out, name, &et);
                        let r = self.call(&search, vec![l, vs[1]]);
                        if et.is_ref() { self.dec(vs[1]); }
                        Some(r)
                    }
                    "reverse" => {
                        self.push(Call(None, "rt_list_reverse".into(), vec![l]));
                        None
                    }
                    "sort" | "sort_by" => {
                        let Type::List(et) = ty(recv) else { unreachable!() };
                        let before = match *et {
                            _ if name == "sort_by" => if et.is_ref() { "rt_before_by_refs" } else { "rt_before_by" },
                            Type::Str => "rt_before_str",
                            Type::Float => "rt_before_float",
                            _ => "rt_before_int",
                        };
                        let (code, f) = (self.f.vreg(), if name == "sort_by" { vs[1] } else { self.konst(0) });
                        self.push(AddrFunc(code, before.into()));
                        self.push(Call(None, "rt_list_sort".into(), vec![l, code, f]));
                        if name == "sort_by" { self.dec(f); }
                        None
                    }
                    _ => unreachable!("checker rejects other list methods"),
                };
                self.dec(l);
                return r;
            }
            ExprKind::List(items) => {
                let Type::List(et) = ty(e) else { unreachable!() };
                let (n, refs) = (self.konst(items.len() as i64), self.konst(et.is_ref() as i64));
                let l = self.call("rt_list_new", vec![n, refs]);
                let mark = self.mark();
                self.hold(l);
                for it in items {
                    let v = self.val(it);
                    self.push(Call(None, "rt_list_push".into(), vec![l, v]));
                }
                self.unhold(mark);
                l
            }
            ExprKind::MapLit(items) => {
                let t = ty(e);
                let Type::Map(kt, vt) = &t else { unreachable!() };
                let flags = self.konst(kt.is_ref() as i64 | (vt.is_ref() as i64) << 1);
                let m = self.call("rt_map_new", vec![flags]);
                let mark = self.mark();
                self.hold(m);
                for (k, v) in items {
                    let kv = self.vals(&[k, v]);
                    self.map_store(m, kv[0], kv[1], &t); // a repeated key keeps its first place and last value
                }
                self.unhold(mark);
                m
            }
            ExprKind::Index(x, i) if matches!(ty(x), Type::Map(..)) => {
                let v = self.vals(&[x, i]);
                let (m, k) = (v[0], v[1]);
                let slot = self.map_slot(m, k, e.line);
                let r = self.f.vreg();
                self.push(Load(r, slot, 0));
                if ty(e).is_ref() { self.inc(r); } // before the map may go
                self.dec(m);
                if ty(i).is_ref() { self.dec(k); }
                r
            }
            ExprKind::Index(x, i) => {
                let (v, line) = (self.vals(&[x, i]), self.loc(e.line));
                let (l, iv) = (v[0], v[1]);
                let v = self.call("rt_list_get", vec![l, iv, line]);
                if ty(e).is_ref() { self.inc(v); } // before the list may go
                self.dec(l);
                v
            }
            ExprKind::StructLit { fields, .. } => {
                let si = struct_index(e);
                let vs = self.vals(&fields.iter().map(|(_, v)| v).collect::<Vec<_>>()); // before the object exists
                let (size, drop) = (self.konst(16 + 8 * self.prog.structs[si].fields.len() as i64), self.f.vreg());
                if ref_fields(self.prog, si).is_empty() {
                    self.push(Const(drop, 0));
                } else {
                    self.push(AddrFunc(drop, format!("drop#{}", self.prog.structs[si].name)));
                }
                let o = self.call("rt_alloc", vec![size, drop]);
                for ((name, _), x) in fields.iter().zip(vs) {
                    let off = field_off(self.prog, si, name);
                    if is_weak(self.prog, e, name) {
                        self.weak_store(o, off, x);
                    } else {
                        self.push(Store(o, off, x)); // moved into the field
                    }
                }
                o
            }
            ExprKind::EnumLit { enum_name, variant, fields } => {
                let Type::Enum(ei) = ty(e) else { unreachable!() };
                let vi = self.prog.enums[ei].variants.iter().position(|(v, _)| v == variant).expect("checker resolved variant");
                let decl = &self.prog.enums[ei].variants[vi].1;
                let v = self.f.vreg();
                if decl.is_empty() {
                    self.push(AddrData(v, format!("enum#{enum_name}#{variant}")));
                    return Some(v);
                }
                let vs = self.vals(&fields.iter().map(|(_, v)| v).collect::<Vec<_>>()); // before the object exists
                let (size, drop) = (self.konst(payload_off(decl.len()) as i64), self.f.vreg());
                if enum_has_refs(self.prog, ei) {
                    self.push(AddrFunc(drop, format!("drop_enum#{enum_name}")));
                } else {
                    self.push(Const(drop, 0));
                }
                let o = self.call("rt_alloc", vec![size, drop]);
                let tag = self.konst(vi as i64);
                self.push(Store(o, 16, tag));
                for ((name, _), x) in fields.iter().zip(vs) {
                    let i = decl.iter().position(|(n, _)| n == name).expect("checker resolved field");
                    self.push(Store(o, payload_off(i), x)); // moved into the payload slot
                }
                o
            }
            ExprKind::Field(x, name) if is_weak(self.prog, x, name) => {
                let (o, off) = (self.val(x), self.konst(self.field_of(x, name) as i64));
                let t = self.call("rt_weak_get", vec![o, off]); // owned, or 0 when the target is gone
                self.dec(o);
                let (r, some, none, end) = (self.f.vreg(), self.f.block(), self.f.block(), self.f.block());
                self.push(Branch(t, some, none));
                self.goto(some);
                let w = self.wrapper(1, t, true);
                self.push(Copy(r, w));
                self.push(Jump(end));
                self.goto(none);
                self.push(AddrData(r, "opt_none".into())); // immortal: owning it needs no inc
                self.push(Jump(end));
                self.goto(end);
                r
            }
            ExprKind::Field(x, name) => {
                let off = self.field_of(x, name);
                let o = self.val(x);
                let v = self.f.vreg();
                self.push(Load(v, o, off));
                if ty(e).is_ref() { self.inc(v); } // before the struct may go
                self.dec(o);
                v
            }
        })
    }
}
