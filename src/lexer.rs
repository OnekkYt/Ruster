use crate::autofix::{best_match, Match, KW_ALIASES};
use crate::error::{err, CompileError};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(u64),
    Float(f64),
    Str(String),
    Ident(String),
    Kw(&'static str),
    Op(&'static str),
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    pub col: u32,
}

pub const KEYWORDS: &[&str] = &[
    "fn", "struct", "let", "var", "if", "elif", "else", "while", "for", "in", "return", "break",
    "continue", "and", "or", "not", "true", "false", "enum", "match", "none", "some", "try", "ok", "err", "use", "weak",
];
// Longest first, so `..` beats `.`, `->` beats `-`, `==` beats `=`.
const OPS: &[&str] = &[
    "..", "->", "+=", "-=", "*=", "/=", "%=", "==", "!=", "<=", ">=", "(", ")", "[", "]", "{", "}", ",", ":", ".", "+", "-",
    "*", "/", "%", "=", "<", ">", "?", "!",
];

pub fn lex(src: &str) -> Result<Vec<Token>, CompileError> {
    lex_with(src, false)
}

/// With `autofix`, `def(...):` ending a line inside brackets opens a block like `fn(...):`; the parser fixes the word.
pub fn lex_with(src: &str, autofix: bool) -> Result<Vec<Token>, CompileError> {
    let c: Vec<char> = src.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let (mut i, mut line, mut ls) = (0usize, 1u32, 0usize); // ls = index where the line starts
    let mut depth = 0u32;
    let mut indents = vec![0usize];
    // Saved (depth, indents) of the brackets around each open `fn(...):` block, innermost last.
    let mut outer: Vec<(u32, Vec<usize>)> = vec![];
    let mut bol = true;
    while i < c.len() {
        let col = (i - ls + 1) as u32;
        if bol && depth == 0 {
            let n = c[i..].iter().take_while(|&&ch| ch == ' ' || ch == '\t').count();
            let tab = c[i..i + n].iter().position(|&ch| ch == '\t');
            i += n;
            if i >= c.len() {
                break;
            }
            if c[i] == '\n' || c[i] == '\r' || c[i] == '#' {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                if i < c.len() {
                    i += 1;
                    line += 1;
                    ls = i;
                }
                continue;
            }
            if let Some(t) = tab {
                return err(line, col + t as u32, "tabs are not allowed for indentation");
            }
            let top = *indents.last().unwrap();
            if n > top {
                indents.push(n);
                out.push(Token { tok: Tok::Indent, line, col: 1 });
            } else {
                while indents.len() > 1 && n < *indents.last().unwrap() {
                    indents.pop();
                    out.push(Token { tok: Tok::Dedent, line, col: 1 });
                }
                if !outer.is_empty() && indents.len() == 1 && n <= indents[0] {
                    // Back at the header line's indentation: the block ends, the brackets resume.
                    (depth, indents) = outer.pop().unwrap();
                } else if n != *indents.last().unwrap() {
                    return err(line, 1, "inconsistent indentation");
                }
            }
            bol = false;
            continue;
        }
        let ch = c[i];
        match ch {
            '\n' => {
                if depth == 0 {
                    out.push(Token { tok: Tok::Newline, line, col });
                    bol = true;
                }
                i += 1;
                line += 1;
                ls = i;
            }
            ' ' | '\t' | '\r' => i += 1,
            '#' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '0'..='9' => {
                let st = i;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
                let int_end = i;
                let digit = |k: usize| c.get(k).is_some_and(|d| d.is_ascii_digit());
                // `1.5` is a float; `1.` and `3.to_float()` stay an int followed by `.`.
                if c.get(i) == Some(&'.') && digit(i + 1) {
                    i += 1;
                    while digit(i) { i += 1; }
                }
                // `1e5` and `1.5e-3` too
                let exp = i + if matches!(c.get(i + 1), Some('+' | '-')) { 2 } else { 1 };
                if matches!(c.get(i), Some('e' | 'E')) && digit(exp) {
                    i = exp;
                    while digit(i) { i += 1; }
                }
                if i > int_end {
                    let x: f64 = c[st..i].iter().collect::<String>().parse().unwrap();
                    if !x.is_finite() {
                        return err(line, col, "float literal too large");
                    }
                    out.push(Token { tok: Tok::Float(x), line, col });
                    continue;
                }
                let mut v: u64 = 0;
                for d in &c[st..i] {
                    v = match v.checked_mul(10).and_then(|v| v.checked_add(*d as u64 - '0' as u64)) {
                        Some(v) => v,
                        None => return err(line, col, "integer literal too large"),
                    };
                }
                out.push(Token { tok: Tok::Int(v), line, col });
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                loop {
                    if i >= c.len() || c[i] == '\n' {
                        return err(line, col, "unterminated string");
                    }
                    match c[i] {
                        '"' => break,
                        '\\' => {
                            i += 1;
                            s.push(match c.get(i) {
                                Some('n') => '\n',
                                Some('r') => '\r',
                                Some('t') => '\t',
                                Some('\\') => '\\',
                                Some('"') => '"',
                                Some(&e) if e != '\n' => {
                                    return err(line, (i - ls + 1) as u32, format!("unknown escape '\\{e}'"))
                                }
                                _ => return err(line, col, "unterminated string"),
                            });
                        }
                        x => s.push(x),
                    }
                    i += 1;
                }
                i += 1;
                out.push(Token { tok: Tok::Str(s), line, col });
            }
            _ if ch.is_ascii_alphabetic() || ch == '_' => {
                let st = i;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                let w: String = c[st..i].iter().collect();
                let tok = match KEYWORDS.iter().find(|k| **k == w) {
                    Some(k) => Tok::Kw(*k),
                    None => Tok::Ident(w),
                };
                out.push(Token { tok, line, col });
            }
            _ => {
                let op = OPS.iter()
                    .find(|o| o.chars().enumerate().all(|(k, oc)| c.get(i + k) == Some(&oc)));
                let Some(op) = op else {
                    return err(line, col, format!("unexpected character '{ch}'"));
                };
                match *op {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth = depth.saturating_sub(1),
                    _ => {}
                }
                i += op.len();
                if *op == ":" && depth > 0 && rest_blank(&c, i) && ends_fn_header(&out, autofix) {
                    // `fn(...):` ending a line inside brackets opens a block, indented from this line.
                    let base = c[ls..].iter().take_while(|&&ch| ch == ' ').count();
                    outer.push((depth, std::mem::replace(&mut indents, vec![base])));
                    depth = 0;
                }
                out.push(Token { tok: Tok::Op(op), line, col });
            }
        }
    }
    let col = (i.saturating_sub(ls) + 1) as u32;
    if !out.is_empty() && out.last().unwrap().tok != Tok::Newline {
        out.push(Token { tok: Tok::Newline, line, col });
    }
    for _ in 1..indents.len() {
        out.push(Token { tok: Tok::Dedent, line, col });
    }
    out.push(Token { tok: Tok::Eof, line, col });
    Ok(out)
}

/// Only spaces or a comment follow `c[i..]` on its line.
fn rest_blank(c: &[char], mut i: usize) -> bool {
    while i < c.len() && matches!(c[i], ' ' | '\t' | '\r') {
        i += 1;
    }
    matches!(c.get(i), None | Some('\n') | Some('#'))
}

/// `toks` ends with `fn(...)` or `fn(...) -> T`; with `autofix`, also a typo of `fn`.
fn ends_fn_header(toks: &[Token], autofix: bool) -> bool {
    let mut bal = 0i32;
    for k in (0..toks.len()).rev() {
        match toks[k].tok {
            Tok::Op(")") if bal == 0 => {
                if k + 1 < toks.len() && toks[k + 1].tok != Tok::Op("->") {
                    return false;
                }
                // Find the matching `(`; it must follow `fn`.
                let mut b = 0;
                for j in (0..k).rev() {
                    match toks[j].tok {
                        Tok::Op(")" | "]" | "}") => b += 1,
                        Tok::Op("(" | "[" | "{") if b > 0 => b -= 1,
                        Tok::Op("(") => return j > 0 && (toks[j - 1].tok == Tok::Kw("fn") || (autofix && fn_typo(toks, j - 1))),
                        _ => {}
                    }
                }
                return false;
            }
            Tok::Op(")" | "]" | "}") => bal += 1,
            Tok::Op("(" | "[" | "{") if bal == 0 => return false,
            Tok::Op("(" | "[" | "{") => bal -= 1,
            _ => {}
        }
    }
    false
}

/// `toks[w]` is a typo of `fn` in a place where `name(...):` cannot be valid: not where a map key can be.
fn fn_typo(toks: &[Token], w: usize) -> bool {
    let Tok::Ident(n) = &toks[w].tok else { return false };
    let mut depth = 0;
    let open = toks[..w].iter().rev().find_map(|t| match t.tok {
        Tok::Op(")" | "]" | "}") => { depth += 1; None }
        Tok::Op(o @ ("(" | "[" | "{")) if depth == 0 => Some(o),
        Tok::Op("(" | "[" | "{") => { depth -= 1; None }
        _ => None,
    });
    (open != Some("{") || toks[w - 1].tok == Tok::Op(":")) && matches!(best_match(n, &["fn"], KW_ALIASES), Match::Fix(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        lex(s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn fn_block() {
        use Tok::*;
        assert_eq!(
            toks("fn main():\n    print(1)\n"),
            vec![Kw("fn"), Ident("main".into()), Op("("), Op(")"), Op(":"), Newline, Indent,
                 Ident("print".into()), Op("("), Int(1), Op(")"), Newline, Dedent, Eof]
        );
    }

    #[test]
    fn brackets_ignore_newlines() {
        use Tok::*;
        assert_eq!(
            toks("x = [1,\n  2]\n"),
            vec![Ident("x".into()), Op("="), Op("["), Int(1), Op(","), Int(2), Op("]"), Newline, Eof]
        );
    }

    #[test]
    fn braces_ignore_newlines() {
        use Tok::*;
        assert_eq!(
            toks("m = {1:\n  2}\n"),
            vec![Ident("m".into()), Op("="), Op("{"), Int(1), Op(":"), Int(2), Op("}"), Newline, Eof]
        );
    }

    #[test]
    fn fn_block_inside_brackets() {
        use Tok::*;
        assert_eq!(
            toks("f(fn(x: int) -> list[int]:\n    g(x)\n)\n"),
            vec![Ident("f".into()), Op("("), Kw("fn"), Op("("), Ident("x".into()), Op(":"), Ident("int".into()), Op(")"),
                 Op("->"), Ident("list".into()), Op("["), Ident("int".into()), Op("]"), Op(":"), Newline, Indent,
                 Ident("g".into()), Op("("), Ident("x".into()), Op(")"), Newline, Dedent, Op(")"), Newline, Eof]
        );
        // a map literal's `:` at a line end, and a same-line closure body, stay inside the brackets
        assert_eq!(toks("f({1:\n 2})\n").iter().filter(|t| **t == Newline).count(), 1);
        assert_eq!(toks("f(fn(): g(),\n  1)\n").iter().filter(|t| **t == Newline).count(), 1);
    }

    #[test]
    fn tab_error() {
        assert!(lex("if a:\n\tb\n").unwrap_err().msg.contains("tabs are not allowed"));
        let e = lex("if a:\n  \t b\n").unwrap_err();
        assert_eq!((e.line, e.col), (2, 3));
        // blank and comment-only lines may hold anything
        assert_eq!(toks("if a:\n\t\n    b\n \t # c\n\t\r\n    c\n\t"), toks("if a:\n    b\n    c\n"));
    }

    #[test]
    fn inconsistent_dedent() {
        let e = lex("if a:\n    b\n  c\n").unwrap_err();
        assert!(e.msg.contains("inconsistent indentation"));
        assert_eq!(e.line, 3);
    }

    #[test]
    fn strings_and_comments() {
        use Tok::*;
        assert_eq!(toks("\"a\\nb\""), vec![Str("a\nb".into()), Newline, Eof]);
        assert_eq!(toks("\"a\\r\\n\""), vec![Str("a\r\n".into()), Newline, Eof]);
        assert_eq!(toks("# c\n\nx\n"), vec![Ident("x".into()), Newline, Eof]);
        assert!(lex("\"a\\q\"").is_err());
        assert_eq!(lex("\"abc").unwrap_err().msg, "unterminated string");
    }

    #[test]
    fn ops_and_ints() {
        use Tok::*;
        assert_eq!(
            toks("a..b->c==d!=e<=f+=1"),
            vec![Ident("a".into()), Op(".."), Ident("b".into()), Op("->"), Ident("c".into()),
                 Op("=="), Ident("d".into()), Op("!="), Ident("e".into()), Op("<="),
                 Ident("f".into()), Op("+="), Int(1), Newline, Eof]
        );
        assert_eq!(toks("int!")[1], Op("!"));
        assert_eq!(lex("$").unwrap_err().msg, "unexpected character '$'");
        assert_eq!(toks("18446744073709551615")[0], Int(u64::MAX));
        assert_eq!(lex("18446744073709551616").unwrap_err().msg, "integer literal too large");
    }

    #[test]
    fn floats() {
        use Tok::*;
        assert_eq!(toks("1.5"), vec![Float(1.5), Newline, Eof]);
        assert_eq!(toks("3.to_float"), vec![Int(3), Op("."), Ident("to_float".into()), Newline, Eof]);
        assert_eq!(toks("1..2"), vec![Int(1), Op(".."), Int(2), Newline, Eof]);
        assert_eq!(toks(".5"), vec![Op("."), Int(5), Newline, Eof]);
        assert_eq!(toks("1."), vec![Int(1), Op("."), Newline, Eof]);
        for (s, x) in [("1e5", 1e5), ("2.5e-3", 2.5e-3), ("1E+3", 1e3), ("0e0", 0.0), ("1e-999", 0.0)] {
            assert_eq!(toks(s), vec![Float(x), Newline, Eof], "{s}");
        }
        assert_eq!(toks("1e"), vec![Int(1), Ident("e".into()), Newline, Eof]);
        assert_eq!(toks("1.5e+x")[..3], [Float(1.5), Ident("e".into()), Op("+")]);
        assert_eq!(toks("1.e5"), vec![Int(1), Op("."), Ident("e5".into()), Newline, Eof]);
        assert_eq!(toks("0..1e1"), vec![Int(0), Op(".."), Float(10.0), Newline, Eof]);
        assert_eq!(lex("1e309").unwrap_err().msg, "float literal too large");
    }

    #[test]
    fn multi_dedent_and_eof_without_newline() {
        use Tok::*;
        assert_eq!(
            toks("a:\n  b:\n    c"),
            vec![Ident("a".into()), Op(":"), Newline, Indent, Ident("b".into()), Op(":"), Newline,
                 Indent, Ident("c".into()), Newline, Dedent, Dedent, Eof]
        );
    }
}
