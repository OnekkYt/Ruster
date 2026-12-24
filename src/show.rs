//! `print` and `to_str` of whole values: per type a `text#T(x) -> str` and, for lists, maps, structs and enums, a
//! `show#T(ctx, x, state)`. Nothing recurses: every value that is being printed has a frame on a stack in `ctx`, and
//! `rt_show_end` runs the topmost `show#T` until no frame is left. A `show#T` ends each time it has started a value
//! inside its own, and goes on from `state` when that one is done.
//!
//! `ctx` is a plain list: `[buf, cap]`, then per frame `(x, state, show#T)`. `buf` is a str object with room for `cap`
//! bytes, its length is the text so far; it is the result in the end.
use crate::ast::Program;
use crate::ir::{BinOp, Cond, FnBuilder, Func, Inst::*, Module, V};
use crate::lower::{payload_off, Out};
use crate::runtime::{bin, bytes, call, cmp, count_loop, data, elem_at, k, load, str_new};
use crate::types::{resolve, type_name, Type};

/// Values inside values print this deep, then `...`. It bounds the search for a value that contains itself.
const MAX_DEPTH: i64 = 1000;

/// Whether a value of type `t` may get a frame: then it has printed nothing (or not all) when `show_val` is done.
fn may_open(t: &Type) -> bool {
    match t {
        Type::List(_) | Type::Map(..) | Type::Struct(_) | Type::Enum(_) => true,
        Type::Option(t) | Type::Result(t) => may_open(t),
        _ => false,
    }
}

fn put(f: &mut FnBuilder, out: &mut Out, ctx: V, text: &str) {
    let s = out.lit(f, text);
    f.push(Call(None, "rt_show_put".into(), vec![ctx, s]));
}

/// Name of `text#<t>(x) -> str` (generated on first use), `x` borrowed; for every type but the four with a simpler way.
pub(crate) fn text_fn(prog: &Program, out: &mut Out, t: &Type) -> String {
    let name = format!("text#{t:?}");
    if !out.made.insert(name.clone()) { return name; }
    let mut f = FnBuilder::new(&name, 1);
    let ctx = call(&mut f, "rt_show_new", vec![]);
    // The value of an optional or a result stands on its own, like the value itself: text without quotes.
    let x = f.param(0);
    show_val(&mut f, prog, out, t, x, ctx, false);
    let s = call(&mut f, "rt_show_end", vec![ctx]);
    f.push(Ret(Some(s)));
    out.funcs.push(f.finish());
    name
}

/// Add the text of `v` (borrowed), or a frame for it.
fn show_val(f: &mut FnBuilder, prog: &Program, out: &mut Out, t: &Type, v: V, ctx: V, quote: bool) {
    match t {
        Type::Int | Type::Float => {
            let s = call(f, if *t == Type::Int { "rt_int_to_str" } else { "rt_float_to_str" }, vec![v]);
            f.push(Call(None, "rt_show_put".into(), vec![ctx, s]));
            f.push(Call(None, "rt_dec".into(), vec![s]));
        }
        Type::Bool => either(f, v, |f, yes| put(f, out, ctx, if yes { "true" } else { "false" })),
        Type::Str => f.push(Call(None, if quote { "rt_show_quoted" } else { "rt_show_put" }.into(), vec![ctx, v])),
        Type::Error => {
            put(f, out, ctx, "error(");
            let m = load(f, v, 16);
            f.push(Call(None, "rt_show_quoted".into(), vec![ctx, m]));
            put(f, out, ctx, ")");
        }
        Type::Fn(..) => put(f, out, ctx, "fn"),
        Type::Channel(_) => put(f, out, ctx, "channel"),
        Type::Thread | Type::Ui(_) => put(f, out, ctx, &type_name(prog, t, true)),
        Type::Option(p) | Type::Result(p) => {
            let (tag, result) = (load(f, v, 16), matches!(t, Type::Result(_)));
            either(f, tag, |f, set| match (set, result) {
                (false, false) => put(f, out, ctx, "none"),
                (false, true) if **p == Type::Void => put(f, out, ctx, "ok"), // it has no value
                (set, _) => {
                    let x = load(f, v, payload_off(0));
                    if set && result { show_val(f, prog, out, &Type::Error, x, ctx, true) } else { show_val(f, prog, out, p, x, ctx, quote) }
                }
            })
        }
        Type::List(_) | Type::Map(..) | Type::Struct(_) | Type::Enum(_) => {
            let (name, step) = (show_fn(prog, out, t), f.vreg());
            f.push(AddrFunc(step, name));
            f.push(Call(None, "rt_show_open".into(), vec![ctx, v, step]));
        }
        Type::Void => unreachable!("checker rejects void as text"),
    }
}

