use crate::ast::*;
use crate::autofix::{best_match, distance, suggest_instead, suggest_suffix, tie_error, Fix, Match, Place, GENERIC_TYPE_ALIASES, KW_ALIASES};
use crate::error::{err, CompileError};
use crate::lexer::{Tok, Token, KEYWORDS};
use std::cell::RefCell;
use std::collections::HashSet;

type R<T> = Result<T, CompileError>;

struct P<'a> {
    t: &'a mut [Token],
    i: usize,
    /// Names declared by `enum`; only these make `Name.Variant` an enum literal.
    enums: Vec<String>,
    /// Modules this file `use`s: `m.name` is a qualified name.
    modules: Vec<String>,
    /// Parsing a closure body written on the header's line: its statement ends before `,` `)` `]` `}`
    /// or the line end, which belong to the enclosing code.
    inline: bool,
    /// Where the current statement (or declaration) starts.
    stmt: usize,
    /// Locals in scope, innermost last; and the file's own fns, structs, enums and constants.
    binds: Vec<String>,
    decls: HashSet<String>,
    autofix: bool,
    /// Replaced tokens: (index, original word).
    fixes: Vec<(usize, String)>,
    /// A token was just replaced: parse the declaration again.
    restart: bool,
    /// The error just returned is final; look for no other typo.
    stop: bool,
    /// How many levels enclose the current token, and the height of what the innermost one holds so far.
    depth: usize,
    height: usize,
    /// The first word that parses as a name but looks like a keyword typo, and was not fixed.
    hint: Option<CompileError>,
}

/// Most levels a declaration may nest. The parser, the checker and lowering recurse once per level or more: `main`
/// gives them the stack for this many, with room to spare.
const MAX_DEPTH: usize = 6000;

/// Names declared by one of the keywords `kws` in a file.
fn declared(tokens: &[Token], kws: &[&str]) -> Vec<String> {
    tokens.windows(2).filter_map(|w| match (&w[0].tok, &w[1].tok) {
        (Tok::Kw(k), Tok::Ident(n)) if kws.contains(k) => Some(n.clone()),
        _ => None,
    }).collect()
}

/// Names declared by `enum` in a file.
pub fn enum_names(tokens: &[Token]) -> Vec<String> {
    declared(tokens, &["enum"])
}

/// The `use name` lines at the top of a file, without `use autofix`: (name, index of its token).
pub fn uses(tokens: &mut [Token]) -> R<Vec<(String, usize)>> {
    P::new(tokens, &[], false).use_header()
}

/// Repair typos of `fn`/`struct`/`enum`/`use` where a top-level line starts: no other word is valid there.
/// Runs before anything reads the file's `use` lines or enum names.
pub fn fix_starters(tokens: &mut [Token]) -> Vec<Fix> {
    let mut p = P::new(tokens, &[], true);
    let mut level = 0;
    for s in 0..p.t.len() {
        match p.t[s].tok {
            Tok::Indent => level += 1,
            Tok::Dedent => level -= 1,
            Tok::Ident(_) if level == 0 && (s == 0 || matches!(p.t[s - 1].tok, Tok::Newline | Tok::Dedent)) => {
                p.i = s;
                p.stmt = s;
                if let Some((w, Match::Fix(to))) = p.repair(s) {
                    p.set(w, &to);
                }
            }
            _ => {}
        }
    }
    p.into_fixes()
}

/// Parse one file; `module_enums` are the qualified enum names (`m.Shape`) of the modules it uses.
/// With `autofix`, typos of keywords are replaced in `tokens`; the fixes made are returned on errors too. The last
/// part is a better text for the checker's error about a word that parses as a name but looks like a keyword.
pub fn parse(tokens: &mut [Token], module_enums: &[String], autofix: bool) -> (R<Program>, Vec<Fix>, Option<CompileError>) {
    let mut p = P::new(tokens, module_enums, autofix);
    let (r, hint) = (p.program(), p.hint.take());
    (r, p.into_fixes(), hint)
}

