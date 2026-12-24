//! Typo distance, foreign-language alias mapping, diagnostic suggestions, and `use autofix`.
use std::collections::{BTreeSet, BinaryHeap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub file: usize,
    pub line: u32,
    pub col: u32,
    pub from: String,
    pub to: String,
    pub place: Place,
}

/// Where the word of a `Fix` is, seen from its `line` and `col`; the AST keeps no position for every name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Here,
    /// After a `.` of the expression that starts there.
    Member,
    /// The `name:` before the value that starts there.
    Field,
    /// A type written in the statement or declaration that starts there.
    Type,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    Exact,
    Fix(String),
    /// A single best match that may mean something else: only suggested, never a fix.
    Suggest(String),
    Tie(Vec<String>),
    None,
}

pub const KW_ALIASES: &[(&str, &str)] = &[
    ("def", "fn"),
    ("func", "fn"),
    ("function", "fn"),
    ("fun", "fn"),
    ("switch", "match"),
    ("elseif", "elif"),
    ("elsif", "elif"),
    ("const", "let"),
    ("val", "let"),
    ("mut", "var"),
    ("import", "use"),
    ("include", "use"),
    ("require", "use"),
    ("class", "struct"),
    ("record", "struct"),
    ("ret", "return"),
];

pub const EXPR_ALIASES: &[(&str, &str)] = &[
    ("null", "none"),
    ("nil", "none"),
    ("None", "none"),
    ("nullptr", "none"),
    ("True", "true"),
    ("False", "false"),
];

pub const BUILTIN_FN_ALIASES: &[(&str, &str)] = &[
    ("println", "print"),
    ("printf", "print"),
    ("echo", "print"),
];

/// Built-in functions of other languages that are something else than a function here: (name, what to write).
pub const CALL_HINTS: &[(&str, &str)] = &[
    ("len", "'x.len()'"),
    ("str", "'x.to_str()'"),
    ("int", "'x.to_int()'"),
    ("input", "'io.read_line()', with 'use io' at the top"),
    ("range", "'for i in 0..n'"),
    ("float", "'x.to_float()'"),
    ("sorted", "'xs.sort()', which sorts the list itself"),
    ("sum", "'xs.sum()'"),
    ("reversed", "'xs.reverse()', which turns the list itself around"),
    ("math.log", "'math.ln(x)' or 'math.log10(x)'"),
    ("math.log2", "'math.ln(x) / math.ln(2.0)'"),
    ("math.abs", "'abs(x)'"),
    ("math.fabs", "'abs(x)'"),
    ("math.min", "'min(a, b)'"),
    ("math.max", "'max(a, b)'"),
    ("math.trunc", "'x.to_int()'"),
];

/// The same for methods of `str`, `list` and `map`.
pub const METHOD_HINTS: &[(&str, &str)] = &[
    ("concat", "'xs + ys' for a new list, or 'xs.extend(ys)'"),
    ("items", "'for k in m:' and 'm[k]'"),
    ("entries", "'for k in m:' and 'm[k]'"),
    ("is_empty", "'x.len() == 0'"),
    ("isEmpty", "'x.len() == 0'"),
];

pub const TYPE_ALIASES: &[(&str, &str)] = &[
    ("string", "str"),
    ("String", "str"),
    ("Str", "str"),
    ("integer", "int"),
    ("i64", "int"),
    ("i32", "int"),
    ("Int", "int"),
    ("number", "int"),
    ("f64", "float"),
    ("f32", "float"),
    ("double", "float"),
    ("Float", "float"),
    ("boolean", "bool"),
    ("Boolean", "bool"),
    ("Bool", "bool"),
    ("Thread", "thread"),
    ("Error", "error"),
    ("err", "error"),
];

pub const GENERIC_TYPE_ALIASES: &[(&str, &str)] = &[
    ("vec", "list"),
    ("Vec", "list"),
    ("array", "list"),
    ("Array", "list"),
    ("List", "list"),
    ("dict", "map"),
    ("Dict", "map"),
    ("HashMap", "map"),
    ("Map", "map"),
    ("chan", "channel"),
    ("Chan", "channel"),
    ("Channel", "channel"),
];

