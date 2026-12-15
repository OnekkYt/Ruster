//! `ui` runtime for the Windows target: one top-level window (user32) with its child widgets, and its message loop.
//! Only programs that `use ui` get it (`add_runtime`'s `gui`), and they are built as GUI images.
//! Window object (rt_alloc, drop fn `ui_window_drop`): [16] HWND, [24] closed (set on WM_NCDESTROY, never cleared),
//! [32] list of its widgets (owned) in creation order: widget i has control id FIRST_ID + i, [40] the widgets' font.
//! Widget object (drop fn `ui_widget_drop`): [16] HWND, [24] closed (set with the window's), [32] on_click closure
//! (owned, 0 for none), [40] 1 if it keeps a fixed height. Widgets do not point back at the window, so either can
//! outlive the other. The window -> widget -> closure -> window cycle is broken on WM_NCDESTROY, which releases
//! every closure. The HWND leads back to the window object through GWLP_USERDATA, and `ui_window` holds the
//! current one: both non-owning.
//! shortcut: canvas functions are still stubs that panic `ui not implemented yet` (task 5).
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::os_windows::dword;
use crate::runtime::{bin, call, cmp, count_loop, data, elem_at, k, load, lp, panic_if, str_new};
use crate::x86::Cond;

const USER32: &str = "user32.dll";
const GDI32: &str = "gdi32.dll";
const CLASS_NAME: &str = "ui_class_name";
// window object fields
const HWND: i32 = 16;
const CLOSED: i32 = 24;
const CHILDREN: i32 = 32;
const FONT: i32 = 40;
const WINDOW_SIZE: i64 = 48;
// widget object fields; HWND and CLOSED as in the window
const ON_CLICK: i32 = 32;
const FIXED: i32 = 40;
const WIDGET_SIZE: i64 = 48;
const FIRST_ID: i64 = 100;
// Win32 struct layouts, checked against the C declarations in the tests
const WC_SIZE: i64 = 80; // WNDCLASSEXW; cbSize at 0, style (0) at 4
const WC_PROC: i32 = 8;
const WC_INSTANCE: i32 = 24;
const WC_CURSOR: i32 = 40;
const WC_BACKGROUND: i32 = 48;
const WC_CLASS_NAME: i32 = 64;
const MSG_SIZE: i64 = 48;
const RECT_SIZE: i64 = 16; // left, top at 0; right, bottom at RECT_RIGHT
const RECT_RIGHT: i32 = 8;
/// NONCLIENTMETRICSW (for the system message font): its size and lfMessageFont's offset.
const NCM_SIZE: i64 = 504;
const NCM_MESSAGE_FONT: i32 = 408;

const GWLP_USERDATA: i64 = -21;
const WS_OVERLAPPEDWINDOW: i64 = 0x00cf_0000;
const WS_CHILD: i64 = 0x4000_0000;
const WS_VISIBLE: i64 = 0x1000_0000;
const WS_BORDER: i64 = 0x0080_0000;
const WS_VSCROLL: i64 = 0x0020_0000;
const WS_TABSTOP: i64 = 0x0001_0000;
const ES_MULTILINE: i64 = 0x4;
const ES_AUTOVSCROLL: i64 = 0x40;
const ES_WANTRETURN: i64 = 0x1000;
const WS_EX_CLIENTEDGE: i64 = 0x200;
const WM_DESTROY: i64 = 0x2;
const WM_SIZE: i64 = 0x5;
const WM_QUIT: i64 = 0x12;
const WM_SETFONT: i64 = 0x30;
const WM_NCDESTROY: i64 = 0x82;
const WM_COMMAND: i64 = 0x111;
const EM_SETLIMITTEXT: i64 = 0xc5;
const SPI_GETNONCLIENTMETRICS: i64 = 0x29;
// layout, in 96-DPI pixels
const MARGIN: i64 = 8;
const BUTTON_HEIGHT: i64 = 28;

/// Functions of `crate::ui::RT` implemented here; the rest are stubs.
const DONE: &[&str] = &["rt_ui_window", "rt_ui_run", "rt_ui_close", "rt_ui_set_title", "rt_ui_alert", "rt_ui_textbox",
    "rt_ui_button", "rt_ui_text", "rt_ui_set_text", "rt_ui_on_click", "rt_ui_click"];

fn user(f: &mut FnBuilder, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallImport(Some(r), USER32, sym, args));
    r
}

/// NUL-terminated UTF-16LE.
fn wide(s: &str) -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() }

