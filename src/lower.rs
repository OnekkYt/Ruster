//! Typed AST -> IR. One IR function per user fn (`u_<name>`), one `Cx` per function being lowered.
use crate::ast::{BinOp as B, Expr, ExprKind, FnDecl, Program, Stmt, StmtKind, UnOp};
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
    for f in &prog.fns {
        let func = Cx::new(f).func(f);
        m.funcs.push(func);
    }
    crate::runtime::add_runtime(&mut m, leak_check);
    m
}

struct Cx {
    f: FnBuilder,
    cur: BlockId,
    /// Innermost last; name -> vreg holding the variable.
    scopes: Vec<HashMap<String, V>>,
    /// (continue target, break target), innermost last.
    loops: Vec<(BlockId, BlockId)>,
}

fn ty(e: &Expr) -> Type {
    e.ty.borrow().clone().expect("type checker fills Expr.ty")
}

impl Cx {
    fn new(d: &FnDecl) -> Cx {
        let f = FnBuilder::new(&format!("u_{}", d.name), d.params.len() as u32);
        let params = d.params.iter().enumerate().map(|(i, (n, _))| (n.clone(), f.param(i as u32))).collect();
        Cx { f, cur: 0, scopes: vec![params], loops: vec![] }
    }

    fn func(mut self, d: &FnDecl) -> crate::ir::Func {
        self.block(&d.body);
        self.f.push(Ret(None)); // void fall-off; non-void bodies end in `return` per the checker
        self.f.finish()
    }

    // ---- emit helpers ----
    fn goto(&mut self, b: BlockId) { self.cur = b; self.f.switch_to(b); }
    fn push(&mut self, i: crate::ir::Inst) { self.f.push(i) }
    fn konst(&mut self, n: i64) -> V { let v = self.f.vreg(); self.push(Const(v, n)); v }
    fn bin(&mut self, op: BinOp, a: V, b: V) -> V { let v = self.f.vreg(); self.push(Bin(op, v, a, b)); v }
    fn cmp(&mut self, c: Cond, a: V, b: V) -> V { let v = self.f.vreg(); self.push(Cmp(c, v, a, b)); v }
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
        self.scopes.push(HashMap::new());
        for s in b { self.stmt(s); }
        self.scopes.pop();
    }

    fn lookup(&self, n: &str) -> V {
        *self.scopes.iter().rev().find_map(|s| s.get(n)).expect("checker resolved name")
    }

    fn declare(&mut self, n: &str, v: V) {
        let slot = self.f.vreg();
        self.push(Copy(slot, v)); // own vreg: later assignments must not alias the source
        self.scopes.last_mut().unwrap().insert(n.into(), slot);
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { name, value, .. } => {
                let v = self.val(value);
                self.declare(name, v);
            }
            StmtKind::Assign { target, op, value } => {
                let ExprKind::Name(n) = &target.kind else { todo!("task 8") };
                let dst = self.lookup(n);
                let v = self.val(value);
                match op {
                    None => self.push(Copy(dst, v)),
                    Some(op) => {
                        if ty(target) != Type::Int { todo!("task 7") }
                        let r = self.arith(*op, dst, v, s.line);
                        self.push(Copy(dst, r));
                    }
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
                self.loops.push((head, end));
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
                self.scopes.push(HashMap::from([(var.clone(), i)]));
                self.loops.push((step, done));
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
                let v = v.as_ref().map(|e| self.val(e));
                self.push(Ret(v));
                self.dead_block();
            }
            StmtKind::Break | StmtKind::Continue => {
                let (c, b) = *self.loops.last().expect("checker rejects stray break/continue");
                self.push(Jump(if matches!(s.kind, StmtKind::Break) { b } else { c }));
                self.dead_block();
            }
            StmtKind::Expr(e) => { self.expr(e); }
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
            ExprKind::Name(n) => self.lookup(n),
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
            ExprKind::Binary(op, a, b) => {
                if ty(a) == Type::Str { todo!("task 7") }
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
                    _ => todo!("task 7"),
                };
                let a = self.val(&args[0]);
                self.push(Call(None, rt.into(), vec![a]));
                return None;
            }
            ExprKind::Call { name, args } => {
                let vs: Vec<V> = args.iter().map(|a| self.val(a)).collect();
                let dst = (ty(e) != Type::Void).then(|| self.f.vreg());
                self.push(Call(dst, format!("u_{name}"), vs));
                return dst;
            }
            ExprKind::Str(_) => todo!("task 7"),
            ExprKind::List(_) | ExprKind::Index(..) | ExprKind::Method { .. } => todo!("task 8"),
            ExprKind::StructLit { .. } | ExprKind::Field(..) => todo!("task 8"),
        })
    }
}
