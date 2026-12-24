//! `==` of lists, maps, structs, enums and optionals, by content, also for `x in xs`. Per type an `eq#T(a, b, ctx) -> bool`, which compares
//! the plain parts and puts pairs of values with parts of their own on the worklist in `ctx`; `rt_eq` runs it, so nothing
//! recurses. `ctx` is a plain list: `[classes]`, then per pair `(a, b, eq#T)`.
//!
//! Values that contain themselves are equal if no difference can be reached. For types that can do that, `classes` (a
//! map from an object to another one of its class, a union-find) holds what was compared already: a pair within one
//! class is skipped, so the work stays in proportion to the number of objects.
use crate::ast::Program;
use crate::ir::{BinOp, BlockId, Cond, FCond, FnBuilder, Func, Inst::*, Module, V};
use crate::lower::{payload_off, Out};
use crate::runtime::{bin, call, cmp, count_loop, data, elem_at, fcmp, k, load, ret_int_opt};
use crate::types::{resolve, Type};

/// The types of what `==` compares inside a value of type `t`: `None` for the target of a weak field.
fn parts(prog: &Program, t: &Type) -> Vec<Option<Type>> {
    let ty = |t| resolve(prog, t).expect("checker resolved field types");
    match t {
        Type::List(t) | Type::Map(_, t) | Type::Option(t) => vec![Some((**t).clone())],
        Type::Struct(si) => prog.structs[*si].fields.iter().map(|(_, t, weak)| (!weak).then(|| ty(t))).collect(),
        Type::Enum(ei) => prog.enums[*ei].variants.iter().flat_map(|(_, fs)| fs).map(|(_, t)| Some(ty(t))).collect(),
        _ => vec![],
    }
}

/// Whether a value of type `t` can contain itself.
fn cyclic(prog: &Program, t: &Type) -> bool {
    let (mut seen, mut todo) = (vec![], vec![t.clone()]);
    while let Some(u) = todo.pop() {
        for p in parts(prog, &u).into_iter().flatten() {
            if p == *t { return true; }
            if !seen.contains(&p) {
                seen.push(p.clone());
                todo.push(p);
            }
        }
    }
    false
}

/// Whether values of type `t` are compared without the worklist: a plain value or an optional of one.
fn plain(t: &Type) -> bool {
    match t { Type::Option(t) => plain(t), t => matches!(t, Type::Int | Type::Float | Type::Bool | Type::Str) }
}

/// `a == b` (borrowed) for a type `t` that is a ref but not `str`.
pub(crate) fn equal(f: &mut FnBuilder, prog: &Program, out: &mut Out, t: &Type, a: V, b: V) -> V {
    let name = eq_fn(prog, out, t);
    if parts(prog, t).iter().flatten().all(plain) {
        let none = k(f, 0);
        return call(f, &name, vec![a, b, none]); // it has no use for ctx
    }
    let code = f.vreg();
    f.push(AddrFunc(code, name));
    call(f, "rt_eq", vec![a, b, code])
}

/// Name of `has#<t>(l, x) -> bool` (generated on first use): whether an element of `l` equals `x`.
pub(crate) fn has_fn(prog: &Program, out: &mut Out, t: &Type) -> String {
    let name = format!("has#{t:?}");
    if !out.made.insert(name.clone()) { return name; }
    let mut f = FnBuilder::new(&name, 2);
    let (l, x, found) = (f.param(0), f.param(1), f.block());
    let n = load(&mut f, l, 16);
    count_loop(&mut f, n, 1, |f, i| {
        let (e, next) = (elem_at(f, l, i), f.block());
        let e = load(f, e, 0);
        let same = equal(f, prog, out, t, e, x);
        f.push(Branch(same, found, next));
        f.switch_to(next);
    });
    let (zero, one) = (k(&mut f, 0), k(&mut f, 1));
    f.push(Ret(Some(zero)));
    f.switch_to(found);
    f.push(Ret(Some(one)));
    out.funcs.push(f.finish());
    name
}