pub const METHOD_ALIASES: &[(&str, &str)] = &[
    ("length", "len"),
    ("size", "len"),
    ("count", "len"),
    ("append", "push"),
    ("add", "push"),
    ("to_string", "to_str"),
    ("to_s", "to_str"),
    ("str", "to_str"),
    ("includes", "contains"),
    ("has", "contains"),
    ("has_key", "contains"),
    ("index_of", "find"),
    ("indexOf", "find"),
    ("index", "find"),
    ("delete", "remove"),
    ("del", "remove"),
    ("erase", "remove"),
    ("substr", "slice"),
    ("substring", "slice"),
    ("parse_int", "to_int"),
    ("to_i", "to_int"),
    ("to_f", "to_float"),
    ("parse_float", "to_float"),
    ("strip", "trim"),
    ("startswith", "starts_with"),
    ("startsWith", "starts_with"),
    ("has_prefix", "starts_with"),
    ("endswith", "ends_with"),
    ("endsWith", "ends_with"),
    ("has_suffix", "ends_with"),
    ("to_upper", "upper"),
    ("toUpperCase", "upper"),
    ("uppercase", "upper"),
    ("to_lower", "lower"),
    ("toLowerCase", "lower"),
    ("lowercase", "lower"),
    ("replace_all", "replace"),
    ("replaceAll", "replace"),
    ("push_all", "extend"),
    ("add_all", "extend"),
    ("addAll", "extend"),
    ("append_all", "extend"),
    ("extend_from_slice", "extend"),
];

/// Words that have a meaning of their own in other languages (`a xor b`, `xs.top()`, `eprintln(x)`; `substr` takes a
/// length, not an end; `sorted` makes a new list, `lstrip` trims one end, `isupper` asks), and undeclared functions that
/// look like `print`: what they are close to is never a fix.
const OTHER_MEANING: &[&str] = &[
    "xor", "nor", "nand", "band", "bor", "bnot", // operators
    "splice", "substr", "Substring", "top", "rfind", "clone", "cloned", "closed", "check", "weight", "right", "set", "index", "clean", "expand", "round", "amount", "value", "num", "sub", // methods
    "sorted", "reversed", "reserve", "lstrip", "rstrip", "ltrim", "rtrim", "triml", "trimr", "sorted_by", "sortedBy", "revert", "isupper", "islower", "is_upper", "is_lower", "isUpperCase", "isLowerCase",
    "eprint", "eprintln", "sprint", "sprintf", "perror", "paint", "point", "front", "prime", "min", "max", "abs", "sum", // functions
    "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "sind", "cosd", "tand", "sec", "csc", "cot", "sign", "sqr", "cbrt", "log1p", "expm1", // of math
    "catch", "retry", // statements
];

/// Optimal String Alignment (Damerau-Levenshtein) distance over Unicode characters:
/// insert, delete, substitute, or swap two adjacent characters each cost `1`.
pub fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[n][m]
}

/// Allowed edit distance by word length: 0 for 0..=1 chars, 1 for 2..=4, 2 for 5+.
pub fn max_dist(word: &str) -> usize {
    match word.chars().count() {
        0..=1 => 0,
        2..=4 => 1,
        _ => 2,
    }
}

/// `a` is `b` with two neighbouring letters swapped.
pub fn swapped(a: &str, b: &str) -> bool {
    let letters = |s: &str| s.chars().collect::<BinaryHeap<_>>().into_sorted_vec();
    distance(a, b) == 1 && letters(a) == letters(b)
}

