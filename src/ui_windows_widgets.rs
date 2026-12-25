//! The widgets of `ui_windows.rs` beyond text box, push button and canvas drawing: nested rows and columns, labels,
//! inputs, checkboxes, lists, drop-downs, menus, timers, dialogs, mouse and keyboard.
//! Rows and columns are not Win32 windows: every control is a child of the top-level window, and only `ui_layout`
//! knows about boxes. Notifications of edits and lists are posted to the window (WM_APP) and their handlers run from
//! the message loop: a handler may close the window, which must not happen inside the control's own code.
use super::*;

const WM_SETREDRAW: i64 = 0xb;
const WM_CHANGEUISTATE: i64 = 0x127;
const BM_GETCHECK: i64 = 0xf0;
const BM_SETCHECK: i64 = 0xf1;
const CB_GETDROPPEDSTATE: i64 = 0x157;
const CB_SETMINVISIBLE: i64 = 0x1701;
const WM_CHAR: i64 = 0x102;
const WM_SYSKEYDOWN: i64 = 0x104;
const WM_MOUSEMOVE: i64 = 0x200;
const WM_LBUTTONDOWN: i64 = 0x201;
const EN_CHANGE: i64 = 0x300;
const BS_AUTOCHECKBOX: i64 = 0x3;
const ES_AUTOHSCROLL: i64 = 0x80;
const SS_LEFTNOWORDWRAP: i64 = 0xc;
const SS_NOPREFIX: i64 = 0x80;
const SS_ENDELLIPSIS: i64 = 0x4000;
const GWL_STYLE: i64 = -16;
/// SS_LEFTNOWORDWRAP: long lines are cut off, not wrapped.
const LABEL_STYLE: i64 = WS_CHILD | WS_VISIBLE | SS_LEFTNOWORDWRAP | SS_NOPREFIX;
const LBS_NOTIFY: i64 = 0x1;
const LBS_NOINTEGRALHEIGHT: i64 = 0x100;
const CBS_DROPDOWNLIST: i64 = 0x3;
const SWP_NOSIZE_NOMOVE: i64 = 0x3;
const SWP_NOZORDER: i64 = 0x4;
const SWP_NOACTIVATE: i64 = 0x10;
const SWP_NOCOPYBITS: i64 = 0x100;
/// More than any screen; its pixels, also added up, stay ints.
const MAX_UNITS: i64 = 100_000;
/// What a posted WM_APP says about the control in its lparam.
const CHANGED: i64 = 1;
const OPENED: i64 = 2;
// sizes, in 96-DPI pixels
const BUTTON_MIN_WIDTH: i64 = 75;
const BUTTON_PADDING: i64 = 24; // left and right of the text together
const CHECK_PADDING: i64 = 22; // the box and the gap before the text
const EDIT_PADDING: i64 = 8; // above and below the text together, borders included
const DROP_HEIGHT: i64 = 240; // room for the opened list
const DROP_ITEMS: i64 = 15; // the most it shows with visual styles, which ignore that room; without this 30, too many for a small screen
/// OPENFILENAMEW, checked against the C declaration in the tests.
const OFN_SIZE: i64 = 152;
const OFN_OWNER: i32 = 8;
const OFN_FILE: i32 = 48;
const OFN_MAX_FILE: i32 = 56;
const OFN_INITIAL_DIR: i32 = 80;
const OFN_FLAGS: i32 = 96;
/// TASKDIALOGCONFIG and TASKDIALOG_BUTTON, packed to 1 byte and checked against the C declarations in the tests.
const TD_SIZE: i64 = 160;
const TD_PARENT: i32 = 4;
const TD_FLAGS: i32 = 20;
const TD_TITLE: i32 = 28;
const TD_CONTENT: i32 = 52;
const TD_BUTTONS: i32 = 60;
const TD_BUTTON_LIST: i32 = 64;
const TD_DEFAULT: i32 = 72;
const TD_BUTTON_SIZE: i64 = 12; // the id at 0
const TD_BUTTON_TEXT: i32 = 4;
/// Room for a chosen path, in UTF-16 units.
const PATH_UNITS: i64 = 32768;

/// The list messages of a control class, which otherwise work alike.
struct ListMsgs { add: i64, reset: i64, count: i64, get: i64, set: i64 }
const LB: ListMsgs = ListMsgs { add: 0x180, reset: 0x184, count: 0x18b, get: 0x188, set: 0x186 };
const CB: ListMsgs = ListMsgs { add: 0x143, reset: 0x14b, count: 0x146, get: 0x147, set: 0x14e };

/// `if c { body }`; `body` must not end its block.
pub(super) fn when(f: &mut FnBuilder, c: V, body: impl FnOnce(&mut FnBuilder)) {
    let (yes, next) = (f.block(), f.block());
    f.push(Branch(c, yes, next));
    f.switch_to(yes);
    body(f);
    f.push(Jump(next));
    f.switch_to(next);
}

/// `if c { return v }`
pub(super) fn ret_when(f: &mut FnBuilder, c: V, v: Option<V>) {
    let (yes, next) = (f.block(), f.block());
    f.push(Branch(c, yes, next));
    f.switch_to(yes);
    f.push(Ret(v));
    f.switch_to(next);
}

/// c ? a : b
pub(super) fn pick(f: &mut FnBuilder, c: V, a: V, b: V) -> V {
    let r = f.vreg();
    f.push(Copy(r, b));
    when(f, c, |f| f.push(Copy(r, a)));
    r
}

/// v cond n
pub(super) fn is(f: &mut FnBuilder, c: Cond, v: V, n: i64) -> V {
    let n = k(f, n);
    cmp(f, c, v, n)
}

/// v clamped to lo..=hi
pub(super) fn clamp(f: &mut FnBuilder, v: V, lo: i64, hi: i64) -> V {
    let (low, high, lo, hi) = (is(f, Cond::L, v, lo), is(f, Cond::G, v, hi), k(f, lo), k(f, hi));
    let v = pick(f, low, lo, v);
    pick(f, high, hi, v)
}

fn add_field(f: &mut FnBuilder, obj: V, off: i32, v: V) {
    let old = load(f, obj, off);
    let new = bin(f, BinOp::Add, old, v);
    f.push(Store(obj, off, new));
}

/// The one window (0 before it is made): valid while the widget at hand is not closed.
fn window(f: &mut FnBuilder) -> V {
    let cur = data(f, "ui_window");
    load(f, cur, 0)
}

pub(super) fn send(f: &mut FnBuilder, h: V, msg: i64, wp: V, lp: V) -> V {
    let msg = k(f, msg);
    user(f, "SendMessageW", vec![h, msg, wp, lp])
}

/// Runs handler `cb` (0: nothing) with `args`, on a reference of its own: it may replace itself or close the window.
pub(super) fn fire(f: &mut FnBuilder, cb: V, args: &[V]) {
    when(f, cb, |f| {
        f.push(Call(None, "rt_inc".into(), vec![cb]));
        let code = load(f, cb, 16);
        f.push(CallInd(None, code, [&[cb], args].concat()));
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    });
}

/// ui_px(v) -> v 96-DPI pixels in pixels of the (open) window's monitor.
fn ui_px() -> Func {
    let mut f = FnBuilder::new("ui_px", 1);
    let (v, win) = (f.param(0), window(&mut f));
    let (dpi, c96) = (call(&mut f, "ui_canvas_dpi", vec![win]), k(&mut f, 96));
    let r = call(&mut f, "ui_scale", vec![v, dpi, c96]);
    f.push(Ret(Some(r)));
    f.finish()
}

fn px(f: &mut FnBuilder, v: i64) -> V {
    let v = k(f, v);
    call(f, "ui_px", vec![v])
}

/// ui_measure(text, font) -> width | height << 32 of the NUL-terminated UTF-16 text (several lines).
pub(super) fn ui_measure() -> Func {
    let mut f = FnBuilder::new("ui_measure", 2);
    let (win, font) = (window(&mut f), f.param(1));
    let (hwnd, size) = (load(&mut f, win, HWND), k(&mut f, RECT_SIZE));
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    let dc = user(&mut f, "GetDC", vec![hwnd]);
    let old = gdi(&mut f, "SelectObject", vec![dc, font]);
    let (all, flags) = (k(&mut f, -1), k(&mut f, 0xc40)); // DT_CALCRECT | DT_NOPREFIX | DT_EXPANDTABS
    f.push(CallImport(None, USER32, "DrawTextW", vec![dc, f.param(0), all, r, flags]));
    f.push(CallImport(None, GDI32, "SelectObject", vec![dc, old]));
    f.push(CallImport(None, USER32, "ReleaseDC", vec![hwnd, dc]));
    let v = load(&mut f, r, RECT_RIGHT); // left and top are 0
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    f.push(Ret(Some(v)));
    f.finish()
}

/// ui_amp(s) -> new str with every `&` doubled: a single one in a button or menu text underlines the next letter.
/// Target-independent IR.
pub(super) fn ui_amp() -> Func {
    let mut f = FnBuilder::new("ui_amp", 1);
    let s = f.param(0);
    let (len, src, n, one) = (load(&mut f, s, 16), bytes(&mut f, s), f.vreg(), k(&mut f, 1));
    f.push(Copy(n, len));
    count_loop(&mut f, len, 1, |f, i| {
        let (at, b) = (bin(f, BinOp::Add, src, i), f.vreg());
        f.push(Load8(b, at, 0));
        let amp = is(f, Cond::E, b, b'&' as i64);
        f.push(Bin(BinOp::Add, n, n, amp));
    });
    let r = str_new(&mut f, n);
    let o = bytes(&mut f, r);
    count_loop(&mut f, len, 1, |f, i| {
        let (at, b) = (bin(f, BinOp::Add, src, i), f.vreg());
        f.push(Load8(b, at, 0));
        f.push(Store8(o, 0, b));
        f.push(Bin(BinOp::Add, o, o, one));
        let amp = is(f, Cond::E, b, b'&' as i64);
        when(f, amp, |f| {
            f.push(Store8(o, 0, b));
            f.push(Bin(BinOp::Add, o, o, one));
        });
    });
    f.push(Ret(Some(r)));
    f.finish()
}

/// s with doubled `&` as UTF-16 (caller frees).
fn amp_wide(f: &mut FnBuilder, s: V) -> V {
    let (s, zero) = (call(f, "ui_amp", vec![s]), k(f, 0));
    let w = call(f, "ui_wstr", vec![s, zero]);
    f.push(Call(None, "rt_dec".into(), vec![s]));
    w
}

// ---- the registry and the layout ----

/// ui_add(parent, kind, hwnd) -> new widget object (hwnd 0: a box or menu), with one reference for the window's list and
/// one for the caller. The list is kept depth first (a box, then all that is in it, then what follows), and the
/// controls' z-order, which is the order of the tab stops, follows it.
pub(super) fn ui_add() -> Func {
    let mut f = FnBuilder::new("ui_add", 3);
    let (parent, kind, h) = (f.param(0), f.param(1), f.param(2));
    let (size, drop, zero, one) = (k(&mut f, WIDGET_SIZE), f.vreg(), k(&mut f, 0), k(&mut f, 1));
    f.push(AddrFunc(drop, "ui_widget_drop".into()));
    let w = call(&mut f, "rt_alloc", vec![size, drop]); // zeroed
    let depth = load(&mut f, parent, DEPTH);
    let deeper = bin(&mut f, BinOp::Add, depth, one);
    let control = cmp(&mut f, Cond::Ne, h, zero);
    for (off, v) in [(HWND, h), (KIND, kind), (PARENT, parent), (DEPTH, deeper), (SHOWN, control)] {
        f.push(Store(w, off, v));
    }
    let win = window(&mut f);
    let list = load(&mut f, win, WIDGETS);
    let (n, pos, inside) = (load(&mut f, list, 16), f.vreg(), f.vreg());
    f.push(Copy(pos, n)); // after everything, unless the parent is a box with something after its last widget
    f.push(Copy(inside, zero));
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, list, i);
        let e = load(f, a, 0);
        let (d, unset) = (load(f, e, DEPTH), cmp(f, Cond::E, pos, n));
        let outside = cmp(f, Cond::Le, d, depth);
        let end = bin(f, BinOp::And, inside, outside);
        let end = bin(f, BinOp::And, end, unset);
        when(f, end, |f| f.push(Copy(pos, i)));
        let here = cmp(f, Cond::E, e, parent);
        f.push(Bin(BinOp::Or, inside, inside, here));
    });
    f.push(Call(None, "rt_inc".into(), vec![w]));
    f.push(Call(None, "rt_list_push".into(), vec![list, w]));
    let after = bin(&mut f, BinOp::Sub, n, pos);
    count_loop(&mut f, after, 1, |f, i| {
        let to = bin(f, BinOp::Sub, n, i);
        let a = elem_at(f, list, to);
        let moved = load(f, a, -8);
        f.push(Store(a, 0, moved));
    });
    let a = elem_at(&mut f, list, pos);
    f.push(Store(a, 0, w));
    when(&mut f, h, |f| {
        let (idx, font) = (k(f, GWLP_USERDATA), load(f, win, FONT));
        f.push(CallImport(None, USER32, "SetWindowLongPtrW", vec![h, idx, w]));
        send(f, h, WM_SETFONT, font, one);
        when(f, after, |f| { // Windows put the new control last
            let prev = f.vreg();
            f.push(Copy(prev, zero)); // HWND_TOP
            count_loop(f, pos, 1, |f, i| {
                let a = elem_at(f, list, i);
                let e = load(f, a, 0);
                let eh = load(f, e, HWND);
                when(f, eh, |f| f.push(Copy(prev, eh)));
            });
            let flags = k(f, SWP_NOSIZE_NOMOVE | SWP_NOACTIVATE);
            f.push(CallImport(None, USER32, "SetWindowPos", vec![h, prev, zero, zero, zero, zero, flags]));
        });
    });
    f.push(Ret(Some(w)));
    f.finish()
}

