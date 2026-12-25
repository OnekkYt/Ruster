//! `ui` runtime for the Linux target (GTK 3): one top-level window with vertical GtkBox layout,
//! scrolled GtkTextView, GtkButton, GtkDrawingArea (Cairo/Pango), and GtkMessageDialog. The widgets and dialogs of
//! milestone 9 are in `ui_linux_widgets.rs`.
//! Window object (`ui_window_drop`): [16] GtkWindow*, [24] closed, [32] children list (owned),
//! [40] GtkBox*, [48] the widget that gets the first focus (non-owning), [56] close_pending, [64] GtkBox* around the menu bar and [40],
//! [72] GtkMenuBar* or 0, [80] on_key closure (owned), [88] on_close closure (owned), [96] 1 while that runs.
//! Widget object (`ui_widget_drop`; also a box, a menu, a menu item and a timer; all are in the window's children list):
//! [16] GObject*, [24] closed, [32] handler closure (owned), [40] by kind: cairo_t* of a canvas while draw runs, GtkBox*
//! of a box, last selected index of a list box; [48], [56] more handler closures (owned), [64] GSource id of a timer or of a
//! text box that is about to run its on_change, [72] a fourth handler closure (owned), [80] by kind: size of the text a canvas
//! draws, or of a label's; 0 for the usual one; [88] colour of a label (1 << 24 | r << 16 | g << 8 | b) or 0.
//! Layout: every box is a GtkBox; the children that share its free space have the same size through a GtkSizeGroup
//! (GtkBox alone would share only what is left over beyond their natural sizes), and are expanded by GTK's
//! hexpand/vexpand, which spreads from a widget to the boxes around it.
use crate::ir::{Abi, BinOp, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, bytes, call, cmp, count_loop, data, elem_at, k, load, lp, panic_if, str_new};
use crate::x86::Cond;

pub(crate) const LIBC: &str = "libc.so.6";
pub(crate) const GLIB: &str = "libglib-2.0.so.0";
pub(crate) const GOBJECT: &str = "libgobject-2.0.so.0";
pub(crate) const GTK: &str = "libgtk-3.so.0";
pub(crate) const CAIRO: &str = "libcairo.so.2";
pub(crate) const PANGO: &str = "libpango-1.0.so.0";
const PANGOCAIRO: &str = "libpangocairo-1.0.so.0";

// Window object fields
pub(crate) const GTK_WIDGET: i32 = 16;
pub(crate) const CLOSED: i32 = 24;
const CHILDREN: i32 = 32;
pub(crate) const BOX: i32 = 40;
pub(crate) const FIRST_TEXT: i32 = 48;
const CLOSE_PENDING: i32 = 56;
pub(crate) const OUTER: i32 = 64;
pub(crate) const MENU_BAR: i32 = 72;
pub(crate) const ON_KEY: i32 = 80;
pub(crate) const ON_CLOSE: i32 = 88;
const CLOSING: i32 = 96;
const WINDOW_SIZE: i64 = 104;

// Widget object fields (GTK_WIDGET and CLOSED match Window; BOX of a box too)
pub(crate) const HANDLER: i32 = 32;
const CAIRO_CR: i32 = 40;
pub(crate) const LAST_INDEX: i32 = 40;
pub(crate) const HANDLER2: i32 = 48;
pub(crate) const HANDLER3: i32 = 56;
pub(crate) const SOURCE: i32 = 64;
pub(crate) const HANDLER4: i32 = 72;
pub(crate) const TEXT_SIZE: i32 = 80;
pub(crate) const COLOR: i32 = 88;
const WIDGET_SIZE: i64 = 96;
const HANDLERS: [i32; 4] = [HANDLER, HANDLER2, HANDLER3, HANDLER4];

/// `ui_attach_widget`: shares the free width of a row, the free height of a column.
pub(crate) const WIDE: i64 = 1;
pub(crate) const HIGH: i64 = 2;

// GTK 3 constants
const GTK_WINDOW_TOPLEVEL: i64 = 0;
pub(crate) const GTK_ORIENTATION_HORIZONTAL: i64 = 0;
pub(crate) const GTK_ORIENTATION_VERTICAL: i64 = 1;
const GTK_ALIGN_START: i64 = 1;
const GTK_SIZE_GROUP_VERTICAL: i64 = 2;
pub(crate) const GTK_POLICY_AUTOMATIC: i64 = 1;
pub(crate) const GTK_SHADOW_IN: i64 = 1;
const GTK_WRAP_WORD_CHAR: i64 = 3;
const MARGIN: i64 = 8;
pub(crate) const MIN_BUTTON: i64 = 75;
const TEXT_ITER_SIZE: i64 = 128;

pub(crate) fn sysv(f: &mut FnBuilder, lib: &'static str, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallSysV(Some(r), lib, sym, args, vec![]));
    r
}

pub(crate) fn sysv_void(f: &mut FnBuilder, lib: &'static str, sym: &'static str, args: Vec<V>) {
    f.push(CallSysV(None, lib, sym, args, vec![]));
}

pub(crate) fn cairo_void(f: &mut FnBuilder, sym: &'static str, iargs: Vec<V>, fargs: Vec<V>) {
    f.push(CallSysV(None, CAIRO, sym, iargs, fargs));
}

pub(crate) fn u32_mask(f: &mut FnBuilder, v: V) -> V {
    let mask = k(f, 0xffff_ffff);
    bin(f, BinOp::And, v, mask)
}

pub(crate) fn f64_k(f: &mut FnBuilder, val: f64) -> V { k(f, val.to_bits() as i64) }

pub(crate) fn int_to_f(f: &mut FnBuilder, v: V) -> V {
    let r = f.vreg();
    f.push(IntToF(r, v));
    r
}

pub(crate) fn fbin(f: &mut FnBuilder, op: FOp, a: V, b: V) -> V {
    let r = f.vreg();
    f.push(FBin(op, r, a, b));
    r
}

/// v, but at least lo and at most hi
pub(crate) fn clamp(f: &mut FnBuilder, v: V, lo: i64, hi: i64) -> V {
    let (r, lo, hi, below, above, check_hi, done) = (f.vreg(), k(f, lo), k(f, hi), f.block(), f.block(), f.block(), f.block());
    f.push(Copy(r, v));
    let lt = cmp(f, Cond::L, v, lo);
    f.push(Branch(lt, below, check_hi));
    f.switch_to(below);
    f.push(Copy(r, lo));
    f.push(Jump(done));
    f.switch_to(check_hi);
    let gt = cmp(f, Cond::G, r, hi);
    f.push(Branch(gt, above, done));
    f.switch_to(above);
    f.push(Copy(r, hi));
    f.push(Jump(done));
    f.switch_to(done);
    r
}

fn clamp_min1(f: &mut FnBuilder, v: V) -> V {
    let (r, one, below, done) = (f.vreg(), k(f, 1), f.block(), f.block());
    f.push(Copy(r, v));
    let lt = cmp(f, Cond::L, v, one);
    f.push(Branch(lt, below, done));
    f.switch_to(below);
    f.push(Copy(r, one));
    f.push(Jump(done));
    f.switch_to(done);
    r
}

/// Panics unless this is the main thread (only threaded programs have others).
pub(crate) fn main_thread_only(f: &mut FnBuilder, threaded: bool, loc: V) {
    if threaded {
        let (zero, tls) = (k(f, 0), call(f, "os_tls_get", vec![]));
        let main = load(f, tls, crate::runtime::TLS_IS_MAIN);
        let not_main = cmp(f, Cond::E, main, zero);
        panic_if(f, not_main, "msg_ui_main_thread", loc);
    }
}