/// Name of `find#<t>(l, x) -> int?` or `count#<t>(l, x) -> int` (generated on first use): the index of the first element of
/// `l` that equals `x`, or how many do.
pub(crate) fn search_fn(prog: &Program, out: &mut Out, what: &str, t: &Type) -> String {
    let name = format!("{what}#{t:?}");
    if !out.made.insert(name.clone()) { return name; }
    let mut f = FnBuilder::new(&name, 2);
    let (l, x, total, at, one) = (f.param(0), f.param(1), k(&mut f, 0), f.vreg(), k(&mut f, 1));
    let (n, found) = (load(&mut f, l, 16), f.block());
    count_loop(&mut f, n, 1, |f, i| {
        let e = elem_at(f, l, i);
        let e = load(f, e, 0);
        let same = match t {
            Type::Int | Type::Bool => cmp(f, Cond::E, e, x),
            Type::Float => fcmp(f, FCond::Eq, e, x),
            Type::Str => call(f, "rt_str_eq", vec![e, x]),
            t => equal(f, prog, out, t, e, x),
        };
        if what == "count" { return f.push(Bin(BinOp::Add, total, total, same)); }
        let next = f.block();
        f.push(Copy(at, i));
        f.push(Branch(same, found, next));
        f.switch_to(next);
    });
    if what == "count" {
        f.push(Ret(Some(total)));
    } else {
        let none = data(&mut f, "opt_none");
        f.push(Ret(Some(none)));
        f.switch_to(found);
        ret_int_opt(&mut f, at, one);
    }
    out.funcs.push(f.finish());
    name
}

/// To block `no` if `ok` is 0.
fn need(f: &mut FnBuilder, ok: V, no: BlockId) {
    let next = f.block();
    f.push(Branch(ok, next, no));
    f.switch_to(next);
}

/// Go on if the parts `a` and `b` are equal or left for later, else to block `no`.
fn eq_part(f: &mut FnBuilder, prog: &Program, out: &mut Out, t: &Type, a: V, b: V, ctx: V, no: BlockId) {
    let ok = match t {
        Type::Int | Type::Bool => cmp(f, Cond::E, a, b),
        Type::Float => {
            let r = f.vreg();
            f.push(FCmp(FCond::Eq, r, a, b));
            r
        }
        Type::Str => call(f, "rt_str_eq", vec![a, b]),
        Type::Option(p) => {
            let (ta, tb) = (load(f, a, 16), load(f, b, 16));
            let same = cmp(f, Cond::E, ta, tb);
            need(f, same, no);
            let (some, end) = (f.block(), f.block());
            f.push(Branch(ta, some, end));
            f.switch_to(some);
            let (x, y) = (load(f, a, payload_off(0)), load(f, b, payload_off(0)));
            eq_part(f, prog, out, p, x, y, ctx, no);
            f.push(Jump(end));
            f.switch_to(end);
            return;
        }
        t => {
            let (name, code) = (eq_fn(prog, out, t), f.vreg());
            f.push(AddrFunc(code, name));
            for v in [a, b, code] { f.push(Call(None, "rt_list_push".into(), vec![ctx, v])); }
            return;
        }
    };
    need(f, ok, no);
}