/// Best match for `word` among `candidates` (plus active `aliases` whose canonical is in `candidates`). It is a
/// `Fix` only if the word can hardly mean anything else.
pub fn best_match(word: &str, candidates: &[&str], aliases: &[(&str, &str)]) -> Match {
    if candidates.contains(&word) {
        return Match::Exact;
    }
    let exact_alias: BTreeSet<String> = aliases
        .iter()
        .filter(|&&(a, target)| a == word && candidates.contains(&target))
        .map(|&(_, target)| target.to_string())
        .collect();
    let other = |w: &str| OTHER_MEANING.contains(&w);
    if exact_alias.len() == 1 {
        let to = exact_alias.into_iter().next().unwrap();
        return if other(word) { Match::Suggest(to) } else { Match::Fix(to) };
    }
    if exact_alias.len() > 1 {
        return Match::Tie(exact_alias.into_iter().collect());
    }

    let lim = max_dist(word);
    if lim == 0 {
        return Match::None;
    }

    // An alias of something that does not fit here (`to_i` on an int), or a function of `CALL_HINTS`, is no typo.
    let foreign = other(word) || aliases.iter().any(|a| a.0 == word) || CALL_HINTS.iter().any(|h| h.0 == word);
    let safe = |probe: &str, target: &str, d: usize| {
        let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
        // `one`, `tree` or `value` may be a forgotten variable, so a literal must have two neighbours swapped.
        !foreign && (probe == target || !other(probe)) && d <= max_dist(probe) && digits(word) == digits(probe)
            && (swapped(word, probe) || !["true", "false", "none"].contains(&target))
    };

    let mut best_d = usize::MAX;
    let mut sure = false;
    let mut best: BTreeSet<String> = BTreeSet::new();
    let mut consider = |probe: &str, target: &str| {
        let d = distance(word, probe);
        if d <= lim {
            if d < best_d {
                best_d = d;
                best.clear();
                sure = false;
            }
            if d == best_d {
                best.insert(target.to_string());
                sure |= safe(probe, target, d);
            }
        }
    };

    for &c in candidates {
        consider(c, c);
    }
    for &(alias, target) in aliases {
        if alias.chars().count() >= 2 && candidates.contains(&target) {
            consider(alias, target);
        }
    }

    match best.len() {
        0 => Match::None,
        1 if sure => Match::Fix(best.into_iter().next().unwrap()),
        1 => Match::Suggest(best.into_iter().next().unwrap()),
        _ => Match::Tie(best.into_iter().collect()),
    }
}

pub fn format_options(opts: &[String]) -> String {
    match opts.len() {
        0 => String::new(),
        1 => format!("'{}'", opts[0]),
        _ => {
            let head: Vec<String> = opts[..opts.len() - 1].iter().map(|s| format!("'{s}'")).collect();
            format!("{} or '{}'", head.join(", "), opts[opts.len() - 1])
        }
    }
}

pub fn suggest_suffix(m: &Match) -> String {
    match m {
        Match::Fix(s) | Match::Suggest(s) => format!(" (did you mean '{s}'?)"),
        Match::Tie(opts) => format!(" (did you mean {}?)", format_options(opts)),
        Match::Exact | Match::None => String::new(),
    }
}

/// `suggest_suffix` for an error that is not about `word` itself.
pub fn suggest_instead(m: &Match, word: &str) -> String {
    suggest_suffix(m).replace("?)", &format!(" instead of '{word}'?)"))
}

pub fn tie_error(word: &str, opts: &[String]) -> String {
    format!("ambiguous typo '{word}': could be {}", format_options(opts))
}

