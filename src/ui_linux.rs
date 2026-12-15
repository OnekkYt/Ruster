//! `ui` runtime for the Linux target (GTK 3): one top-level window with vertical GtkBox layout,
//! scrolled GtkTextView, GtkButton, GtkDrawingArea (Cairo/Pango), and GtkMessageDialog.
//! Window object (`ui_window_drop`): [16] GtkWindow*, [24] closed, [32] children list (owned),
//! [40] GtkBox*, [48] first GtkTextView* (non-owning), [56] close_pending.
//! Widget object (`ui_widget_drop`): [16] GtkWidget*, [24] closed, [32] handler closure (owned),
//! [40] cairo_t* (canvas only, while draw runs).
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, count_loop, data, elem_at, k, load, lp, panic_if, str_new};
use crate::x86::Cond;

const LIBC: &str = "libc.so.6";
const GLIB: &str = "libglib-2.0.so.0";
const GOBJECT: &str = "libgobject-2.0.so.0";
const GTK: &str = "libgtk-3.so.0";

// Window object fields
const GTK_WIDGET: i32 = 16;
const CLOSED: i32 = 24;
const CHILDREN: i32 = 32;
const BOX: i32 = 40;
const FIRST_TEXT: i32 = 48;
const CLOSE_PENDING: i32 = 56;
const WINDOW_SIZE: i64 = 64;

// Widget object fields (GTK_WIDGET and CLOSED match Window)
const HANDLER: i32 = 32;
const CAIRO_CR: i32 = 40;
const WIDGET_SIZE: i64 = 48;

// GTK 3 constants
const GTK_WINDOW_TOPLEVEL: i64 = 0;
const GTK_ORIENTATION_VERTICAL: i64 = 1;
const GTK_POLICY_AUTOMATIC: i64 = 1;
const GTK_SHADOW_IN: i64 = 1;
const GTK_WRAP_WORD_CHAR: i64 = 3;
const GTK_DIALOG_MODAL: i64 = 1;
const GTK_DIALOG_DESTROY_WITH_PARENT: i64 = 2;
const GTK_MESSAGE_INFO: i64 = 0;
const GTK_BUTTONS_OK: i64 = 1;
const MARGIN: i64 = 8;
const TEXT_ITER_SIZE: i64 = 128;

fn sysv(f: &mut FnBuilder, lib: &'static str, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallSysV(Some(r), lib, sym, args, vec![]));
    r
}

fn sysv_void(f: &mut FnBuilder, lib: &'static str, sym: &'static str, args: Vec<V>) {
    f.push(CallSysV(None, lib, sym, args, vec![]));
}

fn u32_mask(f: &mut FnBuilder, v: V) -> V {
    let mask = k(f, 0xffff_ffff);
    bin(f, BinOp::And, v, mask)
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
fn rt_ui_window() -> Func {
    let mut f = FnBuilder::new("rt_ui_window", 4);
    let (title, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (made, zero, one) = (data(&mut f, "ui_window_made"), k(&mut f, 0), k(&mut f, 1));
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

    let (orient, spacing) = (k(&mut f, GTK_ORIENTATION_VERTICAL), k(&mut f, MARGIN));
    let vbox = sysv(&mut f, GTK, "gtk_box_new", vec![orient, spacing]);
    sysv_void(&mut f, GTK, "gtk_container_set_border_width", vec![vbox, spacing]);
    sysv_void(&mut f, GTK, "gtk_container_add", vec![gw, vbox]);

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
    ] {
        f.push(Store(win, off, v));
    }
    let cur = data(&mut f, "ui_window");
    f.push(Store(cur, 0, win));

    let (sig, cb) = (data(&mut f, "ui_sig_destroy"), f.vreg());
    f.push(AddrFunc(cb, "ui_on_destroy".into()));
    sysv_void(&mut f, GOBJECT, "g_signal_connect_data", vec![gw, sig, cb, win, zero, zero]);

    f.push(Ret(Some(win)));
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
    let kids = load(&mut f, win, CHILDREN);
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
        let cb = load(f, w, HANDLER);
        f.push(Store(w, HANDLER, zero));
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    });
    f.push(Call(None, "rt_dec".into(), vec![kids]));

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