/// Run `body(f, true)` if `c` is not 0, else `body(f, false)`.
fn either(f: &mut FnBuilder, c: V, mut body: impl FnMut(&mut FnBuilder, bool)) {
    let (yes, no, end) = (f.block(), f.block(), f.block());
    f.push(Branch(c, yes, no));
    for (b, is) in [(yes, true), (no, false)] {
        f.switch_to(b);
        body(f, is);
        f.push(Jump(end));
    }
    f.switch_to(end);
}

/// Run `body` if `a c b`.
fn when(f: &mut FnBuilder, c: Cond, a: V, b: V, body: impl FnOnce(&mut FnBuilder)) {
    let (yes, end) = (f.block(), f.block());
    let c = cmp(f, c, a, b);
    f.push(Branch(c, yes, end));
    f.switch_to(yes);
    body(f);
    f.push(Jump(end));
    f.switch_to(end);
}

/// End of the frames of `ctx`: the topmost one is at `-24` from it.
fn top(f: &mut FnBuilder, ctx: V) -> V {
    let n = load(f, ctx, 16);
    elem_at(f, ctx, n)
}

/// `show_val` of a part of the value whose frame is on top. If that may add a frame, stop here: the next call gets `next`.
fn show_part(f: &mut FnBuilder, prog: &Program, out: &mut Out, t: &Type, v: V, ctx: V, next: V) {
    if may_open(t) {
        let top = top(f, ctx);
        f.push(Store(top, -16, next));
    }
    show_val(f, prog, out, t, v, ctx, true);
    if may_open(t) {
        f.push(Ret(None));
        let after = f.block(); // for the caller, which goes on as if this had returned
        f.switch_to(after);
    }
}

/// Add `text`, the last of this value, and drop its frame.
fn close(f: &mut FnBuilder, out: &mut Out, ctx: V, text: &str) {
    put(f, out, ctx, text);
    let (n, three) = (load(f, ctx, 16), k(f, 3));
    let n = bin(f, BinOp::Sub, n, three);
    f.push(Store(ctx, 16, n));
    f.push(Ret(None));
}

/// The rest of `show#T` for named parts at `at`, `at + 8`, ...: `state` of them are done.
fn show_fields(f: &mut FnBuilder, prog: &Program, out: &mut Out, name: &str, fields: &[(&str, Type, bool)], at: i32) {
    let (ctx, x, state) = (f.param(0), f.param(1), f.param(2));
    for (i, (field, t, weak)) in fields.iter().enumerate() {
        let (go, next, ik) = (f.block(), f.block(), k(f, i as i64));
        let todo = cmp(f, Cond::Le, state, ik);
        f.push(Branch(todo, go, next));
        f.switch_to(go);
        put(f, out, ctx, &if i == 0 { format!("{name}({field}: ") } else { format!(", {field}: ") });
        let off = at + 8 * i as i32;
        if *weak {
            let o = k(f, off as i64);
            let t0 = call(f, "rt_weak_get", vec![x, o]); // owned, or 0 when the target is gone
            either(f, t0, |f, there| {
                put(f, out, ctx, &if there { format!("weak {}", type_name(prog, t, true)) } else { "none".into() });
                if there { f.push(Call(None, "rt_dec".into(), vec![t0])); }
            });
        } else {
            let (v, done) = (load(f, x, off), k(f, i as i64 + 1));
            show_part(f, prog, out, t, v, ctx, done);
        }
        f.push(Jump(next));
        f.switch_to(next);
    }
    close(f, out, ctx, &if fields.is_empty() { format!("{name}()") } else { ")".into() });
}