/// Whether `src` begins with `use autofix` in its top `use` header (before declarations). A typo of `use` on
/// an earlier line (`import fs`) does not end the header: no declaration is just two words.
pub fn has_use_autofix(src: &str) -> bool {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    for line in src.lines() {
        let head = line.split('#').next().unwrap_or("").trim();
        if head.is_empty() {
            continue;
        }
        let words: Vec<&str> = head.split_whitespace().collect();
        if words == ["use", "autofix"] {
            return true;
        }
        if words[0] != "use" && (words.len() != 2 || !matches!(best_match(words[0], &["use"], KW_ALIASES), Match::Fix(_))) {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osa_distances() {
        assert_eq!(distance("match", "match"), 0);
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("reutrn", "return"), 1);
        assert_eq!(distance("pritn", "print"), 1);
        assert_eq!(distance("fi", "if"), 1);
        assert_eq!(distance("swich", "switch"), 1);
        assert_eq!(distance("wihle", "while"), 1);
        assert_eq!(distance("whlie", "while"), 1);
        assert_eq!(distance("cont", "count"), 1);
        assert_eq!(distance("abc", "xyz"), 3);
        assert_eq!(distance("zażółć", "zazółc"), 2);
    }

    #[test]
    fn length_thresholds() {
        assert_eq!(max_dist(""), 0);
        assert_eq!(max_dist("y"), 0);
        assert_eq!(max_dist("fi"), 1);
        assert_eq!(max_dist("for"), 1);
        assert_eq!(max_dist("true"), 1);
        assert_eq!(max_dist("whlie"), 2);
        assert_eq!(max_dist("switch"), 2);
    }

    #[test]
    fn matches_and_aliases() {
        let kws = crate::lexer::KEYWORDS;
        assert_eq!(best_match("match", kws, KW_ALIASES), Match::Exact);
        assert_eq!(best_match("y", &["x", "z"], &[]), Match::None);
        assert_eq!(best_match("switch", kws, KW_ALIASES), Match::Fix("match".into()));
        assert_eq!(best_match("swich", kws, KW_ALIASES), Match::Fix("match".into()));
        assert_eq!(best_match("def", kws, KW_ALIASES), Match::Fix("fn".into()));
        assert_eq!(best_match("func", kws, KW_ALIASES), Match::Fix("fn".into()));
        assert_eq!(best_match("fucn", kws, KW_ALIASES), Match::Fix("fn".into()));
        assert_eq!(best_match("elseif", kws, KW_ALIASES), Match::Fix("elif".into()));
        assert_eq!(best_match("const", kws, KW_ALIASES), Match::Fix("let".into()));
        assert_eq!(best_match("mut", kws, KW_ALIASES), Match::Fix("var".into()));
        assert_eq!(best_match("class", kws, KW_ALIASES), Match::Fix("struct".into()));
        assert_eq!(best_match("ret", kws, KW_ALIASES), Match::Fix("return".into()));

        // Context filtering: alias must not fire when canonical is not in candidates
        assert_eq!(best_match("def", &["let", "var"], KW_ALIASES), Match::None);
        assert_eq!(best_match("switch", &["let", "var"], KW_ALIASES), Match::None);

        // Expression literals
        let expr_cands = &["count", "true", "false", "none"];
        assert_eq!(best_match("null", expr_cands, EXPR_ALIASES), Match::Fix("none".into()));
        assert_eq!(best_match("nil", expr_cands, EXPR_ALIASES), Match::Fix("none".into()));
        assert_eq!(best_match("nul", expr_cands, EXPR_ALIASES), Match::Suggest("none".into()));
        assert_eq!(best_match("True", expr_cands, EXPR_ALIASES), Match::Fix("true".into()));
        assert_eq!(best_match("False", expr_cands, EXPR_ALIASES), Match::Fix("false".into()));

        // Closest distance beats farther distance
        assert_eq!(best_match("cat", &["cats", "chart"], &[]), Match::Fix("cats".into()));

        // Genuine tie is sorted and reported
        assert_eq!(
            best_match("count3", &["count2", "count1"], &[]),
            Match::Tie(vec!["count1".into(), "count2".into()])
        );
    }

    #[test]
    fn common_keyword_typos_have_unique_fixes_in_context() {
        let top_kws = &["fn", "struct", "enum", "use"];
        for (typo, want) in [("nf", "fn"), ("def", "fn"), ("func", "fn"), ("class", "struct"), ("strcut", "struct"), ("enmu", "enum"), ("import", "use")] {
            assert_eq!(best_match(typo, top_kws, KW_ALIASES), Match::Fix(want.into()), "top {typo}");
        }
        let stmt_kws = &["let", "var", "if", "elif", "else", "while", "for", "match", "return", "break", "continue"];
        for (typo, want) in [
            ("lte", "let"), ("vra", "var"), ("const", "let"), ("mut", "var"),
            ("fi", "if"), ("eliff", "elif"), ("elseif", "elif"), ("esle", "else"),
            ("whlie", "while"), ("fro", "for"), ("swich", "match"), ("switch", "match"),
            ("reutrn", "return"), ("ret", "return"), ("braek", "break"), ("contineu", "continue"),
        ] {
            assert_eq!(best_match(typo, stmt_kws, KW_ALIASES), Match::Fix(want.into()), "stmt {typo}");
        }
        let expr_kws = &["true", "false", "none", "try", "not", "fn"];
        for (typo, want) in [
            ("ture", "true"), ("flase", "false"), ("nnoe", "none"), ("True", "true"), ("False", "false"),
            ("null", "none"), ("nil", "none"), ("tyr", "try"), ("nto", "not"),
        ] {
            let mut aliases = Vec::from(KW_ALIASES);
            aliases.extend_from_slice(EXPR_ALIASES);
            assert_eq!(best_match(typo, expr_kws, &aliases), Match::Fix(want.into()), "expr {typo}");
        }
        assert_eq!(best_match("ni", &["in"], &[]), Match::Fix("in".into()));
        assert_eq!(best_match("adn", &["and", "or"], &[]), Match::Fix("and".into()));
        assert_eq!(best_match("ro", &["and", "or"], &[]), Match::Fix("or".into()));
        assert_eq!(best_match("waek", &["weak"], &[]), Match::Fix("weak".into()));
        assert_eq!(best_match("smoe", &["some", "none", "ok", "err"], &[]), Match::Fix("some".into()));
    }

    /// What could mean something else is suggested, not fixed.
    #[test]
    fn unsafe_matches_are_only_suggested() {
        let suggests = |w: &str, c: &[&str], a: &[(&str, &str)], to: &str| assert_eq!(best_match(w, c, a), Match::Suggest(to.into()), "{w}");
        // digits differ, or the word is too short for that many edits
        for (w, to) in [("price2", "price"), ("price2", "price1"), ("price", "price1"), ("jj", "j"), ("treee", "tr1ee"), ("abcde", "abc")] {
            suggests(w, &[to], &[], to);
        }
        assert_eq!(best_match("pirce1", &["price1"], &[]), Match::Fix("price1".into()));
        assert_eq!(best_match("price3", &["price1", "price2"], &[]), Match::Tie(vec!["price1".into(), "price2".into()]));
        // literals: only two swapped neighbours
        let lits = &["true", "false", "none"];
        for (w, to) in [("tree", "true"), ("tru", "true"), ("value", "false"), ("one", "none"), ("node", "none"), ("nonce", "none"), ("nail", "none")] {
            suggests(w, lits, EXPR_ALIASES, to);
        }
        for (w, to) in [("treu", "true"), ("Ture", "true"), ("flase", "false"), ("nnoe", "none"), ("nlul", "none")] {
            assert_eq!(best_match(w, lits, EXPR_ALIASES), Match::Fix(to.into()), "{w}");
        }
        // other meanings, also of the alias a word is close to
        for w in ["xor", "bor"] { suggests(w, &["and", "or"], &[], "or"); }
        suggests("nand", &["and", "or"], &[], "and");
        suggests("top", &["len", "pop", "push"], METHOD_ALIASES, "pop");
        for w in ["splice", "substr", "subtsr"] { suggests(w, &["len", "slice"], METHOD_ALIASES, "slice"); }
        suggests("eprintln", &["print"], BUILTIN_FN_ALIASES, "print");
        for w in ["len", "input"] { suggests(w, &["lens", "inputs"], &[], &format!("{w}s")); }
        // but a declared `sum` is just a name
        assert_eq!(best_match("smu", &["sum"], &[]), Match::Fix("sum".into()));
        // `to_f` is known, but a str has no `to_float`
        suggests("to_f", &["split", "to_int"], METHOD_ALIASES, "to_int");
        assert_eq!(best_match("to_s", &["to_float", "to_str"], METHOD_ALIASES), Match::Fix("to_str".into()));
    }

    #[test]
    fn diagnostic_formatting() {
        assert_eq!(format_options(&["a".into()]), "'a'");
        assert_eq!(format_options(&["a".into(), "b".into()]), "'a' or 'b'");
        assert_eq!(format_options(&["a".into(), "b".into(), "c".into()]), "'a', 'b' or 'c'");
        assert_eq!(suggest_suffix(&Match::None), "");
        assert_eq!(suggest_suffix(&Match::Fix("count".into())), " (did you mean 'count'?)");
        assert_eq!(
            suggest_suffix(&Match::Tie(vec!["a".into(), "b".into()])),
            " (did you mean 'a' or 'b'?)"
        );
        assert_eq!(suggest_instead(&Match::Suggest("match".into()), "swich"), " (did you mean 'match' instead of 'swich'?)");
        assert_eq!(suggest_instead(&Match::None, "swich"), "");
        assert_eq!(
            tie_error("x", &["a".into(), "b".into()]),
            "ambiguous typo 'x': could be 'a' or 'b'"
        );
    }

    #[test]
    fn autofix_directive_detection() {
        assert!(has_use_autofix("use autofix\nfn main():\n    print(1)\n"));
        assert!(has_use_autofix("\u{feff}# note\r\n\r\nuse fs\r\nuse autofix\r\nfn main():\n    print(1)\n"));
        assert!(has_use_autofix("import fs\nues io\nuse autofix\n"));
        assert!(!has_use_autofix("import autofix\nfn main():\n    print(1)\n"));
        assert!(!has_use_autofix("fn main():\n    print(1)\n"));
        assert!(!has_use_autofix("# use autofix\nfn main():\n    print(1)\n"));
        assert!(!has_use_autofix("fn main():\n    use autofix\n"));
        assert!(!has_use_autofix("use autofix_other\nfn main():\n    print(1)\n"));
    }
}