/// Starts placing the widgets of box b, whose rectangle is known: CUR is where the first one goes, LEFT the pixels for
/// its NFLEX (width in a row, height in a column) sharing widgets.
fn begin_box(f: &mut FnBuilder, b: V, margin: V) {
    let (kind, count, one) = (load(f, b, KIND), load(f, b, COUNT), k(f, 1));
    let row = is(f, Cond::E, kind, ROW);
    let between = bin(f, BinOp::Sub, count, one);
    let gaps = bin(f, BinOp::Mul, between, margin);
    let of = |f: &mut FnBuilder, r: i32, c: i32| { let (r, c) = (load(f, b, r), load(f, b, c)); pick(f, row, r, c) };
    let (start, len, fixed, flex) = (of(f, X, Y), of(f, W, H), of(f, FIX_W, FIX_H), of(f, FLEX_WS, FLEX_HS));
    let left = bin(f, BinOp::Sub, len, fixed);
    let left = bin(f, BinOp::Sub, left, gaps);
    let left = clamp0(f, left);
    for (off, v) in [(CUR, start), (LEFT, left), (SHARES, flex)] {
        f.push(Store(b, off, v));
    }
}

/// (shares the width of a row, the width it needs in one) of widget w; set_width comes first.
fn width_in_row(f: &mut FnBuilder, w: V) -> (V, V) {
    let (own, flex, nat, zero) = (load(f, w, OWN_W), load(f, w, FLEX_W), load(f, w, NAT_W), k(f, 0));
    (pick(f, own, zero, flex), pick(f, own, own, nat))
}

/// ui_layout(): places every widget of the (open) window. Two passes over the depth-first list instead of a recursion:
/// backwards, each widget adds what it needs to its box; forwards, each takes its place from its box.
/// Column: full width, one below the other; row: side by side. MARGIN between widgets and around the whole. What is
/// left after the fixed sizes is shared equally by the widgets with FLEX_H (FLEX_W in a row). In a row everything
/// starts at the top, but the ONE_LINE widgets are centred on the highest of them, so that their texts line up. An empty box takes no space, not even a gap.
/// A width from set_width is kept in a row that is too small; what sticks out at the right of a box is clipped (a window region).
/// Setting a position runs no Ruster code; only controls whose place changed are touched.
/// A minimized window has no client area: everything keeps its place, WM_SIZE comes back here when it is restored.
pub(super) fn ui_layout() -> Func {
    let mut f = FnBuilder::new("ui_layout", 0);
    let win = window(&mut f);
    let hwnd = load(&mut f, win, HWND);
    let minimized = user(&mut f, "IsIconic", vec![hwnd]);
    let minimized = dword(&mut f, minimized);
    ret_when(&mut f, minimized, None);
    let size = k(&mut f, RECT_SIZE);
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, USER32, "GetClientRect", vec![hwnd, r]));
    let right_bottom = load(&mut f, r, RECT_RIGHT); // left and top are 0
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    let (c32, zero, one, c96) = (k(&mut f, 32), k(&mut f, 0), k(&mut f, 1), k(&mut f, 96));
    let (cw, ch) = (dword(&mut f, right_bottom), bin(&mut f, BinOp::Shr, right_bottom, c32));
    let dpi = call(&mut f, "ui_canvas_dpi", vec![win]);
    let (margin, drop) = (px(&mut f, MARGIN), px(&mut f, DROP_HEIGHT));
    let list = load(&mut f, win, WIDGETS);
    let n = load(&mut f, list, 16);

    let clear = |f: &mut FnBuilder, b: V| for off in [COUNT, FIX_W, FLEX_WS, FIX_H, FLEX_HS, MAX_H, LINE_H] { f.push(Store(b, off, zero)) };
    clear(&mut f, win);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, list, i);
        let w = load(f, a, 0);
        let kind = load(f, w, KIND);
        let is_box = is(f, Cond::Le, kind, ROW);
        when(f, is_box, |f| clear(f, w));
    });
    count_loop(&mut f, n, 1, |f, i| {
        let last = bin(f, BinOp::Sub, n, one);
        let i = bin(f, BinOp::Sub, last, i);
        let a = elem_at(f, list, i);
        let w = load(f, a, 0);
        let kind = load(f, w, KIND);
        let is_box = is(f, Cond::Le, kind, ROW);
        when(f, is_box, |f| { // everything in it has been added up
            let (row, count) = (is(f, Cond::E, kind, ROW), load(f, w, COUNT));
            let between = bin(f, BinOp::Sub, count, one);
            let gaps = bin(f, BinOp::Mul, between, margin);
            let (fix_w, fix_h, max_h) = (load(f, w, FIX_W), load(f, w, FIX_H), load(f, w, MAX_H));
            let (width, stacked) = (bin(f, BinOp::Add, fix_w, gaps), bin(f, BinOp::Add, fix_h, gaps));
            let height = pick(f, row, max_h, stacked);
            let (ws, hs) = (load(f, w, FLEX_WS), load(f, w, FLEX_HS));
            let (any_w, any_h) = (cmp(f, Cond::Ne, ws, zero), cmp(f, Cond::Ne, hs, zero));
            let flex_w = pick(f, row, any_w, one);
            let shown = cmp(f, Cond::Ne, count, zero);
            let line_h = load(f, w, LINE_H);
            let all_lines = cmp(f, Cond::E, line_h, max_h);
            let one_line = cmp(f, Cond::G, all_lines, any_h);
            let one_line = bin(f, BinOp::And, one_line, row); // such a row lines up with the widgets around it
            for (off, v) in [(NAT_W, width), (NAT_H, height), (FLEX_W, flex_w), (FLEX_H, any_h), (SHOWN, shown), (ONE_LINE, one_line)] {
                f.push(Store(w, off, v));
            }
        });
        let shown = load(f, w, SHOWN);
        when(f, shown, |f| {
            let (p, (flex_w, nat_w)) = (load(f, w, PARENT), width_in_row(f, w));
            let (flex_h, nat_h) = (load(f, w, FLEX_H), load(f, w, NAT_H));
            let (width, height) = (pick(f, flex_w, zero, nat_w), pick(f, flex_h, zero, nat_h));
            for (off, v) in [(COUNT, one), (FLEX_WS, flex_w), (FLEX_HS, flex_h), (FIX_W, width), (FIX_H, height)] {
                add_field(f, p, off, v);
            }
            let max = load(f, p, MAX_H);
            let higher = cmp(f, Cond::G, height, max);
            when(f, higher, |f| f.push(Store(p, MAX_H, height)));
            let (one_line, max) = (load(f, w, ONE_LINE), load(f, p, LINE_H));
            let higher = cmp(f, Cond::G, height, max);
            let higher = bin(f, BinOp::And, one_line, higher);
            when(f, higher, |f| f.push(Store(p, LINE_H, height)));
        });
    });

    for (off, len_off, all) in [(X, W, cw), (Y, H, ch)] {
        let inner = bin(&mut f, BinOp::Sub, all, margin);
        let inner = bin(&mut f, BinOp::Sub, inner, margin);
        let inner = clamp0(&mut f, inner);
        f.push(Store(win, off, margin));
        f.push(Store(win, len_off, inner));
    }
    let right = bin(&mut f, BinOp::Sub, cw, margin);
    f.push(Store(win, LIMIT, right));
    begin_box(&mut f, win, margin);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, list, i);
        let w = load(f, a, 0);
        let shown = load(f, w, SHOWN);
        when(f, shown, |f| {
            let (p, kind) = (load(f, w, PARENT), load(f, w, KIND));
            let ((flex_w, nat_w), flex_h, nat_h) = (width_in_row(f, w), load(f, w, FLEX_H), load(f, w, NAT_H));
            let (px, py, pw, ph) = (load(f, p, X), load(f, p, Y), load(f, p, W), load(f, p, H));
            let pkind = load(f, p, KIND);
            let row = is(f, Cond::E, pkind, ROW);
            // along the box: the natural size or an equal share of what is left
            let (flex, len) = (pick(f, row, flex_w, flex_h), pick(f, row, nat_w, nat_h));
            when(f, flex, |f| {
                let (left, shares) = (load(f, p, LEFT), load(f, p, SHARES));
                f.push(Div(len, left, shares));
                let (left, shares) = (bin(f, BinOp::Sub, left, len), bin(f, BinOp::Sub, shares, one));
                f.push(Store(p, LEFT, left));
                f.push(Store(p, SHARES, shares));
            });
            let at = load(f, p, CUR);
            let (right, bottom) = (bin(f, BinOp::Add, px, pw), bin(f, BinOp::Add, py, ph));
            let end = pick(f, row, right, bottom);
            let room = bin(f, BinOp::Sub, end, at);
            let room = clamp0(f, room);
            let (own_w, too_long) = (load(f, w, OWN_W), cmp(f, Cond::G, len, room));
            let own_w = pick(f, row, own_w, zero);
            let too_long = pick(f, own_w, zero, too_long);
            let len = pick(f, too_long, room, len); // a small window cuts things off inside their box
            let next = bin(f, BinOp::Add, at, len);
            let next = bin(f, BinOp::Add, next, margin);
            f.push(Store(p, CUR, next));
            // across the box
            let (one_line, line_h) = (load(f, w, ONE_LINE), load(f, p, LINE_H));
            let lower = bin(f, BinOp::Sub, line_h, nat_h);
            let lower = bin(f, BinOp::Shr, lower, one);
            let lower = pick(f, one_line, lower, zero);
            let in_row = bin(f, BinOp::Add, py, lower);
            let too_high = cmp(f, Cond::G, nat_h, ph);
            let own = pick(f, too_high, ph, nat_h);
            let own = pick(f, flex_h, ph, own);
            let (x, y) = (pick(f, row, at, px), pick(f, row, in_row, at));
            let (width, height) = (pick(f, row, len, pw), pick(f, row, own, len));
            let canvas = is(f, Cond::E, kind, CANVAS);
            when(f, canvas, |f| for v in [width, height] { // the most whole canvas units in v, so that width() and height() are exact
                let above = bin(f, BinOp::Add, v, one);
                let above = bin(f, BinOp::Mul, above, c96);
                let (below, units) = (bin(f, BinOp::Sub, above, one), f.vreg());
                f.push(Div(units, below, dpi)); // the last one with units * dpi / 96 < v + 1
                f.push(Call(Some(v), "ui_scale".into(), vec![units, dpi, c96]));
            });
            // At the box's edge a canvas is clipped with a window region, so its width() stays; the system's controls ignore
            // regions while they draw (their classes have CS_PARENTDC) and end there.
            let (end, limit, changed, clip) = (bin(f, BinOp::Add, x, width), load(f, p, LIMIT), f.vreg(), f.vreg());
            let sticks_out = cmp(f, Cond::G, end, limit);
            let visible = bin(f, BinOp::Sub, limit, x);
            let visible = clamp0(f, visible);
            f.push(Copy(changed, zero));
            f.push(Copy(clip, zero));
            when(f, canvas, |f| {
                let (old, mark) = (load(f, w, VISIBLE), bin(f, BinOp::Add, visible, one));
                let mark = pick(f, sticks_out, mark, zero);
                f.push(Store(w, VISIBLE, mark));
                f.push(Cmp(Cond::Ne, changed, old, mark));
                f.push(Bin(BinOp::Or, clip, old, mark));
            });
            let is_control = is(f, Cond::G, kind, ROW);
            let cut = cmp(f, Cond::G, is_control, canvas);
            let cut = bin(f, BinOp::And, cut, sticks_out);
            let width = pick(f, cut, visible, width);
            for (off, v) in [(X, x), (Y, y), (W, width), (H, height)] {
                let old = load(f, w, off);
                let c = cmp(f, Cond::Ne, old, v);
                f.push(Bin(BinOp::Or, changed, changed, c));
                f.push(Store(w, off, v));
            }
            let h = load(f, w, HWND);
            let is_box = cmp(f, Cond::E, h, zero);
            when(f, is_box, |f| {
                let limit = pick(f, sticks_out, limit, end);
                f.push(Store(w, LIMIT, limit));
                begin_box(f, w, margin);
            });
            let control = cmp(f, Cond::Ne, h, zero);
            let place = bin(f, BinOp::And, changed, control);
            when(f, place, |f| {
                let list_too = is(f, Cond::E, kind, DROPDOWN); // its height includes the opened list
                let extra = pick(f, list_too, drop, zero);
                // Drawn again, not copied: a widget placed before it may already have drawn over its old place.
                let (full, flags) = (bin(f, BinOp::Add, height, extra), k(f, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS));
                f.push(CallImport(None, USER32, "SetWindowPos", vec![h, zero, x, y, width, full, flags]));
                when(f, clip, |f| {
                    let region = f.vreg();
                    f.push(Copy(region, zero)); // all of it shows again
                    when(f, sticks_out, |f| f.push(CallImport(Some(region), GDI32, "CreateRectRgn", vec![zero, zero, visible, full])));
                    f.push(CallImport(None, USER32, "SetWindowRgn", vec![h, region, one])); // Windows owns the region now
                });
            });
        });
    });
    f.push(Ret(None));
    f.finish()
}