/// Calls the closure `cb` with `args`, holding it for the time of the call: the handler may replace itself.
pub(crate) fn run_handler(f: &mut FnBuilder, cb: V, args: &[V]) {
    f.push(Call(None, "rt_inc".into(), vec![cb]));
    let code = load(f, cb, 16);
    f.push(CallInd(None, code, [&[cb], args].concat()));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
}

/// g_signal_connect(gw, signal, cb, w); `sig` is a rodata name.
pub(crate) fn connect(f: &mut FnBuilder, gw: V, sig: &str, cb: &str, w: V) {
    let (zero, sig, code) = (k(f, 0), data(f, sig), f.vreg());
    f.push(AddrFunc(code, cb.into()));
    sysv_void(f, GOBJECT, "g_signal_connect_data", vec![gw, sig, code, w, zero, zero]);
}

/// ui_gtk_init(loc): lazily runs gtk_init_check(NULL, NULL) once; panics `cannot create the window` on failure.
fn ui_gtk_init() -> Func {
    let mut f = FnBuilder::new("ui_gtk_init", 1);
    let loc = f.param(0);
    let (inited, zero, one, init, done) = (data(&mut f, "ui_gtk_inited"), k(&mut f, 0), k(&mut f, 1), f.block(), f.block());
    let already = load(&mut f, inited, 0);
    f.push(Branch(already, done, init));
    f.switch_to(init);
    let ok = sysv(&mut f, GTK, "gtk_init_check", vec![zero, zero]);
    let ok = u32_mask(&mut f, ok);
    let failed = cmp(&mut f, Cond::E, ok, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);
    f.push(Store(inited, 0, one));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// ui_utf8_cstr(s) -> NUL-terminated valid UTF-8 C string allocated by GLib (caller frees with g_free).
/// Invalid UTF-8 sequences become U+FFFD; truncates at the first NUL like Windows.
fn ui_utf8_cstr() -> Func {
    let mut f = FnBuilder::new("ui_utf8_cstr", 1);
    let s = f.param(0);
    let (zero, m1) = (k(&mut f, 0), k(&mut f, -1));
    let c = call(&mut f, "ui_cstr", vec![s, zero]);
    let valid = sysv(&mut f, GLIB, "g_utf8_make_valid", vec![c, m1]);
    f.push(Call(None, "rt_mem_free".into(), vec![c]));
    f.push(Ret(Some(valid)));
    f.finish()
}

/// ui_str(cstr) -> new Ruster string (the C string stays with the caller).
fn ui_str() -> Func {
    let mut f = FnBuilder::new("ui_str", 1);
    let cstr = f.param(0);
    let len = sysv(&mut f, LIBC, "strlen", vec![cstr]);
    let s = str_new(&mut f, len);
    let dst = bytes(&mut f, s);
    f.push(Call(None, "rt_memcpy".into(), vec![dst, cstr, len]));
    f.push(Ret(Some(s)));
    f.finish()
}

/// ui_check_open(obj, loc): panics `the window is closed` once the window was destroyed.
fn ui_check_open() -> Func {
    let mut f = FnBuilder::new("ui_check_open", 2);
    let (obj, loc) = (f.param(0), f.param(1));
    let closed = load(&mut f, obj, CLOSED);
    panic_if(&mut f, closed, "msg_ui_closed", loc);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_window(title, w, h, loc) -> window: creates one top-level GtkWindow with a vertical GtkBox.
fn rt_ui_window(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_ui_window", 4);
    let (title, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (made, zero, one) = (data(&mut f, "ui_window_made"), k(&mut f, 0), k(&mut f, 1));
    main_thread_only(&mut f, threaded, loc);
    let again = load(&mut f, made, 0);
    panic_if(&mut f, again, "msg_ui_one_window", loc);
    f.push(Call(None, "ui_gtk_init".into(), vec![loc]));
    f.push(Store(made, 0, one));

    let toplevel = k(&mut f, GTK_WINDOW_TOPLEVEL);
    let gw = sysv(&mut f, GTK, "gtk_window_new", vec![toplevel]);
    let failed = cmp(&mut f, Cond::E, gw, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);
    sysv_void(&mut f, GOBJECT, "g_object_ref_sink", vec![gw]);

    let ctitle = call(&mut f, "ui_utf8_cstr", vec![title]);
    sysv_void(&mut f, GTK, "gtk_window_set_title", vec![gw, ctitle]);
    sysv_void(&mut f, GLIB, "g_free", vec![ctitle]);

    let (cw, ch) = (clamp_min1(&mut f, w), clamp_min1(&mut f, h));
    sysv_void(&mut f, GTK, "gtk_window_set_default_size", vec![gw, cw, ch]);

    let (orient, margin) = (k(&mut f, GTK_ORIENTATION_VERTICAL), k(&mut f, MARGIN));
    let outer = sysv(&mut f, GTK, "gtk_box_new", vec![orient, zero]); // the menu bar goes above vbox, without a margin
    sysv_void(&mut f, GTK, "gtk_container_add", vec![gw, outer]);
    let vbox = call(&mut f, "ui_box_new", vec![orient]);
    sysv_void(&mut f, GTK, "gtk_container_set_border_width", vec![vbox, margin]);
    sysv_void(&mut f, GTK, "gtk_box_pack_start", vec![outer, vbox, one, one, zero]);
    sysv_void(&mut f, GTK, "gtk_widget_show_all", vec![outer]);

    let (kids, drop, osize) = (call(&mut f, "rt_list_new", vec![zero, one]), f.vreg(), k(&mut f, WINDOW_SIZE));
    f.push(AddrFunc(drop, "ui_window_drop".into()));
    let win = call(&mut f, "rt_alloc", vec![osize, drop]);
    for (off, v) in [
        (GTK_WIDGET, gw),
        (CLOSED, zero),
        (CHILDREN, kids),
        (BOX, vbox),
        (FIRST_TEXT, zero),
        (CLOSE_PENDING, zero),
        (OUTER, outer),
        (MENU_BAR, zero),
        (ON_KEY, zero),
        (ON_CLOSE, zero),
        (CLOSING, zero),
    ] {
        f.push(Store(win, off, v));
    }
    let cur = data(&mut f, "ui_window");
    f.push(Store(cur, 0, win));

    connect(&mut f, gw, "ui_sig_destroy", "ui_on_destroy", win);
    connect(&mut f, gw, "ui_sig_delete", "ui_delete_cb", win);
    f.push(Ret(Some(win)));
    f.finish()
}

/// ui_box_new(orientation) -> GtkBox* with 8 px between its children and its size groups in the data "ui_share" (the
/// children sharing its free space) and, in a row, "ui_line" (its one-line widgets).
fn ui_box_new() -> Func {
    let mut f = FnBuilder::new("ui_box_new", 1);
    let (orient, row, done) = (f.param(0), f.block(), f.block());
    let (one, margin) = (k(&mut f, 1), k(&mut f, MARGIN));
    let b = sysv(&mut f, GTK, "gtk_box_new", vec![orient, margin]);
    // shortcut: the groups are never freed; give them to the box's destruction if a program can have many windows
    let add_group = |f: &mut FnBuilder, mode: V, key: &str| {
        let (key, group) = (data(f, key), sysv(f, GTK, "gtk_size_group_new", vec![mode]));
        sysv_void(f, GOBJECT, "g_object_set_data", vec![b, key, group]);
    };
    let mode = bin(&mut f, BinOp::Add, orient, one); // GTK_SIZE_GROUP_HORIZONTAL or _VERTICAL
    add_group(&mut f, mode, "ui_share");
    f.push(Branch(orient, done, row));
    f.switch_to(row);
    let mode = k(&mut f, GTK_SIZE_GROUP_VERTICAL);
    add_group(&mut f, mode, "ui_line");
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(Some(b)));
    f.finish()
}

/// ui_on_destroy(gw, win) (Abi::SysV): marks window and children closed first, then releases all handler closures,
/// breaking the window -> widget -> closure -> window cycle; quits gtk_main if running inside rt_ui_run.
fn ui_on_destroy() -> Func {
    let mut f = FnBuilder::new("ui_on_destroy", 2);
    let win = f.param(1);
    let (live, check_main, quit, done) = (f.block(), f.block(), f.block(), f.block());
    let (zero, one) = (k(&mut f, 0), k(&mut f, 1));
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, live));
    f.switch_to(live);
    f.push(Store(win, CLOSED, one));
    let (sid, kids) = (load(&mut f, win, CLOSE_PENDING), load(&mut f, win, CHILDREN));
    f.push(Store(win, CLOSE_PENDING, zero));
    f.push(Call(None, "rt_inc".into(), vec![kids]));
    let n = load(&mut f, kids, 16);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, kids, i);
        let w = load(f, a, 0);
        f.push(Store(w, CLOSED, one));
    });
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, kids, i);
        let w = load(f, a, 0);
        for slot in HANDLERS {
            let cb = load(f, w, slot);
            f.push(Store(w, slot, zero));
            f.push(Call(None, "rt_dec".into(), vec![cb]));
        }
        let (sid, stop, next) = (load(f, w, SOURCE), f.block(), f.block());
        f.push(Branch(sid, stop, next));
        f.switch_to(stop);
        sysv_void(f, GLIB, "g_source_remove", vec![sid]);
        f.push(Jump(next));
        f.switch_to(next);
    });
    for slot in [ON_KEY, ON_CLOSE] {
        let cb = load(&mut f, win, slot);
        f.push(Store(win, slot, zero));
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    }
    f.push(Call(None, "rt_dec".into(), vec![kids]));

    // A message dialog goes with its window by itself, a file dialog does not.
    let (file, hide, no_file) = (data(&mut f, "ui_file_dialog"), f.block(), f.block());
    let file = load(&mut f, file, 0);
    f.push(Branch(file, hide, no_file));
    f.switch_to(hide);
    sysv_void(&mut f, GTK, "gtk_native_dialog_hide", vec![file]);
    f.push(Jump(no_file));
    f.switch_to(no_file);

    let (cancel_idle, after_idle) = (f.block(), f.block());
    f.push(Branch(sid, cancel_idle, after_idle));
    f.switch_to(cancel_idle);
    sysv_void(&mut f, GLIB, "g_source_remove", vec![sid]);
    f.push(Call(None, "rt_dec".into(), vec![win]));
    f.push(Jump(after_idle));
    f.switch_to(after_idle);

    let in_main = data(&mut f, "ui_in_main");
    let running = load(&mut f, in_main, 0);
    f.push(Branch(running, check_main, done));
    f.switch_to(check_main);
    let lvl = sysv(&mut f, GTK, "gtk_main_level", vec![]);
    let lvl = u32_mask(&mut f, lvl);
    f.push(Branch(lvl, quit, done));
    f.switch_to(quit);
    sysv_void(&mut f, GTK, "gtk_main_quit", vec![]);
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

