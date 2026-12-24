use crate::autofix::{best_match, Match, KW_ALIASES};
use crate::error::{err, CompileError};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(u64),
    Float(f64),
    Str(String),
    /// A text piece of `f"..."`: the first one, or the one after a `}`. With `true` a `{`, an expression and a `}` follow.
    FStr(String, bool),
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
    let mut braces: Vec<Brace> = vec![]; // open `{` of f-strings, innermost last
    let unclosed = |b: &Brace| err(b.line, b.col, "missing `}` (the part of an f-string from `{` to `}` stands on one line)");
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
                if let Some(b) = braces.last() {
                    return unclosed(b);
                }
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
                let s = match text(&c, &mut i, (line, ls, col), false) {
                    Err(e) if e.msg == UNTERMINATED && !braces.is_empty() => return unclosed(braces.last().unwrap()),
                    s => s?.0,
                };
                out.push(Token { tok: Tok::Str(s), line, col });
            }
            _ if ch.is_ascii_alphabetic() || ch == '_' => {
                let st = i;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                let w: String = c[st..i].iter().collect();
                if c.get(i) == Some(&'"') && w == "F" {
                    return err(line, col, "unknown name 'F' (did you mean f\"...\"?)");
                }
                if c.get(i) == Some(&'"') && w == "f" {
                    i += 1;
                    let (s, more) = text(&c, &mut i, (line, ls, col), true)?;
                    out.push(Token { tok: Tok::FStr(s, more), line, col });
                    if more {
                        open_brace(&mut out, &mut braces, &mut depth, (line, (i - ls) as u32, col));
                    }
                    continue;
                }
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
                    let hint = match ch {
                        '$' if c.get(i + 1) == Some(&'"') => " (did you mean f\"...\"?)",
                        '\\' if !braces.is_empty() => " (quotes between { and } need no '\\')",
                        _ => "",
                    };
                    return err(line, col, format!("unexpected character '{ch}'{hint}"));
                };
                if let Some(Brace { inner, depth: before, start, .. }) = braces.last_mut() {
                    match *op {
                        "(" | "[" | "{" => inner.push(op),
                        ")" | "]" if inner.last().is_some_and(|o| *o != "{") => { inner.pop(); }
                        "}" if inner.last() == Some(&"{") => { inner.pop(); }
                        "}" => { // ends the part of the f-string, also after an open `(`, which is the parser's error
                            let start = *start;
                            (depth, i) = (*before, i + 1);
                            braces.pop();
                            out.push(Token { tok: Tok::Op(op), line, col });
                            let (s, more) = text(&c, &mut i, (line, ls, start), true)?;
                            out.push(Token { tok: Tok::FStr(s, more), line, col: col + 1 });
                            if more {
                                open_brace(&mut out, &mut braces, &mut depth, (line, (i - ls) as u32, start));
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                match *op {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth = depth.saturating_sub(1),
                    _ => {}
                }
                i += op.len();
                if *op == ":" && depth > 0 && braces.is_empty() && rest_blank(&c, i) && ends_fn_header(&out, autofix) {
                    // `fn(...):` ending a line inside brackets opens a block, indented from this line.
                    let base = c[ls..].iter().take_while(|&&ch| ch == ' ').count();
                    outer.push((depth, std::mem::replace(&mut indents, vec![base])));
                    depth = 0;
                }
                out.push(Token { tok: Tok::Op(op), line, col });
            }
        }
    }
    if let Some(b) = braces.last() {
        return unclosed(b);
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

const UNTERMINATED: &str = "unterminated string";

/// The text of a string from `c[i]` on, up to its closing `"` or, in an f-string, up to a `{`, and whether that was a `{`;
/// `i` is behind it afterwards. `ls`: index where the line starts; `line`, `col`: where the string starts.
fn text(c: &[char], i: &mut usize, (line, ls, col): (u32, usize, u32), fstr: bool) -> Result<(String, bool), CompileError> {
    let mut s = String::new();
    loop {
        let Some(&ch) = c.get(*i).filter(|ch| **ch != '\n') else { return err(line, col, UNTERMINATED) };
        *i += 1;
        match ch {
            '"' => return Ok((s, false)),
            '{' | '}' if fstr && c.get(*i) == Some(&ch) => {
                *i += 1;
                s.push(ch);
            }
            '{' if fstr => return Ok((s, true)),
            '}' if fstr => return err(line, (*i - ls) as u32, "a single `}` in an f-string (write `}}` for a brace)"),
            '\\' => {
                s.push(match c.get(*i) {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some('\\') => '\\',
                    Some('"') => '"',
                    Some(&e) if e != '\n' => return err(line, (*i - ls + 1) as u32, format!("unknown escape '\\{e}'")),
                    _ => return err(line, col, UNTERMINATED),
                });
                *i += 1;
            }
            x => s.push(x),
        }
    }
}

/// An open `{` of an f-string.
struct Brace {
    /// The brackets open inside it.
    inner: Vec<&'static str>,
    /// The bracket depth around it.
    depth: u32,
    line: u32,
    col: u32,
    /// The column of the f-string.
    start: u32,
}

fn open_brace(out: &mut Vec<Token>, braces: &mut Vec<Brace>, depth: &mut u32, (line, col, start): (u32, u32, u32)) {
    out.push(Token { tok: Tok::Op("{"), line, col });
    braces.push(Brace { inner: vec![], depth: *depth, line, col, start });
    *depth += 1;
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
    fn fstrings() {
        use Tok::*;
        let id = |s: &str| Ident(s.into());
        let all = lex("a = f\"ż{x}{{{m[\"}\"]}\"\n").unwrap();
        let at: Vec<_> = all.iter().map(|t| (t.tok.clone(), t.col)).collect();
        assert_eq!(at, vec![
            (id("a"), 1), (Op("="), 3), (FStr("ż".into(), true), 5), (Op("{"), 8), (id("x"), 9), (Op("}"), 10), (FStr("{".into(), true), 11),
            (Op("{"), 13), (id("m"), 14), (Op("["), 15), (Str("}".into()), 16), (Op("]"), 19), (Op("}"), 20), (FStr("".into(), false), 21),
            (Newline, 22), (Eof, 1),
        ]);
        assert_eq!(toks("f\"a\""), vec![FStr("a".into(), false), Newline, Eof]);
        // only right before the quote, and only a small f
        assert_eq!(toks("f \"a\""), vec![id("f"), Str("a".into()), Newline, Eof]);
        assert_eq!(toks("ff\"a\""), vec![id("ff"), Str("a".into()), Newline, Eof]);
        // the braces count as brackets, and those inside close first
        assert_eq!(toks("(f\"{ {1: 2} }{ f\"{y}\" }\"\n)").iter().filter(|t| **t == Newline).count(), 1);
        for (src, col, msg) in [
            ("f\"{x", 3, "missing `}`"), ("f\"{x\"", 3, "missing `}`"), ("f\"{x\n}\"", 3, "missing `}`"), ("f\"{x}a", 1, "unterminated"),
            ("f\"a}\"", 4, "a single `}`"), ("f\"{x}}\"", 6, "a single `}`"), ("f\"{x}\\q\"", 7, "unknown escape"), ("F\"a\"", 1, "did you mean f"),
        ] {
            let e = lex(src).unwrap_err();
            assert!(e.msg.contains(msg) && e.col == col, "{src}: {e:?}");
        }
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