/// rt_ui_window(title, w, h, loc) -> window: registers the class, creates the (hidden) window with a w x h client
/// area in 96-DPI pixels, scaled to the system DPI.
fn rt_ui_window() -> Func {
    let mut f = FnBuilder::new("rt_ui_window", 4);
    let (title, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (made, zero, one) = (data(&mut f, "ui_window_made"), k(&mut f, 0), k(&mut f, 1));
    let again = load(&mut f, made, 0);
    panic_if(&mut f, again, "msg_ui_one_window", loc);
    f.push(Store(made, 0, one));
    // the class, registered once as there is only one window
    let (wc, size, proc_, cls) = (data(&mut f, "ui_wndclass"), k(&mut f, WC_SIZE), f.vreg(), data(&mut f, CLASS_NAME));
    f.push(AddrFunc(proc_, "ui_wndproc".into()));
    let inst = f.vreg();
    f.push(CallImport(Some(inst), "kernel32.dll", "GetModuleHandleW", vec![zero]));
    let arrow = k(&mut f, 32512); // IDC_ARROW
    let cursor = user(&mut f, "LoadCursorW", vec![zero, arrow]);
    let brush = k(&mut f, 6); // COLOR_WINDOW + 1
    f.push(Store(wc, 0, size)); // cbSize, and style 0
    for (off, v) in [(WC_PROC, proc_), (WC_INSTANCE, inst), (WC_CURSOR, cursor), (WC_BACKGROUND, brush), (WC_CLASS_NAME, cls)] {
        f.push(Store(wc, off, v));
    }
    let atom = user(&mut f, "RegisterClassExW", vec![wc]);
    let low16 = k(&mut f, 0xffff);
    let atom = bin(&mut f, BinOp::And, atom, low16);
    let failed = cmp(&mut f, Cond::E, atom, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);

    let dpi = user(&mut f, "GetDpiForSystem", vec![]);
    let (dpi, c96, cw, ch) = (dword(&mut f, dpi), k(&mut f, 96), f.vreg(), f.vreg());
    let (sw, sh) = (bin(&mut f, BinOp::Mul, w, dpi), bin(&mut f, BinOp::Mul, h, dpi));
    f.push(Div(cw, sw, c96));
    f.push(Div(ch, sh, c96));
    // RECT {0, 0, cw, ch} grown by the frame
    let (r, mask, c32) = (data(&mut f, "ui_rect"), k(&mut f, 0xffff_ffff), k(&mut f, 32));
    let (lo, hi) = (bin(&mut f, BinOp::And, cw, mask), bin(&mut f, BinOp::Shl, ch, c32));
    let right_bottom = bin(&mut f, BinOp::Or, lo, hi);
    f.push(Store(r, 0, zero));
    f.push(Store(r, RECT_RIGHT, right_bottom));
    let style = k(&mut f, WS_OVERLAPPEDWINDOW);
    f.push(CallImport(None, USER32, "AdjustWindowRectExForDpi", vec![r, style, zero, zero, dpi]));
    let (left_top, right_bottom) = (load(&mut f, r, 0), load(&mut f, r, RECT_RIGHT));
    // only the low 32 bits of each difference count: the sizes are ints
    let width = bin(&mut f, BinOp::Sub, right_bottom, left_top);
    let (top, bottom) = (bin(&mut f, BinOp::Shr, left_top, c32), bin(&mut f, BinOp::Shr, right_bottom, c32));
    let height = bin(&mut f, BinOp::Sub, bottom, top);

    let t = call(&mut f, "ui_wstr", vec![title, zero]);
    let default = k(&mut f, 0x8000_0000); // CW_USEDEFAULT
    let hwnd = user(&mut f, "CreateWindowExW", vec![zero, cls, t, style, default, default, width, height, zero, zero, inst, zero]);
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    let failed = cmp(&mut f, Cond::E, hwnd, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);
    let (kids, drop, osize) = (call(&mut f, "rt_list_new", vec![zero, one]), f.vreg(), k(&mut f, WINDOW_SIZE));
    f.push(AddrFunc(drop, "ui_window_drop".into()));
    let win = call(&mut f, "rt_alloc", vec![osize, drop]);
    f.push(Store(win, HWND, hwnd));
    f.push(Store(win, CLOSED, zero));
    f.push(Store(win, CHILDREN, kids));
    // the widgets' font: the system message font at the window's DPI, deleted on WM_NCDESTROY
    let (ncm_size, wdpi) = (k(&mut f, NCM_SIZE), user(&mut f, "GetDpiForWindow", vec![hwnd]));
    let (ncm, wdpi, spi) = (call(&mut f, "rt_mem_alloc", vec![ncm_size]), dword(&mut f, wdpi), k(&mut f, SPI_GETNONCLIENTMETRICS));
    f.push(Store(ncm, 0, ncm_size)); // cbSize
    f.push(CallImport(None, USER32, "SystemParametersInfoForDpi", vec![spi, ncm_size, ncm, zero, wdpi]));
    let (lf_off, font) = (k(&mut f, NCM_MESSAGE_FONT as i64), f.vreg());
    let lf = bin(&mut f, BinOp::Add, ncm, lf_off); // all zero if that failed: CreateFontIndirectW then picks a default
    f.push(CallImport(Some(font), GDI32, "CreateFontIndirectW", vec![lf]));
    f.push(Call(None, "rt_mem_free".into(), vec![ncm]));
    f.push(Store(win, FONT, font));
    let idx = k(&mut f, GWLP_USERDATA);
    f.push(CallImport(None, USER32, "SetWindowLongPtrW", vec![hwnd, idx, win]));
    let cur = data(&mut f, "ui_window");
    f.push(Store(cur, 0, win));
    f.push(Ret(Some(win)));
    f.finish()
}

/// ui_window_drop(win): destroys the window if still open (its WM_NCDESTROY still finds this object: the memory is
/// freed after the drop), then releases the widget list.
fn ui_window_drop() -> Func {
    let mut f = FnBuilder::new("ui_window_drop", 1);
    let win = f.param(0);
    let (open, gone) = (f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, gone, open));
    f.switch_to(open);
    let hwnd = load(&mut f, win, HWND);
    f.push(CallImport(None, USER32, "DestroyWindow", vec![hwnd]));
    f.push(Jump(gone));
    f.switch_to(gone);
    let (cur, zero) = (data(&mut f, "ui_window"), k(&mut f, 0));
    f.push(Store(cur, 0, zero));
    let kids = load(&mut f, win, CHILDREN);
    f.push(Call(None, "rt_dec".into(), vec![kids]));
    f.push(Ret(None));
    f.finish()
}