/// Name of `show#<t>(ctx, x, state)` (generated on first use): add the text of `x` from `state` on (0 at first).
fn show_fn(prog: &Program, out: &mut Out, t: &Type) -> String {
    let name = format!("show#{t:?}");
    if !out.made.insert(name.clone()) { return name; }
    let mut f = FnBuilder::new(&name, 3);
    let (ctx, x, state, zero) = (f.param(0), f.param(1), f.param(2), k(&mut f, 0));
    let ty = |t| resolve(prog, t).expect("checker resolved field types");
    match t {
        Type::List(_) | Type::Map(..) => {
            let list = matches!(t, Type::List(_));
            let first = f.vreg(); // whether nothing is printed yet; a map may start with removed entries
            f.push(Cmp(Cond::E, first, state, zero));
            when(&mut f, Cond::E, state, zero, |f| put(f, out, ctx, if list { "[" } else { "{" }));
            let (n, i, one) = (load(&mut f, x, if list { 16 } else { crate::map::USED }), f.vreg(), k(&mut f, 1));
            f.push(Copy(i, state));
            let (head, body, step, done) = (f.block(), f.block(), f.block(), f.block());
            f.push(Jump(head));
            f.switch_to(head);
            let more = cmp(&mut f, Cond::L, i, n);
            f.push(Branch(more, body, done));
            f.switch_to(body);
            let next = bin(&mut f, BinOp::Add, i, one);
            let entry = if list {
                elem_at(&mut f, x, i)
            } else {
                let (ents, live) = (load(&mut f, x, crate::map::ENTRIES), f.block());
                let e = crate::map::entry(&mut f, ents, i);
                let there = load(&mut f, e, 16);
                f.push(Branch(there, live, step));
                f.switch_to(live);
                e
            };
            when(&mut f, Cond::E, first, zero, |f| put(f, out, ctx, ", "));
            f.push(Copy(first, zero));
            let v = load(&mut f, entry, 0);
            match t {
                Type::List(et) => show_part(&mut f, prog, out, et, v, ctx, next),
                Type::Map(kt, vt) => {
                    show_val(&mut f, prog, out, kt, v, ctx, true);
                    put(&mut f, out, ctx, ": ");
                    let v = load(&mut f, entry, 8);
                    show_part(&mut f, prog, out, vt, v, ctx, next);
                }
                _ => unreachable!(),
            }
            f.push(Jump(step));
            f.switch_to(step);
            f.push(Copy(i, next));
            f.push(Jump(head));
            f.switch_to(done);
            close(&mut f, out, ctx, if list { "]" } else { "}" });
        }
        Type::Struct(si) => {
            let fields: Vec<_> = prog.structs[*si].fields.iter().map(|(n, t, w)| (n.as_str(), ty(t), *w)).collect();
            show_fields(&mut f, prog, out, &type_name(prog, t, true), &fields, 16);
        }
        Type::Enum(ei) => {
            let tag = load(&mut f, x, 16);
            for (vi, (variant, fields)) in prog.enums[*ei].variants.iter().enumerate() {
                let vk = k(&mut f, vi as i64);
                let name = format!("{}.{variant}", type_name(prog, t, true));
                let fields: Vec<_> = fields.iter().map(|(n, t)| (n.as_str(), ty(t), false)).collect();
                when(&mut f, Cond::E, tag, vk, |f| {
                    if fields.is_empty() { close(f, out, ctx, &name) } else { show_fields(f, prog, out, &name, &fields, payload_off(0)) }
                    let after = f.block(); // unreachable: `when` jumps from here
                    f.switch_to(after);
                });
            }
            f.push(Trap); // every tag is a variant
        }
        t => unreachable!("no frame for {t:?}"),
    }
    out.funcs.push(f.finish());
    name
}