/// Name of `eq#<t>(a, b, ctx) -> bool` (generated on first use): 0 if they differ, 1 if not or if pairs in ctx decide.
fn eq_fn(prog: &Program, out: &mut Out, t: &Type) -> String {
    let name = format!("eq#{t:?}");
    if !out.made.insert(name.clone()) { return name; }
    let mut f = FnBuilder::new(&name, 3);
    let (a, b, ctx) = (f.param(0), f.param(1), f.param(2));
    let (yes, no) = (f.block(), f.block());
    let end_if = |f: &mut FnBuilder, c: V| {
        let next = f.block();
        f.push(Branch(c, yes, next));
        f.switch_to(next);
    };
    if !matches!(t, Type::Option(_)) { // `some` of a NaN differs from itself, like the NaN
        let same = cmp(&mut f, Cond::E, a, b);
        end_if(&mut f, same);
    }
    if cyclic(prog, t) {
        let seen = call(&mut f, "rt_eq_seen", vec![ctx, a, b]);
        end_if(&mut f, seen);
    }
    let ty = |t| resolve(prog, t).expect("checker resolved field types");
    match t {
        Type::Option(_) => eq_part(&mut f, prog, out, t, a, b, ctx, no),
        Type::List(et) => {
            let (n, nb) = (load(&mut f, a, 16), load(&mut f, b, 16));
            let same = cmp(&mut f, Cond::E, n, nb);
            need(&mut f, same, no);
            count_loop(&mut f, n, 1, |f, i| {
                let (x, y) = (elem_at(f, a, i), elem_at(f, b, i));
                let (x, y) = (load(f, x, 0), load(f, y, 0));
                eq_part(f, prog, out, et, x, y, ctx, no);
            });
        }
        Type::Map(_, vt) => { // the order of the entries does not count
            let (n, nb) = (load(&mut f, a, crate::map::LEN), load(&mut f, b, crate::map::LEN));
            let same = cmp(&mut f, Cond::E, n, nb);
            need(&mut f, same, no);
            let (ents, used) = (load(&mut f, a, crate::map::ENTRIES), load(&mut f, a, crate::map::USED));
            crate::map::each_live(&mut f, ents, used, |f, e| {
                let key = load(f, e, 0);
                let slot = call(f, "rt_map_slot", vec![b, key]);
                need(f, slot, no);
                let (x, y) = (load(f, e, 8), load(f, slot, 0));
                eq_part(f, prog, out, vt, x, y, ctx, no);
            });
        }
        Type::Struct(si) => for (i, (_, ft, weak)) in prog.structs[*si].fields.iter().enumerate() {
            let off = 16 + 8 * i as i32;
            if *weak { // the same target, or none in both
                let o = k(&mut f, off as i64);
                let (x, y) = (call(&mut f, "rt_eq_weak", vec![a, o]), call(&mut f, "rt_eq_weak", vec![b, o]));
                let same = cmp(&mut f, Cond::E, x, y);
                need(&mut f, same, no);
            } else {
                let (x, y) = (load(&mut f, a, off), load(&mut f, b, off));
                eq_part(&mut f, prog, out, &ty(ft), x, y, ctx, no);
            }
        },
        Type::Enum(ei) => {
            let (tag, tb) = (load(&mut f, a, 16), load(&mut f, b, 16));
            let same = cmp(&mut f, Cond::E, tag, tb);
            need(&mut f, same, no);
            for (vi, (_, fields)) in prog.enums[*ei].variants.iter().enumerate() {
                if fields.is_empty() { continue; }
                let (hit, next, vk) = (f.block(), f.block(), k(&mut f, vi as i64));
                let is = cmp(&mut f, Cond::E, tag, vk);
                f.push(Branch(is, hit, next));
                f.switch_to(hit);
                for (i, (_, ft)) in fields.iter().enumerate() {
                    let (x, y) = (load(&mut f, a, payload_off(i)), load(&mut f, b, payload_off(i)));
                    eq_part(&mut f, prog, out, &ty(ft), x, y, ctx, no);
                }
                f.push(Jump(yes));
                f.switch_to(next);
            }
        }
        t => unreachable!("checker rejects comparing {t:?}"),
    }
    f.push(Jump(yes));
    for (b, r) in [(yes, 1), (no, 0)] {
        f.switch_to(b);
        let r = k(&mut f, r);
        f.push(Ret(Some(r)));
    }
    out.funcs.push(f.finish());
    name
}

// ---- runtime ----

pub fn add_eq_runtime(m: &mut Module) {
    m.funcs.extend([rt_eq(), rt_eq_seen(), rt_eq_find(), rt_eq_weak()]);
}

