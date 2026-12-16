use crate::ast::*;
use crate::error::{err, CompileError};
use crate::lexer::{Tok, Token};
use std::cell::RefCell;

type R<T> = Result<T, CompileError>;

struct P<'a> {
    t: &'a [Token],
    i: usize,
    /// Names declared by `enum`; only these make `Name.Variant` an enum literal.
    enums: Vec<String>,
    /// Modules this file `use`s: `m.name` is a qualified name.
    modules: Vec<String>,
    /// Parsing a closure body written on the header's line: its statement ends before `,` `)` `]` `}`
    /// or the line end, which belong to the enclosing code.
    inline: bool,
}

/// Names declared by `enum` in a file.
pub fn enum_names(tokens: &[Token]) -> Vec<String> {
    tokens.windows(2).filter_map(|w| match (&w[0].tok, &w[1].tok) {
        (Tok::Kw("enum"), Tok::Ident(n)) => Some(n.clone()),
        _ => None,
    }).collect()
}

/// The `use name` lines at the top of a file: (name, line, col of `use`).
pub fn uses(tokens: &[Token]) -> R<Vec<(String, u32, u32)>> {
    P { t: tokens, i: 0, enums: vec![], modules: vec![], inline: false }.use_header()
}

/// Parse one file; `module_enums` are the qualified enum names (`m.Shape`) of the modules it uses.
pub fn parse(tokens: &[Token], module_enums: &[String]) -> R<Program> {
    let mut enums = enum_names(tokens);
    enums.extend_from_slice(module_enums);
    let mut p = P { t: tokens, i: 0, enums, modules: vec![], inline: false };
    p.modules = p.use_header()?.into_iter().map(|(n, ..)| n).collect();
    let mut prog = Program { structs: vec![], enums: vec![], fns: vec![], uses: vec![p.modules.clone()] };
    loop {
        match p.peek().clone() {
            Tok::Eof => return Ok(prog),
            Tok::Newline => p.i += 1,
            Tok::Kw("use") => return p.use_not_top(),
            Tok::Kw("struct") => prog.structs.push(p.struct_decl()?),
            Tok::Kw("enum") => prog.enums.push(p.enum_decl()?),
            Tok::Kw("fn") => prog.fns.push(p.fn_decl()?),
            _ => return p.unexpected("`fn`, `struct` or `enum`"),
        }
    }
}

fn mk(kind: ExprKind, line: u32, col: u32) -> Expr {
    Expr { kind, line, col, ty: RefCell::new(None), wrap: RefCell::new(None) }
}