/// Functions the checker provides.
const BUILTINS: &[&str] = &["print", "error", "copy", "channel", "spawn"];

fn names(params: &[(String, TypeExpr)]) -> Vec<String> {
    params.iter().map(|(n, _)| n.clone()).collect()
}

fn mk(kind: ExprKind, line: u32, col: u32) -> Expr {
    Expr { kind, line, col, ty: RefCell::new(None), wrap: RefCell::new(None) }
}

impl<'a> P<'a> {
    fn new(t: &'a mut [Token], module_enums: &[String], autofix: bool) -> Self {
        let mut enums = enum_names(t);
        enums.extend_from_slice(module_enums);
        let mut decls: HashSet<String> = declared(t, &["fn", "struct", "enum"]).into_iter().collect();
        decls.extend(t.windows(2).filter(|w| w[0].col == 1).flat_map(|w| declared(w, &["let"])));
        P {
            t, i: 0, enums, modules: vec![], inline: false, stmt: 0, binds: vec![], decls, autofix, fixes: vec![],
            restart: false, stop: false, depth: 0, height: 0, hint: None,
        }
    }

    fn program(&mut self) -> R<Program> {
        self.modules = self.use_header()?.into_iter().map(|(n, _)| n).collect();
        let mut prog = Program { consts: vec![], structs: vec![], enums: vec![], fns: vec![], uses: vec![self.modules.clone()] };
        while *self.peek() != Tok::Eof {
            let s = self.i;
            while let Err(e) = self.decl_at(s, &mut prog) {
                if self.stop {
                    return Err(e);
                }
                match self.repair(s) {
                    None => return Err(e),
                    Some((w, Match::Fix(to))) if self.autofix => self.set(w, &to),
                    Some((w, m @ Match::Tie(_))) if self.autofix => return self.tie(w, &m),
                    Some((w, m)) => {
                        let here = (self.t[w].line, self.t[w].col) == (e.line, e.col);
                        let hint = if here { suggest_suffix(&m) } else { suggest_instead(&m, self.word(w).unwrap()) };
                        return err(e.line, e.col, e.msg + &hint);
                    }
                }
            }
        }
        Ok(prog)
    }

    /// Parse the declaration at token `s`, again after each word replaced on the way.
    fn decl_at(&mut self, s: usize, prog: &mut Program) -> R<()> {
        loop {
            (self.i, self.stmt, self.inline, self.stop, self.depth, self.height) = (s, s, false, false, 0, 0);
            self.binds.clear();
            let r = self.decl(prog);
            if !std::mem::take(&mut self.restart) {
                return r;
            }
        }
    }

    fn decl(&mut self, prog: &mut Program) -> R<()> {
        match self.peek() {
            Tok::Newline => self.i += 1,
            Tok::Kw("use") => return self.use_not_top(),
            Tok::Kw("struct") => prog.structs.push(self.struct_decl()?),
            Tok::Kw("enum") => prog.enums.push(self.enum_decl()?),
            Tok::Kw("fn") => prog.fns.push(self.fn_decl()?),
            Tok::Kw("let") => prog.consts.push(self.const_decl()?),
            Tok::Kw("var") => {
                self.stop = true;
                let (l, c) = self.pos();
                return err(l, c, "var is not allowed outside functions; pass the value or use a struct");
            }
            Tok::Ident(n) if self.op_at(self.i + 1, &["="]) => {
                let (l, c) = self.pos();
                return err(l, c, format!("expected `fn`, `struct` or `enum`, found `{n}` (a constant is written 'let {n} = ...')"));
            }
            _ => return self.unexpected("`fn`, `struct` or `enum`"),
        }
        Ok(())
    }