/// ui_check_open(win, loc): panics `the window is closed` once it was destroyed.
fn ui_check_open() -> Func {
    let mut f = FnBuilder::new("ui_check_open", 2);
    let (win, loc) = (f.param(0), f.param(1));
    let closed = load(&mut f, win, CLOSED);
    panic_if(&mut f, closed, "msg_ui_closed", loc);
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_run(win, loc): shows the window and runs the message loop until it is destroyed; returns at once if it
/// already is (close() before run(), e.g. by a handler run through click()). The loop ends on the
/// closed flag as well as on WM_QUIT, which a message box may have taken (see ui_drop_quit). The MSG buffer is
/// per call: handlers re-enter the loop's callers (nested modal loops, run() itself).
fn rt_ui_run() -> Func {
    let mut f = FnBuilder::new("rt_ui_run", 2);
    let (win, open, closed_already) = (f.param(0), f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, closed_already, open));
    f.switch_to(closed_already);
    f.push(Ret(None));
    f.switch_to(open);
    let (hwnd, show) = (load(&mut f, win, HWND), k(&mut f, 10)); // SW_SHOWDEFAULT
    f.push(CallImport(None, USER32, "ShowWindow", vec![hwnd, show]));
    f.push(CallImport(None, USER32, "UpdateWindow", vec![hwnd]));
    let size = k(&mut f, MSG_SIZE);
    let msg = call(&mut f, "rt_mem_alloc", vec![size]);
    let (head, get, dispatch, done) = (f.block(), f.block(), f.block(), f.block());
    f.push(Jump(head));
    f.switch_to(head);
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, get));
    f.switch_to(get);
    let zero = k(&mut f, 0);
    let r = user(&mut f, "GetMessageW", vec![msg, zero, zero, zero]);
    let (r, error) = (dword(&mut f, r), k(&mut f, 0xffff_ffff)); // a BOOL: 0 on WM_QUIT, -1 on error
    let (quit, failed) = (cmp(&mut f, Cond::E, r, zero), cmp(&mut f, Cond::E, r, error));
    let stop = bin(&mut f, BinOp::Or, quit, failed);
    f.push(Branch(stop, done, dispatch));
    f.switch_to(dispatch);
    f.push(CallImport(None, USER32, "TranslateMessage", vec![msg]));
    f.push(CallImport(None, USER32, "DispatchMessageW", vec![msg]));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Call(None, "rt_mem_free".into(), vec![msg]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_close(win, loc): destroys the window; nothing once it is closed.
fn rt_ui_close() -> Func {
    let mut f = FnBuilder::new("rt_ui_close", 2);
    let win = f.param(0);
    let (open, done) = (f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let hwnd = load(&mut f, win, HWND);
    f.push(CallImport(None, USER32, "DestroyWindow", vec![hwnd]));
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_set_title() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_title", 3);
    let (win, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let (hwnd, no) = (load(&mut f, win, HWND), k(&mut f, 0));
    let t = call(&mut f, "ui_wstr", vec![s, no]);
    f.push(CallImport(None, USER32, "SetWindowTextW", vec![hwnd, t]));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_alert(msg, loc): an OK message box, modal to the window while it is open.
fn rt_ui_alert() -> Func {
    let mut f = FnBuilder::new("rt_ui_alert", 2);
    let msg = f.param(0);
    let (owner, zero) = (f.vreg(), k(&mut f, 0));
    let t = call(&mut f, "ui_wstr", vec![msg, zero]);
    f.push(Copy(owner, zero));
    let (has, own, show) = (f.block(), f.block(), f.block());
    let cur = data(&mut f, "ui_window");
    let win = load(&mut f, cur, 0);
    f.push(Branch(win, has, show));
    f.switch_to(has);
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, show, own));
    f.switch_to(own);
    let hwnd = load(&mut f, win, HWND);
    f.push(Copy(owner, hwnd));
    f.push(Jump(show));
    f.switch_to(show);
    f.push(Call(None, "ui_drop_quit".into(), vec![]));
    let title = data(&mut f, "ui_alert_title");
    f.push(CallImport(None, USER32, "MessageBoxW", vec![owner, t, title, zero])); // MB_OK
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Ret(None));
    f.finish()
}

/// ui_drop_quit(): removes a pending WM_QUIT (posted when the window was destroyed, e.g. by close() in a handler):
/// a modal loop that sees it ends at once, so the message box would vanish.
fn ui_drop_quit() -> Func {
    let mut f = FnBuilder::new("ui_drop_quit", 0);
    let (size, zero, quit, remove) = (k(&mut f, MSG_SIZE), k(&mut f, 0), k(&mut f, WM_QUIT), k(&mut f, 1)); // PM_REMOVE
    let buf = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, USER32, "PeekMessageW", vec![buf, zero, quit, quit, remove]));
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    f.push(Ret(None));
    f.finish()
}

/// ui_wstr(s, crlf) -> new NUL-terminated UTF-16 copy of s up to its first NUL (rt_mem_alloc block, caller frees),
/// with lone `\n` made `\r\n` when crlf is 1 (see ui_cstr); empty when s is not valid UTF-8.
fn ui_wstr() -> Func {
    let mut f = FnBuilder::new("ui_wstr", 2);
    let (s, crlf) = (f.param(0), f.param(1));
    let c = call(&mut f, "ui_cstr", vec![s, crlf]);
    let w = call(&mut f, "rt_utf8_to_utf16", vec![c]);
    f.push(Call(None, "rt_mem_free".into(), vec![c]));
    let (ok, empty) = (f.block(), f.block());
    f.push(Branch(w, ok, empty));
    f.switch_to(ok);
    f.push(Ret(Some(w)));
    f.switch_to(empty);
    let two = k(&mut f, 2);
    let e = call(&mut f, "rt_mem_alloc", vec![two]);
    f.push(Ret(Some(e)));
    f.finish()
}

/// ui_cstr(s, crlf) -> new NUL-terminated copy of str s (rt_mem_alloc block, caller frees). When crlf is 1 each `\n`
/// not preceded by `\r` becomes `\r\n`, the text box's line ending; an existing `\r\n` and a lone `\r` stay.
/// Target-independent IR.
fn ui_cstr() -> Func {
    let mut f = FnBuilder::new("ui_cstr", 2);
    let (s, crlf) = (f.param(0), f.param(1));
    let (len, c24, zero, one, lf, cr) = (load(&mut f, s, 16), k(&mut f, 24), k(&mut f, 0), k(&mut f, 1), k(&mut f, 10), k(&mut f, 13));
    let (src, prev, extra, o) = (bin(&mut f, BinOp::Add, s, c24), f.vreg(), f.vreg(), f.vreg());
    // 1 when byte b needs a `\r` in front
    let needs_cr = |f: &mut FnBuilder, b: V, prev: V| {
        let (is_lf, not_after_cr) = (cmp(f, Cond::E, b, lf), cmp(f, Cond::Ne, prev, cr));
        let lone = bin(f, BinOp::And, is_lf, not_after_cr);
        bin(f, BinOp::And, lone, crlf)
    };
    f.push(Copy(prev, zero));
    f.push(Copy(extra, zero));
    count_loop(&mut f, len, 1, |f, i| {
        let (at, b) = (bin(f, BinOp::Add, src, i), f.vreg());
        f.push(Load8(b, at, 0));
        let add = needs_cr(f, b, prev);
        f.push(Bin(BinOp::Add, extra, extra, add));
        f.push(Copy(prev, b));
    });
    let n = bin(&mut f, BinOp::Add, len, extra);
    let n = bin(&mut f, BinOp::Add, n, one);
    let buf = call(&mut f, "rt_mem_alloc", vec![n]); // zeroed: the NUL is there
    f.push(Copy(prev, zero));
    f.push(Copy(o, buf));
    count_loop(&mut f, len, 1, |f, i| {
        let (at, b) = (bin(f, BinOp::Add, src, i), f.vreg());
        f.push(Load8(b, at, 0));
        let add = needs_cr(f, b, prev);
        f.push(Store8(o, 0, cr)); // kept only when add is 1, else overwritten by b
        f.push(Bin(BinOp::Add, o, o, add));
        f.push(Store8(o, 0, b));
        f.push(Bin(BinOp::Add, o, o, one));
        f.push(Copy(prev, b));
    });
    f.push(Ret(Some(buf)));
    f.finish()
}

