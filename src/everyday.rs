//! Runtime of the everyday `str` and `list` methods: changing case, trimming, replacing, comparing, text to float, sorting.
use crate::ir::{BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, count_loop, data, k, load, lp, panic_if, str_new};
use crate::x86::Cond;

/// Letters of U+0000..U+017F as `rt_str_upper` / `rt_str_lower` map them, one u32 each; a letter whose other form is
/// longer, outside this range or does not map back stays as it is.
fn case_table(upper: bool) -> Vec<u8> {
    let one = |mut cs: Box<dyn Iterator<Item = char>>| cs.next().filter(|c| cs.next().is_none() && *c < '\u{180}');
    let up = |c: char| one(Box::new(c.to_uppercase()));
    let low = |c: char| one(Box::new(c.to_lowercase()));
    ('\0'..'\u{180}')
        .map(|c| {
            let to = if upper { up(c).filter(|u| low(*u) == Some(c)) } else { low(c).filter(|l| up(*l) == Some(c)) };
            to.unwrap_or(c)
        })
        .flat_map(|c| (c as u32).to_le_bytes())
        .collect()
}

/// `name(s)` -> new str of the same length with every letter mapped through rodata `table`. Only the characters
/// U+00C0..U+017F are mapped besides ASCII: two bytes, the first 0xC3..=0xC5. All other bytes are copied.
fn str_case(name: &str, table: &str) -> Func {
    let mut f = FnBuilder::new(name, 1);
    let s = f.param(0);
    let (n, table) = (load(&mut f, s, 16), data(&mut f, table));
    let r = str_new(&mut f, n);
    let mapped = |f: &mut FnBuilder, c: V| {
        let (two, m) = (k(f, 2), f.vreg());
        let off = bin(f, BinOp::Shl, c, two);
        let p = bin(f, BinOp::Add, table, off);
        f.push(Load32(m, p, 0));
        m
    };
    let (i, one, c, d, c80) = (k(&mut f, 0), k(&mut f, 1), f.vreg(), f.vreg(), k(&mut f, 0x80));
    let (head, body, lead, second, pair, single, ascii, step, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let more = cmp(&mut f, Cond::L, i, n);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let (from, to) = (bin(&mut f, BinOp::Add, s, i), bin(&mut f, BinOp::Add, r, i));
    f.push(Load8(c, from, 24));
    f.push(Store8(to, 24, c));
    let (c3, c5) = (k(&mut f, 0xC3), k(&mut f, 0xC5));
    let (ge, le) = (cmp(&mut f, Cond::Ge, c, c3), cmp(&mut f, Cond::Le, c, c5));
    let is_lead = bin(&mut f, BinOp::And, ge, le);
    f.push(Branch(is_lead, lead, single));
    f.switch_to(lead);
    let next = bin(&mut f, BinOp::Add, i, one);
    let more = cmp(&mut f, Cond::L, next, n);
    f.push(Branch(more, second, step));
    f.switch_to(second);
    f.push(Load8(d, from, 25));
    let top = k(&mut f, 0xC0);
    let high = bin(&mut f, BinOp::And, d, top);
    let cont = cmp(&mut f, Cond::E, high, c80);
    f.push(Branch(cont, pair, step));
    f.switch_to(pair); // 110xxxyy 10yyyyyy
    let (low5, low6, six) = (k(&mut f, 0x1F), k(&mut f, 0x3F), k(&mut f, 6));
    let (hi, lo) = (bin(&mut f, BinOp::And, c, low5), bin(&mut f, BinOp::And, d, low6));
    let hi = bin(&mut f, BinOp::Shl, hi, six);
    let cp = bin(&mut f, BinOp::Or, hi, lo);
    let m = mapped(&mut f, cp);
    let (hi, lo) = (bin(&mut f, BinOp::Shr, m, six), bin(&mut f, BinOp::And, m, low6));
    let (b1, b2) = (bin(&mut f, BinOp::Or, hi, top), bin(&mut f, BinOp::Or, lo, c80));
    f.push(Store8(to, 24, b1));
    f.push(Store8(to, 25, b2));
    f.push(Copy(i, next));
    f.push(Jump(step));
    f.switch_to(single);
    let small = cmp(&mut f, Cond::L, c, c80);
    f.push(Branch(small, ascii, step));
    f.switch_to(ascii);
    let m = mapped(&mut f, c);
    f.push(Store8(to, 24, m));
    f.push(Jump(step));
    f.switch_to(step);
    f.push(Bin(BinOp::Add, i, i, one));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_trim(s) -> new str without the spaces, tabs, line ends (and vertical tabs, form feeds) at both ends.
fn rt_str_trim() -> Func {
    let mut f = FnBuilder::new("rt_str_trim", 1);
    let s = f.param(0);
    let (a, b, zero, one) = (k(&mut f, 0), load(&mut f, s, 16), k(&mut f, 0), k(&mut f, 1));
    for front in [true, false] {
        let (head, look, skip, done) = (f.block(), f.block(), f.block(), f.block());
        f.push(Jump(head));
        f.switch_to(head);
        let more = cmp(&mut f, Cond::L, a, b);
        f.push(Branch(more, look, done));
        f.switch_to(look);
        let (p, c) = (bin(&mut f, BinOp::Add, s, if front { a } else { b }), f.vreg());
        f.push(Load8(c, p, if front { 24 } else { 23 }));
        let (space, tab, cr) = (k(&mut f, 32), k(&mut f, 9), k(&mut f, 13));
        let (ge, le) = (cmp(&mut f, Cond::Ge, c, tab), cmp(&mut f, Cond::Le, c, cr));
        let (ctl, sp) = (bin(&mut f, BinOp::And, ge, le), cmp(&mut f, Cond::E, c, space));
        let blank = bin(&mut f, BinOp::Or, ctl, sp);
        f.push(Branch(blank, skip, done));
        f.switch_to(skip);
        f.push(if front { Bin(BinOp::Add, a, a, one) } else { Bin(BinOp::Sub, b, b, one) });
        f.push(Jump(head));
        f.switch_to(done);
    }
    let r = call(&mut f, "rt_str_slice", vec![s, a, b, zero]);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_replace(s, old, new, line) -> new str; an empty `old` panics.
fn rt_str_replace() -> Func {
    let mut f = FnBuilder::new("rt_str_replace", 4);
    let (s, old, new, line) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (len, zero) = (load(&mut f, old, 16), k(&mut f, 0));
    let empty = cmp(&mut f, Cond::E, len, zero);
    panic_if(&mut f, empty, "msg_replace_empty", line);
    let parts = call(&mut f, "rt_str_split", vec![s, old, line]);
    let r = call(&mut f, "rt_list_join", vec![parts, new]);
    f.push(Call(None, "rt_dec".into(), vec![parts]));
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_str_has_at(s, t, i) -> whether t is in s at byte i, which may be out of bounds.
fn rt_str_has_at() -> Func {
    let mut f = FnBuilder::new("rt_str_has_at", 3);
    let (s, t, i) = (f.param(0), f.param(1), f.param(2));
    let (ls, lt, zero, one) = (load(&mut f, s, 16), load(&mut f, t, 16), k(&mut f, 0), k(&mut f, 1));
    let end = bin(&mut f, BinOp::Add, i, lt);
    let (low, high) = (cmp(&mut f, Cond::L, i, zero), cmp(&mut f, Cond::G, end, ls));
    let out = bin(&mut f, BinOp::Or, low, high);
    let (no, start) = (f.block(), f.block());
    f.push(Branch(out, no, start));
    f.switch_to(start);
    let at = bin(&mut f, BinOp::Add, s, i);
    count_loop(&mut f, lt, 1, |f, j| {
        let (p, q, x, y) = (bin(f, BinOp::Add, at, j), bin(f, BinOp::Add, t, j), f.vreg(), f.vreg());
        f.push(Load8(x, p, 24));
        f.push(Load8(y, q, 24));
        let (same, next) = (cmp(f, Cond::E, x, y), f.block());
        f.push(Branch(same, next, no));
        f.switch_to(next);
    });
    f.push(Ret(Some(one)));
    f.switch_to(no);
    f.push(Ret(Some(zero)));
    f.finish()
}

/// rt_str_cmp(a, b) -> negative, 0 or positive: by unsigned bytes, a str before a longer one that starts with it.
fn rt_str_cmp() -> Func {
    let mut f = FnBuilder::new("rt_str_cmp", 2);
    let (a, b, n, i) = (f.param(0), f.param(1), f.vreg(), k(&mut f, 0));
    let (la, lb) = (load(&mut f, a, 16), load(&mut f, b, 16));
    let (longer, start) = (f.block(), f.block());
    f.push(Copy(n, la));
    let c = cmp(&mut f, Cond::G, la, lb);
    f.push(Branch(c, longer, start));
    f.switch_to(longer);
    f.push(Copy(n, lb));
    f.push(Jump(start));
    f.switch_to(start);
    // Equal words are skipped 8 bytes at a time; the first byte that differs decides.
    for step in [8, 1] {
        let (head, body, next, done) = (f.block(), f.block(), f.block(), f.block());
        let (st, x, y) = (k(&mut f, step), f.vreg(), f.vreg());
        f.push(Jump(head));
        f.switch_to(head);
        let end = bin(&mut f, BinOp::Add, i, st);
        let more = cmp(&mut f, Cond::Le, end, n);
        f.push(Branch(more, body, done));
        f.switch_to(body);
        for (v, p) in [(x, a), (y, b)] {
            let p = bin(&mut f, BinOp::Add, p, i);
            f.push(if step == 8 { Load(v, p, 24) } else { Load8(v, p, 24) });
        }
        let same = cmp(&mut f, Cond::E, x, y);
        if step == 8 {
            f.push(Branch(same, next, done));
        } else {
            let differ = f.block();
            f.push(Branch(same, next, differ));
            f.switch_to(differ);
            let d = bin(&mut f, BinOp::Sub, x, y);
            f.push(Ret(Some(d)));
        }
        f.switch_to(next);
        f.push(Copy(i, end));
        f.push(Jump(head));
        f.switch_to(done);
    }
    let d = bin(&mut f, BinOp::Sub, la, lb);
    f.push(Ret(Some(d)));
    f.finish()
}

/// Called by `lower` rather than `add_runtime`: these functions need `add_rodata`.
pub fn add_everyday_runtime(m: &mut Module) {
    m.funcs.extend([
        str_case("rt_str_upper", "case_upper"), str_case("rt_str_lower", "case_lower"), rt_str_trim(), rt_str_replace(),
        rt_str_has_at(), rt_str_cmp(),
    ]);
}

/// Add the tables and texts of the functions above that the program kept, so that others stay as small as they were.
pub fn add_rodata(m: &mut Module) {
    let mut add = |func: &str, name: &str, bytes: fn() -> Vec<u8>| {
        if m.funcs.iter().any(|f| f.name == func) { m.rodata.push((name.into(), bytes())); }
    };
    add("rt_str_upper", "case_upper", || case_table(true));
    add("rt_str_lower", "case_lower", || case_table(false));
    add("rt_str_replace", "msg_replace_empty", || lp(b"cannot replace an empty str"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_tables() {
        let read = |upper| -> Vec<char> {
            case_table(upper).chunks(4).map(|b| char::from_u32(u32::from_le_bytes(b.try_into().unwrap())).unwrap()).collect()
        };
        let (up, low) = (read(true), read(false));
        for (l, u) in "azążśźćńółęéüÿœžŋ".chars().zip("AZĄŻŚŹĆŃÓŁĘÉÜŸŒŽŊ".chars()) {
            assert_eq!((up[l as usize], low[u as usize], up[u as usize], low[l as usize]), (u, l, u, l));
        }
        for c in "ßıİŉſĸµ÷×[`{@0 \0\u{80}\u{9f}ª".chars() {
            assert_eq!((up[c as usize], low[c as usize]), (c, c), "{c}");
        }
        // the length in bytes stays, and the maps undo each other
        for c in '\0'..'\u{180}' {
            let (u, l) = (up[c as usize], low[c as usize]);
            assert!(u.len_utf8() == c.len_utf8() && l.len_utf8() == c.len_utf8(), "{c}");
            assert!(u == c || low[u as usize] == c, "{c}");
            assert!(l == c || up[l as usize] == c, "{c}");
        }
    }
}