/// ui_window_drop(win): destroys GtkWindow if still open, unrefs our native ref, clears ui_window, releases children.
fn ui_window_drop() -> Func {
    let mut f = FnBuilder::new("ui_window_drop", 1);
    let win = f.param(0);
    let (open, gone) = (f.block(), f.block());
    let (gw, closed) = (load(&mut f, win, GTK_WIDGET), load(&mut f, win, CLOSED));
    f.push(Branch(closed, gone, open));
    f.switch_to(open);
    sysv_void(&mut f, GTK, "gtk_widget_destroy", vec![gw]);
    f.push(Jump(gone));
    f.switch_to(gone);
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![gw]);
    let (cur, zero) = (data(&mut f, "ui_window"), k(&mut f, 0));
    f.push(Store(cur, 0, zero));
    let kids = load(&mut f, win, CHILDREN);
    f.push(Call(None, "rt_dec".into(), vec![kids]));
    f.push(Ret(None));
    f.finish()
}

/// ui_widget_drop(w): releases its handler closures and native ref.
fn ui_widget_drop() -> Func {
    let mut f = FnBuilder::new("ui_widget_drop", 1);
    let w = f.param(0);
    for slot in HANDLERS {
        let cb = load(&mut f, w, slot);
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    }
    let gw = load(&mut f, w, GTK_WIDGET);
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![gw]);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_run(win, loc): shows the window, focuses the first text box or input or what focus() chose, and runs gtk_main
/// until destroyed.
fn rt_ui_run() -> Func {
    let mut f = FnBuilder::new("rt_ui_run", 2);
    let win = f.param(0);
    let (open, focus, after_focus, run_loop, check_outer, check_lvl, quit_outer, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let gw = load(&mut f, win, GTK_WIDGET);
    sysv_void(&mut f, GTK, "gtk_widget_show", vec![gw]); // not show_all: empty boxes stay hidden
    let (ft, no_text, none) = (load(&mut f, win, FIRST_TEXT), f.block(), k(&mut f, 0));
    f.push(Branch(ft, focus, no_text));
    f.switch_to(no_text); // GTK gave it to the first widget: a button would take Enter and Space from on_key, unlike on Windows
    sysv_void(&mut f, GTK, "gtk_window_set_focus", vec![gw, none]);
    f.push(Jump(after_focus));
    f.switch_to(focus);
    f.push(Call(None, "ui_grab_focus".into(), vec![ft]));
    f.push(Jump(after_focus));
    f.switch_to(after_focus);
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, run_loop));
    f.switch_to(run_loop);
    let (in_main, one) = (data(&mut f, "ui_in_main"), k(&mut f, 1));
    let depth = load(&mut f, in_main, 0);
    let depth = bin(&mut f, BinOp::Add, depth, one);
    f.push(Store(in_main, 0, depth));
    sysv_void(&mut f, GTK, "gtk_main", vec![]);
    let cur = load(&mut f, in_main, 0);
    let rem = bin(&mut f, BinOp::Sub, cur, one);
    f.push(Store(in_main, 0, rem));
    f.push(Branch(rem, check_outer, done));
    f.switch_to(check_outer);
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, check_lvl, done));
    f.switch_to(check_lvl);
    let lvl = sysv(&mut f, GTK, "gtk_main_level", vec![]);
    let lvl = u32_mask(&mut f, lvl);
    f.push(Branch(lvl, quit_outer, done));
    f.switch_to(quit_outer);
    sysv_void(&mut f, GTK, "gtk_main_quit", vec![]);
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// ui_try_close(win): destroys the (open) window unless on_close says no or is running already. Takes back an open menu
/// first, GTK complains when it loses its window.
fn ui_try_close() -> Func {
    let mut f = FnBuilder::new("ui_try_close", 1);
    let (win, zero, one) = (f.param(0), k(&mut f, 0), k(&mut f, 1));
    let (idle, ask, close, done) = (f.block(), f.block(), f.block(), f.block());
    let running = load(&mut f, win, CLOSING);
    f.push(Branch(running, done, idle));
    f.switch_to(idle);
    f.push(Call(None, "rt_inc".into(), vec![win]));
    let (cb, keep) = (load(&mut f, win, ON_CLOSE), f.block());
    f.push(Branch(cb, ask, close));
    f.switch_to(ask);
    f.push(Store(win, CLOSING, one));
    f.push(Call(None, "rt_inc".into(), vec![cb]));
    let (code, yes) = (load(&mut f, cb, 16), f.vreg());
    f.push(CallInd(Some(yes), code, vec![cb]));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    f.push(Store(win, CLOSING, zero));
    let yes = bin(&mut f, BinOp::And, yes, one);
    f.push(Branch(yes, close, keep));
    f.switch_to(close);
    let (gw, bar, shut, destroy) = (load(&mut f, win, GTK_WIDGET), load(&mut f, win, MENU_BAR), f.block(), f.block());
    f.push(Branch(bar, shut, destroy));
    f.switch_to(shut);
    sysv_void(&mut f, GTK, "gtk_menu_shell_deactivate", vec![bar]);
    f.push(Jump(destroy));
    f.switch_to(destroy);
    sysv_void(&mut f, GTK, "gtk_widget_destroy", vec![gw]);
    f.push(Jump(keep));
    f.switch_to(keep);
    f.push(Call(None, "rt_dec".into(), vec![win]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// ui_delete_cb(gw, event, win) -> TRUE (Abi::SysV): the user closes the window; GTK itself does nothing more.
fn ui_delete_cb() -> Func {
    let mut f = FnBuilder::new("ui_delete_cb", 3);
    let (win, one) = (f.param(2), k(&mut f, 1));
    f.push(Call(None, "ui_try_close".into(), vec![win]));
    f.push(Ret(Some(one)));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

/// ui_close_idle_cb(win) (Abi::SysV): runs on the next idle tick after on_draw finishes to close the window.
fn ui_close_idle_cb() -> Func {
    let mut f = FnBuilder::new("ui_close_idle_cb", 1);
    let win = f.param(0);
    let (open, after) = (f.block(), f.block());
    let zero = k(&mut f, 0);
    f.push(Store(win, CLOSE_PENDING, zero));
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, after, open));
    f.switch_to(open);
    f.push(Call(None, "ui_try_close".into(), vec![win]));
    f.push(Jump(after));
    f.switch_to(after);
    f.push(Call(None, "rt_dec".into(), vec![win]));
    f.push(Ret(Some(zero)));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

/// rt_ui_close(win, loc): closes the window if on_close allows it (deferred via idle callback if inside on_draw); no-op once closed.
fn rt_ui_close() -> Func {
    let mut f = FnBuilder::new("rt_ui_close", 2);
    let win = f.param(0);
    let (open, now, later, sched, done) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let painting = data(&mut f, "ui_painting");
    let painting = load(&mut f, painting, 0);
    f.push(Branch(painting, later, now));
    f.switch_to(now);
    f.push(Call(None, "ui_try_close".into(), vec![win]));
    f.push(Jump(done));
    f.switch_to(later);
    let pending = load(&mut f, win, CLOSE_PENDING);
    f.push(Branch(pending, done, sched));
    f.switch_to(sched);
    f.push(Call(None, "rt_inc".into(), vec![win]));
    let cb = f.vreg();
    f.push(AddrFunc(cb, "ui_close_idle_cb".into()));
    let sid = sysv(&mut f, GLIB, "g_idle_add", vec![cb, win]);
    let sid = u32_mask(&mut f, sid);
    f.push(Store(win, CLOSE_PENDING, sid));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_set_title() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_title", 3);
    let (win, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let gw = load(&mut f, win, GTK_WIDGET);
    let ct = call(&mut f, "ui_utf8_cstr", vec![s]);
    sysv_void(&mut f, GTK, "gtk_window_set_title", vec![gw, ct]);
    sysv_void(&mut f, GLIB, "g_free", vec![ct]);
    f.push(Ret(None));
    f.finish()
}

/// ui_new_widget(gw) -> widget object: takes over gw's floating reference (or adds one) and puts the object in the
/// window's children list, which closes it with the window. Callers checked that the window is open.
fn ui_new_widget() -> Func {
    let mut f = FnBuilder::new("ui_new_widget", 1);
    let gw = f.param(0);
    let zero = k(&mut f, 0);
    sysv_void(&mut f, GOBJECT, "g_object_ref_sink", vec![gw]);
    let (size, drop) = (k(&mut f, WIDGET_SIZE), f.vreg());
    f.push(AddrFunc(drop, "ui_widget_drop".into()));
    let w = call(&mut f, "rt_alloc", vec![size, drop]);
    for (off, v) in [(GTK_WIDGET, gw), (CLOSED, zero), (HANDLER, zero), (CAIRO_CR, zero), (HANDLER2, zero), (HANDLER3, zero), (SOURCE, zero), (HANDLER4, zero), (TEXT_SIZE, zero), (COLOR, zero)] {
        f.push(Store(w, off, v));
    }
    let win = data(&mut f, "ui_window");
    let win = load(&mut f, win, 0);
    let kids = load(&mut f, win, CHILDREN);
    f.push(Call(None, "rt_inc".into(), vec![w]));
    f.push(Call(None, "rt_list_push".into(), vec![kids, w]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// ui_pack(box, child): Tab goes through a box in the order of creation; GTK's own order depends on the positions.
fn ui_pack() -> Func {
    let mut f = FnBuilder::new("ui_pack", 2);
    let (b, child, zero, one) = (f.param(0), f.param(1), k(&mut f, 0), k(&mut f, 1));
    sysv_void(&mut f, GTK, "gtk_box_pack_start", vec![b, child, zero, one, zero]);
    let kids = sysv(&mut f, GTK, "gtk_container_get_children", vec![b]);
    sysv_void(&mut f, GTK, "gtk_container_set_focus_chain", vec![b, kids]);
    sysv_void(&mut f, GLIB, "g_list_free", vec![kids]);
    f.push(Ret(None));
    f.finish()
}

/// ui_attach_widget(parent, gw, outer, share) -> widget object for gw. Packs outer (gw or the scrolled window around
/// it, or the box around a drop-down) into parent, a window or a box, and shows it and the boxes around it, which are hidden while empty.
/// share: `WIDE | HIGH`; each box around it that then holds something sharing its free space shares too.
fn ui_attach_widget() -> Func {
    let mut f = FnBuilder::new("ui_attach_widget", 4);
    let (parent, gw, outer, share) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (zero, one, wide, high) = (k(&mut f, 0), k(&mut f, 1), f.vreg(), k(&mut f, HIGH));
    let w = call(&mut f, "ui_new_widget", vec![gw]);
    let b = load(&mut f, parent, BOX);
    f.push(Call(None, "ui_pack".into(), vec![b, outer]));
    f.push(Bin(BinOp::And, wide, share, one));
    let high = bin(&mut f, BinOp::And, share, high);
    let high = cmp(&mut f, Cond::Ne, high, zero);
    sysv_void(&mut f, GTK, "gtk_widget_set_hexpand", vec![outer, wide]);
    sysv_void(&mut f, GTK, "gtk_widget_set_vexpand", vec![outer, high]);
    let (line, show, head, row, column, group, next, up, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(high, show, line));
    f.switch_to(line); // one-line widgets stay at the top of a row, all as high as the highest, so their texts line up
    let (start, key, in_row) = (k(&mut f, GTK_ALIGN_START), data(&mut f, "ui_line"), f.block());
    sysv_void(&mut f, GTK, "gtk_widget_set_valign", vec![outer, start]);
    let sg = sysv(&mut f, GOBJECT, "g_object_get_data", vec![b, key]);
    f.push(Branch(sg, in_row, show));
    f.switch_to(in_row);
    sysv_void(&mut f, GTK, "gtk_size_group_add_widget", vec![sg, outer]);
    f.push(Jump(show));
    f.switch_to(show);
    sysv_void(&mut f, GTK, "gtk_widget_show_all", vec![outer]);
    let win = data(&mut f, "ui_window");
    let win = load(&mut f, win, 0);
    let (root, cur) = (load(&mut f, win, BOX), f.vreg());
    f.push(Copy(cur, outer));
    f.push(Jump(head));

    f.switch_to(head); // cur is in b; wide, high: cur shares the free width, height
    let b = sysv(&mut f, GTK, "gtk_widget_get_parent", vec![cur]);
    sysv_void(&mut f, GTK, "gtk_widget_show", vec![b]);
    let vertical = sysv(&mut f, GTK, "gtk_orientable_get_orientation", vec![b]);
    let vertical = u32_mask(&mut f, vertical);
    f.push(Branch(vertical, column, row));
    f.switch_to(row);
    let (key, fixed, free) = (data(&mut f, "ui_width"), f.block(), f.block());
    let width = sysv(&mut f, GOBJECT, "g_object_get_data", vec![cur, key]);
    f.push(Branch(width, fixed, free));
    f.switch_to(fixed); // by set_width: whatever is in it, it shares nothing
    f.push(Copy(wide, zero));
    f.push(Jump(next));
    f.switch_to(free);
    f.push(Branch(wide, group, next));
    f.switch_to(column);
    f.push(Branch(high, group, next));
    f.switch_to(group);
    let key = data(&mut f, "ui_share");
    let sg = sysv(&mut f, GOBJECT, "g_object_get_data", vec![b, key]);
    sysv_void(&mut f, GTK, "gtk_size_group_add_widget", vec![sg, cur]); // does nothing when cur is in it
    f.push(Jump(next));
    f.switch_to(next);
    let top = cmp(&mut f, Cond::E, b, root);
    f.push(Branch(top, done, up));
    f.switch_to(up);
    f.push(Bin(BinOp::Or, wide, wide, vertical)); // a column always shares the width of a row
    f.push(Copy(cur, b));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Ret(Some(w)));
    f.finish()
}

/// ui_first_text(gw): run() gives the first text box or input the focus.
fn ui_first_text() -> Func {
    let mut f = FnBuilder::new("ui_first_text", 1);
    let (gw, first, later) = (f.param(0), f.block(), f.block());
    let win = data(&mut f, "ui_window");
    let win = load(&mut f, win, 0);
    let had = load(&mut f, win, FIRST_TEXT);
    f.push(Branch(had, later, first));
    f.switch_to(first);
    f.push(Store(win, FIRST_TEXT, gw));
    f.push(Jump(later));
    f.switch_to(later);
    f.push(Ret(None));
    f.finish()
}

/// ui_grab_focus(gw). An input keeps its cursor: gtk_widget_grab_focus would select its text for the next key to replace.
fn ui_grab_focus() -> Func {
    let mut f = FnBuilder::new("ui_grab_focus", 1);
    let (gw, entry, other) = (f.param(0), f.block(), f.block());
    let class = load(&mut f, gw, 0);
    let (kind, t) = (load(&mut f, class, 0), sysv(&mut f, GTK, "gtk_entry_get_type", vec![]));
    let is_entry = cmp(&mut f, Cond::E, kind, t);
    f.push(Branch(is_entry, entry, other));
    f.switch_to(entry);
    sysv_void(&mut f, GTK, "gtk_entry_grab_focus_without_selecting", vec![gw]);
    f.push(Ret(None));
    f.switch_to(other);
    sysv_void(&mut f, GTK, "gtk_widget_grab_focus", vec![gw]);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_focus(w, loc): now, and again when run() shows the window.
fn rt_ui_focus() -> Func {
    let mut f = FnBuilder::new("rt_ui_focus", 2);
    let (w, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (gw, win) = (load(&mut f, w, GTK_WIDGET), data(&mut f, "ui_window"));
    let win = load(&mut f, win, 0);
    f.push(Store(win, FIRST_TEXT, gw));
    f.push(Call(None, "ui_grab_focus".into(), vec![gw]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_textbox(win, loc) -> scrolled multi-line GtkTextView (Tab moves focus, wraps at word/char).
fn rt_ui_textbox() -> Func {
    let mut f = FnBuilder::new("rt_ui_textbox", 2);
    let (win, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let (zero, share, policy, shadow, wrap) = (
        k(&mut f, 0),
        k(&mut f, WIDE | HIGH),
        k(&mut f, GTK_POLICY_AUTOMATIC),
        k(&mut f, GTK_SHADOW_IN),
        k(&mut f, GTK_WRAP_WORD_CHAR),
    );
    let sw = sysv(&mut f, GTK, "gtk_scrolled_window_new", vec![zero, zero]);
    sysv_void(&mut f, GTK, "gtk_scrolled_window_set_policy", vec![sw, policy, policy]);
    sysv_void(&mut f, GTK, "gtk_scrolled_window_set_shadow_type", vec![sw, shadow]);
    let tv = sysv(&mut f, GTK, "gtk_text_view_new", vec![]);
    sysv_void(&mut f, GTK, "gtk_text_view_set_wrap_mode", vec![tv, wrap]);
    sysv_void(&mut f, GTK, "gtk_text_view_set_accepts_tab", vec![tv, zero]);
    sysv_void(&mut f, GTK, "gtk_container_add", vec![sw, tv]);
    let w = call(&mut f, "ui_attach_widget", vec![win, tv, sw, share]);
    f.push(Call(None, "ui_first_text".into(), vec![tv]));
    let buf = sysv(&mut f, GTK, "gtk_text_view_get_buffer", vec![tv]);
    connect(&mut f, buf, "ui_sig_changed", "ui_text_changed_cb", w);
    f.push(Ret(Some(w)));
    f.finish()
}

/// rt_ui_text(tb, loc) -> text box contents as UTF-8 with `\r\n` converted to `\n`.
fn rt_ui_text() -> Func {
    let mut f = FnBuilder::new("rt_ui_text", 2);
    let (tb, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![tb, loc]));
    let tv = load(&mut f, tb, GTK_WIDGET);
    let buf = sysv(&mut f, GTK, "gtk_text_view_get_buffer", vec![tv]);
    let (two_iters, iter_sz, one) = (k(&mut f, 2 * TEXT_ITER_SIZE), k(&mut f, TEXT_ITER_SIZE), k(&mut f, 1));
    let iters = call(&mut f, "rt_mem_alloc", vec![two_iters]);
    let iter_end = bin(&mut f, BinOp::Add, iters, iter_sz);
    sysv_void(&mut f, GTK, "gtk_text_buffer_get_start_iter", vec![buf, iters]);
    sysv_void(&mut f, GTK, "gtk_text_buffer_get_end_iter", vec![buf, iter_end]);
    let cstr = sysv(&mut f, GTK, "gtk_text_buffer_get_text", vec![buf, iters, iter_end, one]);
    f.push(Call(None, "rt_mem_free".into(), vec![iters]));
    let s = call(&mut f, "ui_str", vec![cstr]);
    sysv_void(&mut f, GLIB, "g_free", vec![cstr]);
    f.push(Call(None, "ui_crlf_to_lf".into(), vec![s]));
    f.push(Ret(Some(s)));
    f.finish()
}

fn rt_ui_set_text() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_text", 3);
    let (tb, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![tb, loc]));
    let tv = load(&mut f, tb, GTK_WIDGET);
    let buf = sysv(&mut f, GTK, "gtk_text_view_get_buffer", vec![tv]);
    let ct = call(&mut f, "ui_utf8_cstr", vec![s]);
    let m1 = k(&mut f, -1);
    crate::ui_linux_widgets::quietly(&mut f, |f| sysv_void(f, GTK, "gtk_text_buffer_set_text", vec![buf, ct, m1]));
    sysv_void(&mut f, GLIB, "g_free", vec![ct]);
    let size = k(&mut f, TEXT_ITER_SIZE); // the cursor goes to the start, as on Windows
    let iter = call(&mut f, "rt_mem_alloc", vec![size]);
    sysv_void(&mut f, GTK, "gtk_text_buffer_get_start_iter", vec![buf, iter]);
    sysv_void(&mut f, GTK, "gtk_text_buffer_place_cursor", vec![buf, iter]);
    f.push(Call(None, "rt_mem_free".into(), vec![iter]));
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_button() -> Func {
    let mut f = FnBuilder::new("rt_ui_button", 3);
    let (win, label, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let cl = call(&mut f, "ui_utf8_cstr", vec![label]);
    let btn = sysv(&mut f, GTK, "gtk_button_new_with_label", vec![cl]);
    sysv_void(&mut f, GLIB, "g_free", vec![cl]);
    let (zero, min, natural) = (k(&mut f, 0), k(&mut f, MIN_BUTTON), k(&mut f, -1));
    sysv_void(&mut f, GTK, "gtk_widget_set_size_request", vec![btn, min, natural]);
    let w = call(&mut f, "ui_attach_widget", vec![win, btn, btn, zero]);
    connect(&mut f, btn, "ui_sig_clicked", "ui_on_click_cb", w);
    f.push(Ret(Some(w)));
    f.finish()
}

/// Signal handler (Abi::SysV) `name(instance, .., w)` with `nparams` parameters, for every signal without a result:
/// calls the closure in `slot` of w unless the window is closed or a change made by code causes the signal.
pub(crate) fn signal_cb(name: &str, nparams: u32, slot: i32) -> Func {
    let mut f = FnBuilder::new(name, nparams);
    let w = f.param(nparams - 1);
    let (open, loud, run, done) = (f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, w, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let quiet = data(&mut f, "ui_quiet");
    let quiet = load(&mut f, quiet, 0);
    f.push(Branch(quiet, done, loud));
    f.switch_to(loud);
    let cb = load(&mut f, w, slot);
    f.push(Branch(cb, run, done));
    f.switch_to(run);
    run_handler(&mut f, cb, &[]);
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

/// `name(w, cb, loc)`: cb moves into `slot` of w, the handler it replaces is released.
pub(crate) fn set_handler(name: &str, slot: i32) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (w, cb, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let old = load(&mut f, w, slot);
    f.push(Store(w, slot, cb));
    f.push(Call(None, "rt_dec".into(), vec![old]));
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_click() -> Func {
    let mut f = FnBuilder::new("rt_ui_click", 2);
    let (btn, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![btn, loc]));
    let gw = load(&mut f, btn, GTK_WIDGET);
    sysv_void(&mut f, GTK, "gtk_button_clicked", vec![gw]);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_canvas(win, loc) -> GtkDrawingArea widget packed to expand/fill alongside text boxes.
fn rt_ui_canvas() -> Func {
    let mut f = FnBuilder::new("rt_ui_canvas", 2);
    let (win, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let share = k(&mut f, WIDE | HIGH);
    let da = sysv(&mut f, GTK, "gtk_drawing_area_new", vec![]);
    let cv = call(&mut f, "ui_attach_widget", vec![win, da, da, share]);
    let events = k(&mut f, crate::ui_linux_widgets::CANVAS_EVENTS);
    sysv_void(&mut f, GTK, "gtk_widget_add_events", vec![da, events]);
    for (sig, cb) in [("ui_sig_draw", "ui_canvas_draw_cb"), ("ui_sig_press", "ui_press_cb"), ("ui_sig_motion", "ui_drag_cb"), ("ui_sig_release", "ui_release_cb")] {
        connect(&mut f, da, sig, cb, cv);
    }
    f.push(Ret(Some(cv)));
    f.finish()
}

/// ui_canvas_draw_cb(da, cr, cv) -> FALSE (Abi::SysV): clears white, sets default black/1px pen,
/// activates CAIRO_CR + ui_painting, runs on_draw with retained cv and closure, then restores state.
fn ui_canvas_draw_cb() -> Func {
    let mut f = FnBuilder::new("ui_canvas_draw_cb", 3);
    let (cr, cv) = (f.param(1), f.param(2));
    let (open, draw, done) = (f.block(), f.block(), f.block());
    let (zero, one) = (k(&mut f, 0), k(&mut f, 1));
    let closed = load(&mut f, cv, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let (f0, f1) = (f64_k(&mut f, 0.0), f64_k(&mut f, 1.0));
    cairo_void(&mut f, "cairo_set_source_rgb", vec![cr], vec![f1, f1, f1]);
    cairo_void(&mut f, "cairo_paint", vec![cr], vec![]);
    cairo_void(&mut f, "cairo_set_source_rgb", vec![cr], vec![f0, f0, f0]);
    cairo_void(&mut f, "cairo_set_line_width", vec![cr], vec![f1]);
    let cb = load(&mut f, cv, HANDLER);
    f.push(Branch(cb, draw, done));
    f.switch_to(draw);
    f.push(Call(None, "rt_inc".into(), vec![cv]));
    let prev_cr = load(&mut f, cv, CAIRO_CR);
    f.push(Store(cv, CAIRO_CR, cr));
    f.push(Store(cv, TEXT_SIZE, zero));
    let painting = data(&mut f, "ui_painting");
    let pn = load(&mut f, painting, 0);
    let pn = bin(&mut f, BinOp::Add, pn, one);
    f.push(Store(painting, 0, pn));
    run_handler(&mut f, cb, &[]);
    let pn = load(&mut f, painting, 0);
    let pn = bin(&mut f, BinOp::Sub, pn, one);
    f.push(Store(painting, 0, pn));
    f.push(Store(cv, CAIRO_CR, prev_cr));
    f.push(Store(cv, TEXT_SIZE, zero)); // text_width() outside on_draw is about the usual size
    f.push(Call(None, "rt_dec".into(), vec![cv]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(Some(zero)));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

fn rt_ui_on_draw() -> Func {
    let mut f = FnBuilder::new("rt_ui_on_draw", 3);
    let (cv, cb, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "rt_ui_on_click".into(), vec![cv, cb, loc]));
    f.push(Call(None, "rt_ui_redraw".into(), vec![cv, loc]));
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_redraw() -> Func {
    let mut f = FnBuilder::new("rt_ui_redraw", 2);
    let (cv, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let da = load(&mut f, cv, GTK_WIDGET);
    sysv_void(&mut f, GTK, "gtk_widget_queue_draw", vec![da]);
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_extent(name: &str, sym: &'static str) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (cv, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let da = load(&mut f, cv, GTK_WIDGET);
    let v = sysv(&mut f, GTK, sym, vec![da]);
    let v = u32_mask(&mut f, v);
    f.push(Ret(Some(v)));
    f.finish()
}

/// ui_canvas_cr(cv, loc) -> the cairo_t* on_draw draws with; panics outside it.
fn ui_canvas_cr() -> Func {
    let mut f = FnBuilder::new("ui_canvas_cr", 2);
    let (cv, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let (cr, zero) = (load(&mut f, cv, CAIRO_CR), k(&mut f, 0));
    let outside = cmp(&mut f, Cond::E, cr, zero);
    panic_if(&mut f, outside, "msg_ui_draw_outside", loc);
    f.push(Ret(Some(cr)));
    f.finish()
}

fn rt_ui_color() -> Func {
    let mut f = FnBuilder::new("rt_ui_color", 5);
    let (cv, r, g, b, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4));
    let cr = call(&mut f, "ui_canvas_cr", vec![cv, loc]);
    let f255 = f64_k(&mut f, 255.0);
    let fargs: Vec<V> = [r, g, b].into_iter().map(|c| {
        let c = clamp(&mut f, c, 0, 255);
        let cf = int_to_f(&mut f, c);
        fbin(&mut f, FOp::Div, cf, f255)
    }).collect();
    cairo_void(&mut f, "cairo_set_source_rgb", vec![cr], fargs);
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_line() -> Func {
    let mut f = FnBuilder::new("rt_ui_line", 6);
    let (cv, x1, y1, x2, y2, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5));
    let cr = call(&mut f, "ui_canvas_cr", vec![cv, loc]);
    let half = f64_k(&mut f, 0.5);
    let [x1f, y1f, x2f, y2f] = [x1, y1, x2, y2].map(|v| {
        let vf = int_to_f(&mut f, v);
        fbin(&mut f, FOp::Add, vf, half)
    });
    cairo_void(&mut f, "cairo_move_to", vec![cr], vec![x1f, y1f]);
    cairo_void(&mut f, "cairo_line_to", vec![cr], vec![x2f, y2f]);
    cairo_void(&mut f, "cairo_stroke", vec![cr], vec![]);
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_rect() -> Func {
    let mut f = FnBuilder::new("rt_ui_rect", 6);
    let (cv, x, y, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5));
    let cr = call(&mut f, "ui_canvas_cr", vec![cv, loc]);
    let (zero, draw, done) = (k(&mut f, 0), f.block(), f.block());
    let (w_ok, h_ok) = (cmp(&mut f, Cond::G, w, zero), cmp(&mut f, Cond::G, h, zero));
    let ok = bin(&mut f, BinOp::And, w_ok, h_ok);
    f.push(Branch(ok, draw, done));
    f.switch_to(draw);
    let (half, one) = (f64_k(&mut f, 0.5), f64_k(&mut f, 1.0));
    let [xi, yi, wi, hi] = [x, y, w, h].map(|v| int_to_f(&mut f, v));
    let xf = fbin(&mut f, FOp::Add, xi, half);
    let yf = fbin(&mut f, FOp::Add, yi, half);
    let wf = fbin(&mut f, FOp::Sub, wi, one);
    let hf = fbin(&mut f, FOp::Sub, hi, one);
    cairo_void(&mut f, "cairo_rectangle", vec![cr], vec![xf, yf, wf, hf]);
    cairo_void(&mut f, "cairo_stroke", vec![cr], vec![]);
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_fill_rect() -> Func {
    let mut f = FnBuilder::new("rt_ui_fill_rect", 6);
    let (cv, x, y, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5));
    let cr = call(&mut f, "ui_canvas_cr", vec![cv, loc]);
    let (zero, draw, done) = (k(&mut f, 0), f.block(), f.block());
    let (w_ok, h_ok) = (cmp(&mut f, Cond::G, w, zero), cmp(&mut f, Cond::G, h, zero));
    let ok = bin(&mut f, BinOp::And, w_ok, h_ok);
    f.push(Branch(ok, draw, done));
    f.switch_to(draw);
    let [xf, yf, wf, hf] = [x, y, w, h].map(|v| int_to_f(&mut f, v));
    cairo_void(&mut f, "cairo_rectangle", vec![cr], vec![xf, yf, wf, hf]);
    cairo_void(&mut f, "cairo_fill", vec![cr], vec![]);
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

/// ui_text_layout(cv, s) -> new PangoLayout* of s in the size that text_size set.
fn ui_text_layout() -> Func {
    let mut f = FnBuilder::new("ui_text_layout", 2);
    let (cv, s) = (f.param(0), f.param(1));
    let da = load(&mut f, cv, GTK_WIDGET);
    let ct = call(&mut f, "ui_utf8_cstr", vec![s]);
    let layout = sysv(&mut f, GTK, "gtk_widget_create_pango_layout", vec![da, ct]);
    sysv_void(&mut f, GLIB, "g_free", vec![ct]);
    let attrs = call(&mut f, "ui_text_attrs", vec![cv]);
    sysv_void(&mut f, PANGO, "pango_layout_set_attributes", vec![layout, attrs]);
    sysv_void(&mut f, PANGO, "pango_attr_list_unref", vec![attrs]);
    f.push(Ret(Some(layout)));
    f.finish()
}

fn rt_ui_draw_text() -> Func {
    let mut f = FnBuilder::new("rt_ui_draw_text", 5);
    let (cv, x, y, s, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4));
    let cr = call(&mut f, "ui_canvas_cr", vec![cv, loc]);
    let layout = call(&mut f, "ui_text_layout", vec![cv, s]);
    let (xf, yf) = (int_to_f(&mut f, x), int_to_f(&mut f, y));
    cairo_void(&mut f, "cairo_move_to", vec![cr], vec![xf, yf]);
    sysv_void(&mut f, PANGOCAIRO, "pango_cairo_show_layout", vec![cr, layout]);
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![layout]);
    f.push(Ret(None));
    f.finish()
}

pub fn add_ui_linux(m: &mut Module, threaded: bool) {
    m.funcs.extend([
        ui_gtk_init(), ui_utf8_cstr(), ui_str(), ui_check_open(),
        rt_ui_window(threaded), ui_box_new(), ui_on_destroy(), ui_try_close(), ui_delete_cb(), ui_close_idle_cb(), ui_window_drop(), ui_widget_drop(),
        rt_ui_run(), rt_ui_close(), rt_ui_set_title(),
        ui_new_widget(), ui_pack(), ui_attach_widget(), ui_first_text(), ui_grab_focus(), rt_ui_focus(), rt_ui_textbox(), rt_ui_text(), rt_ui_set_text(),
        rt_ui_button(), signal_cb("ui_on_click_cb", 2, HANDLER), set_handler("rt_ui_on_click", HANDLER), rt_ui_click(),
        crate::ui_windows::ui_cstr(), crate::ui_windows::ui_crlf_to_lf(),
        rt_ui_canvas(), ui_canvas_draw_cb(), rt_ui_on_draw(), rt_ui_redraw(),
        rt_ui_extent("rt_ui_width", "gtk_widget_get_allocated_width"),
        rt_ui_extent("rt_ui_height", "gtk_widget_get_allocated_height"),
        ui_canvas_cr(), rt_ui_color(), rt_ui_line(), rt_ui_rect(), rt_ui_fill_rect(), ui_text_layout(), rt_ui_draw_text(),
    ]);
    for (n, s) in [
        ("msg_ui_closed", "the window is closed"),
        ("msg_ui_draw_outside", "draw outside on_draw"),
        ("msg_ui_one_window", "only one window is supported"),
        ("msg_ui_create", "cannot create the window"),
    ] {
        m.rodata.push((n.into(), lp(s.as_bytes())));
    }
    if threaded {
        m.rodata.push(("msg_ui_main_thread".into(), lp(b"ui can only be used on the main thread")));
    }
    for (n, s) in [
        ("ui_share", &b"ui_share\0"[..]),
        ("ui_line", b"ui_line\0"),
        ("ui_sig_destroy", b"destroy\0"),
        ("ui_sig_clicked", b"clicked\0"),
        ("ui_sig_draw", b"draw\0"),
        ("ui_sig_release", b"button-release-event\0"),
    ] {
        m.rodata.push((n.into(), s.to_vec()));
    }
    for n in ["ui_gtk_inited", "ui_window_made", "ui_window", "ui_in_main", "ui_painting", "ui_quiet", "ui_file_dialog"] {
        m.data.push((n.into(), 8));
    }
    crate::ui_linux_widgets::add_widgets(m, threaded);
    crate::ui_linux_apps::add_apps(m, threaded);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::Target;
    use crate::ir::{Abi, Module};
    use std::mem::size_of;

    #[repr(C)]
    struct GtkTextIter {
        d1: usize, d2: usize,
        d3: i32, d4: i32, d5: i32, d6: i32, d7: i32, d8: i32,
        d9: usize, d10: usize,
        d11: i32, d12: i32, d13: i32,
        d14: usize,
    }

    fn linux_ui_module() -> Module {
        let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
        crate::runtime::add_runtime(&mut m, false, Target::Linux, true, false);
        m
    }

    #[test]
    fn text_iter_size_sufficient() {
        assert_eq!(size_of::<GtkTextIter>(), 80);
        assert!(TEXT_ITER_SIZE as usize >= size_of::<GtkTextIter>());
    }

    /// Without its two floats GTK reads what is left in xmm0 and xmm1: it complains and does not scroll.
    #[test]
    fn scrolling_to_a_row_passes_floats() {
        let m = linux_ui_module();
        let f = m.funcs.iter().find(|f| f.name == "rt_ui_list_select").unwrap();
        assert!(f.blocks.iter().flatten().any(|i| matches!(i, CallSysV(_, _, "gtk_tree_view_scroll_to_cell", _, floats) if floats.len() == 2)));
    }

    /// What follows a jump or return in a block could run in place of the block it falls through to.
    #[test]
    fn blocks_end_with_their_only_jump() {
        for f in linux_ui_module().funcs {
            for b in &f.blocks {
                let end = b.iter().position(|i| matches!(i, Jump(_) | Branch(..) | Ret(_) | Trap));
                assert!(b.is_empty() || end == Some(b.len() - 1), "{}: {:?}", f.name, b);
            }
        }
    }

    #[test]
    fn callbacks_use_sysv_abi() {
        let m = linux_ui_module();
        for (name, np) in [
            ("ui_on_destroy", 2),
            ("ui_on_click_cb", 2),
            ("ui_canvas_draw_cb", 3),
            ("ui_close_idle_cb", 1),
            ("ui_delete_cb", 3),
            ("ui_release_cb", 3),
            ("ui_width_cb", 3),
            ("ui_width_for_height_cb", 4),
            ("ui_real_class_cb", 2),
        ] {
            let f = m.funcs.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("{name} missing"));
            assert_eq!((f.abi, f.params.len()), (Abi::SysV, np), "{name}");
        }
    }

    #[test]
    fn destroy_marks_closed_before_releasing_handlers() {
        let m = linux_ui_module();
        let f = m.funcs.iter().find(|f| f.name == "ui_on_destroy").expect("ui_on_destroy missing");
        let ins: Vec<&crate::ir::Inst> = f.blocks.iter().flatten().collect();
        let closed = ins.iter().position(|i| matches!(i, Store(_, CLOSED, _))).unwrap();
        let dec = ins.iter().position(|i| matches!(i, Call(_, n, _) if n == "rt_dec")).unwrap();
        assert!(closed < dec, "closed={closed} dec={dec}");
    }

    #[test]
    fn click_cb_retains_handler_across_call() {
        let m = linux_ui_module();
        let f = m.funcs.iter().find(|f| f.name == "ui_on_click_cb").expect("ui_on_click_cb missing");
        let ins: Vec<&crate::ir::Inst> = f.blocks.iter().flatten().collect();
        let at = ins.iter().position(|i| matches!(i, CallInd(..))).unwrap();
        let CallInd(None, _, args) = ins[at] else { panic!() };
        let cb = args[0];
        assert!(matches!(ins[at - 2], Call(None, n, a) if n == "rt_inc" && a == &vec![cb]), "{:?}", &ins[at - 2..at]);
        assert!(matches!(ins[at + 1], Call(None, n, a) if n == "rt_dec" && a == &vec![cb]), "{:?}", ins[at + 1]);
    }

    #[test]
    fn every_ui_function_is_implemented() {
        let m = linux_ui_module();
        for (name, n, _) in crate::ui::RT {
            let f = m.funcs.iter().find(|f| f.name == *name).unwrap_or_else(|| panic!("{name} missing"));
            assert_eq!(f.params.len() as u32, *n, "{name}");
        }
        assert!(!m.rodata.iter().any(|(n, _)| n == "msg_ui_stub"));
    }

    #[test]
    fn draw_cb_sets_restores_cr_and_retains_refs() {
        let m = linux_ui_module();
        let f = m.funcs.iter().find(|f| f.name == "ui_canvas_draw_cb").expect("ui_canvas_draw_cb missing");
        let cv = f.params[2];
        let ins: Vec<&crate::ir::Inst> = f.blocks.iter().flatten().collect();
        let at = ins.iter().position(|i| matches!(i, CallInd(..))).unwrap();
        let CallInd(None, _, args) = ins[at] else { panic!() };
        let cb = args[0];
        assert!(matches!(ins[at - 2], Call(None, n, a) if n == "rt_inc" && a == &vec![cb]), "{:?}", &ins[at - 2..at]);
        assert!(matches!(ins[at + 1], Call(None, n, a) if n == "rt_dec" && a == &vec![cb]), "{:?}", ins[at + 1]);
        assert!(ins[..at].iter().any(|i| matches!(i, Store(_, CAIRO_CR, _))));
        assert!(ins[at + 1..].iter().any(|i| matches!(i, Store(_, CAIRO_CR, _))));
        assert!(ins[..at].iter().any(|i| matches!(i, Call(None, n, a) if n == "rt_inc" && a == &vec![cv])));
        assert!(ins[at + 1..].iter().any(|i| matches!(i, Call(None, n, a) if n == "rt_dec" && a == &vec![cv])));
    }
}