/// ui_crlf_to_lf(s): each `\r\n` in str s (owned by the caller, not shared) becomes `\n`, in place; a lone `\r`
/// stays. Target-independent IR.
fn ui_crlf_to_lf() -> Func {
    let mut f = FnBuilder::new("ui_crlf_to_lf", 1);
    let s = f.param(0);
    let (len, c24, zero, one, lf, cr) = (load(&mut f, s, 16), k(&mut f, 24), k(&mut f, 0), k(&mut f, 1), k(&mut f, 10), k(&mut f, 13));
    let (base, prev, o) = (bin(&mut f, BinOp::Add, s, c24), f.vreg(), f.vreg());
    f.push(Copy(prev, zero));
    f.push(Copy(o, base));
    count_loop(&mut f, len, 1, |f, i| {
        let (at, b) = (bin(f, BinOp::Add, base, i), f.vreg());
        f.push(Load8(b, at, 0));
        let (is_lf, after_cr) = (cmp(f, Cond::E, b, lf), cmp(f, Cond::E, prev, cr));
        let pair = bin(f, BinOp::And, is_lf, after_cr);
        f.push(Bin(BinOp::Sub, o, o, pair)); // the `\n` goes over the `\r` just written
        f.push(Store8(o, 0, b));
        f.push(Bin(BinOp::Add, o, o, one));
        f.push(Copy(prev, b));
    });
    let n = bin(&mut f, BinOp::Sub, o, base);
    f.push(Store(s, 16, n));
    f.push(Ret(None));
    f.finish()
}

/// The text box's line-ending helpers (also used by the Linux unit test).
pub fn add_text_helpers(m: &mut Module) {
    m.funcs.extend([ui_cstr(), ui_crlf_to_lf()]);
}

/// ui_panic_box(name, line, msg): rt_panic's `panic at <name>:<line>: <msg>` in an error message box (title
/// `Ruster panic`). From now on the window procedure only calls DefWindowProcW, so no Ruster code runs while the
/// box is up (a handler that panics again, an on_draw panicking on every repaint).
fn ui_panic_box() -> Func {
    let mut f = FnBuilder::new("ui_panic_box", 3);
    let (name, line, msg) = (f.param(0), f.param(1), f.param(2));
    let (panicking, one, eight, c32) = (data(&mut f, "ui_panicking"), k(&mut f, 1), k(&mut f, 8), k(&mut f, 32));
    f.push(Store(panicking, 0, one));
    let pos = call(&mut f, "rt_fmt_int", vec![line]);
    let nb = data(&mut f, "numbuf");
    let end = bin(&mut f, BinOp::Add, nb, c32); // rt_fmt_int's digits end at numbuf + 32
    let digits = bin(&mut f, BinOp::Sub, end, pos);
    let (pre, colon, colon_sp) = (data(&mut f, "panic_pre"), data(&mut f, "str_colon"), data(&mut f, "str_colon_sp"));
    let mut pieces = vec![];
    for p in [pre, name, colon] {
        pieces.push((bin(&mut f, BinOp::Add, p, eight), load(&mut f, p, 0))); // length-prefixed
    }
    pieces.push((pos, digits));
    for p in [colon_sp, msg] {
        pieces.push((bin(&mut f, BinOp::Add, p, eight), load(&mut f, p, 0)));
    }
    let total = f.vreg();
    f.push(Copy(total, one)); // the NUL
    for &(_, n) in &pieces { f.push(Bin(BinOp::Add, total, total, n)); }
    let (buf, at) = (call(&mut f, "rt_mem_alloc", vec![total]), f.vreg());
    f.push(Copy(at, buf));
    for (src, n) in pieces {
        f.push(Call(None, "rt_memcpy".into(), vec![at, src, n]));
        f.push(Bin(BinOp::Add, at, at, n));
    }
    let text = call(&mut f, "rt_utf8_to_utf16", vec![buf]); // 0 (no text) for invalid UTF-8
    f.push(Call(None, "ui_drop_quit".into(), vec![]));
    let (zero, title, icon) = (k(&mut f, 0), data(&mut f, "ui_panic_title"), k(&mut f, 0x2010)); // MB_OK | MB_ICONERROR | MB_TASKMODAL
    f.push(CallImport(None, USER32, "MessageBoxW", vec![zero, text, title, icon]));
    f.push(Ret(None));
    f.finish()
}

/// max(v, 0)
fn clamp0(f: &mut FnBuilder, v: V) -> V {
    let (r, zero, neg, done) = (f.vreg(), k(f, 0), f.block(), f.block());
    f.push(Copy(r, v));
    let below = cmp(f, Cond::L, v, zero);
    f.push(Branch(below, neg, done));
    f.switch_to(neg);
    f.push(Copy(r, zero));
    f.push(Jump(done));
    f.switch_to(done);
    r
}