impl<'a> P<'a> {
    fn use_header(&mut self) -> R<Vec<(String, u32, u32)>> {
        let mut v = vec![];
        loop {
            let (line, col) = self.pos();
            if self.eat_kw("use") {
                let n = self.ident()?;
                self.newline()?;
                v.push((n, line, col));
            } else if *self.peek() == Tok::Newline {
                self.i += 1;
            } else {
                return Ok(v);
            }
        }
    }
    fn use_not_top<T>(&self) -> R<T> {
        let (l, c) = self.pos();
        err(l, c, "use must be at the top of the file")
    }
    /// `m.name` after the name `n` of a used module `m`; any other name as is.
    fn qualified(&mut self, n: String) -> R<String> {
        if self.modules.contains(&n) && self.eat_op(".") {
            return Ok(format!("{}.{}", n, self.ident()?));
        }
        Ok(n)
    }
    fn peek(&self) -> &Tok {
        // The lexer always ends with Eof; clamp so we never run past it.
        &self.t[self.i.min(self.t.len() - 1)].tok
    }
    fn pos(&self) -> (u32, u32) {
        let t = &self.t[self.i.min(self.t.len() - 1)];
        (t.line, t.col)
    }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        self.i += 1;
        t
    }
    fn unexpected<T>(&self, what: &str) -> R<T> {
        let (l, c) = self.pos();
        err(l, c, format!("expected {}, found {}", what, show(self.peek())))
    }
    fn is_op(&self, o: &str) -> bool {
        matches!(self.peek(), Tok::Op(x) if *x == o)
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Tok::Kw(x) if *x == k)
    }
    fn eat_op(&mut self, o: &str) -> bool {
        let b = self.is_op(o);
        if b { self.i += 1; }
        b
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        let b = self.is_kw(k);
        if b { self.i += 1; }
        b
    }
    fn expect_op(&mut self, o: &str) -> R<()> {
        if self.eat_op(o) { Ok(()) } else { self.unexpected(&format!("`{}`", o)) }
    }
    fn expect_kw(&mut self, k: &str) -> R<()> {
        if self.eat_kw(k) { Ok(()) } else { self.unexpected(&format!("`{}`", k)) }
    }
    fn ident(&mut self) -> R<String> {
        match self.peek().clone() {
            Tok::Ident(s) => {
                self.i += 1;
                Ok(s)
            }
            Tok::Kw(k) => {
                let (l, c) = self.pos();
                err(l, c, format!("expected a name, found `{k}` (`{k}` is a keyword)"))
            }
            _ => self.unexpected("a name"),
        }
    }
    fn newline(&mut self) -> R<()> {
        match self.peek() {
            Tok::Newline | Tok::Op(")" | "," | "]" | "}") if self.inline => Ok(()),
            Tok::Newline => { self.i += 1; Ok(()) }
            Tok::Eof | Tok::Dedent => Ok(()),
            // The statement ended with a closure's indented block, which took the line end.
            _ if self.i > 0 && self.t[self.i - 1].tok == Tok::Dedent => Ok(()),
            _ => self.unexpected("end of line"),
        }
    }

    fn type_expr(&mut self) -> R<TypeExpr> {
        if self.eat_kw("fn") {
            self.expect_op("(")?;
            let mut ps = vec![];
            while !self.is_op(")") {
                ps.push(self.type_expr()?);
                if !self.eat_op(",") { break; }
            }
            self.expect_op(")")?;
            return Ok(TypeExpr::Fn(ps, self.ret_type()?.map(Box::new)));
        }
        let n = self.ident()?;
        let n = self.qualified(n)?;
        let mut t = if n == "list" && self.eat_op("[") {
            let t = self.type_expr()?;
            self.expect_op("]")?;
            TypeExpr::List(Box::new(t))
        } else if n == "map" && self.eat_op("[") {
            let k = self.type_expr()?;
            self.expect_op(",")?;
            let v = self.type_expr()?;
            self.expect_op("]")?;
            TypeExpr::Map(Box::new(k), Box::new(v))
        } else if n == "channel" && self.eat_op("[") {
            let t = self.type_expr()?;
            self.expect_op("]")?;
            TypeExpr::Channel(Box::new(t))
        } else {
            TypeExpr::Name(n)
        };
        loop {
            if self.eat_op("?") {
                t = TypeExpr::Option(Box::new(t));
            } else if self.eat_op("!") {
                t = TypeExpr::Result(Box::new(t));
            } else {
                return Ok(t);
            }
        }
    }

    fn struct_decl(&mut self) -> R<StructDecl> {
        let (line, col) = self.pos();
        self.expect_kw("struct")?;
        let name = self.ident()?;
        self.expect_op(":")?;
        self.newline()?;
        if self.next() != Tok::Indent { self.i -= 1; return self.unexpected("an indented block"); }
        let mut fields = vec![];
        while *self.peek() != Tok::Dedent && *self.peek() != Tok::Eof {
            let weak = self.eat_kw("weak");
            let f = self.ident()?;
            self.expect_op(":")?;
            fields.push((f, self.type_expr()?, weak));
            self.newline()?;
        }
        self.eat_dedent();
        Ok(StructDecl { name, fields, line, col, file: 0 })
    }

    fn enum_decl(&mut self) -> R<EnumDecl> {
        let (line, col) = self.pos();
        self.expect_kw("enum")?;
        let name = self.ident()?;
        self.expect_op(":")?;
        self.newline()?;
        if self.next() != Tok::Indent { self.i -= 1; return self.unexpected("an indented block"); }
        let mut variants = vec![];
        while *self.peek() != Tok::Dedent && *self.peek() != Tok::Eof {
            let v = self.ident()?;
            let mut fields = vec![];
            if self.eat_op("(") {
                while !self.is_op(")") {
                    let f = self.ident()?;
                    self.expect_op(":")?;
                    fields.push((f, self.type_expr()?));
                    if !self.eat_op(",") { break; }
                }
                self.expect_op(")")?;
            }
            variants.push((v, fields));
            self.newline()?;
        }
        self.eat_dedent();
        Ok(EnumDecl { name, variants, line, col, file: 0 })
    }

    fn eat_dedent(&mut self) {
        if *self.peek() == Tok::Dedent { self.i += 1; }
    }

    fn fn_decl(&mut self) -> R<FnDecl> {
        let (line, col) = self.pos();
        self.expect_kw("fn")?;
        let name = self.ident()?;
        let (params, ret) = self.signature()?;
        let body = self.block()?;
        Ok(FnDecl { name, params, ret, body, line, col, file: 0 })
    }

    /// `(name: T, ...)` and an optional `-> T` / `-> !`.
    fn signature(&mut self) -> R<(Vec<(String, TypeExpr)>, Option<TypeExpr>)> {
        self.expect_op("(")?;
        let mut params = vec![];
        while !self.is_op(")") {
            let n = self.ident()?;
            self.expect_op(":")?;
            params.push((n, self.type_expr()?));
            if !self.eat_op(",") { break; }
        }
        self.expect_op(")")?;
        Ok((params, self.ret_type()?))
    }

    fn ret_type(&mut self) -> R<Option<TypeExpr>> {
        Ok(if !self.eat_op("->") {
            None
        } else if self.eat_op("!") {
            Some(TypeExpr::Result(Box::new(TypeExpr::Void)))
        } else {
            Some(self.type_expr()?)
        })
    }

    /// `:` Newline Indent stmt+ Dedent, or `:` one simple statement on the same line
    fn block(&mut self) -> R<Vec<Stmt>> {
        self.expect_op(":")?;
        if !matches!(self.peek(), Tok::Newline) {
            if matches!(self.peek(), Tok::Kw("if" | "while" | "for" | "match")) {
                return self.unexpected("a simple statement or end of line");
            }
            return Ok(vec![self.stmt()?]);
        }
        self.i += 1;
        if *self.peek() != Tok::Indent { return self.unexpected("an indented block"); }
        self.i += 1;
        let mut v = vec![];
        while *self.peek() != Tok::Dedent && *self.peek() != Tok::Eof {
            v.push(self.stmt()?);
        }
        self.eat_dedent();
        Ok(v)
    }

    fn stmt(&mut self) -> R<Stmt> {
        let (line, col) = self.pos();
        let kind = match self.peek().clone() {
            Tok::Kw(k @ ("let" | "var")) => {
                self.i += 1;
                let name = self.ident()?;
                let ty = if self.eat_op(":") { Some(self.type_expr()?) } else { None };
                self.expect_op("=")?;
                let value = self.expr()?;
                self.newline()?;
                StmtKind::Let { mutable: k == "var", name, ty, value }
            }
            Tok::Kw("if") if matches!(self.t.get(self.i + 1).map(|t| &t.tok), Some(Tok::Kw("let"))) => {
                self.i += 2;
                let name = self.ident()?;
                self.expect_op("=")?;
                let value = self.expr()?;
                let then = self.block()?;
                let els = if self.eat_kw("else") { Some(self.block()?) } else { None };
                StmtKind::IfLet { name, value, then, els }
            }
            Tok::Kw("if") => {
                self.i += 1;
                let mut branches = vec![];
                let c = self.expr()?;
                branches.push((c, self.block()?));
                let mut els = None;
                loop {
                    if self.eat_kw("elif") {
                        let c = self.expr()?;
                        branches.push((c, self.block()?));
                    } else if self.eat_kw("else") {
                        els = Some(self.block()?);
                        break;
                    } else {
                        break;
                    }
                }
                StmtKind::If { branches, els }
            }
            Tok::Kw("while") => {
                self.i += 1;
                let cond = self.expr()?;
                StmtKind::While { cond, body: self.block()? }
            }
            Tok::Kw("for") => {
                self.i += 1;
                let var = self.ident()?;
                self.expect_kw("in")?;
                let a = self.expr()?;
                if self.eat_op("..") {
                    let end = self.expr()?;
                    StmtKind::ForRange { var, start: a, end, body: self.block()? }
                } else {
                    StmtKind::ForIn { var, iter: a, body: self.block()? }
                }
            }
            Tok::Kw("match") => {
                self.i += 1;
                let subject = self.expr()?;
                self.expect_op(":")?;
                self.newline()?;
                if self.next() != Tok::Indent { self.i -= 1; return self.unexpected("an indented block"); }
                let mut arms = vec![];
                while *self.peek() != Tok::Dedent && *self.peek() != Tok::Eof {
                    let (line, col) = self.pos();
                    let pat = if self.eat_kw("some") {
                        Pattern::Some(self.ident()?)
                    } else if self.eat_kw("none") {
                        Pattern::None
                    } else if self.eat_kw("ok") {
                        Pattern::Ok(if self.is_op(":") { None } else { Some(self.ident()?) })
                    } else if self.eat_kw("err") {
                        Pattern::Err(self.ident()?)
                    } else {
                        let name = self.ident()?;
                        self.variant_pattern(name)?
                    };
                    arms.push(MatchArm { pat, body: self.block()?, line, col });
                }
                self.eat_dedent();
                StmtKind::Match { subject, arms }
            }
            Tok::Kw("return") => {
                self.i += 1;
                let v = if matches!(self.peek(), Tok::Newline | Tok::Dedent | Tok::Eof) { None } else { Some(self.expr()?) };
                self.newline()?;
                StmtKind::Return(v)
            }
            Tok::Kw("use") => return self.use_not_top(),
            Tok::Kw("break") => { self.i += 1; self.newline()?; StmtKind::Break }
            Tok::Kw("continue") => { self.i += 1; self.newline()?; StmtKind::Continue }
            _ => {
                let e = self.expr()?;
                let op = match self.peek() {
                    Tok::Op("=") => Some(None),
                    Tok::Op("+=") => Some(Some(BinOp::Add)),
                    Tok::Op("-=") => Some(Some(BinOp::Sub)),
                    _ => None,
                };
                let k = if let Some(op) = op {
                    if !matches!(e.kind, ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Index(..)) {
                        return err(e.line, e.col, "cannot assign to this");
                    }
                    self.i += 1;
                    StmtKind::Assign { target: e, op, value: self.expr()? }
                } else {
                    StmtKind::Expr(e)
                };
                self.newline()?;
                k
            }
        };
        Ok(Stmt { kind, line, col })
    }

    /// `_` or `Variant` / `Variant(a, b)` after the arm's leading name.
    fn variant_pattern(&mut self, name: String) -> R<Pattern> {
        if name == "_" {
            return Ok(Pattern::Wildcard);
        }
        let mut binds: Vec<String> = vec![];
        if self.eat_op("(") {
            while !self.is_op(")") {
                let (bl, bc) = self.pos();
                let b = self.ident()?;
                if binds.contains(&b) {
                    return err(bl, bc, format!("duplicate bind '{}'", b));
                }
                binds.push(b);
                if !self.eat_op(",") { break; }
            }
            self.expect_op(")")?;
        }
        Ok(Pattern::Variant { name, binds })
    }

    fn expr(&mut self) -> R<Expr> { self.or() }

    fn bin(&self, op: BinOp, l: Expr, r: Expr) -> Expr {
        let (line, col) = (l.line, l.col);
        mk(ExprKind::Binary(op, Box::new(l), Box::new(r)), line, col)
    }

    fn or(&mut self) -> R<Expr> {
        let mut l = self.and()?;
        while self.eat_kw("or") {
            let r = self.and()?;
            l = self.bin(BinOp::Or, l, r);
        }
        Ok(l)
    }

    fn and(&mut self) -> R<Expr> {
        let mut l = self.not()?;
        while self.eat_kw("and") {
            let r = self.not()?;
            l = self.bin(BinOp::And, l, r);
        }
        Ok(l)
    }

    fn not(&mut self) -> R<Expr> {
        let (line, col) = self.pos();
        if self.eat_kw("not") {
            let e = self.not()?;
            return Ok(mk(ExprKind::Unary(UnOp::Not, Box::new(e)), line, col));
        }
        self.cmp()
    }

    fn cmp_op(&self) -> Option<BinOp> {
        Some(match self.peek() {
            Tok::Op("==") => BinOp::Eq,
            Tok::Op("!=") => BinOp::Ne,
            Tok::Op("<") => BinOp::Lt,
            Tok::Op("<=") => BinOp::Le,
            Tok::Op(">") => BinOp::Gt,
            Tok::Op(">=") => BinOp::Ge,
            _ => return None,
        })
    }

    fn cmp(&mut self) -> R<Expr> {
        let l = self.add()?;
        let Some(op) = self.cmp_op() else { return Ok(l) };
        self.i += 1;
        let r = self.add()?;
        if self.cmp_op().is_some() {
            let (line, col) = self.pos();
            return err(line, col, "comparisons cannot be chained");
        }
        Ok(self.bin(op, l, r))
    }

    fn add(&mut self) -> R<Expr> {
        let mut l = self.mul()?;
        loop {
            let op = match self.peek() { Tok::Op("+") => BinOp::Add, Tok::Op("-") => BinOp::Sub, _ => return Ok(l) };
            self.i += 1;
            let r = self.mul()?;
            l = self.bin(op, l, r);
        }
    }

    fn mul(&mut self) -> R<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek() {
                Tok::Op("*") => BinOp::Mul,
                Tok::Op("/") => BinOp::Div,
                Tok::Op("%") => BinOp::Rem,
                _ => return Ok(l),
            };
            self.i += 1;
            let r = self.unary()?;
            l = self.bin(op, l, r);
        }
    }

    fn unary(&mut self) -> R<Expr> {
        let (line, col) = self.pos();
        if self.eat_op("-") {
            // `-9223372036854775808` is the one literal that only fits when negated.
            if let Tok::Int(n) = *self.peek() {
                if n == 1u64 << 63 {
                    self.i += 1;
                    return Ok(mk(ExprKind::Int(i64::MIN), line, col));
                }
            }
            let e = self.unary()?;
            return Ok(mk(ExprKind::Unary(UnOp::Neg, Box::new(e)), line, col));
        }
        if self.eat_kw("try") {
            let e = self.unary()?;
            return Ok(mk(ExprKind::Try(Box::new(e)), line, col));
        }
        self.postfix()
    }

    fn args(&mut self) -> R<Vec<Expr>> {
        let mut v = vec![];
        while !self.is_op(")") {
            v.push(self.expr()?);
            if !self.eat_op(",") { break; }
        }
        self.expect_op(")")?;
        Ok(v)
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            let (line, col) = (e.line, e.col);
            if self.eat_op(".") {
                let name = self.ident()?;
                e = if self.eat_op("(") {
                    let args = self.args()?;
                    mk(ExprKind::Method { recv: Box::new(e), name, args }, line, col)
                } else {
                    mk(ExprKind::Field(Box::new(e), name), line, col)
                };
            } else if self.eat_op("[") {
                let i = self.expr()?;
                self.expect_op("]")?;
                e = mk(ExprKind::Index(Box::new(e), Box::new(i)), line, col);
            } else if self.is_op("(") {
                return err(self.pos().0, self.pos().1, "can only call a function by name");
            } else {
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let (line, col) = self.pos();
        match self.peek().clone() {
            Tok::Int(n) => {
                self.i += 1;
                match i64::try_from(n) {
                    Ok(v) => Ok(mk(ExprKind::Int(v), line, col)),
                    Err(_) => err(line, col, "integer literal too large"),
                }
            }
            Tok::Float(x) => { self.i += 1; Ok(mk(ExprKind::Float(x), line, col)) }
            Tok::Str(s) => { self.i += 1; Ok(mk(ExprKind::Str(s), line, col)) }
            Tok::Kw("true") => { self.i += 1; Ok(mk(ExprKind::Bool(true), line, col)) }
            Tok::Kw("false") => { self.i += 1; Ok(mk(ExprKind::Bool(false), line, col)) }
            Tok::Kw("none") => { self.i += 1; Ok(mk(ExprKind::None, line, col)) }
            Tok::Kw("fn") => {
                self.i += 1;
                let (params, ret) = self.signature()?;
                let saved = self.inline;
                self.inline = !matches!(self.t.get(self.i + 1).map(|t| &t.tok), Some(Tok::Newline));
                let body = self.block();
                self.inline = saved;
                Ok(mk(ExprKind::Closure { params, ret, body: body? }, line, col))
            }
            Tok::Op("(") => {
                self.i += 1;
                let e = self.expr()?;
                self.expect_op(")")?;
                Ok(e)
            }
            Tok::Op("[") => {
                self.i += 1;
                let mut v = vec![];
                while !self.is_op("]") {
                    v.push(self.expr()?);
                    if !self.eat_op(",") { break; }
                }
                self.expect_op("]")?;
                Ok(mk(ExprKind::List(v), line, col))
            }
            Tok::Op("{") => {
                self.i += 1;
                let mut v = vec![];
                while !self.is_op("}") {
                    let k = self.expr()?;
                    self.expect_op(":")?;
                    v.push((k, self.expr()?));
                    if !self.eat_op(",") { break; }
                }
                self.expect_op("}")?;
                Ok(mk(ExprKind::MapLit(v), line, col))
            }
            Tok::Ident(name) => {
                self.i += 1;
                let name = self.qualified(name)?;
                let upper = name.rsplit('.').next().unwrap().starts_with(|c: char| c.is_ascii_uppercase());
                if self.enums.contains(&name) && self.is_op(".") && matches!(self.t.get(self.i + 1).map(|t| &t.tok), Some(Tok::Ident(_))) {
                    self.i += 1;
                    let variant = self.ident()?;
                    let mut fields = vec![];
                    if self.eat_op("(") {
                        while !self.is_op(")") {
                            let f = self.ident()?;
                            self.expect_op(":")?;
                            fields.push((f, self.expr()?));
                            if !self.eat_op(",") { break; }
                        }
                        self.expect_op(")")?;
                    }
                    return Ok(mk(ExprKind::EnumLit { enum_name: name, variant, fields }, line, col));
                }
                if !self.eat_op("(") {
                    return Ok(mk(ExprKind::Name(name), line, col));
                }
                let named = matches!(self.peek(), Tok::Ident(_))
                    && matches!(self.t.get(self.i + 1).map(|t| &t.tok), Some(Tok::Op(":")));
                if upper && (named || self.is_op(")")) {
                    let mut fields = vec![];
                    while !self.is_op(")") {
                        let f = self.ident()?;
                        self.expect_op(":")?;
                        fields.push((f, self.expr()?));
                        if !self.eat_op(",") { break; }
                    }
                    self.expect_op(")")?;
                    Ok(mk(ExprKind::StructLit { name, fields }, line, col))
                } else {
                    let args = self.args()?;
                    Ok(mk(ExprKind::Call { name, args }, line, col))
                }
            }
            _ => self.unexpected("an expression"),
        }
    }
}

