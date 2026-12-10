//! Typed AST -> IR. One IR function per user fn (`u_<name>`), one `Cx` per function being lowered.
use crate::ast::{BinOp as B, Expr, ExprKind, FnDecl, Program, Stmt, StmtKind, TypeExpr, UnOp};
use crate::ir::{BinOp, BlockId, FnBuilder, Inst::*, Module, V};
use crate::runtime::lp;
use crate::types::Type;
use crate::x86::Cond;
use std::collections::HashMap;

pub fn lower(prog: &Program, file: &str, leak_check: bool) -> Module {
    let mut m = Module { funcs: vec![], rodata: vec![], data: vec![] };
    m.rodata.push(("file_name".into(), lp(file.as_bytes())));
    for (n, s) in [
        ("msg_overflow", "integer overflow"),
        ("msg_divzero", "division by zero"),
        ("msg_bounds", "index out of bounds"),
        ("msg_pop_empty", "pop from empty list"),
    ] {
        m.rodata.push((n.into(), lp(s.as_bytes())));
    }
    let mut lits = vec![];
    for f in &prog.fns {
        let func = Cx::new(f, &mut lits).func(f);
        m.funcs.push(func);
    }
    // Immortal string objects: rc = -1, drop = 0, len, bytes.
    for (i, t) in lits.iter().enumerate() {
        let mut b = [(-1i64).to_le_bytes(), [0; 8]].concat();
        b.extend(lp(t.as_bytes()));
        m.rodata.push((format!("strlit_{i}"), b));
    }
    crate::runtime::add_runtime(&mut m, leak_check);
    m
}

/// ARC rule: every ref-typed expression yields an owned (+1) value; locals own theirs.
struct Cx<'a> {
    f: FnBuilder,
    cur: BlockId,
    /// Innermost last.
    scopes: Vec<Scope>,
    /// (continue target, break target, scope depth outside the loop body), innermost last.
    loops: Vec<(BlockId, BlockId, usize)>,
    /// Distinct string literals of the module; index i is rodata `strlit_<i>`.
    lits: &'a mut Vec<String>,
}

#[derive(Default)]
struct Scope {
    /// name -> vreg holding the variable
    names: HashMap<String, V>,
    /// vregs holding owned refs, released when the scope is left (shadowed ones included)
    owned: Vec<V>,
}

fn ty(e: &Expr) -> Type {
    e.ty.borrow().clone().expect("type checker fills Expr.ty")
}

/// Whether a (checked) param type annotation names a ref type: anything but int and bool.
fn is_ref_type(t: &TypeExpr) -> bool {
    !matches!(t, TypeExpr::Name(n) if n == "int" || n == "bool")
}