/// ui_widget(parent, kind, class, style, ex_style, loc) -> widget: a control of `class` (UTF-16) without text in a window
/// or box. The caller sets its sizes and calls ui_layout, so it has its size before the window is shown.
pub(super) fn ui_widget() -> Func {
    let mut f = FnBuilder::new("ui_widget", 6);
    let (parent, kind, class, style, ex, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5));
    f.push(Call(None, "ui_check_open".into(), vec![parent, loc]));
    let win = window(&mut f);
    let (list, first, zero, shared) = (load(&mut f, win, WIDGETS), k(&mut f, FIRST_ID), k(&mut f, 0), k(&mut f, WS_CHILD | WS_VISIBLE));
    let n = load(&mut f, list, 16);
    let (id, style) = (bin(&mut f, BinOp::Add, n, first), bin(&mut f, BinOp::Or, style, shared));
    let (hwnd, inst) = (load(&mut f, win, HWND), f.vreg());
    f.push(CallImport(Some(inst), "kernel32.dll", "GetModuleHandleW", vec![zero]));
    let h = user(&mut f, "CreateWindowExW", vec![ex, class, zero, style, zero, zero, zero, zero, hwnd, id, inst, zero]);
    let failed = cmp(&mut f, Cond::E, h, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);
    let w = call(&mut f, "ui_add", vec![parent, kind, h]);
    f.push(Ret(Some(w)));
    f.finish()
}

/// Calls ui_widget; `flex`: (shares the width of a row, shares the height of a column).
pub(super) fn widget(f: &mut FnBuilder, parent: V, kind: i64, class: &str, style: i64, ex: i64, flex: (i64, i64), loc: V) -> V {
    let (kind, class, style, ex) = (k(f, kind), data(f, class), k(f, style), k(f, ex));
    let w = call(f, "ui_widget", vec![parent, kind, class, style, ex, loc]);
    for (off, v) in [(FLEX_W, flex.0), (FLEX_H, flex.1), (ONE_LINE, 1 - flex.1)] {
        let v = k(f, v);
        f.push(Store(w, off, v));
    }
    w
}