/// ui_widget_drop(w): releases its handler closure and native widget ref.
fn ui_widget_drop() -> Func {
    let mut f = FnBuilder::new("ui_widget_drop", 1);
    let w = f.param(0);
    let (cb, gw) = (load(&mut f, w, HANDLER), load(&mut f, w, GTK_WIDGET));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![gw]);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_run(win, loc): shows the window, focuses the first text box, and runs gtk_main until destroyed.
fn rt_ui_run() -> Func {
    let mut f = FnBuilder::new("rt_ui_run", 2);
    let win = f.param(0);
    let (open, focus, after_focus, run_loop, check_outer, check_lvl, quit_outer, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let gw = load(&mut f, win, GTK_WIDGET);
    sysv_void(&mut f, GTK, "gtk_widget_show_all", vec![gw]);
    let ft = load(&mut f, win, FIRST_TEXT);
    f.push(Branch(ft, focus, after_focus));
    f.switch_to(focus);
    sysv_void(&mut f, GTK, "gtk_widget_grab_focus", vec![ft]);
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

/// rt_ui_close(win, loc): destroys the GtkWindow; no-op once already closed.
fn rt_ui_close() -> Func {
    let mut f = FnBuilder::new("rt_ui_close", 2);
    let win = f.param(0);
    let (open, done) = (f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let gw = load(&mut f, win, GTK_WIDGET);
    sysv_void(&mut f, GTK, "gtk_widget_destroy", vec![gw]);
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

/// rt_ui_alert(msg, loc): an OK GtkMessageDialog, modal to the open window if one exists.
fn rt_ui_alert() -> Func {
    let mut f = FnBuilder::new("rt_ui_alert", 2);
    let (msg, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_gtk_init".into(), vec![loc]));
    let cmsg = call(&mut f, "ui_utf8_cstr", vec![msg]);
    let (parent, flags) = (f.vreg(), f.vreg());
    let (zero, modal, modal_parent) = (k(&mut f, 0), k(&mut f, GTK_DIALOG_MODAL), k(&mut f, GTK_DIALOG_MODAL | GTK_DIALOG_DESTROY_WITH_PARENT));
    f.push(Copy(parent, zero));
    f.push(Copy(flags, modal));
    let (has, own, show) = (f.block(), f.block(), f.block());
    let cur = data(&mut f, "ui_window");
    let win = load(&mut f, cur, 0);
    f.push(Branch(win, has, show));
    f.switch_to(has);
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, show, own));
    f.switch_to(own);
    let gw = load(&mut f, win, GTK_WIDGET);
    f.push(Copy(parent, gw));
    f.push(Copy(flags, modal_parent));
    f.push(Jump(show));
    f.switch_to(show);
    let (info, ok_btn, fmt, title) = (k(&mut f, GTK_MESSAGE_INFO), k(&mut f, GTK_BUTTONS_OK), data(&mut f, "ui_fmt_s"), data(&mut f, "ui_alert_title"));
    let dlg = sysv(&mut f, GTK, "gtk_message_dialog_new", vec![parent, flags, info, ok_btn, fmt, cmsg]);
    sysv_void(&mut f, GTK, "gtk_window_set_title", vec![dlg, title]);
    sysv_void(&mut f, GTK, "gtk_dialog_run", vec![dlg]);
    sysv_void(&mut f, GTK, "gtk_widget_destroy", vec![dlg]);
    sysv_void(&mut f, GLIB, "g_free", vec![cmsg]);
    f.push(Ret(None));
    f.finish()
}

/// ui_attach_widget(win, gw, pack_widget, expand) -> widget: sinks gw's floating ref (or increments it),
/// packs pack_widget into win's vertical box, shows it, allocates the widget object and appends it to win's list.
fn ui_attach_widget() -> Func {
    let mut f = FnBuilder::new("ui_attach_widget", 4);
    let (win, gw, pack_widget, expand) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let zero = k(&mut f, 0);
    sysv_void(&mut f, GOBJECT, "g_object_ref_sink", vec![gw]);
    let vbox = load(&mut f, win, BOX);
    sysv_void(&mut f, GTK, "gtk_box_pack_start", vec![vbox, pack_widget, expand, expand, zero]);
    sysv_void(&mut f, GTK, "gtk_widget_show_all", vec![pack_widget]);
    let (size, drop) = (k(&mut f, WIDGET_SIZE), f.vreg());
    f.push(AddrFunc(drop, "ui_widget_drop".into()));
    let w = call(&mut f, "rt_alloc", vec![size, drop]);
    for (off, v) in [(GTK_WIDGET, gw), (CLOSED, zero), (HANDLER, zero), (CAIRO_CR, zero)] {
        f.push(Store(w, off, v));
    }
    let kids = load(&mut f, win, CHILDREN);
    f.push(Call(None, "rt_inc".into(), vec![w]));
    f.push(Call(None, "rt_list_push".into(), vec![kids, w]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// rt_ui_textbox(win, loc) -> scrolled multi-line GtkTextView (Tab moves focus, wraps at word/char).
fn rt_ui_textbox() -> Func {
    let mut f = FnBuilder::new("rt_ui_textbox", 2);
    let (win, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let (zero, one, policy, shadow, wrap) = (
        k(&mut f, 0),
        k(&mut f, 1),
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
    let w = call(&mut f, "ui_attach_widget", vec![win, tv, sw, one]);
    let (first, later) = (f.block(), f.block());
    let had = load(&mut f, win, FIRST_TEXT);
    f.push(Branch(had, later, first));
    f.switch_to(first);
    f.push(Store(win, FIRST_TEXT, tv));
    f.push(Jump(later));
    f.switch_to(later);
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
    let (two_iters, iter_sz, one, c24) = (k(&mut f, 2 * TEXT_ITER_SIZE), k(&mut f, TEXT_ITER_SIZE), k(&mut f, 1), k(&mut f, 24));
    let iters = call(&mut f, "rt_mem_alloc", vec![two_iters]);
    let iter_end = bin(&mut f, BinOp::Add, iters, iter_sz);
    sysv_void(&mut f, GTK, "gtk_text_buffer_get_start_iter", vec![buf, iters]);
    sysv_void(&mut f, GTK, "gtk_text_buffer_get_end_iter", vec![buf, iter_end]);
    let cstr = sysv(&mut f, GTK, "gtk_text_buffer_get_text", vec![buf, iters, iter_end, one]);
    f.push(Call(None, "rt_mem_free".into(), vec![iters]));
    let len = sysv(&mut f, LIBC, "strlen", vec![cstr]);
    let s = str_new(&mut f, len);
    let dst = bin(&mut f, BinOp::Add, s, c24);
    f.push(Call(None, "rt_memcpy".into(), vec![dst, cstr, len]));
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
    sysv_void(&mut f, GTK, "gtk_text_buffer_set_text", vec![buf, ct, m1]);
    sysv_void(&mut f, GLIB, "g_free", vec![ct]);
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
    let zero = k(&mut f, 0);
    let w = call(&mut f, "ui_attach_widget", vec![win, btn, btn, zero]);
    let (sig, cb) = (data(&mut f, "ui_sig_clicked"), f.vreg());
    f.push(AddrFunc(cb, "ui_on_click_cb".into()));
    sysv_void(&mut f, GOBJECT, "g_signal_connect_data", vec![btn, sig, cb, w, zero, zero]);
    f.push(Ret(Some(w)));
    f.finish()
}

/// ui_on_click_cb(btn, w) (Abi::SysV): dispatches the button's on_click closure if the widget is open.
fn ui_on_click_cb() -> Func {
    let mut f = FnBuilder::new("ui_on_click_cb", 2);
    let w = f.param(1);
    let (open, run, done) = (f.block(), f.block(), f.block());
    let closed = load(&mut f, w, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let cb = load(&mut f, w, HANDLER);
    f.push(Branch(cb, run, done));
    f.switch_to(run);
    f.push(Call(None, "rt_inc".into(), vec![cb]));
    let code = load(&mut f, cb, 16);
    f.push(CallInd(None, code, vec![cb]));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

fn rt_ui_on_click() -> Func {
    let mut f = FnBuilder::new("rt_ui_on_click", 3);
    let (btn, cb, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![btn, loc]));
    let old = load(&mut f, btn, HANDLER);
    f.push(Store(btn, HANDLER, cb));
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

fn stub(name: &str, nparams: u32, ret: bool) -> Func {
    let mut f = FnBuilder::new(name, nparams);
    let loc = f.param(nparams - 1);
    let msg = data(&mut f, "msg_ui_stub");
    f.push(Call(None, "rt_panic".into(), vec![msg, loc]));
    let z = ret.then(|| k(&mut f, 0));
    f.push(Ret(z));
    f.finish()
}

pub fn add_ui_linux(m: &mut Module) {
    m.funcs.extend([
        ui_gtk_init(), ui_utf8_cstr(), ui_check_open(),
        rt_ui_window(), ui_on_destroy(), ui_window_drop(), ui_widget_drop(),
        rt_ui_run(), rt_ui_close(), rt_ui_set_title(), rt_ui_alert(),
        ui_attach_widget(), rt_ui_textbox(), rt_ui_text(), rt_ui_set_text(),
        rt_ui_button(), ui_on_click_cb(), rt_ui_on_click(), rt_ui_click(),
        crate::ui_windows::ui_cstr(), crate::ui_windows::ui_crlf_to_lf(),
        stub("rt_ui_canvas", 2, true),
        stub("rt_ui_on_draw", 3, false),
        stub("rt_ui_redraw", 2, false),
        stub("rt_ui_width", 2, true),
        stub("rt_ui_height", 2, true),
        stub("rt_ui_color", 5, false),
        stub("rt_ui_line", 6, false),
        stub("rt_ui_rect", 6, false),
        stub("rt_ui_fill_rect", 6, false),
        stub("rt_ui_draw_text", 5, false),
    ]);
    for (n, s) in [
        ("msg_ui_closed", "the window is closed"),
        ("msg_ui_draw_outside", "draw outside on_draw"),
        ("msg_ui_one_window", "only one window is supported"),
        ("msg_ui_create", "cannot create the window"),
        ("msg_ui_stub", "canvas not implemented yet"),
    ] {
        m.rodata.push((n.into(), lp(s.as_bytes())));
    }
    for (n, s) in [
        ("ui_alert_title", &b"Ruster\0"[..]),
        ("ui_fmt_s", b"%s\0"),
        ("ui_sig_destroy", b"destroy\0"),
        ("ui_sig_clicked", b"clicked\0"),
    ] {
        m.rodata.push((n.into(), s.to_vec()));
    }
    for n in ["ui_gtk_inited", "ui_window_made", "ui_window", "ui_in_main", "ui_painting"] {
        m.data.push((n.into(), 8));
    }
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
        crate::runtime::add_runtime(&mut m, false, Target::Linux, true);
        m
    }

    #[test]
    fn text_iter_size_sufficient() {
        assert_eq!(size_of::<GtkTextIter>(), 80);
        assert!(TEXT_ITER_SIZE as usize >= size_of::<GtkTextIter>());
    }

    #[test]
    fn callbacks_use_sysv_abi() {
        let m = linux_ui_module();
        for name in ["ui_on_destroy", "ui_on_click_cb"] {
            let f = m.funcs.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("{name} missing"));
            assert_eq!((f.abi, f.params.len()), (Abi::SysV, 2), "{name}");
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
}