/// ui_layout(win): stacks the widgets top to bottom in creation order, full width, MARGIN apart and from the edges;
/// fixed ones are BUTTON_HEIGHT high, the others share the rest equally (sizes scaled by the window's DPI).
fn ui_layout() -> Func {
    let mut f = FnBuilder::new("ui_layout", 1);
    let win = f.param(0);
    let (hwnd, size) = (load(&mut f, win, HWND), k(&mut f, RECT_SIZE));
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, USER32, "GetClientRect", vec![hwnd, r]));
    let right_bottom = load(&mut f, r, RECT_RIGHT); // left and top are 0
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    let (low, c32, one, c96) = (k(&mut f, 0xffff_ffff), k(&mut f, 32), k(&mut f, 1), k(&mut f, 96));
    let (cw, ch) = (bin(&mut f, BinOp::And, right_bottom, low), bin(&mut f, BinOp::Shr, right_bottom, c32));
    let dpi = user(&mut f, "GetDpiForWindow", vec![hwnd]);
    let dpi = dword(&mut f, dpi);
    let (margin, bh) = (f.vreg(), f.vreg());
    for (dst, px) in [(margin, MARGIN), (bh, BUTTON_HEIGHT)] {
        let v = k(&mut f, px);
        let v = bin(&mut f, BinOp::Mul, v, dpi);
        f.push(Div(dst, v, c96));
    }
    let kids = load(&mut f, win, CHILDREN);
    let (n, fixed) = (load(&mut f, kids, 16), f.vreg());
    let zero = k(&mut f, 0);
    f.push(Copy(fixed, zero));
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, kids, i);
        let c = load(f, a, 0);
        let x = load(f, c, FIXED);
        f.push(Bin(BinOp::Add, fixed, fixed, x));
    });
    // free height = ch - margin * (n + 1) - fixed * bh, shared by the others
    let n1 = bin(&mut f, BinOp::Add, n, one);
    let gaps = bin(&mut f, BinOp::Mul, margin, n1);
    let taken = bin(&mut f, BinOp::Mul, fixed, bh);
    let free = bin(&mut f, BinOp::Sub, ch, gaps);
    let free = bin(&mut f, BinOp::Sub, free, taken);
    let free = clamp0(&mut f, free);
    let (flex, each, share, place) = (bin(&mut f, BinOp::Sub, n, fixed), f.vreg(), f.block(), f.block());
    f.push(Copy(each, zero));
    f.push(Branch(flex, share, place));
    f.switch_to(share);
    f.push(Div(each, free, flex));
    f.push(Jump(place));
    f.switch_to(place);
    let width = bin(&mut f, BinOp::Sub, cw, margin);
    let width = bin(&mut f, BinOp::Sub, width, margin);
    let width = clamp0(&mut f, width);
    let y = f.vreg();
    f.push(Copy(y, margin));
    // MoveWindow may re-enter the window procedure (child notifications): only vregs and the live list are used
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, kids, i);
        let c = load(f, a, 0);
        let (x, h) = (load(f, c, FIXED), f.vreg());
        let d = bin(f, BinOp::Sub, bh, each);
        let d = bin(f, BinOp::Mul, d, x);
        f.push(Bin(BinOp::Add, h, each, d)); // bh if fixed, else each
        let ch = load(f, c, HWND);
        f.push(CallImport(None, USER32, "MoveWindow", vec![ch, margin, y, width, h, one]));
        f.push(Bin(BinOp::Add, y, y, h));
        f.push(Bin(BinOp::Add, y, y, margin));
    });
    f.push(Ret(None));
    f.finish()
}