// ---- runtime ----

pub fn add_show_runtime(m: &mut Module) {
    m.funcs.extend([rt_show_new(), rt_show_end(), rt_show_open(), rt_show_room(), rt_show_put(), rt_show_quoted()]);
}

/// rt_show_new() -> ctx with an empty text.
fn rt_show_new() -> Func {
    let mut f = FnBuilder::new("rt_show_new", 0);
    let (n, zero, cap) = (k(&mut f, 8), k(&mut f, 0), k(&mut f, 40));
    let (ctx, buf) = (call(&mut f, "rt_list_new", vec![n, zero]), str_new(&mut f, cap));
    f.push(Store(buf, 16, zero));
    for v in [buf, cap] { f.push(Call(None, "rt_list_push".into(), vec![ctx, v])); }
    f.push(Ret(Some(ctx)));
    f.finish()
}

/// rt_show_end(ctx) -> str: print the frames until none is left, free ctx.
fn rt_show_end() -> Func {
    let mut f = FnBuilder::new("rt_show_end", 1);
    let (ctx, two) = (f.param(0), k(&mut f, 2));
    let (head, body, done) = (f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let n = load(&mut f, ctx, 16);
    let more = cmp(&mut f, Cond::G, n, two);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let t = top(&mut f, ctx);
    let (x, state, step) = (load(&mut f, t, -24), load(&mut f, t, -16), load(&mut f, t, -8));
    f.push(CallInd(None, step, vec![ctx, x, state]));
    f.push(Jump(head));
    f.switch_to(done);
    let items = load(&mut f, ctx, 32);
    let buf = load(&mut f, items, 0);
    f.push(Call(None, "rt_dec".into(), vec![ctx]));
    f.push(Ret(Some(buf)));
    f.finish()
}

/// rt_show_open(ctx, x, show_fn): add a frame for `x`; `...` if `x` has one already or there are too many.
fn rt_show_open() -> Func {
    let mut f = FnBuilder::new("rt_show_open", 3);
    let (ctx, x, step) = (f.param(0), f.param(1), f.param(2));
    let (cut, look, fresh) = (f.block(), f.block(), f.block());
    let (n, max, two) = (load(&mut f, ctx, 16), k(&mut f, 2 + 3 * MAX_DEPTH), k(&mut f, 2));
    let deep = cmp(&mut f, Cond::Ge, n, max);
    f.push(Branch(deep, cut, look));
    f.switch_to(look);
    let frames = bin(&mut f, BinOp::Sub, n, two);
    count_loop(&mut f, frames, 3, |f, i| {
        let (a, next) = (elem_at(f, ctx, i), f.block());
        let y = load(f, a, 16);
        let same = cmp(f, Cond::E, x, y);
        f.push(Branch(same, cut, next));
        f.switch_to(next);
    });
    f.push(Jump(fresh));
    f.switch_to(fresh);
    let zero = k(&mut f, 0);
    for v in [x, zero, step] { f.push(Call(None, "rt_list_push".into(), vec![ctx, v])); }
    f.push(Ret(None));
    f.switch_to(cut);
    let dots = data(&mut f, "show_dots");
    f.push(Call(None, "rt_show_put".into(), vec![ctx, dots]));
    f.push(Ret(None));
    f.finish()
}

/// rt_show_room(ctx, n) -> where the next n bytes go; the text is n longer now.
fn rt_show_room() -> Func {
    let mut f = FnBuilder::new("rt_show_room", 2);
    let (ctx, n) = (f.param(0), f.param(1));
    let (items, grow, fits, buf) = (load(&mut f, ctx, 32), f.block(), f.block(), f.vreg());
    let (old, cap) = (load(&mut f, items, 0), load(&mut f, items, 8));
    let len = load(&mut f, old, 16);
    let end = bin(&mut f, BinOp::Add, len, n);
    f.push(Copy(buf, old));
    let full = cmp(&mut f, Cond::G, end, cap);
    f.push(Branch(full, grow, fits));
    f.switch_to(grow);
    let one = k(&mut f, 1);
    let cap = bin(&mut f, BinOp::Shl, end, one);
    let new = str_new(&mut f, cap);
    let (d, s) = (bytes(&mut f, new), bytes(&mut f, old));
    f.push(Call(None, "rt_memcpy".into(), vec![d, s, len]));
    f.push(Call(None, "rt_dec".into(), vec![old]));
    f.push(Store(items, 0, new));
    f.push(Store(items, 8, cap));
    f.push(Copy(buf, new));
    f.push(Jump(fits));
    f.switch_to(fits);
    f.push(Store(buf, 16, end));
    let b = bytes(&mut f, buf);
    let at = bin(&mut f, BinOp::Add, b, len);
    f.push(Ret(Some(at)));
    f.finish()
}

/// rt_show_put(ctx, s): add the str as it is.
fn rt_show_put() -> Func {
    let mut f = FnBuilder::new("rt_show_put", 2);
    let (ctx, s) = (f.param(0), f.param(1));
    let n = load(&mut f, s, 16);
    let (to, from) = (call(&mut f, "rt_show_room", vec![ctx, n]), bytes(&mut f, s));
    f.push(Call(None, "rt_memcpy".into(), vec![to, from, n]));
    f.push(Ret(None));
    f.finish()
}

/// rt_show_quoted(ctx, s): add the str as a literal, in quotes and with escapes.
fn rt_show_quoted() -> Func {
    let mut f = FnBuilder::new("rt_show_quoted", 2);
    let (ctx, s) = (f.param(0), f.param(1));
    let (n, one, two) = (load(&mut f, s, 16), k(&mut f, 1), k(&mut f, 2));
    let twice = bin(&mut f, BinOp::Shl, n, one);
    let most = bin(&mut f, BinOp::Add, twice, two);
    let to = call(&mut f, "rt_show_room", vec![ctx, most]);
    let (quote, slash) = (k(&mut f, b'"' as i64), k(&mut f, b'\\' as i64));
    f.push(Store8(to, 0, quote));
    f.push(Bin(BinOp::Add, to, to, one));
    count_loop(&mut f, n, 1, |f, i| {
        let (from, c, e) = (bin(f, BinOp::Add, s, i), f.vreg(), f.vreg());
        let (escape, plain, next) = (f.block(), f.block(), f.block());
        f.push(Load8(c, from, 24));
        for (from, to) in [(b'\n', b'n'), (b'\t', b't'), (b'\r', b'r'), (b'"', b'"'), (b'\\', b'\\')] {
            let (hit, other, from, to) = (f.block(), f.block(), k(f, from as i64), k(f, to as i64));
            let is = cmp(f, Cond::E, c, from);
            f.push(Branch(is, hit, other));
            f.switch_to(hit);
            f.push(Copy(e, to));
            f.push(Jump(escape));
            f.switch_to(other);
        }
        f.push(Jump(plain));
        f.switch_to(escape);
        f.push(Store8(to, 0, slash));
        f.push(Bin(BinOp::Add, to, to, one));
        f.push(Copy(c, e));
        f.push(Jump(plain));
        f.switch_to(plain);
        f.push(Store8(to, 0, c));
        f.push(Bin(BinOp::Add, to, to, one));
        f.push(Jump(next));
        f.switch_to(next);
    });
    f.push(Store8(to, 0, quote));
    // Most texts need fewer bytes than were taken.
    let items = load(&mut f, ctx, 32);
    let buf = load(&mut f, items, 0);
    let (start, end) = (bytes(&mut f, buf), bin(&mut f, BinOp::Add, to, one));
    let len = bin(&mut f, BinOp::Sub, end, start);
    f.push(Store(buf, 16, len));
    f.push(Ret(None));
    f.finish()
}