    /// Parse a part that is one level deeper.
    fn deeper<T>(&mut self, part: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let before = std::mem::take(&mut self.height);
        self.depth += 1;
        self.check_depth()?;
        let v = part(self)?;
        self.depth -= 1; // after an error `decl_at` starts again from 0
        self.height = before.max(self.height + 1);
        Ok(v)
    }

    /// What was parsed on this level becomes a part of a new node: `a + b` in `a + b + c`.
    fn wrap(&mut self) -> R<()> {
        self.height += 1;
        self.check_depth()
    }

    fn check_depth(&mut self) -> R<()> {
        if self.depth + self.height <= MAX_DEPTH {
            return Ok(());
        }
        self.stop = true;
        let (l, c) = self.pos();
        err(l, c, format!("nested too deeply (more than {MAX_DEPTH} levels)"))
    }

    /// The word at token `w`, if it is a name.
    fn word(&self, w: usize) -> Option<&str> {
        match self.t.get(w).map(|t| &t.tok) {
            Some(Tok::Ident(n)) => Some(n),
            _ => None,
        }
    }

    fn op_at(&self, w: usize, ops: &[&str]) -> bool {
        matches!(self.t.get(w).map(|t| &t.tok), Some(Tok::Op(o)) if ops.contains(o))
    }

    /// Replace the word at token `w`.
    fn set(&mut self, w: usize, to: &str) {
        let tok = match KEYWORDS.iter().find(|k| **k == to) {
            Some(k) => Tok::Kw(k),
            None => Tok::Ident(to.to_string()),
        };
        if let Tok::Ident(from) = std::mem::replace(&mut self.t[w].tok, tok) {
            self.fixes.push((w, from));
        }
    }

    fn into_fixes(self) -> Vec<Fix> {
        self.fixes.into_iter().map(|(w, from)| {
            let t = &self.t[w];
            let to = match &t.tok { Tok::Ident(n) => n.clone(), Tok::Kw(k) => k.to_string(), _ => unreachable!() };
            Fix { file: 0, line: t.line, col: t.col, from, to, place: Place::Here }
        }).collect()
    }

    fn tie<T>(&mut self, w: usize, m: &Match) -> R<T> {
        self.stop = true;
        let Match::Tie(opts) = m else { unreachable!() };
        err(self.t[w].line, self.t[w].col, tie_error(self.word(w).unwrap(), opts))
    }

    /// `n` is declared where the parser stands (or built in), so it is no typo.
    fn known(&self, n: &str) -> bool {
        BUILTINS.contains(&n) || self.decls.contains(n) || self.binds.iter().chain(&self.modules).any(|b| b == n)
    }