/// rt_eq(a, b, eq_fn) -> bool: compare until the worklist is empty or two parts differ.
fn rt_eq() -> Func {
    let mut f = FnBuilder::new("rt_eq", 3);
    let (zero, one, three, r) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 3), f.vreg());
    let ctx = call(&mut f, "rt_list_new", vec![zero, zero]);
    let classes = call(&mut f, "rt_map_new", vec![zero]);
    for v in [classes, f.param(0), f.param(1), f.param(2)] { f.push(Call(None, "rt_list_push".into(), vec![ctx, v])); }
    let (head, body, done) = (f.block(), f.block(), f.block());
    f.push(Copy(r, one));
    f.push(Jump(head));
    f.switch_to(head);
    let n = load(&mut f, ctx, 16);
    let pairs = cmp(&mut f, Cond::G, n, one);
    let more = bin(&mut f, BinOp::And, pairs, r);
    f.push(Branch(more, body, done));
    f.switch_to(body);
    let n = bin(&mut f, BinOp::Sub, n, three);
    f.push(Store(ctx, 16, n));
    let p = elem_at(&mut f, ctx, n);
    let (a, b, code) = (load(&mut f, p, 0), load(&mut f, p, 8), load(&mut f, p, 16));
    f.push(CallInd(Some(r), code, vec![a, b, ctx]));
    f.push(Jump(head));
    f.switch_to(done);
    for o in [classes, ctx] { f.push(Call(None, "rt_dec".into(), vec![o])); }
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_eq_seen(ctx, a, b) -> bool: whether a and b are in one class; they are from now on.
fn rt_eq_seen() -> Func {
    let mut f = FnBuilder::new("rt_eq_seen", 3);
    let (ctx, a, b) = (f.param(0), f.param(1), f.param(2));
    let items = load(&mut f, ctx, 32);
    let classes = load(&mut f, items, 0);
    let (a, b) = (call(&mut f, "rt_eq_find", vec![classes, a]), call(&mut f, "rt_eq_find", vec![classes, b]));
    let (join, end, same) = (f.block(), f.block(), cmp(&mut f, Cond::E, a, b));
    f.push(Branch(same, end, join));
    f.switch_to(join);
    f.push(Call(None, "rt_map_insert".into(), vec![classes, a, b]));
    f.push(Jump(end));
    f.switch_to(end);
    f.push(Ret(Some(same)));
    f.finish()
}

/// rt_eq_find(classes, x) -> the object that stands for x's class. Every second step of the way gets shorter.
fn rt_eq_find() -> Func {
    let mut f = FnBuilder::new("rt_eq_find", 2);
    let (m, x) = (f.param(0), f.param(1));
    let (head, up, further, done) = (f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let s = call(&mut f, "rt_map_slot", vec![m, x]);
    f.push(Branch(s, up, done));
    f.switch_to(up);
    f.push(Load(x, s, 0));
    let s2 = call(&mut f, "rt_map_slot", vec![m, x]);
    f.push(Branch(s2, further, done));
    f.switch_to(further);
    f.push(Load(x, s2, 0));
    f.push(Store(s, 0, x));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(Some(x)));
    f.finish()
}

/// rt_eq_weak(obj, off) -> address of the target of a weak field, borrowed; 0 when it is gone.
fn rt_eq_weak() -> Func {
    let mut f = FnBuilder::new("rt_eq_weak", 2);
    let (o, off) = (f.param(0), f.param(1));
    let t = call(&mut f, "rt_weak_get", vec![o, off]);
    let (there, end) = (f.block(), f.block());
    f.push(Branch(t, there, end));
    f.switch_to(there);
    f.push(Call(None, "rt_dec".into(), vec![t])); // something else holds it
    f.push(Jump(end));
    f.switch_to(end);
    f.push(Ret(Some(t)));
    f.finish()
}