/// ui_widget(win, class, text, style, ex_style, fixed, loc) -> widget: a child window of `class` (UTF-16) with the
/// next control id and the window's font, appended to the window's widgets; the layout is redone at once, so the
/// widget has its size before the window is shown (click() needs it).
fn ui_widget() -> Func {
    let mut f = FnBuilder::new("ui_widget", 7);
    let (win, class, text, style, ex, fixed, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5), f.param(6));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
    let (kids, first, zero, one) = (load(&mut f, win, CHILDREN), k(&mut f, FIRST_ID), k(&mut f, 0), k(&mut f, 1));
    let n = load(&mut f, kids, 16);
    let id = bin(&mut f, BinOp::Add, n, first);
    let (parent, inst) = (load(&mut f, win, HWND), f.vreg());
    f.push(CallImport(Some(inst), "kernel32.dll", "GetModuleHandleW", vec![zero]));
    let h = user(&mut f, "CreateWindowExW", vec![ex, class, text, style, zero, zero, zero, zero, parent, id, inst, zero]);
    let failed = cmp(&mut f, Cond::E, h, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);
    let (font, set_font) = (load(&mut f, win, FONT), k(&mut f, WM_SETFONT));
    f.push(CallImport(None, USER32, "SendMessageW", vec![h, set_font, font, one]));
    let (size, drop) = (k(&mut f, WIDGET_SIZE), f.vreg());
    f.push(AddrFunc(drop, "ui_widget_drop".into()));
    let w = call(&mut f, "rt_alloc", vec![size, drop]);
    for (off, v) in [(HWND, h), (CLOSED, zero), (ON_CLICK, zero), (FIXED, fixed)] {
        f.push(Store(w, off, v));
    }
    f.push(Call(None, "rt_inc".into(), vec![w])); // one reference for the window's list, one for the caller
    f.push(Call(None, "rt_list_push".into(), vec![kids, w]));
    f.push(Call(None, "ui_layout".into(), vec![win]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// ui_widget_drop(w): releases its on_click closure (normally already released on WM_NCDESTROY). The native
/// control dies with its parent window.
fn ui_widget_drop() -> Func {
    let mut f = FnBuilder::new("ui_widget_drop", 1);
    let w = f.param(0);
    let cb = load(&mut f, w, ON_CLICK);
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_textbox(win, loc) -> a multi-line text box with a scroll bar and no length limit.
fn rt_ui_textbox() -> Func {
    let mut f = FnBuilder::new("rt_ui_textbox", 2);
    let (win, loc) = (f.param(0), f.param(1));
    let (class, zero) = (data(&mut f, "ui_edit_class"), k(&mut f, 0));
    let style = k(&mut f, WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN);
    let ex = k(&mut f, WS_EX_CLIENTEDGE);
    let w = call(&mut f, "ui_widget", vec![win, class, zero, style, ex, zero, loc]);
    let (h, limit) = (load(&mut f, w, HWND), k(&mut f, EM_SETLIMITTEXT));
    f.push(CallImport(None, USER32, "SendMessageW", vec![h, limit, zero, zero])); // 0: the maximum
    f.push(Ret(Some(w)));
    f.finish()
}

/// rt_ui_button(win, label, loc) -> a push button.
fn rt_ui_button() -> Func {
    let mut f = FnBuilder::new("rt_ui_button", 3);
    let (win, label, loc) = (f.param(0), f.param(1), f.param(2));
    let (class, zero, one) = (data(&mut f, "ui_button_class"), k(&mut f, 0), k(&mut f, 1));
    let style = k(&mut f, WS_CHILD | WS_VISIBLE | WS_TABSTOP); // BS_PUSHBUTTON is 0
    let t = call(&mut f, "ui_wstr", vec![label, zero]);
    let w = call(&mut f, "ui_widget", vec![win, class, t, style, zero, one, loc]);
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// rt_ui_on_click(btn, f, loc): f moves in, replacing (and releasing) the previous handler.
fn rt_ui_on_click() -> Func {
    let mut f = FnBuilder::new("rt_ui_on_click", 3);
    let (btn, cb, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![btn, loc]));
    let old = load(&mut f, btn, ON_CLICK);
    f.push(Store(btn, ON_CLICK, cb));
    f.push(Call(None, "rt_dec".into(), vec![old]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_click(btn, loc): presses the button from code: sends the window the button's own BN_CLICKED notification
/// (WM_COMMAND, wparam = control id | BN_CLICKED << 16, lparam = button), so the handler runs before this returns.
/// Not BM_CLICK: that goes through mouse capture and focus, which may fail while the window is hidden or inactive.
fn rt_ui_click() -> Func {
    let mut f = FnBuilder::new("rt_ui_click", 2);
    let (btn, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![btn, loc]));
    let h = load(&mut f, btn, HWND);
    let (parent, id) = (user(&mut f, "GetParent", vec![h]), user(&mut f, "GetDlgCtrlID", vec![h]));
    let (id, command) = (dword(&mut f, id), k(&mut f, WM_COMMAND)); // BN_CLICKED is 0
    f.push(CallImport(None, USER32, "SendMessageW", vec![parent, command, id, h]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_text(tb, loc) -> the text box's text as UTF-8 with `\n` line endings. Unpaired surrogates become U+FFFD.
fn rt_ui_text() -> Func {
    let mut f = FnBuilder::new("rt_ui_text", 2);
    let (tb, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![tb, loc]));
    let h = load(&mut f, tb, HWND);
    let n = user(&mut f, "GetWindowTextLengthW", vec![h]);
    let (n, one, two, three) = (dword(&mut f, n), k(&mut f, 1), k(&mut f, 2), k(&mut f, 3));
    let room = bin(&mut f, BinOp::Add, n, one);
    let size = bin(&mut f, BinOp::Mul, room, two);
    let w = call(&mut f, "rt_mem_alloc", vec![size]);
    let got = user(&mut f, "GetWindowTextW", vec![h, w, room]);
    let got = dword(&mut f, got);
    // each UTF-16 unit is at most 3 UTF-8 bytes; 0 units converts to nothing
    let cap = bin(&mut f, BinOp::Mul, got, three);
    let s = str_new(&mut f, cap);
    let (utf8, zero, c24) = (k(&mut f, 65001), k(&mut f, 0), k(&mut f, 24));
    let dst = bin(&mut f, BinOp::Add, s, c24);
    let len = f.vreg();
    f.push(CallImport(Some(len), "kernel32.dll", "WideCharToMultiByte", vec![utf8, zero, w, got, dst, cap, zero, zero]));
    let len = dword(&mut f, len);
    f.push(Store(s, 16, len));
    f.push(Call(None, "rt_mem_free".into(), vec![w]));
    f.push(Call(None, "ui_crlf_to_lf".into(), vec![s]));
    f.push(Ret(Some(s)));
    f.finish()
}

/// rt_ui_set_text(tb, s, loc): replaces the text box's text (`\n` shown as line breaks).
fn rt_ui_set_text() -> Func {
    let mut f = FnBuilder::new("rt_ui_set_text", 3);
    let (tb, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![tb, loc]));
    let (h, crlf) = (load(&mut f, tb, HWND), k(&mut f, 1));
    let w = call(&mut f, "ui_wstr", vec![s, crlf]);
    f.push(CallImport(None, USER32, "SetWindowTextW", vec![h, w]));
    f.push(Call(None, "rt_mem_free".into(), vec![w]));
    f.push(Ret(None));
    f.finish()
}

/// The window procedure, called by Windows (Microsoft x64) as (hwnd, msg, wparam, lparam) -> LRESULT. Messages
/// sent during CreateWindowExW arrive before GWLP_USERDATA is set: no window object then. Handlers can re-enter
/// it (click(), close(), set_text, alert): nothing is kept in globals across those calls.
fn ui_wndproc() -> Func {
    let mut f = FnBuilder::new("ui_wndproc", 4);
    let (hwnd, msg, wp, lp) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (size, command, destroy, ncdestroy, ret0, def) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let (zero, one, idx) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, GWLP_USERDATA));
    let (panicking, live) = (data(&mut f, "ui_panicking"), f.block());
    let p = load(&mut f, panicking, 0);
    f.push(Branch(p, def, live));
    f.switch_to(live);
    let m = dword(&mut f, msg); // a UINT: rdx's upper half is undefined
    for (code, b) in [(WM_SIZE, size), (WM_COMMAND, command), (WM_DESTROY, destroy), (WM_NCDESTROY, ncdestroy)] {
        let (next, c) = (f.block(), k(&mut f, code));
        let hit = cmp(&mut f, Cond::E, m, c);
        f.push(Branch(hit, b, next));
        f.switch_to(next);
    }
    f.push(Jump(def));

    f.switch_to(size);
    let (win, lay) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block());
    f.push(Branch(win, lay, ret0));
    f.switch_to(lay);
    f.push(Call(None, "ui_layout".into(), vec![win]));
    f.push(Jump(ret0));

    // BN_CLICKED (notification 0 in HIWORD(wparam)) from control LOWORD(wparam): run that widget's on_click. Other
    // ids (IDOK/IDCANCEL from keys, ids not ours yet) and widgets without a handler are ignored. The closure is
    // held for the call: the handler may replace itself or close the window, which releases it.
    f.switch_to(command);
    let (win, has_win, clicked, ours, has_cb) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(win, has_win, ret0));
    f.switch_to(has_win);
    let (c16, low16, first) = (k(&mut f, 16), k(&mut f, 0xffff), k(&mut f, FIRST_ID));
    let note = bin(&mut f, BinOp::Shr, wp, c16);
    let note = bin(&mut f, BinOp::And, note, low16);
    f.push(Branch(note, ret0, clicked));
    f.switch_to(clicked);
    let id = bin(&mut f, BinOp::And, wp, low16);
    let i = bin(&mut f, BinOp::Sub, id, first);
    let kids = load(&mut f, win, CHILDREN);
    let n = load(&mut f, kids, 16);
    let inside = cmp(&mut f, Cond::B, i, n); // unsigned: ids below FIRST_ID wrap to huge
    f.push(Branch(inside, ours, ret0));
    f.switch_to(ours);
    let a = elem_at(&mut f, kids, i);
    let w = load(&mut f, a, 0);
    let cb = load(&mut f, w, ON_CLICK);
    f.push(Branch(cb, has_cb, ret0));
    f.switch_to(has_cb);
    f.push(Call(None, "rt_inc".into(), vec![cb]));
    let code = load(&mut f, cb, 16);
    f.push(CallInd(None, code, vec![cb]));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    f.push(Jump(ret0));

    f.switch_to(destroy);
    f.push(CallImport(None, USER32, "PostQuitMessage", vec![zero]));
    f.push(Jump(ret0));

    // The last message (the widgets are gone already): mark the window and its widgets closed first, so code run by
    // the releases sees it, then release the on_click closures (breaking the cycles through them) and the font.
    f.switch_to(ncdestroy);
    let (win, mark) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block());
    f.push(Branch(win, mark, def));
    f.switch_to(mark);
    f.push(Store(win, CLOSED, one));
    let (font, kids) = (load(&mut f, win, FONT), load(&mut f, win, CHILDREN));
    f.push(Call(None, "rt_inc".into(), vec![kids])); // the releases could free the window and its list
    let n = load(&mut f, kids, 16);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, kids, i);
        let w = load(f, a, 0);
        f.push(Store(w, CLOSED, one));
    });
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, kids, i);
        let w = load(f, a, 0);
        let cb = load(f, w, ON_CLICK);
        f.push(Store(w, ON_CLICK, zero));
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    });
    f.push(Call(None, "rt_dec".into(), vec![kids]));
    f.push(CallImport(None, GDI32, "DeleteObject", vec![font]));
    f.push(Jump(def));

    f.switch_to(ret0);
    f.push(Ret(Some(zero)));
    f.switch_to(def);
    let r = user(&mut f, "DefWindowProcW", vec![hwnd, msg, wp, lp]);
    f.push(Ret(Some(r)));
    let mut f = f.finish();
    f.abi = Abi::Win64;
    f
}