fn show(t: &Tok) -> String {
    match t {
        Tok::Int(n) => format!("`{}`", n),
        Tok::Float(x) => format!("`{}`", x),
        Tok::Str(_) => "a string".into(),
        Tok::Ident(s) => format!("`{}`", s),
        Tok::Kw(k) | Tok::Op(k) => format!("`{}`", k),
        Tok::Newline => "end of line".into(),
        Tok::Indent => "indent".into(),
        Tok::Dedent => "dedent".into(),
        Tok::Eof => "end of file".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn p(src: &str) -> R<Program> {
        parse(&lex(src)?, &[])
    }
    fn body(src: &str) -> Vec<Stmt> {
        p(&format!("fn main():\n    {}\n", src)).unwrap().fns.remove(0).body
    }
    fn body_err(src: &str) -> String {
        p(&format!("fn main():\n    {}\n", src)).unwrap_err().msg
    }

    #[test]
    fn fizzbuzz_like() {
        let src = "fn f(n: int) -> int:\n    if n % 15 == 0:\n        return 1\n    elif n % 3 == 0:\n        return 2\n    else:\n        return 3\n";
        let prog = p(src).unwrap();
        let f = &prog.fns[0];
        assert_eq!(f.name, "f");
        assert!(f.ret.is_some());
        match &f.body[0].kind {
            StmtKind::If { branches, els } => {
                assert_eq!(branches.len(), 2);
                assert!(els.is_some());
            }
            k => panic!("{:?}", k),
        }
    }

    #[test]
    fn precedence() {
        let s = body("let x = 1 + 2 * 3");
        let StmtKind::Let { value, .. } = &s[0].kind else { panic!() };
        let ExprKind::Binary(BinOp::Add, l, r) = &value.kind else { panic!("{:?}", value) };
        assert!(matches!(l.kind, ExprKind::Int(1)));
        assert!(matches!(&r.kind, ExprKind::Binary(BinOp::Mul, ..)));
    }

    #[test]
    fn struct_literal_and_decl() {
        let prog = p("struct P:\n    x: int\n    xs: list[int]\nfn main():\n    let p = P(x: 1, xs: [])\n").unwrap();
        assert_eq!(prog.structs[0].fields.len(), 2);
        assert_eq!(prog.structs[0].fields[1].1, TypeExpr::List(Box::new(TypeExpr::Name("int".into()))));
        let StmtKind::Let { value, .. } = &prog.fns[0].body[0].kind else { panic!() };
        assert!(matches!(&value.kind, ExprKind::StructLit { name, fields } if name == "P" && fields.len() == 1 + 1));
    }

    #[test]
    fn assign_to_field_of_index() {
        let s = body("xs[0].y = 3");
        let StmtKind::Assign { target, op: None, .. } = &s[0].kind else { panic!() };
        let ExprKind::Field(inner, f) = &target.kind else { panic!() };
        assert_eq!(f, "y");
        assert!(matches!(inner.kind, ExprKind::Index(..)));
        let s = body("x += 1");
        assert!(matches!(&s[0].kind, StmtKind::Assign { op: Some(BinOp::Add), .. }));
    }

    #[test]
    fn for_range_and_for_in() {
        assert!(matches!(&body("for i in 0..10:\n        break")[0].kind, StmtKind::ForRange { .. }));
        assert!(matches!(&body("for x in xs:\n        continue")[0].kind, StmtKind::ForIn { .. }));
    }

    #[test]
    fn int_literals() {
        let s = body("let x = -9223372036854775808");
        let StmtKind::Let { value, .. } = &s[0].kind else { panic!() };
        assert!(matches!(value.kind, ExprKind::Int(i64::MIN)));
        assert_eq!(body_err("let x = 9223372036854775808"), "integer literal too large");
    }

    #[test]
    fn empty_struct_literal() {
        let s = body("let p = P()");
        let StmtKind::Let { value, .. } = &s[0].kind else { panic!() };
        assert!(matches!(&value.kind, ExprKind::StructLit { name, fields } if name == "P" && fields.is_empty()));
        let s = body("let p = f()");
        let StmtKind::Let { value, .. } = &s[0].kind else { panic!() };
        assert!(matches!(value.kind, ExprKind::Call { .. }));
    }

    #[test]
    fn errors() {
        assert_eq!(body_err("1 = 2"), "cannot assign to this");
        assert_eq!(body_err("let b = 1 < 2 < 3"), "comparisons cannot be chained");
        assert_eq!(body_err("let b = f(1)(2)"), "can only call a function by name");
        assert_eq!(body_err("let f = fn(): if x: y()"), "expected a simple statement or end of line, found `if`");
        assert!(body_err("let = 1").starts_with("expected a name, found `=`"));
    }

    #[test]
    fn closures_and_fn_types() {
        let s = body("let f: fn(int, str) -> fn() = fn(a: int, b: str) -> fn(): return g\n    f(1, \"x\")");
        let StmtKind::Let { ty, value, .. } = &s[0].kind else { panic!() };
        let int = TypeExpr::Name("int".into());
        let str_ = TypeExpr::Name("str".into());
        assert_eq!(ty.clone().unwrap(), TypeExpr::Fn(vec![int, str_], Some(Box::new(TypeExpr::Fn(vec![], None)))));
        let ExprKind::Closure { params, body: b, .. } = &value.kind else { panic!() };
        assert_eq!(params.len(), 2);
        assert!(matches!(b[0].kind, StmtKind::Return(Some(_))));
        assert!(matches!(&s[1].kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::Call { .. })));
        // a block body at statement level; a block body as an argument, closed by `)` on its own line
        let s = body("let f = fn():\n        g()\n        h()\n    k(fn(x: int):\n        g()\n    , 1)\n    k(fn(): g(), 2)");
        assert!(matches!(&s[0].kind, StmtKind::Let { value, .. } if matches!(&value.kind, ExprKind::Closure { body, .. } if body.len() == 2)));
        let StmtKind::Expr(e) = &s[1].kind else { panic!() };
        assert!(matches!(&e.kind, ExprKind::Call { args, .. } if args.len() == 2));
        assert!(matches!(&s[2].kind, StmtKind::Expr(e) if matches!(&e.kind, ExprKind::Call { args, .. } if args.len() == 2)));
    }

    #[test]
    fn map_type_and_literal() {
        let s = body("let m: map[str, list[int]] = {\"a\": [], \"b\": [1]}");
        let StmtKind::Let { ty, value, .. } = &s[0].kind else { panic!() };
        let list_int = TypeExpr::List(Box::new(TypeExpr::Name("int".into())));
        assert_eq!(ty.clone().unwrap(), TypeExpr::Map(Box::new(TypeExpr::Name("str".into())), Box::new(list_int)));
        assert!(matches!(&value.kind, ExprKind::MapLit(items) if items.len() == 2));
    }

    #[test]
    fn methods_fields_annotations() {
        let s = body("let x: list[int] = a.b.push(1)");
        let StmtKind::Let { ty, value, .. } = &s[0].kind else { panic!() };
        assert!(ty.is_some());
        let ExprKind::Method { recv, name, .. } = &value.kind else { panic!() };
        assert_eq!(name, "push");
        assert!(matches!(recv.kind, ExprKind::Field(..)));
    }
}