    /// The name before the brackets that enclose token `at` or end right before it: `func` in `func(x: int)`.
    fn callee(&self, s: usize, at: usize) -> Option<usize> {
        let closed = self.op_at(at.wrapping_sub(1), &[")"]);
        let mut depth = 0;
        for j in (s..at).rev() {
            match self.t[j].tok {
                Tok::Op(")" | "]" | "}") => depth += 1,
                Tok::Op("(" | "[" | "{") => {
                    depth -= 1;
                    if depth < 0 || (closed && depth == 0) {
                        return j.checked_sub(1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The declaration at `s` failed to parse at the current token: the word whose replacement by a close
    /// match makes it parse furthest, if any does better. A program that parses never gets here.
    fn repair(&mut self, s: usize) -> Option<(usize, Match)> {
        let (at, done) = (self.i, self.fixes.len());
        let prev = at.wrapping_sub(1);
        let mut tries: Vec<(usize, String)> = vec![];
        let mut aliases: Vec<(&str, &str)> = vec![];
        if let Some(word) = self.word(prev).filter(|_| self.op_at(at, &["["])) {
            // An expression can always go on with `[`, so this is a type.
            let types = declared(self.t, &["struct", "enum"]);
            let own = |n: &str| types.iter().any(|t| t == n);
            if !own(word) && !self.op_at(prev.wrapping_sub(1), &["."]) {
                aliases.extend(GENERIC_TYPE_ALIASES.iter().filter(|(a, _)| !own(a)));
                tries.extend(["list", "map", "channel"].map(|c| (prev, c.to_string())));
            }
        } else if self.word(prev).is_some_and(|n| !self.known(n)) && self.op_at(at, &["."]) {
            // The same for `.`: the module in `helprs.Point`.
            tries.extend(self.modules.iter().map(|m| (prev, m.clone())));
        } else {
            // A one-letter slip of a three-letter alias (`get` ~ `ret`) says little, except at the top level.
            // An alias that is a declared name is no alias.
            aliases.extend(KW_ALIASES.iter().filter(|(a, _)| at == s || (a.len() > 3 && !self.known(a))));
            let callee = self.callee(s, at);
            let mut words = vec![at, prev, self.stmt];
            words.extend(callee);
            for (k, &w) in words.iter().enumerate() {
                let Some(word) = self.word(w) else { continue };
                if words[..k].contains(&w) || self.op_at(w.wrapping_sub(1), &["."]) || (w != s && self.known(word)) {
                    continue;
                }
                aliases.extend(KW_ALIASES.iter().filter(|(a, _)| *a == word));
                tries.extend(KEYWORDS.iter().filter(|k| match **k {
                    "let" | "var" => self.op_at(w + 2, &["=", ":"]),
                    "not" => w != self.stmt,
                    "in" => word != "is" || (w == self.stmt + 2 && self.t[self.stmt].tok == Tok::Kw("for")), // `x is y` means `==`
                    _ => true,
                }).map(|k| (w, k.to_string())));
            }
            // `Shpae.Circle(r: 1)`, `helprs.Point(x: 1)` and `point(x: 1)` parse only for a declared enum, a used
            // module and an upper-case struct.
            if let Some(c) = callee.filter(|&c| self.word(c).is_some() && self.op_at(at, &[":"])) {
                let before = |w: usize| w.checked_sub(2).filter(|&p| self.op_at(p + 1, &["."]) && self.word(p).is_some());
                let module = |w: usize| self.modules.iter().map(move |m| (w, m.clone()));
                match (before(c), before(c).and_then(before)) {
                    (Some(w), Some(m)) => {
                        let pre = format!("{}.", self.word(m).unwrap());
                        tries.extend(self.enums.iter().filter_map(|e| e.strip_prefix(&pre)).map(|e| (w, e.to_string())));
                        if !self.known(self.word(m).unwrap()) {
                            tries.extend(module(m));
                        }
                    }
                    (Some(w), None) if !self.known(self.word(w).unwrap()) => {
                        tries.extend(self.enums.iter().filter(|e| !e.contains('.')).map(|e| (w, e.clone())));
                        tries.extend(module(w));
                    }
                    (None, _) if !self.known(self.word(c).unwrap()) => {
                        tries.extend(declared(self.t, &["struct"]).into_iter().map(|n| (c, n)));
                    }
                    _ => {}
                }
            }
        }
        tries.retain(|(w, to)| matches!(best_match(self.word(*w).unwrap(), &[to], &aliases), Match::Fix(_) | Match::Suggest(_)));
        let (mut far, mut good) = (0, vec![]);
        for (w, to) in tries {
            self.set(w, &to);
            let mut scratch = Program { consts: vec![], structs: vec![], enums: vec![], fns: vec![], uses: vec![] };
            let reach = if self.decl_at(s, &mut scratch).is_ok() { usize::MAX } else { self.i };
            for (k, from) in self.fixes.drain(done..).rev() {
                self.t[k].tok = Tok::Ident(from);
            }
            // The new word and the one after it must both fit.
            if reach > at.max(w + 1) && reach >= far {
                if reach > far {
                    good.clear();
                }
                far = reach;
                good.push((w, to));
            }
        }
        (self.i, self.stop) = (at, false);
        let w = good.first()?.0;
        let names: Vec<&str> = good.iter().filter(|g| g.0 == w).map(|g| g.1.as_str()).collect();
        Some((w, best_match(self.word(w).unwrap(), &names, &aliases)))
    }

    /// The undeclared name at token `w` parses, but only a keyword of `kws` makes sense: `braek` alone, `nto (x)`.
    /// `what` is what the checker would call it. Declared names win if they are as close.
    fn keyword_typo(&mut self, w: usize, kws: &[&str], what: &str) -> R<()> {
        if !self.autofix && self.hint.is_some() { return Ok(()) } // the checker stops there
        let Some(word) = self.word(w).filter(|n| !self.known(n)).map(str::to_string) else { return Ok(()) };
        let mut names = kws.to_vec();
        names.extend(self.binds.iter().chain(&self.decls).map(String::as_str).chain(BUILTINS.iter().copied()));
        let aliases: Vec<_> = KW_ALIASES.iter().copied().filter(|(a, _)| *a == word).collect();
        let m = best_match(&word, &names, &aliases);
        let hit = match &m {
            Match::Fix(k) | Match::Suggest(k) => {
                // `rerun(5)`, without a space, is a call unless it is all but certain.
                let tight = self.op_at(w + 1, &["("]) && self.t[w + 1].col as usize == self.t[w].col as usize + word.len();
                kws.contains(&k.as_str()) && (!tight || !aliases.is_empty() || word.len() > 4 && distance(&word, k) == 1)
            }
            Match::Tie(v) => what == "name" && v.iter().any(|k| kws.contains(&k.as_str())),
            _ => false,
        };
        if !hit {
            return Ok(());
        }
        let (l, c) = (self.t[w].line, self.t[w].col);
        let e = CompileError { line: l, col: c, msg: format!("unknown {what} '{word}'{}", suggest_suffix(&m)) };
        if !self.autofix || matches!(m, Match::Suggest(_)) {
            self.hint.get_or_insert(e);
            return Ok(());
        }
        let Match::Fix(to) = m else { return self.tie(w, &m) };
        self.set(w, &to);
        self.restart = true;
        Err(e)
    }

    fn use_header(&mut self) -> R<Vec<(String, usize)>> {
        let mut v = vec![];
        loop {
            if self.eat_kw("use") {
                let n = self.ident()?;
                let at = self.i - 1;
                self.newline()?;
                if n != "autofix" {
                    v.push((n, at));
                }
            } else if *self.peek() == Tok::Newline {
                self.i += 1;
            } else {
                return Ok(v);
            }
        }
    }
    fn use_not_top<T>(&mut self) -> R<T> {
        let (l, c) = self.pos();
        self.i += 1;
        let _ = self.ident().and_then(|_| self.newline()); // how far `repair` got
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
            _ if self.block_ended() => Ok(()),
            _ => self.unexpected("end of line"),
        }
    }

    fn type_expr(&mut self) -> R<TypeExpr> { self.deeper(Self::type_level) }

    fn type_level(&mut self) -> R<TypeExpr> {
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
            t = if self.eat_op("?") {
                TypeExpr::Option(Box::new(t))
            } else if self.eat_op("!") {
                TypeExpr::Result(Box::new(t))
            } else {
                return Ok(t);
            };
            self.wrap()?;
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

    fn const_decl(&mut self) -> R<ConstDecl> {
        let (line, col) = self.pos();
        self.expect_kw("let")?;
        let name = self.ident()?;
        let ty = if self.eat_op(":") { Some(self.type_expr()?) } else { None };
        self.expect_op("=")?;
        let (l, c) = self.pos();
        let sign = self.is_op("-") as usize;
        let value = match self.t[self.i + sign].tok {
            Tok::Int(_) | Tok::Float(_) => Some(self.literal()?),
            Tok::Str(_) | Tok::Kw("true" | "false") if sign == 0 => Some(self.literal()?),
            _ => None,
        };
        match value.filter(|_| self.newline().is_ok()) {
            Some(value) => Ok(ConstDecl { name, ty, value, line, col, file: 0 }),
            None => err(l, c, "a top-level let needs a plain value"),
        }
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
        let body = self.block(&names(&params))?;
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

    fn else_block(&mut self) -> R<Vec<Stmt>> {
        if self.is_kw("if") {
            let (l, c) = self.pos();
            return err(l, c, "expected `:`, found `if` (write 'elif' instead of 'else if')");
        }
        self.block(&[])
    }

    /// A block with `binds` in scope.
    fn block(&mut self, binds: &[String]) -> R<Vec<Stmt>> {
        let n = self.binds.len();
        self.binds.extend_from_slice(binds);
        let b = self.deeper(Self::block_body)?;
        self.binds.truncate(n);
        Ok(b)
    }

    /// `:` Newline Indent stmt+ Dedent, or `:` one simple statement on the same line
    fn block_body(&mut self) -> R<Vec<Stmt>> {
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
        let start = self.i;
        self.stmt = start;
        let kind = match self.peek().clone() {
            Tok::Kw(k @ ("let" | "var")) => {
                self.i += 1;
                let name = self.ident()?;
                self.binds.push(name.clone());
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
                let then = self.block(std::slice::from_ref(&name))?;
                let els = if self.eat_kw("else") { Some(self.block(&[])?) } else { None };
                StmtKind::IfLet { name, value, then, els }
            }
            Tok::Kw("if") => {
                self.i += 1;
                let mut branches = vec![];
                let c = self.expr()?;
                branches.push((c, self.block(&[])?));
                let mut els = None;
                loop {
                    if self.eat_kw("elif") {
                        let c = self.expr()?;
                        branches.push((c, self.block(&[])?));
                    } else if self.eat_kw("else") {
                        els = Some(self.else_block()?);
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
                StmtKind::While { cond, body: self.block(&[])? }
            }
            Tok::Kw("for") => {
                self.i += 1;
                let var = self.ident()?;
                let bind = [var.clone()];
                self.expect_kw("in")?;
                let a = self.expr()?;
                if self.eat_op("..") {
                    let end = self.expr()?;
                    StmtKind::ForRange { var, start: a, end, body: self.block(&bind)? }
                } else {
                    StmtKind::ForIn { var, iter: a, body: self.block(&bind)? }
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
                    } else if matches!(self.peek(), Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::Kw("true" | "false") | Tok::Op("-")) {
                        Pattern::Lit(self.literal()?)
                    } else if matches!(self.peek(), Tok::FStr(..)) {
                        let (l, c) = self.pos();
                        return err(l, c, "an f-string cannot be a match arm (write a plain string, or use `if`)");
                    } else if self.is_kw("else") {
                        let (l, c) = self.pos();
                        return err(l, c, "expected a name, found `else` (write '_:' for all other values)");
                    } else {
                        let name = self.ident()?;
                        self.variant_pattern(name)?
                    };
                    let binds = match &pat {
                        Pattern::Wildcard => vec![],
                        p => crate::types::pattern_parts(p).1.to_vec(),
                    };
                    arms.push(MatchArm { pat, body: self.block(&binds)?, line, col });
                }
                self.eat_dedent();
                StmtKind::Match { subject, arms }
            }
            Tok::Kw("return") => {
                self.i += 1;
                let v = match self.peek() {
                    Tok::Newline | Tok::Dedent | Tok::Eof => None,
                    Tok::Op(")" | "," | "]" | "}") if self.inline => None,
                    _ => Some(self.expr()?),
                };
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
                    Tok::Op("*=") => Some(Some(BinOp::Mul)),
                    Tok::Op("/=") => Some(Some(BinOp::Div)),
                    Tok::Op("%=") => Some(Some(BinOp::Rem)),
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
                if matches!(k, StmtKind::Expr(_)) {
                    match self.t[start + 1].tok {
                        Tok::Op("-" | "[") => self.keyword_typo(start, &["return"], "name")?,
                        Tok::Newline | Tok::Eof | Tok::Op(")" | "," | "]" | "}") => {
                            self.keyword_typo(start, &["break", "continue", "return"], "name")?
                        }
                        _ => {}
                    }
                }
                k
            }
        };
        Ok(Stmt { kind, line, col })
    }

    /// The literal of a match arm.
    fn literal(&mut self) -> R<Expr> {
        let (line, col) = self.pos();
        if !self.eat_op("-") {
            return self.primary();
        }
        let kind = match *self.peek() {
            Tok::Int(n) if n <= 1 << 63 => ExprKind::Int((n as i64).wrapping_neg()),
            Tok::Int(_) => return err(line, col, "integer literal too large"),
            Tok::Float(x) => ExprKind::Float(-x),
            _ => return self.unexpected("a number"),
        };
        self.i += 1;
        Ok(mk(kind, line, col))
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
                if b != "_" && binds.contains(&b) {
                    return err(bl, bc, format!("duplicate bind '{}'", b));
                }
                binds.push(b);
                if !self.eat_op(",") { break; }
            }
            self.expect_op(")")?;
        }
        Ok(Pattern::Variant { name, binds })
    }

    fn expr(&mut self) -> R<Expr> { self.deeper(Self::or) }

    /// `l op r`, with `r` still to be parsed by `right`.
    fn bin(&mut self, op: BinOp, l: Expr, right: fn(&mut Self) -> R<Expr>) -> R<Expr> {
        let (line, col, r) = (l.line, l.col, self.deeper(right)?);
        self.wrap()?;
        Ok(mk(ExprKind::Binary(op, Box::new(l), Box::new(r)), line, col))
    }

    fn or(&mut self) -> R<Expr> {
        let mut l = self.and()?;
        while self.eat_kw("or") {
            l = self.bin(BinOp::Or, l, Self::and)?;
        }
        Ok(l)
    }

    fn and(&mut self) -> R<Expr> {
        let mut l = self.not()?;
        while self.eat_kw("and") {
            l = self.bin(BinOp::And, l, Self::not)?;
        }
        Ok(l)
    }

    fn not(&mut self) -> R<Expr> {
        let (line, col) = self.pos();
        if self.eat_kw("not") {
            let e = self.deeper(Self::not)?;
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
            Tok::Kw("in") => BinOp::In,
            _ => return None,
        })
    }

    fn cmp(&mut self) -> R<Expr> {
        let l = self.add()?;
        let not_in = *self.peek() == Tok::Kw("not") && self.t.get(self.i + 1).is_some_and(|t| t.tok == Tok::Kw("in"));
        if not_in { self.i += 1; }
        let Some(op) = self.cmp_op() else { return Ok(l) };
        self.i += 1;
        let mut e = self.bin(op, l, Self::add)?;
        if not_in {
            let (line, col) = (e.line, e.col);
            self.wrap()?;
            e = mk(ExprKind::Unary(UnOp::Not, Box::new(e)), line, col);
        }
        if self.cmp_op().is_some() {
            let (line, col) = self.pos();
            return err(line, col, "comparisons cannot be chained");
        }
        Ok(e)
    }

    /// The expression ends with a closure's block: a `[`, `(` or `-` after it starts the next line's statement.
    fn block_ended(&self) -> bool {
        self.i > 0 && self.t[self.i - 1].tok == Tok::Dedent
    }

    fn add(&mut self) -> R<Expr> {
        let mut l = self.mul()?;
        loop {
            if self.block_ended() { return Ok(l); }
            let op = match self.peek() { Tok::Op("+") => BinOp::Add, Tok::Op("-") => BinOp::Sub, _ => return Ok(l) };
            self.i += 1;
            l = self.bin(op, l, Self::mul)?;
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
            l = self.bin(op, l, Self::unary)?;
        }
    }

    fn unary(&mut self) -> R<Expr> {
        let (line, col) = self.pos();
        if self.eat_op("-") {
            // `-9223372036854775808` is the one literal that only fits when negated.
            if let Tok::Int(n) = *self.peek() {
                if n == 1u64 << 63 {
                    self.i += 1;
                    return self.postfix(mk(ExprKind::Int(i64::MIN), line, col));
                }
            }
            let e = self.deeper(Self::unary)?;
            return Ok(mk(ExprKind::Unary(UnOp::Neg, Box::new(e)), line, col));
        }
        if self.eat_kw("try") {
            let e = self.deeper(Self::unary)?;
            return Ok(mk(ExprKind::Try(Box::new(e)), line, col));
        }
        let e = self.primary()?;
        self.postfix(e)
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

    /// `e` with the `.x`, `.m()` and `[i]` that follow it.
    fn postfix(&mut self, mut e: Expr) -> R<Expr> {
        loop {
            if self.block_ended() { return Ok(e); }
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
            self.wrap()?;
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
            Tok::FStr(s, false) => { self.i += 1; Ok(mk(ExprKind::Str(s), line, col)) }
            Tok::FStr(..) => {
                let mut v = vec![];
                loop {
                    let (l, c) = self.pos();
                    let Tok::FStr(s, more) = self.next() else { unreachable!("the lexer puts a text after each part") };
                    if !s.is_empty() {
                        v.push(mk(ExprKind::Str(s), l, c));
                    }
                    if !more {
                        return Ok(mk(ExprKind::FStr(v), line, col));
                    }
                    self.i += 1; // the `{`
                    v.push(self.expr()?);
                    if self.is_op(":") {
                        let (l, c) = self.pos();
                        return err(l, c, "expected `}`, found `:` (there are no format codes; for 2 digits after the point write 'x.to_fixed(2)')");
                    }
                    self.expect_op("}")?;
                }
            }
            Tok::Kw("true") => { self.i += 1; Ok(mk(ExprKind::Bool(true), line, col)) }
            Tok::Kw("false") => { self.i += 1; Ok(mk(ExprKind::Bool(false), line, col)) }
            Tok::Kw("none") => { self.i += 1; Ok(mk(ExprKind::None, line, col)) }
            Tok::Kw("fn") => {
                self.i += 1;
                let (params, ret) = self.signature()?;
                let saved = self.inline;
                self.inline = !matches!(self.t.get(self.i + 1).map(|t| &t.tok), Some(Tok::Newline));
                let (at, body) = (self.stmt, self.block(&names(&params)));
                self.stmt = at;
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
                if self.op_at(self.i + 1, &["("]) && !self.op_at(self.i + 2, &[")"]) {
                    let kws: &[&str] = if self.i == self.stmt {
                        &["return", "try"]
                    } else if self.op_at(self.i - 1, &["+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">="]) {
                        &["try"]
                    } else {
                        &["not", "try"]
                    };
                    self.keyword_typo(self.i, kws, "function")?;
                }
                self.i += 1;
                let name = self.qualified(name)?;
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
                let upper = name.rsplit('.').next().unwrap().starts_with(|c: char| c.is_ascii_uppercase());
                let own = |kw| declared(self.t, &[kw]).contains(&name);
                // Every struct has a field, so `Foo()` never is a valid literal; `func(x: int)` may be a typo of `fn`.
                let lit = if named {
                    upper || name.contains('.') || own("struct")
                } else {
                    upper && self.is_op(")") && !name.contains('.') && !self.binds.contains(&name) && !own("fn")
                };
                if lit {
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
        Tok::FStr(..) => "an f-string".into(),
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
        parse(&mut lex(src)?, &[], false).0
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