/// Ends the function that made widget w.
pub(super) fn laid_out(mut f: FnBuilder, w: V) -> Func {
    f.push(Call(None, "ui_layout".into(), vec![]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// h gets the keyboard focus when the window is shown, if it is the first text field.
pub(super) fn first_focus(f: &mut FnBuilder, h: V) {
    let win = window(f);
    let had = load(f, win, FOCUS);
    let first = is(f, Cond::E, had, 0);
    when(f, first, |f| f.push(Store(win, FOCUS, h)));
}

/// rt_ui_row / rt_ui_column(parent, loc) -> an empty box.
fn rt_ui_box(name: &str, kind: i64) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (parent, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![parent, loc]));
    let (kind, zero) = (k(&mut f, kind), k(&mut f, 0));
    let b = call(&mut f, "ui_add", vec![parent, kind, zero]);
    f.push(Ret(Some(b)));
    f.finish()
}

/// rt_ui_set_width(w, units, loc): 0 goes back to the normal rule, less than 0 counts as 1.
fn rt_ui_set_width() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_width", 3);
    let (w, units, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let clamped = clamp(&mut f, units, 1, MAX_UNITS);
    let units = pick(&mut f, units, clamped, units);
    let width = call(&mut f, "ui_px", vec![units]); // at least 1: a scale is at least 96 DPI
    f.push(Store(w, OWN_W, width));
    f.push(Call(None, "ui_layout".into(), vec![]));
    f.push(Ret(None));
    f.finish()
}

// ---- label, button, checkbox: natural sizes follow the text ----

/// ui_set_label(w, s): the text of a label, button or checkbox, its natural size from that, and a new layout.
fn ui_set_label() -> Func {
    let mut f = FnBuilder::new("ui_set_label", 2);
    let (w, s) = (f.param(0), f.param(1));
    let (h, kind, zero, c32) = (load(&mut f, w, HWND), load(&mut f, w, KIND), k(&mut f, 0), k(&mut f, 32));
    let plain = call(&mut f, "ui_wstr", vec![s, zero]);
    let win = window(&mut f);
    let (own, font, line) = (load(&mut f, w, OWN_FONT), load(&mut f, win, FONT), load(&mut f, win, LINE));
    let font = pick(&mut f, own, own, font);
    when(&mut f, own, |f| {
        let letter = data(f, "ui_one_letter");
        let size = call(f, "ui_measure", vec![letter, own]);
        f.push(Bin(BinOp::Shr, line, size, c32));
    });
    let size = call(&mut f, "ui_measure", vec![plain, font]);
    let (width, height) = (dword(&mut f, size), bin(&mut f, BinOp::Shr, size, c32));
    let empty = cmp(&mut f, Cond::L, height, line);
    let height = pick(&mut f, empty, line, height);
    let (label, other, done) = (f.block(), f.block(), f.block());
    let is_label = is(&mut f, Cond::E, kind, LABEL);
    f.push(Branch(is_label, label, other));
    f.switch_to(label);
    let one_line = cmp(&mut f, Cond::E, height, line);
    for (off, v) in [(NAT_W, width), (NAT_H, height), (ONE_LINE, one_line)] {
        f.push(Store(w, off, v));
    }
    // A line that does not fit ends in "...", which Windows only draws in labels of one line. Before the text: that repaints.
    let (index, lines, single) = (k(&mut f, GWL_STYLE), k(&mut f, LABEL_STYLE), k(&mut f, LABEL_STYLE | SS_ENDELLIPSIS));
    let style = pick(&mut f, one_line, single, lines);
    f.push(CallImport(None, USER32, "SetWindowLongPtrW", vec![h, index, style]));
    f.push(CallImport(None, USER32, "SetWindowTextW", vec![h, plain]));
    f.push(Jump(done));
    f.switch_to(other);
    let button = is(&mut f, Cond::E, kind, BUTTON);
    let (check_pad, button_pad, min, check_h, button_h) = (px(&mut f, CHECK_PADDING), px(&mut f, BUTTON_PADDING),
        px(&mut f, BUTTON_MIN_WIDTH), px(&mut f, 4), px(&mut f, BUTTON_HEIGHT));
    let pad = pick(&mut f, button, button_pad, check_pad);
    let width = bin(&mut f, BinOp::Add, width, pad);
    let min = pick(&mut f, button, min, zero);
    let short = cmp(&mut f, Cond::L, width, min);
    let width = pick(&mut f, short, min, width);
    let check_h = bin(&mut f, BinOp::Add, line, check_h);
    let height = pick(&mut f, button, button_h, check_h);
    f.push(Store(w, NAT_W, width));
    f.push(Store(w, NAT_H, height));
    let t = amp_wide(&mut f, s);
    f.push(CallImport(None, USER32, "SetWindowTextW", vec![h, t]));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Call(None, "rt_mem_free".into(), vec![plain]));
    f.push(Call(None, "ui_layout".into(), vec![]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_label / rt_ui_button / rt_ui_checkbox(parent, text, loc) -> widget.
fn rt_ui_labelled(name: &str, kind: i64, class: &str, style: i64) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (parent, s, loc) = (f.param(0), f.param(1), f.param(2));
    let w = widget(&mut f, parent, kind, class, style, 0, (0, 0), loc);
    f.push(Call(None, "ui_set_label".into(), vec![w, s]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// rt_ui_label_set_text / rt_ui_button_set_text(w, s, loc)
fn rt_ui_relabel(name: &str) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (w, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    f.push(Call(None, "ui_set_label".into(), vec![w, s]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_label_size(w, units, loc): the layout follows, as after a new text.
fn rt_ui_label_size() -> Func {
    let mut f = FnBuilder::new("rt_ui_label_size", 3);
    let (w, units, loc) = (f.param(0), f.param(1), f.param(2));
    let s = call(&mut f, "rt_ui_label_text", vec![w, loc]);
    let (h, old, font, zero) = (load(&mut f, w, HWND), load(&mut f, w, OWN_FONT), call(&mut f, "ui_font", vec![units]), k(&mut f, 0));
    send(&mut f, h, WM_SETFONT, font, zero);
    f.push(Store(w, OWN_FONT, font));
    f.push(CallImport(None, GDI32, "DeleteObject", vec![old])); // nothing for 0
    f.push(Call(None, "ui_set_label".into(), vec![w, s]));
    f.push(Call(None, "rt_dec".into(), vec![s]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_label_color(w, r, g, b, loc): see WM_CTLCOLORSTATIC in ui_wndproc.
fn rt_ui_label_color() -> Func {
    let mut f = FnBuilder::new("rt_ui_label_color", 5);
    let (w, loc) = (f.param(0), f.param(4));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (c, set, h, zero, one) = (color_ref(&mut f), k(&mut f, 1 << 32), load(&mut f, w, HWND), k(&mut f, 0), k(&mut f, 1));
    let c = bin(&mut f, BinOp::Or, c, set);
    f.push(Store(w, TEXT_COLOR, c));
    f.push(CallImport(None, USER32, "InvalidateRect", vec![h, zero, one]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_checked(w, loc) -> bool
fn rt_ui_checked() -> Func {
    let mut f = FnBuilder::new("rt_ui_checked", 2);
    let (w, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (h, zero, one) = (load(&mut f, w, HWND), k(&mut f, 0), k(&mut f, 1));
    let r = send(&mut f, h, BM_GETCHECK, zero, zero);
    let r = bin(&mut f, BinOp::And, r, one); // BST_CHECKED
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_ui_set_checked(w, b, loc): sends no BN_CLICKED.
fn rt_ui_set_checked() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_checked", 3);
    let (w, on, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (h, zero) = (load(&mut f, w, HWND), k(&mut f, 0));
    send(&mut f, h, BM_SETCHECK, on, zero);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_set_enabled(btn, b, loc). A disabled control gets no keys, so the focus leaves it first (to the window: moving
/// it to the next button would let a held Enter press that one).
fn rt_ui_set_enabled() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_enabled", 3);
    let (w, on, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (h, off) = (load(&mut f, w, HWND), is(&mut f, Cond::E, on, 0));
    let now = user(&mut f, "GetFocus", vec![]);
    let focused = cmp(&mut f, Cond::E, now, h);
    let leave = bin(&mut f, BinOp::And, focused, off);
    when(&mut f, leave, |f| {
        let win = window(f);
        let top = load(f, win, HWND);
        f.push(CallImport(None, USER32, "SetFocus", vec![top]));
    });
    f.push(CallImport(None, USER32, "EnableWindow", vec![h, on]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_input(parent, loc) -> a one-line edit without a length limit.
fn rt_ui_input() -> Func {
    let mut f = FnBuilder::new("rt_ui_input", 2);
    let (parent, loc) = (f.param(0), f.param(1));
    let w = widget(&mut f, parent, INPUT, "ui_edit_class", WS_TABSTOP | ES_AUTOHSCROLL, WS_EX_CLIENTEDGE, (1, 0), loc);
    let (h, zero, pad, win) = (load(&mut f, w, HWND), k(&mut f, 0), px(&mut f, EDIT_PADDING), window(&mut f));
    send(&mut f, h, EM_SETLIMITTEXT, zero, zero); // 0: the maximum
    let line = load(&mut f, win, LINE);
    let height = bin(&mut f, BinOp::Add, line, pad);
    f.push(Store(w, NAT_H, height));
    first_focus(&mut f, h);
    laid_out(f, w)
}

// ---- list box and drop-down ----

/// rt_ui_listbox(parent, loc)
fn rt_ui_listbox() -> Func {
    let mut f = FnBuilder::new("rt_ui_listbox", 2);
    let (parent, loc) = (f.param(0), f.param(1));
    let style = WS_TABSTOP | WS_VSCROLL | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT;
    let w = widget(&mut f, parent, LISTBOX, "ui_listbox_class", style, WS_EX_CLIENTEDGE, (1, 1), loc);
    let none = k(&mut f, NO_SELECTION);
    f.push(Store(w, SEL, none));
    laid_out(f, w)
}

/// rt_ui_dropdown(parent, items, loc): as high as Windows makes the closed box for the font.
fn rt_ui_dropdown() -> Func {
    let mut f = FnBuilder::new("rt_ui_dropdown", 3);
    let (parent, items, loc) = (f.param(0), f.param(1), f.param(2));
    let w = widget(&mut f, parent, DROPDOWN, "ui_combobox_class", WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST, 0, (1, 0), loc);
    let (h, size, c32) = (load(&mut f, w, HWND), k(&mut f, RECT_SIZE), k(&mut f, 32));
    // any size: it then takes the height that fits the font set after it was made
    let (zero, some, flags) = (k(&mut f, 0), px(&mut f, DROP_HEIGHT), k(&mut f, SWP_NOZORDER | SWP_NOACTIVATE));
    f.push(CallImport(None, USER32, "SetWindowPos", vec![h, zero, zero, zero, some, some, flags]));
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, USER32, "GetWindowRect", vec![h, r]));
    let (left_top, right_bottom) = (load(&mut f, r, 0), load(&mut f, r, RECT_RIGHT));
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    let (top, bottom) = (bin(&mut f, BinOp::Shr, left_top, c32), bin(&mut f, BinOp::Shr, right_bottom, c32));
    let height = bin(&mut f, BinOp::Sub, bottom, top);
    let height = dword(&mut f, height);
    f.push(Store(w, NAT_H, height));
    let items_shown = k(&mut f, DROP_ITEMS);
    send(&mut f, h, CB_SETMINVISIBLE, items_shown, zero);
    f.push(Call(None, "rt_ui_drop_set_items".into(), vec![w, items, loc]));
    laid_out(f, w)
}

/// rt_ui_list_set_items / rt_ui_drop_set_items(w, items, loc): copies of the strings; a drop-down selects item 0.
fn rt_ui_set_items(name: &str, m: ListMsgs, drop: bool) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (w, items, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (h, n, zero, one, sel) = (load(&mut f, w, HWND), load(&mut f, items, 16), k(&mut f, 0), k(&mut f, 1), k(&mut f, NO_SELECTION));
    if !drop { send(&mut f, h, WM_SETREDRAW, zero, zero); }
    send(&mut f, h, m.reset, zero, zero);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, items, i);
        let s = load(f, a, 0);
        let t = call(f, "ui_wstr", vec![s, zero]);
        send(f, h, m.add, zero, t);
        f.push(Call(None, "rt_mem_free".into(), vec![t]));
    });
    f.push(Store(w, SEL, sel));
    if drop {
        when(&mut f, n, |f| {
            send(f, h, m.set, zero, zero);
            f.push(Store(w, SEL, zero));
        });
    } else {
        send(&mut f, h, WM_SETREDRAW, one, zero);
        f.push(CallImport(None, USER32, "InvalidateRect", vec![h, zero, one]));
    }
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_list_selected / rt_ui_drop_selected(w, loc) -> int?
fn rt_ui_selected(name: &str) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (w, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let sel = call(&mut f, "ui_selection", vec![w]);
    let some = is(&mut f, Cond::Ne, sel, NO_SELECTION);
    crate::runtime::ret_int_opt(&mut f, sel, some);
    f.finish()
}

/// ui_selection(w) -> what the list box or drop-down has selected now, or NO_SELECTION (LB_ERR and CB_ERR, -1, as a
/// DWORD).
fn ui_selection() -> Func {
    let mut f = FnBuilder::new("ui_selection", 1);
    let w = f.param(0);
    let (h, kind, zero) = (load(&mut f, w, HWND), load(&mut f, w, KIND), k(&mut f, 0));
    let (list, lb, cb) = (is(&mut f, Cond::E, kind, LISTBOX), k(&mut f, LB.get), k(&mut f, CB.get));
    let msg = pick(&mut f, list, lb, cb);
    let r = user(&mut f, "SendMessageW", vec![h, msg, zero, zero]);
    let r = dword(&mut f, r);
    f.push(Ret(Some(r)));
    f.finish()
}

/// rt_ui_list_select / rt_ui_drop_select(w, i, loc)
fn rt_ui_select(name: &str, m: ListMsgs) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (w, i, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (h, zero) = (load(&mut f, w, HWND), k(&mut f, 0));
    let n = send(&mut f, h, m.count, zero, zero);
    let n = dword(&mut f, n);
    let out = cmp(&mut f, Cond::Ae, i, n); // unsigned: a negative index is huge
    panic_if(&mut f, out, "msg_bounds", loc);
    f.push(Store(w, SEL, i));
    send(&mut f, h, m.set, i, zero);
    f.push(Ret(None));
    f.finish()
}

// ---- handlers ----

/// rt_ui_*(w, f, loc): f moves into slot `off`, replacing (and releasing) the previous handler.
pub(super) fn set_handler(name: &str, off: i32) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (w, cb, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let old = load(&mut f, w, off);
    f.push(Store(w, off, cb));
    f.push(Call(None, "rt_dec".into(), vec![old]));
    f.push(Ret(None));
    f.finish()
}

/// ui_command(hwnd, note, h): notification `note` from control h. A click runs its handler at once; the others are
/// posted (see the top). Unknown ones are ignored: codes mean different things in different classes.
pub(super) fn ui_command() -> Func {
    let mut f = FnBuilder::new("ui_command", 3);
    let (hwnd, note, h) = (f.param(0), f.param(1), f.param(2));
    let (idx, zero, app) = (k(&mut f, GWLP_USERDATA), k(&mut f, 0), k(&mut f, WM_APP));
    let w = user(&mut f, "GetWindowLongPtrW", vec![h, idx]);
    let early = is(&mut f, Cond::E, w, 0); // a control being created
    ret_when(&mut f, early, None);
    let kind = load(&mut f, w, KIND);
    let test = |f: &mut FnBuilder, kinds: &[i64], code: i64| {
        let any = f.vreg();
        f.push(Copy(any, zero));
        for &x in kinds {
            let hit = is(f, Cond::E, kind, x);
            f.push(Bin(BinOp::Or, any, any, hit));
        }
        let c = is(f, Cond::E, note, code);
        bin(f, BinOp::And, any, c)
    };
    let clicked = test(&mut f, &[BUTTON, CHECKBOX], 0); // BN_CLICKED
    when(&mut f, clicked, |f| {
        let cb = load(f, w, HANDLER);
        fire(f, cb, &[]);
    });
    let post = |f: &mut FnBuilder, c: V, what: i64| when(f, c, |f| {
        let what = k(f, what);
        f.push(CallImport(None, USER32, "PostMessageW", vec![hwnd, app, what, h]));
    });
    let typed = test(&mut f, &[INPUT, TEXTBOX], EN_CHANGE);
    when(&mut f, typed, |f| {
        let quiet = load(f, w, QUIET); // set_text: not the user
        let user_did = is(f, Cond::E, quiet, 0);
        post(f, user_did, CHANGED);
    });
    let chosen = test(&mut f, &[LISTBOX, DROPDOWN], 1); // LBN_SELCHANGE, CBN_SELCHANGE
    post(&mut f, chosen, CHANGED);
    let shut = test(&mut f, &[DROPDOWN], 8); // CBN_CLOSEUP, see ui_notified
    post(&mut f, shut, CHANGED);
    let opened = test(&mut f, &[LISTBOX], 2); // LBN_DBLCLK, also below the last item
    when(&mut f, opened, |f| {
        let on_it = call(f, "ui_mouse_on_selection", vec![w]);
        post(f, on_it, OPENED);
    });
    f.push(Ret(None));
    f.finish()
}

/// ui_mouse_on_selection(list) -> 1 when the mouse message being handled is on the selected item of a list box.
fn ui_mouse_on_selection() -> Func {
    let mut f = FnBuilder::new("ui_mouse_on_selection", 1);
    let w = f.param(0);
    let (h, sel, zero, size) = (load(&mut f, w, HWND), call(&mut f, "ui_selection", vec![w]), k(&mut f, 0), k(&mut f, RECT_SIZE));
    let none = is(&mut f, Cond::E, sel, NO_SELECTION);
    ret_when(&mut f, none, Some(zero));
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    let place = user(&mut f, "GetMessagePos", vec![]);
    for (off, shift) in [(0, 0), (4, 16)] {
        let v = signed_word(&mut f, place, shift);
        f.push(Store32(r, off, v));
    }
    f.push(CallImport(None, USER32, "ScreenToClient", vec![h, r]));
    let (y, bottom) = (f.vreg(), f.vreg());
    f.push(Load32(y, r, 4));
    send(&mut f, h, 0x198, sel, r); // LB_GETITEMRECT
    f.push(Load32(bottom, r, 12));
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    let on = cmp(&mut f, Cond::L, y, bottom);
    f.push(Ret(Some(on)));
    f.finish()
}

/// ui_notified(what, h): a posted notification of control h. Windows also reports a click on the selected item: only a
/// new selection counts.
pub(super) fn ui_notified() -> Func {
    let mut f = FnBuilder::new("ui_notified", 2);
    let (what, h, idx) = (f.param(0), f.param(1), k(&mut f, GWLP_USERDATA));
    let w = user(&mut f, "GetWindowLongPtrW", vec![h, idx]);
    let kind = load(&mut f, w, KIND);
    let (input, text) = (is(&mut f, Cond::E, kind, INPUT), is(&mut f, Cond::E, kind, TEXTBOX));
    let edit = bin(&mut f, BinOp::Or, input, text);
    let (typed, list) = (f.block(), f.block());
    f.push(Branch(edit, typed, list));
    f.switch_to(typed);
    let cb = load(&mut f, w, HANDLER);
    fire(&mut f, cb, &[]);
    f.push(Ret(None));
    f.switch_to(list);
    let (sel, old) = (call(&mut f, "ui_selection", vec![w]), load(&mut f, w, SEL));
    let opened = is(&mut f, Cond::E, what, OPENED);
    let some = is(&mut f, Cond::Ne, sel, NO_SELECTION);
    let open = bin(&mut f, BinOp::And, opened, some);
    when(&mut f, open, |f| {
        let cb = load(f, w, HANDLER2);
        fire(f, cb, &[]);
    });
    ret_when(&mut f, opened, None);
    // The arrow keys walk through an open drop-down list: the choice is made when it closes (CBN_CLOSEUP), as on Linux.
    let drop = is(&mut f, Cond::E, kind, DROPDOWN);
    when(&mut f, drop, |f| {
        let zero = k(f, 0);
        let open = send(f, h, CB_GETDROPPEDSTATE, zero, zero);
        let open = dword(f, open);
        ret_when(f, open, None);
    });
    let same = cmp(&mut f, Cond::E, sel, old);
    ret_when(&mut f, same, None);
    f.push(Store(w, SEL, sel));
    let cb = load(&mut f, w, HANDLER);
    fire(&mut f, cb, &[]);
    f.push(Ret(None));
    f.finish()
}

// ---- menus and timers: their handlers are in the window's CALLS list, FIRST_ID + index is the id Windows gives back ----

/// Appends cb (moves in) to the window's CALLS -> its id.
fn new_call(f: &mut FnBuilder, cb: V) -> V {
    let win = window(f);
    let (calls, first) = (load(f, win, CALLS), k(f, FIRST_ID));
    let n = load(f, calls, 16);
    f.push(Call(None, "rt_list_push".into(), vec![calls, cb]));
    bin(f, BinOp::Add, n, first)
}

/// A stopped timer: an immortal object, so the list can release it like a handler.
const STOPPED: &str = "opt_none";

/// ui_call(id): runs the handler of a menu item or timer. While it runs it is out of the list, so a timer whose handler
/// shows a message box is not called again until that returns. The list is held: closing the window releases it.
pub(super) fn ui_call() -> Func {
    let mut f = FnBuilder::new("ui_call", 1);
    let (id, first, win, zero) = (f.param(0), k(&mut f, FIRST_ID), window(&mut f), k(&mut f, 0));
    let (i, calls) = (bin(&mut f, BinOp::Sub, id, first), load(&mut f, win, CALLS));
    let n = load(&mut f, calls, 16);
    let none = cmp(&mut f, Cond::Ae, i, n); // unsigned: IDOK and IDCANCEL are below FIRST_ID
    ret_when(&mut f, none, None);
    let a = elem_at(&mut f, calls, i);
    let cb = load(&mut f, a, 0);
    let (running, stopped) = (is(&mut f, Cond::E, cb, 0), data(&mut f, STOPPED));
    ret_when(&mut f, running, None);
    let late = cmp(&mut f, Cond::E, cb, stopped); // its last WM_TIMER was on the way already
    ret_when(&mut f, late, None);
    f.push(Store(a, 0, zero));
    f.push(Call(None, "rt_inc".into(), vec![calls]));
    let code = load(&mut f, cb, 16);
    f.push(CallInd(None, code, vec![cb]));
    let a = elem_at(&mut f, calls, i); // the handler may have made the list longer
    let stopped = load(&mut f, a, 0); // or have stopped its timer
    let back = is(&mut f, Cond::E, stopped, 0);
    when(&mut f, back, |f| f.push(Store(a, 0, cb)));
    when(&mut f, stopped, |f| f.push(Call(None, "rt_dec".into(), vec![cb])));
    f.push(Call(None, "rt_dec".into(), vec![calls]));
    f.push(Ret(None));
    f.finish()
}

/// (Re)starts timer `id` of window hwnd. Windows itself rounds up to about 10 ms and never queues
/// more than one WM_TIMER.
fn set_timer(f: &mut FnBuilder, hwnd: V, id: V, ms: V) {
    let (max, zero) = (k(f, 0x7fff_ffff), k(f, 0)); // USER_TIMER_MAXIMUM
    let long = cmp(f, Cond::G, ms, max);
    let ms = pick(f, long, max, ms);
    f.push(CallImport(None, USER32, "SetTimer", vec![hwnd, id, ms, zero]));
}

/// rt_ui_every(win, ms, f, loc) -> timer
fn rt_ui_every() -> Func {
    let mut f = FnBuilder::new("rt_ui_every", 4);
    let (win, ms, cb, loc) = (f.param(0), f.param(1), f.param(2), f.param(3));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let short = is(&mut f, Cond::L, ms, 1);
    panic_if(&mut f, short, "msg_ui_timer", loc);
    let (hwnd, id) = (load(&mut f, win, HWND), new_call(&mut f, cb));
    set_timer(&mut f, hwnd, id, ms);
    let (size, zero) = (k(&mut f, 24), k(&mut f, 0));
    let t = call(&mut f, "rt_alloc", vec![size, zero]);
    f.push(Store(t, TIMER_ID, id));
    f.push(Ret(Some(t)));
    f.finish()
}

/// (window, address of the timer's handler in CALLS); returns from the function when the window is closed or gone.
fn timer_place(f: &mut FnBuilder, t: V) -> (V, V) {
    let win = window(f);
    let gone = is(f, Cond::E, win, 0);
    ret_when(f, gone, None);
    let closed = load(f, win, CLOSED);
    ret_when(f, closed, None);
    let (calls, id, first) = (load(f, win, CALLS), load(f, t, TIMER_ID), k(f, FIRST_ID));
    let i = bin(f, BinOp::Sub, id, first);
    (win, elem_at(f, calls, i))
}

/// rt_ui_timer_stop(t, loc): its handler is released now, or by ui_call when it is the one that runs.
fn rt_ui_timer_stop() -> Func {
    let mut f = FnBuilder::new("rt_ui_timer_stop", 2);
    let t = f.param(0);
    let (win, a) = timer_place(&mut f, t);
    let (hwnd, id) = (load(&mut f, win, HWND), load(&mut f, t, TIMER_ID));
    let (cb, stopped) = (load(&mut f, a, 0), data(&mut f, STOPPED));
    f.push(CallImport(None, USER32, "KillTimer", vec![hwnd, id]));
    f.push(Store(a, 0, stopped));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_timer_set_ms(t, ms, loc)
fn rt_ui_timer_set_ms() -> Func {
    let mut f = FnBuilder::new("rt_ui_timer_set_ms", 3);
    let (t, ms, loc) = (f.param(0), f.param(1), f.param(2));
    let (win, a) = timer_place(&mut f, t);
    let short = is(&mut f, Cond::L, ms, 1);
    panic_if(&mut f, short, "msg_ui_timer", loc);
    let (cb, stopped) = (load(&mut f, a, 0), data(&mut f, STOPPED));
    let over = cmp(&mut f, Cond::E, cb, stopped);
    ret_when(&mut f, over, None);
    let (hwnd, id) = (load(&mut f, win, HWND), load(&mut f, t, TIMER_ID));
    set_timer(&mut f, hwnd, id, ms); // the same id: replaces the running one
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_menu(win, title, loc) -> menu: a new entry in the menu bar, which the first one makes (WM_SIZE then lays the
/// widgets out in the smaller client area). The menus are destroyed with the window.
fn rt_ui_menu() -> Func {
    let mut f = FnBuilder::new("rt_ui_menu", 3);
    let (win, title, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let (hwnd, bar, popup) = (load(&mut f, win, HWND), load(&mut f, win, MENU_BAR), user(&mut f, "CreatePopupMenu", vec![]));
    let first = is(&mut f, Cond::E, bar, 0);
    when(&mut f, first, |f| {
        f.push(CallImport(Some(bar), USER32, "CreateMenu", vec![]));
        f.push(Store(win, MENU_BAR, bar));
    });
    let (t, flags) = (amp_wide(&mut f, title), k(&mut f, 0x10)); // MF_POPUP
    f.push(CallImport(None, USER32, "AppendMenuW", vec![bar, flags, popup, t]));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    when(&mut f, first, |f| f.push(CallImport(None, USER32, "SetMenu", vec![hwnd, bar])));
    f.push(CallImport(None, USER32, "DrawMenuBar", vec![hwnd]));
    let (kind, zero) = (k(&mut f, MENU), k(&mut f, 0));
    let m = call(&mut f, "ui_add", vec![win, kind, zero]);
    f.push(Store(m, HMENU, popup));
    f.push(Ret(Some(m)));
    f.finish()
}

/// rt_ui_menu_item(menu, label, f, loc)
fn rt_ui_menu_item() -> Func {
    let mut f = FnBuilder::new("rt_ui_menu_item", 4);
    let (m, label, cb, loc) = (f.param(0), f.param(1), f.param(2), f.param(3));
    f.push(Call(None, "ui_check_open".into(), vec![m, loc]));
    let (popup, id, zero) = (load(&mut f, m, HMENU), new_call(&mut f, cb), k(&mut f, 0)); // MF_STRING
    let t = amp_wide(&mut f, label);
    f.push(CallImport(None, USER32, "AppendMenuW", vec![popup, zero, id, t]));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_menu_separator(menu, loc)
fn rt_ui_menu_separator() -> Func {
    let mut f = FnBuilder::new("rt_ui_menu_separator", 2);
    let (m, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![m, loc]));
    let (popup, flags, zero) = (load(&mut f, m, HMENU), k(&mut f, 0x800), k(&mut f, 0)); // MF_SEPARATOR
    f.push(CallImport(None, USER32, "AppendMenuW", vec![popup, flags, zero, zero]));
    f.push(Ret(None));
    f.finish()
}

// ---- dialogs ----

/// ui_dialog_owner() -> the window's HWND (0: none, or closed), called before any dialog: also gives the mouse back (a
/// handler that runs while the button is down would leave the dialog unreachable) and drops a pending WM_QUIT.
fn ui_dialog_owner() -> Func {
    let mut f = FnBuilder::new("ui_dialog_owner", 0);
    f.push(CallImport(None, USER32, "ReleaseCapture", vec![]));
    f.push(Call(None, "ui_drop_quit".into(), vec![]));
    let (win, owner) = (window(&mut f), f.vreg());
    let zero = k(&mut f, 0);
    f.push(Copy(owner, zero));
    when(&mut f, win, |f| {
        let (hwnd, closed) = (load(f, win, HWND), load(f, win, CLOSED));
        let v = pick(f, closed, zero, hwnd);
        f.push(Copy(owner, v));
    });
    f.push(Ret(Some(owner)));
    f.finish()
}

/// ui_dialog_owner() and the title for its dialog, that of the window (to be freed) or "Ruster" without one.
fn owner_and_title(f: &mut FnBuilder) -> (V, V) {
    let (owner, title) = (call(f, "ui_dialog_owner", vec![]), data(f, "ui_alert_title"));
    when(f, owner, |f| {
        let n = user(f, "GetWindowTextLengthW", vec![owner]);
        let (n, one) = (dword(f, n), k(f, 1));
        let room = bin(f, BinOp::Add, n, one);
        let size = bin(f, BinOp::Add, room, room);
        f.push(Call(Some(title), "rt_mem_alloc".into(), vec![size]));
        f.push(CallImport(None, USER32, "GetWindowTextW", vec![owner, title, room]));
    });
    (owner, title)
}

/// rt_ui_choose(msg, options, loc) -> int?: a task dialog with a button for each option, the first one the default. A line break
/// in an option becomes a space: a button has one line.
fn rt_ui_choose(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_ui_choose", 3);
    let (msg, options, loc) = (f.param(0), f.param(1), f.param(2));
    main_thread_only(&mut f, threaded, loc);
    let (n, zero) = (load(&mut f, options, 16), k(&mut f, 0));
    let empty = is(&mut f, Cond::E, n, 0);
    panic_if(&mut f, empty, "msg_ui_choose", loc);
    let (each, first, two) = (k(&mut f, TD_BUTTON_SIZE), k(&mut f, FIRST_ID), k(&mut f, 2)); // ids above IDCANCEL
    let size = bin(&mut f, BinOp::Mul, n, each);
    let buttons = call(&mut f, "rt_mem_alloc", vec![size]);
    let button = |f: &mut FnBuilder, i: V| { let off = bin(f, BinOp::Mul, i, each); bin(f, BinOp::Add, buttons, off) };
    count_loop(&mut f, n, 1, |f, i| {
        let (a, b) = (elem_at(f, options, i), button(f, i));
        let s = load(f, a, 0);
        let (text, id, len) = (amp_wide(f, s), bin(f, BinOp::Add, i, first), f.vreg());
        f.push(CallImport(Some(len), "kernel32.dll", "lstrlenW", vec![text]));
        let len = dword(f, len);
        let (blank, space) = (is(f, Cond::E, len, 0), k(f, 0x20));
        when(f, blank, |f| f.push(Store8(text, 0, space))); // Windows shows no dialog at all with an empty button
        count_loop(f, len, 1, |f, j| {
            let off = bin(f, BinOp::Mul, j, two);
            let (at, low, high) = (bin(f, BinOp::Add, text, off), f.vreg(), f.vreg());
            f.push(Load8(low, at, 0));
            f.push(Load8(high, at, 1));
            let below = is(f, Cond::L, low, 0x20);
            let control = cmp(f, Cond::G, below, high); // high 0 (any other is at least 1)
            when(f, control, |f| f.push(Store8(at, 0, space)));
        });
        f.push(Store32(b, 0, id));
        f.push(Store(b, TD_BUTTON_TEXT, text));
    });
    let (text, size, eight, (owner, title)) = (call(&mut f, "ui_wstr", vec![msg, zero]), k(&mut f, TD_SIZE), k(&mut f, 8), owner_and_title(&mut f));
    let (config, pressed, r) = (call(&mut f, "rt_mem_alloc", vec![size]), call(&mut f, "rt_mem_alloc", vec![eight]), f.vreg());
    // TaskDialogIndirect wants no hidden parent: a window before run()
    let visible = user(&mut f, "IsWindowVisible", vec![owner]); // 0 for no window
    let visible = dword(&mut f, visible);
    let parent = pick(&mut f, visible, owner, zero);
    let flags = k(&mut f, 0x1008); // TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW
    for (off, v) in [(0, size), (TD_FLAGS, flags), (TD_BUTTONS, n), (TD_DEFAULT, first)] { f.push(Store32(config, off, v)); }
    for (off, v) in [(TD_PARENT, parent), (TD_TITLE, title), (TD_CONTENT, text), (TD_BUTTON_LIST, buttons)] { f.push(Store(config, off, v)); }
    f.push(CallImport(None, "comctl32.dll", "TaskDialogIndirect", vec![config, pressed, zero, zero]));
    f.push(Load32(r, pressed, 0)); // IDCANCEL when closed; 0 when the window took the dialog with it, or it failed
    let i = bin(&mut f, BinOp::Sub, r, first);
    count_loop(&mut f, n, 1, |f, i| {
        let b = button(f, i);
        let text = load(f, b, TD_BUTTON_TEXT);
        f.push(Call(None, "rt_mem_free".into(), vec![text]));
    });
    when(&mut f, owner, |f| f.push(Call(None, "rt_mem_free".into(), vec![title])));
    for p in [buttons, text, config, pressed] { f.push(Call(None, "rt_mem_free".into(), vec![p])); }
    let some = cmp(&mut f, Cond::B, i, n); // unsigned
    crate::runtime::ret_int_opt(&mut f, i, some);
    f.finish()
}

/// rt_ui_alert(msg, loc): an OK box. rt_ui_ask(msg, loc) -> bool: a Yes/No box. Modal to the window while it is open,
/// and with its title.
fn rt_ui_message(name: &str, flags: i64, answer: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (msg, loc) = (f.param(0), f.param(1));
    main_thread_only(&mut f, threaded, loc);
    let zero = k(&mut f, 0);
    let t = call(&mut f, "ui_wstr", vec![msg, zero]);
    let ((owner, title), flags) = (owner_and_title(&mut f), k(&mut f, flags));
    let r = user(&mut f, "MessageBoxW", vec![owner, t, title, flags]);
    when(&mut f, owner, |f| f.push(Call(None, "rt_mem_free".into(), vec![title])));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    let r = dword(&mut f, r);
    let yes = is(&mut f, Cond::E, r, 6); // IDYES
    f.push(Ret(answer.then_some(yes)));
    f.finish()
}

/// rt_ui_open_file(loc) / rt_ui_save_file(name, loc) -> str?: the chosen path, none when cancelled.
/// The current directory is put back (OFN_NOCHANGEDIR does not work for the open dialog). A proposed name Windows does
/// not allow makes the dialog fail at once: it is shown again without one.
fn rt_ui_file(name: &str, save: bool, threaded: bool) -> Func {
    let mut f = FnBuilder::new(name, 1 + save as u32);
    let loc = f.param(save as u32);
    main_thread_only(&mut f, threaded, loc);
    let (zero, units, size) = (k(&mut f, 0), k(&mut f, PATH_UNITS), k(&mut f, 2 * PATH_UNITS));
    let (path, dir) = (call(&mut f, "rt_mem_alloc", vec![size]), call(&mut f, "rt_mem_alloc", vec![size]));
    if save {
        let name = f.param(0);
        let t = call(&mut f, "ui_wstr", vec![name, zero]);
        f.push(CallImport(None, "kernel32.dll", "lstrcpynW", vec![path, t, units]));
        f.push(Call(None, "rt_mem_free".into(), vec![t]));
    }
    f.push(CallImport(None, "kernel32.dll", "GetCurrentDirectoryW", vec![units, dir]));
    let (ofn_size, owner) = (k(&mut f, OFN_SIZE), call(&mut f, "ui_dialog_owner", vec![]));
    let ofn = call(&mut f, "rt_mem_alloc", vec![ofn_size]);
    f.push(Store(ofn, 0, ofn_size)); // lStructSize
    f.push(Store(ofn, OFN_OWNER, owner));
    f.push(Store(ofn, OFN_FILE, path));
    f.push(Store32(ofn, OFN_MAX_FILE, units));
    f.push(Store(ofn, OFN_INITIAL_DIR, dir)); // else Windows starts in the folder used last time
    // OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY, OFN_OVERWRITEPROMPT or OFN_FILEMUSTEXIST
    let flags = k(&mut f, 0x8_080c | if save { 0x2 } else { 0x1000 });
    f.push(Store32(ofn, OFN_FLAGS, flags));
    let sym = if save { "GetSaveFileNameW" } else { "GetOpenFileNameW" };
    let ok = f.vreg();
    f.push(CallImport(Some(ok), COMDLG32, sym, vec![ofn]));
    if save {
        let r = dword(&mut f, ok);
        let failed = is(&mut f, Cond::E, r, 0);
        when(&mut f, failed, |f| {
            let e = f.vreg();
            f.push(CallImport(Some(e), COMDLG32, "CommDlgExtendedError", vec![])); // 0: cancelled
            let e = dword(f, e);
            let bad_name = is(f, Cond::E, e, 0x3002); // FNERR_INVALIDFILENAME
            when(f, bad_name, |f| {
                f.push(Store(path, 0, zero));
                f.push(CallImport(Some(ok), COMDLG32, sym, vec![ofn]));
            });
        });
    }
    let ok = dword(&mut f, ok);
    f.push(CallImport(None, "kernel32.dll", "SetCurrentDirectoryW", vec![dir]));
    let (r, none) = (f.vreg(), data(&mut f, "opt_none"));
    f.push(Copy(r, none));
    when(&mut f, ok, |f| {
        let n = f.vreg();
        f.push(CallImport(Some(n), "kernel32.dll", "lstrlenW", vec![path]));
        let n = dword(f, n);
        let s = call(f, "ui_utf8", vec![path, n]);
        let some = crate::fs::result(f, 1, s);
        f.push(Copy(r, some));
    });
    for p in [path, dir, ofn] { f.push(Call(None, "rt_mem_free".into(), vec![p])); }
    f.push(Ret(Some(r)));
    f.finish()
}

// ---- mouse and keyboard ----

/// The signed 16-bit number at bit `shift` of v.
fn signed_word(f: &mut FnBuilder, v: V, shift: i64) -> V {
    let (shift, low, sign) = (k(f, shift), k(f, 0xffff), k(f, 0x8000));
    let v = bin(f, BinOp::Shr, v, shift);
    let v = bin(f, BinOp::And, v, low);
    let v = bin(f, BinOp::Xor, v, sign);
    bin(f, BinOp::Sub, v, sign)
}

/// ui_mouse(cv, msg, wparam, lparam): WM_MOUSEMOVE, WM_LBUTTONDOWN or WM_LBUTTONUP on a canvas. The mouse is captured
/// while the button is down, so on_drag and on_release also get places outside. Windows sends moves without a movement: ignored.
fn ui_mouse() -> Func {
    let mut f = FnBuilder::new("ui_mouse", 4);
    let (cv, msg, wp, lp) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (h, place, one) = (load(&mut f, cv, HWND), dword(&mut f, lp), k(&mut f, 1));
    let (dpi, c96) = (call(&mut f, "ui_canvas_dpi", vec![cv]), k(&mut f, 96));
    let at = [0, 16].map(|shift| {
        let v = signed_word(&mut f, place, shift);
        call(&mut f, "ui_scale", vec![v, c96, dpi])
    });
    let (down, moving) = (is(&mut f, Cond::E, msg, WM_LBUTTONDOWN), is(&mut f, Cond::E, msg, WM_MOUSEMOVE));
    let (pressed, moved, not_down, released) = (f.block(), f.block(), f.block(), f.block());
    f.push(Branch(down, pressed, not_down));
    f.switch_to(pressed);
    let (win, zero) = (window(&mut f), k(&mut f, 0)); // the click takes the keyboard from the widget that had it
    let top = load(&mut f, win, HWND);
    f.push(Store(win, FOCUS, zero));
    f.push(CallImport(None, USER32, "SetFocus", vec![top]));
    f.push(CallImport(None, USER32, "SetCapture", vec![h]));
    f.push(Store(cv, POINT, place));
    let cb = load(&mut f, cv, HANDLER2);
    fire(&mut f, cb, &at);
    f.push(Ret(None));
    f.switch_to(not_down);
    let capture = user(&mut f, "GetCapture", vec![]);
    let other = cmp(&mut f, Cond::Ne, capture, h);
    ret_when(&mut f, other, None);
    f.push(Branch(moving, moved, released));
    f.switch_to(moved);
    let (held, old) = (bin(&mut f, BinOp::And, wp, one), load(&mut f, cv, POINT)); // MK_LBUTTON
    let new = cmp(&mut f, Cond::Ne, old, place);
    let drag = bin(&mut f, BinOp::And, held, new);
    when(&mut f, drag, |f| {
        f.push(Store(cv, POINT, place));
        let cb = load(f, cv, HANDLER3);
        fire(f, cb, &at);
    });
    f.push(Ret(None));
    f.switch_to(released);
    f.push(CallImport(None, USER32, "ReleaseCapture", vec![])); // first: the handler may show a dialog
    let cb = load(&mut f, cv, HANDLER4);
    fire(&mut f, cb, &at);
    f.push(Ret(None));
    f.finish()
}

/// The names on_key gets with their key codes (VK_*): the ones that arrive even in a text, then the others.
const EVERYWHERE: &[(&str, u8)] = &[("Escape", 0x1b), ("F1", 0x70), ("F2", 0x71), ("F3", 0x72), ("F4", 0x73), ("F5", 0x74), ("F6", 0x75),
    ("F7", 0x76), ("F8", 0x77), ("F9", 0x78), ("F10", 0x79), ("F11", 0x7a), ("F12", 0x7b)];
const NOT_IN_TEXT: &[(&str, u8)] = &[("Left", 0x25), ("Up", 0x26), ("Right", 0x27), ("Down", 0x28), ("Home", 0x24), ("End", 0x23),
    ("PageUp", 0x21), ("PageDown", 0x22), ("Enter", 0x0d), ("Backspace", 0x08), ("Delete", 0x2e)];
/// Bytes from one name (an immortal str object) to the next.
const NAME_STRIDE: i64 = 40;

/// `ui_key_names`: the str objects. `ui_key_index`: for each key code its place there + 1, or 0.
fn key_tables() -> (Vec<u8>, Vec<u8>) {
    let (mut names, mut index) = (vec![], vec![0u8; 256]);
    for (i, (name, vk)) in EVERYWHERE.iter().chain(NOT_IN_TEXT).enumerate() {
        index[*vk as usize] = i as u8 + 1;
        names.extend(str_object(name));
        names.resize((i + 1) * NAME_STRIDE as usize, 0);
    }
    (names, index)
}

/// An immortal str (rc -1, no drop function).
fn str_object(s: &str) -> Vec<u8> {
    [&(-1i64).to_le_bytes()[..], &[0; 8], &(s.len() as i64).to_le_bytes(), s.as_bytes()].concat()
}

/// New str of the character with these UTF-16 units (a second one in the upper half).
fn one_char(f: &mut FnBuilder, units: V) -> V {
    let (eight, one) = (k(f, 8), k(f, 1));
    let buf = call(f, "rt_mem_alloc", vec![eight]);
    f.push(Store(buf, 0, units));
    let pair = is(f, Cond::G, units, 0xffff);
    let n = bin(f, BinOp::Add, pair, one);
    let s = call(f, "ui_utf8", vec![buf, n]);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    s
}

/// ui_key(win, msg) -> 1 when the message of the loop was a key that is used up here (Tab, Enter on a button or input,
/// Ctrl+A in a text, and what on_key gets), 0 to go on with it.
/// on_key: characters come from WM_CHAR, so the keyboard layout, dead keys and AltGr (Ctrl+Alt) are Windows' work; keys
/// with a name from WM_KEYDOWN. Keys for a text go to it alone, except the ones of EVERYWHERE and everything with Ctrl
/// but its own C, V, X, A and Z. A list and a drop-down also use the keys themselves, a text the named ones.
fn ui_key() -> Func {
    let mut f = FnBuilder::new("ui_key", 2);
    let (win, msg) = (f.param(0), f.param(1));
    let (zero, one, m, idx) = (k(&mut f, 0), k(&mut f, 1), f.vreg(), k(&mut f, GWLP_USERDATA));
    f.push(Load32(m, msg, MSG_MESSAGE));
    let (down, sys, chr) = (is(&mut f, Cond::E, m, WM_KEYDOWN), is(&mut f, Cond::E, m, WM_SYSKEYDOWN), is(&mut f, Cond::E, m, WM_CHAR));
    let any = bin(&mut f, BinOp::Or, down, sys);
    let any = bin(&mut f, BinOp::Or, any, chr);
    let other = is(&mut f, Cond::E, any, 0);
    ret_when(&mut f, other, Some(zero));
    // the widget with the focus, 0 for the window itself
    let (h, top, wp, lp) = (load(&mut f, msg, 0), load(&mut f, win, HWND), load(&mut f, msg, MSG_WPARAM), load(&mut f, msg, MSG_LPARAM));
    let (w, kind) = (f.vreg(), f.vreg());
    f.push(Copy(w, zero));
    f.push(Copy(kind, zero));
    let child = cmp(&mut f, Cond::Ne, h, top);
    when(&mut f, child, |f| f.push(CallImport(Some(w), USER32, "GetWindowLongPtrW", vec![h, idx])));
    when(&mut f, w, |f| f.push(Load(kind, w, KIND)));
    let one_of = |f: &mut FnBuilder, v: V, xs: &[i64]| {
        let r = f.vreg();
        f.push(Copy(r, zero));
        for &x in xs {
            let hit = is(f, Cond::E, v, x);
            f.push(Bin(BinOp::Or, r, r, hit));
        }
        r
    };
    let (text, button, lists) = (one_of(&mut f, kind, &[TEXTBOX, INPUT]), is(&mut f, Cond::E, kind, BUTTON), one_of(&mut f, kind, &[LISTBOX, DROPDOWN]));
    let key_down = |f: &mut FnBuilder, vk: i64| {
        let (vk, high) = (k(f, vk), k(f, 0x8000));
        let s = user(f, "GetKeyState", vec![vk]); // a SHORT
        let s = bin(f, BinOp::And, s, high);
        cmp(f, Cond::Ne, s, zero)
    };

    let tab = is(&mut f, Cond::E, wp, 9);
    let tab = bin(&mut f, BinOp::And, tab, down);
    let (moves, no_tab) = (f.block(), f.block());
    f.push(Branch(tab, moves, no_tab));
    f.switch_to(moves);
    let (from, back) = (pick(&mut f, child, h, zero), key_down(&mut f, 0x10)); // VK_SHIFT
    let to = user(&mut f, "GetNextDlgTabItem", vec![top, from, back]);
    let show = k(&mut f, 0x1_0002); // UIS_CLEAR, UISF_HIDEFOCUS: draw focus rectangles from now on
    send(&mut f, top, WM_CHANGEUISTATE, show, zero);
    when(&mut f, to, |f| {
        f.push(CallImport(None, USER32, "SetFocus", vec![to]));
        let w = user(f, "GetWindowLongPtrW", vec![to, idx]);
        let kind = load(f, w, KIND);
        let input = is(f, Cond::E, kind, INPUT);
        let all = k(f, -1);
        when(f, input, |f| { send(f, to, EM_SETSEL, zero, all); });
    });
    f.push(Ret(Some(one)));
    f.switch_to(no_tab);

    // Alt+F4, bit 29: Alt is down. What DefWindowProcW does; a drop-down may keep the key (Wine's does).
    let (f4, alt) = (is(&mut f, Cond::E, wp, 0x73), k(&mut f, 1 << 29));
    let alt = bin(&mut f, BinOp::And, lp, alt);
    let alt = cmp(&mut f, Cond::Ne, alt, zero);
    let shut = bin(&mut f, BinOp::And, f4, alt);
    let shut = bin(&mut f, BinOp::And, shut, sys);
    let (close, no_close) = (f.block(), f.block());
    f.push(Branch(shut, close, no_close));
    f.switch_to(close);
    let (command, sc_close) = (k(&mut f, 0x112), k(&mut f, 0xf060)); // WM_SYSCOMMAND, SC_CLOSE
    f.push(CallImport(None, USER32, "PostMessageW", vec![top, command, sc_close, zero]));
    f.push(Ret(Some(one)));
    f.switch_to(no_close);

    // an open drop-down list has the keyboard for itself (Enter and Escape close it)
    let drop = is(&mut f, Cond::E, kind, DROPDOWN);
    let open = f.vreg();
    f.push(Copy(open, zero));
    when(&mut f, drop, |f| {
        let r = send(f, h, CB_GETDROPPEDSTATE, zero, zero);
        let r = dword(f, r);
        f.push(Copy(open, r));
    });
    ret_when(&mut f, open, Some(zero));
    let cb = load(&mut f, win, ON_KEY);
    let no_cb = is(&mut f, Cond::E, cb, 0);
    // after a handler: used up, except where the widget `also` wants it, unless the window is gone
    let finish = |f: &mut FnBuilder, also: V| {
        let closed = load(f, win, CLOSED);
        ret_when(f, closed, Some(one));
        let used = is(f, Cond::E, also, 0);
        f.push(Ret(Some(used)));
    };

    let (character, named, low16) = (f.block(), f.block(), k(&mut f, 0xffff));
    f.push(Branch(chr, character, named));
    f.switch_to(character);
    let c = bin(&mut f, BinOp::And, wp, low16);
    let (control, delete, space) = (is(&mut f, Cond::L, c, 0x20), is(&mut f, Cond::E, c, 0x7f), is(&mut f, Cond::E, c, 0x20));
    let press = bin(&mut f, BinOp::And, space, button); // Space presses the button when it goes up
    let (ctrl, alt) = (key_down(&mut f, 0x11), key_down(&mut f, 0x12)); // VK_CONTROL, VK_MENU
    let again = cmp(&mut f, Cond::G, ctrl, alt); // Ctrl+Space came as a key already, but not AltGr (both)
    let skip = [text, no_cb, control, delete, again].into_iter().fold(press, |a, b| bin(&mut f, BinOp::Or, a, b));
    ret_when(&mut f, skip, Some(zero));
    let (mask, high) = (k(&mut f, 0xfc00), data(&mut f, "ui_high_surrogate"));
    let half = bin(&mut f, BinOp::And, c, mask);
    let first_half = is(&mut f, Cond::E, half, 0xd800);
    let (keep, whole) = (f.block(), f.block());
    f.push(Branch(first_half, keep, whole));
    f.switch_to(keep);
    f.push(Store(high, 0, c));
    f.push(Ret(Some(one)));
    f.switch_to(whole);
    let (second_half, c16, units) = (is(&mut f, Cond::E, half, 0xdc00), k(&mut f, 16), f.vreg());
    f.push(Copy(units, c));
    when(&mut f, second_half, |f| {
        let first = load(f, high, 0);
        let second = bin(f, BinOp::Shl, c, c16);
        f.push(Bin(BinOp::Or, units, first, second));
    });
    let s = one_char(&mut f, units);
    fire(&mut f, cb, &[s]);
    finish(&mut f, lists);

    f.switch_to(named);
    let (f10, c29) = (is(&mut f, Cond::E, wp, 0x79), k(&mut f, 29)); // F10 comes as a system key; bit 29: Alt is down
    let alt = bin(&mut f, BinOp::Shr, lp, c29);
    let alt = bin(&mut f, BinOp::And, alt, one);
    let not_f10 = bin(&mut f, BinOp::Xor, f10, one);
    let with_alt = bin(&mut f, BinOp::Or, alt, not_f10);
    let system = bin(&mut f, BinOp::And, sys, with_alt);
    ret_when(&mut f, system, Some(zero));
    let (ctrl, alt) = (key_down(&mut f, 0x11), key_down(&mut f, 0x12)); // VK_CONTROL, VK_MENU
    let not_alt = bin(&mut f, BinOp::Xor, alt, one);
    let ctrl = bin(&mut f, BinOp::And, ctrl, not_alt); // both: AltGr
    let enter = is(&mut f, Cond::E, wp, 0x0d);
    let (input, list) = (is(&mut f, Cond::E, kind, INPUT), is(&mut f, Cond::E, kind, LISTBOX));
    let [press, go, open] = [button, input, list].map(|focus| bin(&mut f, BinOp::And, enter, focus));
    let go = cmp(&mut f, Cond::G, go, ctrl); // Ctrl+Enter is a key for on_key
    let (pressed, not_pressed) = (f.block(), f.block());
    f.push(Branch(press, pressed, not_pressed));
    f.switch_to(pressed);
    let c30 = k(&mut f, 30); // bit 30: a repeat of a key held down
    let repeat = bin(&mut f, BinOp::Shr, lp, c30);
    let repeat = bin(&mut f, BinOp::And, repeat, one);
    ret_when(&mut f, repeat, Some(one));
    f.push(Call(None, "rt_ui_click".into(), vec![w, zero]));
    f.push(Ret(Some(one)));
    f.switch_to(not_pressed);
    let (entered, not_entered) = (f.block(), f.block());
    f.push(Branch(go, entered, not_entered));
    f.switch_to(entered);
    let enter_cb = load(&mut f, w, HANDLER2);
    fire(&mut f, enter_cb, &[]);
    f.push(Ret(Some(one))); // never to the edit, which would beep
    f.switch_to(not_entered);
    when(&mut f, open, |f| {
        let (app, opened) = (k(f, WM_APP), k(f, OPENED));
        f.push(CallImport(None, USER32, "PostMessageW", vec![top, app, opened, h]));
    });
    let own = one_of(&mut f, wp, &[b'C' as i64, b'V' as i64, b'X' as i64, b'A' as i64, b'Z' as i64]);
    let select_all = is(&mut f, Cond::E, wp, b'A' as i64);
    let select_all = bin(&mut f, BinOp::And, select_all, text);
    let select_all = bin(&mut f, BinOp::And, select_all, ctrl);
    let (selects, no_select) = (f.block(), f.block());
    f.push(Branch(select_all, selects, no_select));
    f.switch_to(selects); // a multi-line edit does not know Ctrl+A itself
    let all = k(&mut f, -1);
    send(&mut f, h, EM_SETSEL, zero, all);
    f.push(Ret(Some(one)));
    f.switch_to(no_select);
    // Escape never reaches an edit: one that has been part of a dialog answers it by closing its parent
    let escape = is(&mut f, Cond::E, wp, 0x1b);
    let dropped = bin(&mut f, BinOp::And, escape, text);
    ret_when(&mut f, no_cb, Some(dropped));
    let (table, c255, i) = (data(&mut f, "ui_key_index"), k(&mut f, 255), f.vreg());
    let vk = bin(&mut f, BinOp::And, wp, c255);
    let at = bin(&mut f, BinOp::Add, table, vk);
    f.push(Load8(i, at, 0));
    let anywhere = is(&mut f, Cond::B, i, EVERYWHERE.len() as i64 + 1);
    let (named, character, go) = (f.block(), f.block(), f.block());
    let (name, also) = (f.vreg(), f.vreg());
    f.push(Copy(also, zero));
    f.push(Branch(i, named, character));
    f.switch_to(named);
    let exempt = bin(&mut f, BinOp::Or, anywhere, ctrl);
    let texts_own = cmp(&mut f, Cond::G, text, exempt);
    ret_when(&mut f, texts_own, Some(zero));
    let moves = cmp(&mut f, Cond::G, text, anywhere); // Ctrl+Left: also to the text
    f.push(Copy(also, moves));
    let (names, stride) = (data(&mut f, "ui_key_names"), k(&mut f, NAME_STRIDE));
    let i = bin(&mut f, BinOp::Sub, i, one);
    let off = bin(&mut f, BinOp::Mul, i, stride);
    f.push(Bin(BinOp::Add, name, names, off));
    f.push(Jump(go));
    // Without Ctrl it comes again as WM_CHAR. With Ctrl: what the key types without Shift, letters in upper case.
    f.switch_to(character);
    let to_char = k(&mut f, 2); // MAPVK_VK_TO_CHAR
    let c = user(&mut f, "MapVirtualKeyW", vec![wp, to_char]);
    let c = bin(&mut f, BinOp::And, c, low16);
    let texts_own = bin(&mut f, BinOp::And, text, own);
    let (no_ctrl, no_char) = (bin(&mut f, BinOp::Xor, ctrl, one), is(&mut f, Cond::L, c, 0x20)); // Shift, Tab ..
    let skip = bin(&mut f, BinOp::Or, no_ctrl, no_char);
    let skip = bin(&mut f, BinOp::Or, skip, texts_own);
    ret_when(&mut f, skip, Some(zero));
    let s = one_char(&mut f, c);
    f.push(Copy(name, s));
    f.push(Jump(go));
    f.switch_to(go);
    when(&mut f, ctrl, |f| {
        let (pre, base) = (data(f, "ui_key_ctrl"), f.vreg());
        f.push(Copy(base, name));
        f.push(Call(Some(name), "rt_str_concat".into(), vec![pre, base]));
        f.push(Call(None, "rt_dec".into(), vec![base]));
    });
    fire(&mut f, cb, &[name]);
    let also = bin(&mut f, BinOp::Or, also, lists);
    finish(&mut f, also);
    f.finish()
}

// ---- circles ----

/// rt_ui_circle / rt_ui_fill_circle(cv, x, y, r, loc): every point at most r from (x, y), nothing for r < 1.
/// Ellipse draws inside its box, whose right and bottom edges are excluded, like Rectangle's. line_width is not for the filled
/// one: its edge is drawn with the pen every device context has.
fn rt_ui_circle(name: &str, fill: bool) -> Func {
    let mut f = FnBuilder::new(name, 5);
    let (cv, x, y, r, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let none = is(&mut f, Cond::L, r, 1);
    ret_when(&mut f, none, None);
    let (left, top) = (bin(&mut f, BinOp::Sub, x, r), bin(&mut f, BinOp::Sub, y, r));
    let (right, bottom) = (bin(&mut f, BinOp::Add, x, r), bin(&mut f, BinOp::Add, y, r));
    let p = to_px(&mut f, cv, &[left, top, right, bottom]);
    let one = k(&mut f, 1);
    let (right, bottom) = (bin(&mut f, BinOp::Add, p[2], one), bin(&mut f, BinOp::Add, p[3], one));
    let brush = if fill { load(&mut f, cv, BRUSH) } else {
        let hollow = k(&mut f, 5); // NULL_BRUSH
        gdi(&mut f, "GetStockObject", vec![hollow])
    };
    let old = gdi(&mut f, "SelectObject", vec![dc, brush]);
    let edge = fill.then(|| {
        let (color, pen) = (load(&mut f, cv, COLOR), k(&mut f, 19)); // DC_PEN: 1 px
        f.push(CallImport(None, GDI32, "SetDCPenColor", vec![dc, color]));
        let pen = gdi(&mut f, "GetStockObject", vec![pen]);
        gdi(&mut f, "SelectObject", vec![dc, pen])
    });
    f.push(CallImport(None, GDI32, "Ellipse", vec![dc, p[0], p[1], right, bottom]));
    for v in [Some(old), edge].into_iter().flatten() { f.push(CallImport(None, GDI32, "SelectObject", vec![dc, v])); }
    f.push(Ret(None));
    f.finish()
}

pub(super) fn add_widgets(m: &mut Module, threaded: bool) {
    m.funcs.extend([ui_px(), ui_measure(), ui_add(), ui_layout(), ui_widget(), ui_set_label(), ui_selection(), ui_command(), ui_mouse_on_selection(), ui_notified(),
        ui_call(), ui_dialog_owner(), ui_mouse(), ui_key(),
        rt_ui_box("rt_ui_row", ROW), rt_ui_box("rt_ui_column", COLUMN),
        rt_ui_labelled("rt_ui_label", LABEL, "ui_static_class", LABEL_STYLE),
        rt_ui_labelled("rt_ui_button", BUTTON, "ui_button_class", WS_TABSTOP), // BS_PUSHBUTTON is 0
        rt_ui_labelled("rt_ui_checkbox", CHECKBOX, "ui_button_class", WS_TABSTOP | BS_AUTOCHECKBOX),
        rt_ui_label_size(), rt_ui_label_color(), rt_ui_relabel("rt_ui_label_set_text"), rt_ui_relabel("rt_ui_button_set_text"),
        rt_ui_checked(), rt_ui_set_checked(), rt_ui_set_enabled(), rt_ui_input(), rt_ui_listbox(), rt_ui_dropdown(),
        rt_ui_set_items("rt_ui_list_set_items", LB, false), rt_ui_set_items("rt_ui_drop_set_items", CB, true),
        rt_ui_selected("rt_ui_list_selected"), rt_ui_selected("rt_ui_drop_selected"),
        rt_ui_select("rt_ui_list_select", LB), rt_ui_select("rt_ui_drop_select", CB),
        rt_ui_set_width(), rt_ui_every(), rt_ui_timer_stop(), rt_ui_timer_set_ms(), rt_ui_menu(), rt_ui_menu_item(), rt_ui_menu_separator(),
        rt_ui_message("rt_ui_alert", 0, false, threaded), rt_ui_message("rt_ui_ask", 4, true, threaded), // MB_OK, MB_YESNO
        rt_ui_choose(threaded), rt_ui_file("rt_ui_open_file", false, threaded), rt_ui_file("rt_ui_save_file", true, threaded),
        rt_ui_circle("rt_ui_circle", false), rt_ui_circle("rt_ui_fill_circle", true)]);
    m.funcs.extend([("rt_ui_on_click", HANDLER), ("rt_ui_input_on_change", HANDLER), ("rt_ui_textbox_on_change", HANDLER), ("rt_ui_input_on_enter", HANDLER2),
        ("rt_ui_check_on_change", HANDLER), ("rt_ui_list_on_select", HANDLER), ("rt_ui_list_on_open", HANDLER2),
        ("rt_ui_drop_on_select", HANDLER), ("rt_ui_canvas_on_click", HANDLER2), ("rt_ui_on_drag", HANDLER3), ("rt_ui_on_release", HANDLER4),
        ("rt_ui_on_key", ON_KEY), ("rt_ui_on_close", ON_CLOSE)].map(|(name, off)| set_handler(name, off)));
    m.rodata.push(("msg_ui_timer".into(), lp(b"timer needs at least 1 ms")));
    m.rodata.push(("msg_ui_choose".into(), lp(b"choose needs at least one option")));
    for (n, s) in [("ui_static_class", "STATIC"), ("ui_listbox_class", "LISTBOX"), ("ui_combobox_class", "COMBOBOX")] {
        m.rodata.push((n.into(), wide(s)));
    }
    let (names, index) = key_tables();
    m.rodata.extend([("ui_key_names".into(), names), ("ui_key_index".into(), index), ("ui_key_ctrl".into(), str_object("Ctrl+"))]);
    m.data.push(("ui_high_surrogate".into(), 8));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// commdlg.h, for x64
    #[repr(C)]
    struct OPENFILENAMEW { struct_size: u32, owner: usize, instance: usize, filter: usize, custom_filter: usize, max_cust_filter: u32,
        filter_index: u32, file: usize, max_file: u32, file_title: usize, max_file_title: u32, initial_dir: usize, title: usize,
        flags: u32, file_offset: u16, file_extension: u16, def_ext: usize, cust_data: isize, hook: usize, template_name: usize,
        reserved: usize, reserved2: u32, flags_ex: u32 }

    #[test]
    fn openfilenamew_layout() {
        type O = OPENFILENAMEW;
        let offs = [offset_of!(O, owner), offset_of!(O, file), offset_of!(O, max_file), offset_of!(O, initial_dir), offset_of!(O, flags),
            offset_of!(O, def_ext), offset_of!(O, flags_ex)];
        assert_eq!((size_of::<O>(), offs), (152, [8, 48, 56, 80, 96, 104, 148]));
        assert_eq!((OFN_SIZE as usize, offs[0], offs[1]), (size_of::<O>(), OFN_OWNER as usize, OFN_FILE as usize));
        assert_eq!((offs[2], offs[3], offs[4]), (OFN_MAX_FILE as usize, OFN_INITIAL_DIR as usize, OFN_FLAGS as usize));
    }

    /// commctrl.h (between pshpack1.h and poppack.h), for x64
    #[repr(C, packed)]
    struct TASKDIALOGCONFIG { cb_size: u32, parent: usize, instance: usize, flags: i32, common_buttons: i32, window_title: usize,
        main_icon: usize, main_instruction: usize, content: usize, n_buttons: u32, buttons: usize, default_button: i32,
        n_radio_buttons: u32, radio_buttons: usize, default_radio_button: i32, verification: usize, expanded_info: usize,
        expanded_control: usize, collapsed_control: usize, footer_icon: usize, footer: usize, callback: usize, callback_data: isize,
        width: u32 }
    #[repr(C, packed)]
    struct TASKDIALOG_BUTTON { id: i32, text: usize }

    #[test]
    fn taskdialogconfig_layout() {
        type T = TASKDIALOGCONFIG;
        let offs = [offset_of!(T, parent), offset_of!(T, flags), offset_of!(T, window_title), offset_of!(T, content), offset_of!(T, n_buttons),
            offset_of!(T, buttons), offset_of!(T, default_button), offset_of!(T, width)];
        assert_eq!((size_of::<T>(), offs), (160, [4, 20, 28, 52, 60, 64, 72, 156]));
        let used = [TD_PARENT, TD_FLAGS, TD_TITLE, TD_CONTENT, TD_BUTTONS, TD_BUTTON_LIST, TD_DEFAULT].map(|o| o as usize);
        assert_eq!((TD_SIZE as usize, &used[..]), (size_of::<T>(), &offs[..7]));
        assert_eq!((TD_BUTTON_SIZE as usize, TD_BUTTON_TEXT as usize), (size_of::<TASKDIALOG_BUTTON>(), offset_of!(TASKDIALOG_BUTTON, text)));
    }

    /// What Wine allows but Windows does not: an empty button text and a hidden parent.
    #[test]
    fn choose_keeps_to_the_rules_of_task_dialogs() {
        let f = rt_ui_choose(false);
        let at = |p: &dyn Fn(&crate::ir::Inst) -> bool| f.blocks.iter().flatten().position(|i| p(i)).unwrap();
        let shown = at(&|i| matches!(i, CallImport(_, _, "TaskDialogIndirect", _)));
        assert!(at(&|i| matches!(i, CallImport(_, _, "IsWindowVisible", _))) < shown);
        assert!(at(&|i| matches!(i, Store8(_, 0, _))) < shown);
        let owner = f.blocks.iter().flatten().find_map(|i| match i { CallImport(_, _, "IsWindowVisible", a) => Some(a[0]), _ => None }).unwrap();
        assert!(!f.blocks.iter().flatten().any(|i| matches!(i, Store(_, TD_PARENT, v) if *v == owner)));
    }

    /// Every key code leads to its own name, a str object that is never freed.
    #[test]
    fn key_names() {
        let (names, index) = key_tables();
        let name = |vk: u8| {
            let at = (index[vk as usize] as usize).checked_sub(1)? * NAME_STRIDE as usize;
            assert_eq!(names[at..at + 16], [[0xff; 8], [0; 8]].concat());
            let len = names[at + 16] as usize;
            Some(String::from_utf8(names[at + 24..at + 24 + len].to_vec()).unwrap())
        };
        for (vk, want) in [(0x1b, "Escape"), (0x70, "F1"), (0x79, "F10"), (0x7b, "F12"), (0x25, "Left"), (0x2e, "Delete"), (0x22, "PageDown"), ] {
            assert_eq!(name(vk).as_deref(), Some(want));
        }
        assert_eq!((name(0x20), name(0x09), name(b'A')), (None, None, None)); // characters, and Tab that moves the focus
        assert_eq!(names.len(), index.iter().filter(|&&i| i > 0).count() * NAME_STRIDE as usize);
    }

    /// While the window is minimized its client area is empty: set_text() in a timer must not shrink everything to nothing.
    #[test]
    fn minimized_window_keeps_its_layout() {
        let f = ui_layout();
        let syms: Vec<&str> = f.blocks.iter().flatten().filter_map(|i| match i { CallImport(_, _, s, _) => Some(*s), _ => None }).collect();
        assert_eq!(syms[..2], ["IsIconic", "GetClientRect"]);
    }

    /// Measuring a text gives back what it takes from Windows: its device context, with the font it had.
    #[test]
    fn measuring_restores_the_context() {
        let f = ui_measure();
        let syms: Vec<&str> = f.blocks.iter().flatten().filter_map(|i| match i { CallImport(_, _, s, _) => Some(*s), _ => None }).collect();
        assert_eq!(syms, ["GetDC", "SelectObject", "DrawTextW", "SelectObject", "ReleaseDC"]);
    }
}