pub fn add_ui_windows(m: &mut Module) {
    m.funcs.extend([rt_ui_window(), ui_window_drop(), ui_check_open(), rt_ui_run(), rt_ui_close(), rt_ui_set_title(),
        rt_ui_alert(), ui_drop_quit(), ui_wstr(), ui_panic_box(), ui_layout(), ui_wndproc(),
        ui_widget(), ui_widget_drop(), rt_ui_textbox(), rt_ui_button(), rt_ui_on_click(), rt_ui_click(), rt_ui_text(),
        rt_ui_set_text()]);
    add_text_helpers(m);
    for &(name, n, ret) in crate::ui::RT.iter().filter(|(name, ..)| !DONE.contains(name)) {
        let mut f = FnBuilder::new(name, n);
        let (p, loc) = (f.vreg(), f.param(n - 1));
        f.push(AddrData(p, "msg_ui_stub".into()));
        f.push(Call(None, "rt_panic".into(), vec![p, loc]));
        let z = k(&mut f, 0);
        f.push(Ret(ret.then_some(z))); // rt_panic never returns
        m.funcs.push(f.finish());
    }
    for (n, s) in [("msg_ui_stub", "ui not implemented yet"), ("msg_ui_closed", "the window is closed"),
        ("msg_ui_one_window", "only one window is supported"), ("msg_ui_create", "cannot create the window")] {
        m.rodata.push((n.into(), lp(s.as_bytes())));
    }
    for (n, s) in [(CLASS_NAME, "RusterWindow"), ("ui_alert_title", "Ruster"), ("ui_panic_title", "Ruster panic"),
        ("ui_edit_class", "EDIT"), ("ui_button_class", "BUTTON")] {
        m.rodata.push((n.into(), wide(s)));
    }
    for (n, size) in [("ui_window_made", 8), ("ui_window", 8), ("ui_panicking", 8), ("ui_wndclass", WC_SIZE),
        ("ui_rect", RECT_SIZE)] {
        m.data.push((n.into(), size as u64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::Target;
    use std::mem::{offset_of, size_of};

    // The Win32 structs as declared in WinUser.h / windef.h, for x64: handles and pointers 8 bytes, UINT/int/LONG 4.
    #[repr(C)]
    struct WNDCLASSEXW { cb_size: u32, style: u32, lpfn_wnd_proc: usize, cb_cls_extra: i32, cb_wnd_extra: i32, h_instance: usize,
        h_icon: usize, h_cursor: usize, hbr_background: usize, lpsz_menu_name: usize, lpsz_class_name: usize, h_icon_sm: usize }
    #[repr(C)]
    struct MSG { hwnd: usize, message: u32, w_param: usize, l_param: isize, time: u32, pt: [i32; 2], l_private: u32 }
    #[repr(C)]
    struct RECT { left: i32, top: i32, right: i32, bottom: i32 }
    #[repr(C)]
    struct LOGFONTW { height: i32, width: i32, escapement: i32, orientation: i32, weight: i32, italic: u8, underline: u8,
        strike_out: u8, char_set: u8, out_precision: u8, clip_precision: u8, quality: u8, pitch_and_family: u8, face_name: [u16; 32] }
    #[repr(C)]
    struct NONCLIENTMETRICSW { cb_size: u32, border_width: i32, scroll_width: i32, scroll_height: i32, caption_width: i32,
        caption_height: i32, caption_font: LOGFONTW, sm_caption_width: i32, sm_caption_height: i32, sm_caption_font: LOGFONTW,
        menu_width: i32, menu_height: i32, menu_font: LOGFONTW, status_font: LOGFONTW, message_font: LOGFONTW,
        padded_border_width: i32 }

    #[test]
    fn wndclassexw_layout() {
        type W = WNDCLASSEXW;
        let offs = [offset_of!(W, cb_size), offset_of!(W, style), offset_of!(W, lpfn_wnd_proc), offset_of!(W, cb_cls_extra),
            offset_of!(W, cb_wnd_extra), offset_of!(W, h_instance), offset_of!(W, h_icon), offset_of!(W, h_cursor),
            offset_of!(W, hbr_background), offset_of!(W, lpsz_menu_name), offset_of!(W, lpsz_class_name), offset_of!(W, h_icon_sm)];
        assert_eq!((size_of::<W>(), offs), (80, [0, 4, 8, 16, 20, 24, 32, 40, 48, 56, 64, 72]));
        // what the IR writes: cbSize as a 64-bit store also zeroes style
        assert_eq!(WC_SIZE as usize, size_of::<W>());
        assert_eq!((offset_of!(W, style), size_of::<u32>()), (4, 4));
        let used = [WC_PROC, WC_INSTANCE, WC_CURSOR, WC_BACKGROUND, WC_CLASS_NAME].map(|o| o as usize);
        assert_eq!(used, [offset_of!(W, lpfn_wnd_proc), offset_of!(W, h_instance), offset_of!(W, h_cursor),
            offset_of!(W, hbr_background), offset_of!(W, lpsz_class_name)]);
    }

    #[test]
    fn msg_and_rect_layout() {
        let msg = [offset_of!(MSG, hwnd), offset_of!(MSG, message), offset_of!(MSG, w_param), offset_of!(MSG, l_param),
            offset_of!(MSG, time), offset_of!(MSG, pt), offset_of!(MSG, l_private)];
        assert_eq!((size_of::<MSG>(), msg), (48, [0, 8, 16, 24, 32, 36, 44]));
        assert_eq!(MSG_SIZE as usize, size_of::<MSG>());
        let rect = [offset_of!(RECT, left), offset_of!(RECT, top), offset_of!(RECT, right), offset_of!(RECT, bottom)];
        assert_eq!((size_of::<RECT>(), rect), (16, [0, 4, 8, 12]));
        // the IR moves left|top<<32 and right|bottom<<32 as two 64-bit words
        assert_eq!((RECT_SIZE as usize, RECT_RIGHT as usize), (size_of::<RECT>(), offset_of!(RECT, right)));
    }

    #[test]
    fn nonclientmetricsw_layout() {
        type N = NONCLIENTMETRICSW;
        assert_eq!((size_of::<LOGFONTW>(), offset_of!(LOGFONTW, face_name)), (92, 28));
        assert_eq!((size_of::<N>(), offset_of!(N, caption_font), offset_of!(N, padded_border_width)), (504, 24, 500));
        assert_eq!((NCM_SIZE as usize, NCM_MESSAGE_FONT as usize), (size_of::<N>(), offset_of!(N, message_font)));
    }

    fn windows_module(gui: bool) -> Module {
        let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
        crate::runtime::add_runtime(&mut m, false, Target::Windows, gui);
        m
    }

    fn calls(m: &Module, f: &str, callee: &str) -> bool {
        let f = m.funcs.iter().find(|x| x.name == f).unwrap();
        f.blocks.iter().flatten().any(|i| matches!(i, Call(_, n, _) if n == callee))
    }

    /// Windows calls the window procedure with (hwnd, msg, wparam, lparam) in the Microsoft x64 convention.
    #[test]
    fn window_procedure_is_win64() {
        let m = windows_module(true);
        let wp = m.funcs.iter().find(|f| f.name == "ui_wndproc").unwrap();
        assert_eq!((wp.abi, wp.params.len()), (crate::ir::Abi::Win64, 4));
    }

    /// A click handler runs on a reference of its own (it may replace itself or close the window, which releases
    /// it), and WM_NCDESTROY marks everything closed before it releases anything.
    #[test]
    fn handlers_outlive_their_release() {
        let m = windows_module(true);
        let wp = m.funcs.iter().find(|f| f.name == "ui_wndproc").unwrap();
        let ins: Vec<&crate::ir::Inst> = wp.blocks.iter().flatten().collect();
        let at = ins.iter().position(|i| matches!(i, CallInd(..))).unwrap();
        let CallInd(None, _, args) = ins[at] else { panic!() };
        let cb = args[0];
        assert!(matches!(ins[at - 2], Call(None, n, a) if n == "rt_inc" && a == &vec![cb]), "{:?}", &ins[at - 2..at]);
        assert!(matches!(ins[at + 1], Call(None, n, a) if n == "rt_dec" && a == &vec![cb]), "{:?}", ins[at + 1]);
        let first = |p: &dyn Fn(&crate::ir::Inst) -> bool| ins.iter().skip(at + 2).position(|i| p(i)).unwrap();
        let closed = first(&|i| matches!(i, Store(_, CLOSED, _)));
        let release = first(&|i| matches!(i, Call(_, n, _) if n == "rt_dec"));
        let font = first(&|i| matches!(i, CallImport(_, _, "DeleteObject", _)));
        assert!(closed < release && release < font, "{closed} {release} {font}");
    }

    /// Only GUI programs get the window runtime, and their panics also show a message box.
    #[test]
    fn panic_box_only_in_gui_programs() {
        for gui in [false, true] {
            let m = windows_module(gui);
            assert_eq!(calls(&m, "rt_panic", "ui_panic_box"), gui);
            assert_eq!(m.funcs.iter().any(|f| f.name.starts_with("rt_ui_")), gui);
            assert_eq!(m.rodata.iter().any(|(n, _)| n.starts_with("msg_ui_")), gui, "console rodata unchanged");
        }
    }
}