impl<'a> Cx<'a> {
    fn new(d: &FnDecl, lits: &'a mut Vec<String>) -> Cx<'a> {
        let f = FnBuilder::new(&format!("u_{}", d.name), d.params.len() as u32);
        let mut params = Scope::default();
        for (i, (n, t)) in d.params.iter().enumerate() {
            params.names.insert(n.clone(), f.param(i as u32));
            // Args are moved in: the callee owns its ref params.
            if is_ref_type(t) { params.owned.push(f.param(i as u32)); }
        }
        Cx { f, cur: 0, scopes: vec![params], loops: vec![], lits }
    }

    fn func(mut self, d: &FnDecl) -> crate::ir::Func {
        self.block(&d.body);
        self.release_scopes(0); // the params
        self.f.push(Ret(None)); // void fall-off; non-void bodies end in `return` per the checker
        self.f.finish()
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
        if !is_ref { return self.push(Copy(dst, v)); }
        let old = self.f.vreg();
        self.push(Copy(old, dst));
        self.push(Copy(dst, v));
        self.dec(old);
    }

    /// Continue emitting in a fresh unreachable block (after return/break/continue).
    fn dead_block(&mut self) { let b = self.f.block(); self.goto(b); }

    /// New block that panics with `msg` (a rodata symbol) at `line`; the current block is unchanged.
    fn panic_block(&mut self, msg: &str, line: u32) -> BlockId {
        let (saved, b) = (self.cur, self.f.block());
        self.goto(b);
        let (p, l) = (self.f.vreg(), self.konst(line as i64));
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

    fn lookup(&self, n: &str) -> V {
        *self.scopes.iter().rev().find_map(|s| s.names.get(n)).expect("checker resolved name")
    }

    /// Bind `n` to `v`; a ref value's ownership moves to the variable.
    fn declare(&mut self, n: &str, v: V, is_ref: bool) {
        let slot = self.f.vreg();
        self.push(Copy(slot, v)); // own vreg: later assignments must not alias the source
        let scope = self.scopes.last_mut().unwrap();
        scope.names.insert(n.into(), slot);
        if is_ref { scope.owned.push(slot); }
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { name, value, .. } => {
                let v = self.val(value);
                self.declare(name, v, ty(value).is_ref());
            }
            StmtKind::Assign { target, op, value } => {
                let ExprKind::Name(n) = &target.kind else { todo!("task 8") };
                let (dst, t) = (self.lookup(n), ty(target));
                let v = self.val(value);
                let v = match op {
                    None => v,
                    Some(_) if t == Type::Str => {
                        let r = self.call("rt_str_concat", vec![dst, v]); // the variable is borrowed as is
                        self.dec(v);
                        r
                    }
                    Some(op) => self.arith(*op, dst, v, s.line),
                };
                self.store(dst, v, t.is_ref());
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
                self.scopes.push(Scope { names: HashMap::from([(var.clone(), i)]), owned: vec![] });
                self.loops.push((step, done, self.scopes.len()));
                self.block(body);
                self.loops.pop();
                self.scopes.pop();
                self.push(Jump(step));
                self.goto(step);
                let one = self.konst(1);
                self.push(Bin(BinOp::Add, i, i, one)); // i < hi <= MAX, cannot overflow
                self.push(Jump(head));
                self.goto(done);
            }
            StmtKind::ForIn { .. } => todo!("task 8"),
            StmtKind::Return(v) => {
                let v = v.as_ref().map(|e| self.val(e)); // owned; evaluated before the locals go
                self.release_scopes(0);
                self.push(Ret(v));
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

    fn expr(&mut self, e: &Expr) -> Option<V> {
        Some(match &e.kind {
            ExprKind::Int(n) => self.konst(*n),
            ExprKind::Bool(b) => self.konst(*b as i64),
            ExprKind::Name(n) => {
                let slot = self.lookup(n);
                if !ty(e).is_ref() { return Some(slot); }
                let v = self.f.vreg(); // the read is a new owner
                self.push(Copy(v, slot));
                self.inc(v);
                v
            }
            ExprKind::Unary(UnOp::Not, x) => {
                let (v, zero) = (self.val(x), self.konst(0));
                self.cmp(Cond::E, v, zero)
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
            ExprKind::Binary(op, a, b) if ty(a) == Type::Str => {
                let (x, y) = (self.val(a), self.val(b));
                match op {
                    B::Add => self.call_rt("rt_str_concat", vec![x, y]),
                    B::Eq => self.call_rt("rt_str_eq", vec![x, y]),
                    B::Ne => {
                        let (eq, zero) = (self.call_rt("rt_str_eq", vec![x, y]), self.konst(0));
                        self.cmp(Cond::E, eq, zero)
                    }
                    _ => unreachable!("checker allows only + == != on str"),
                }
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
                    B::And | B::Or => unreachable!(),
                }
            }
            ExprKind::Call { name, args } if name == "print" => {
                let rt = match ty(&args[0]) {
                    Type::Int => "rt_print_int",
                    Type::Bool => "rt_print_bool",
                    _ => "rt_print_str",
                };
                let a = self.val(&args[0]);
                self.push(Call(None, rt.into(), vec![a]));
                if rt == "rt_print_str" { self.dec(a); }
                return None;
            }
            ExprKind::Call { name, args } => {
                let vs: Vec<V> = args.iter().map(|a| self.val(a)).collect();
                let dst = (ty(e) != Type::Void).then(|| self.f.vreg());
                self.push(Call(dst, format!("u_{name}"), vs));
                return dst;
            }
            ExprKind::Str(t) => {
                // shortcut: linear dedup; use a HashMap if programs grow thousands of literals.
                let i = self.lits.iter().position(|l| l == t).unwrap_or_else(|| {
                    self.lits.push(t.clone());
                    self.lits.len() - 1
                });
                let v = self.f.vreg(); // immortal: owning it needs no inc
                self.push(AddrData(v, format!("strlit_{i}")));
                v
            }
            ExprKind::Method { recv, name, .. } if ty(recv) == Type::Str && name == "len" => {
                let s = self.val(recv);
                self.call_rt("rt_str_len", vec![s])
            }
            ExprKind::Method { recv, name, .. } if ty(recv) == Type::Int && name == "to_str" => {
                let n = self.val(recv);
                self.call("rt_int_to_str", vec![n])
            }
            ExprKind::List(_) | ExprKind::Index(..) | ExprKind::Method { .. } => todo!("task 8"),
            ExprKind::StructLit { .. } | ExprKind::Field(..) => todo!("task 8"),
        })
    }
}
