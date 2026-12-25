//! `ui` runtime for the Windows target: one top-level window (user32) with its child widgets, and its message loop.
//! Only programs that `use ui` get it (`add_runtime`'s `gui`), and they are built as GUI images.
//! This file has the window, text boxes and canvas drawing; `ui_windows_widgets.rs` the layout and all other widgets.
//! Window object (rt_alloc, drop fn `ui_window_drop`): HWND, CLOSED (set on WM_NCDESTROY, never cleared), WIDGETS: list of
//! all its widget, box and menu objects (owned), depth first; FONT of the widgets and its LINE height; FOCUS: the
//! control that gets the keyboard when the window is activated (0 for none), first the first text field; ON_KEY
//! handler; ON_CLOSE handler, CLOSING: 1 while that runs; CALLS: list of the handlers of menu items and timers (owned);
//! MENU_BAR; and the fields of a column.
//! Widget object (drop fn `ui_widget_drop`): HWND (0 for a box or menu), CLOSED (set with the window's), up to four
//! handler closures (owned, 0 for none): click/change/select/draw, enter/open/canvas click, drag, release; and what the layout
//! needs (see `ui_layout`). A canvas also has DC, the device context while on_draw runs (else 0), its PEN and BRUSH
//! (both made by the paint or color(), deleted when replaced and when the paint ends), COLOR, its COLORREF, THICK, the pen's
//! width in pixels, and TEXT_FONT, made by text_size() (0: the window's) and deleted like the pen.
//! A timer object only has TIMER_ID.
//! PARENT does not own the parent and is only used while the window is open, so window and widgets can outlive each
//! other. The window -> widget -> closure -> window cycle is broken on WM_NCDESTROY, which releases every closure. The
//! HWND of the window or a control leads back to its object through GWLP_USERDATA, and `ui_window` holds the current
//! window: all non-owning.
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::os_windows::dword;
use crate::runtime::{bin, bytes, call, cmp, count_loop, data, elem_at, k, load, lp, panic_if, str_new};
use crate::x86::Cond;

#[path = "ui_windows_widgets.rs"]
mod widgets;
#[path = "ui_windows_images.rs"]
mod images;
use widgets::{first_focus, laid_out, widget, when};

const USER32: &str = "user32.dll";
const GDI32: &str = "gdi32.dll";
const COMDLG32: &str = "comdlg32.dll";
const CLASS_NAME: &str = "ui_class_name";
const CANVAS_CLASS: &str = "ui_canvas_class";
// fields of the window and of every widget object
const HWND: i32 = 16;
const CLOSED: i32 = 24;
const KIND: i32 = 56;
const DEPTH: i32 = 72; // 0 for the window, else the parent's + 1
const X: i32 = 112; // where the layout put it, in pixels
const Y: i32 = 120;
const W: i32 = 128;
const H: i32 = 136;
// window only
const WIDGETS: i32 = 32;
const FONT: i32 = 40;
const FOCUS: i32 = 48;
const ON_KEY: i32 = 64;
const CALLS: i32 = 80;
const LINE: i32 = 88;
const MENU_BAR: i32 = 96;
const ON_CLOSE: i32 = 104;
const CLOSING: i32 = 144;
// widgets only
const HANDLER: i32 = 32;
const HANDLER2: i32 = 40;
const HANDLER3: i32 = 48;
const HANDLERS: [i32; 4] = [HANDLER, HANDLER2, HANDLER3, HANDLER4];
const PARENT: i32 = 64; // the box or window it is in
const FLEX_W: i32 = 80; // 1: shares the free width of a row
const FLEX_H: i32 = 88; // 1: shares the free height of a column
const NAT_W: i32 = 96; // the size it needs otherwise
const NAT_H: i32 = 104;
const ONE_LINE: i32 = 232; // 1: a widget with one line of text (see ui_layout)
const HMENU: i32 = NAT_W; // of a menu
const SHOWN: i32 = 144; // 0: an empty box or a menu: takes no space
// by kind; boxes, the window included: what the layout adds up (see ui_layout)
const COUNT: i32 = 152;
const FIX_W: i32 = 160;
const FLEX_WS: i32 = 168;
const FIX_H: i32 = 176;
const FLEX_HS: i32 = 184;
const MAX_H: i32 = 192;
const CUR: i32 = 200;
const LEFT: i32 = 208;
const SHARES: i32 = 216;
const LINE_H: i32 = 224;
// canvas
const DC: i32 = 152;
const PEN: i32 = 160;
const BRUSH: i32 = 168;
const COLOR: i32 = 176;
const POINT: i32 = 184; // the last mouse position it was told
const TEXT_FONT: i32 = 192;
const THICK: i32 = 200;
const SEL: i32 = 152; // list box and drop-down: the selection the program knows
const QUIET: i32 = 152; // edits: 1 while set_text runs
const OWN_W: i32 = 240; // set_width in pixels, 0: none; its width in a row then
const HANDLER4: i32 = 248;
const LIMIT: i32 = 256; // boxes: what is in it shows only up to this x
const VISIBLE: i32 = 256; // canvas: the pixels of its width that show + 1, 0 for all of it
const OWN_FONT: i32 = 264; // label: from set_size, 0 for the window's; deleted with the object, when the control is gone
const TEXT_COLOR: i32 = 152; // label: 1 << 32 | COLORREF, 0: the usual one
const WIDGET_SIZE: i64 = 272;
/// --leak-check: this many paints in a row that leave GDI objects behind are a leak (see `ui_canvas_proc`).
const GDI_GROWN: i64 = 40;
const NO_SELECTION: i64 = 0xffff_ffff;
// kinds; up to ROW: boxes
const COLUMN: i64 = 1; // the window too
const ROW: i64 = 2;
const TEXTBOX: i64 = 3;
const BUTTON: i64 = 4;
const CANVAS: i64 = 5;
const LABEL: i64 = 6;
const INPUT: i64 = 7;
const CHECKBOX: i64 = 8;
const LISTBOX: i64 = 9;
const DROPDOWN: i64 = 10;
const MENU: i64 = 11;
const TIMER_ID: i32 = 16;
/// Ids of menu items and timers; controls have ids from here on too, but nothing uses those.
const FIRST_ID: i64 = 100;
// Win32 struct layouts, checked against the C declarations in the tests
const WC_SIZE: i64 = 80; // WNDCLASSEXW; cbSize at 0, style (0) at 4
const WC_PROC: i32 = 8;
const WC_INSTANCE: i32 = 24;
const WC_CURSOR: i32 = 40;
const WC_BACKGROUND: i32 = 48;
const WC_CLASS_NAME: i32 = 64;
const MSG_SIZE: i64 = 48; // message (UINT) at 8, wParam at 16, lParam at 24
const MSG_MESSAGE: i32 = 8;
const MSG_WPARAM: i32 = 16;
const MSG_LPARAM: i32 = 24;
const RECT_SIZE: i64 = 16; // left, top at 0; right, bottom at RECT_RIGHT
const RECT_RIGHT: i32 = 8;
const PAINTSTRUCT_SIZE: i64 = 72;
/// NONCLIENTMETRICSW (for the system message font): its size and lfMessageFont's offset.
const NCM_SIZE: i64 = 504;
const NCM_MESSAGE_FONT: i32 = 408;
const LOGFONT_SIZE: i64 = 92; // lfHeight at 0

const GWLP_USERDATA: i64 = -21;
const WS_OVERLAPPEDWINDOW: i64 = 0x00cf_0000;
const WS_CLIPCHILDREN: i64 = 0x0200_0000;
const WS_CHILD: i64 = 0x4000_0000;
const WS_VISIBLE: i64 = 0x1000_0000;
const WS_VSCROLL: i64 = 0x0020_0000;
const WS_TABSTOP: i64 = 0x0001_0000;
const ES_MULTILINE: i64 = 0x4;
const ES_AUTOVSCROLL: i64 = 0x40;
const ES_WANTRETURN: i64 = 0x1000;
const WS_EX_CLIENTEDGE: i64 = 0x200;
const WS_EX_CONTROLPARENT: i64 = 0x1_0000;
const WM_DESTROY: i64 = 0x2;
const WM_SIZE: i64 = 0x5;
const WM_ACTIVATE: i64 = 0x6;
const WM_PAINT: i64 = 0xf;
const WM_CLOSE: i64 = 0x10;
const WM_QUIT: i64 = 0x12;
const WM_SETFONT: i64 = 0x30;
const WM_NCDESTROY: i64 = 0x82;
const WM_KEYDOWN: i64 = 0x100;
const WM_COMMAND: i64 = 0x111;
const WM_TIMER: i64 = 0x113;
const WM_CTLCOLORSTATIC: i64 = 0x138;
const WM_APP: i64 = 0x8000;
const EM_SETSEL: i64 = 0xb1;
const EM_SCROLLCARET: i64 = 0xb7;
const EM_SETLIMITTEXT: i64 = 0xc5;
const SPI_GETNONCLIENTMETRICS: i64 = 0x29;
const CS_VREDRAW_HREDRAW: i64 = 0x3;
// layout, in 96-DPI pixels
const MARGIN: i64 = 8;
const BUTTON_HEIGHT: i64 = 28;

fn user(f: &mut FnBuilder, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallImport(Some(r), USER32, sym, args));
    r
}

fn gdi(f: &mut FnBuilder, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallImport(Some(r), GDI32, sym, args));
    r
}

/// NUL-terminated UTF-16LE.
fn wide(s: &str) -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() }

/// Panics unless the program's first thread calls; `loc` is that parameter.
fn main_thread_only(f: &mut FnBuilder, threaded: bool, loc: u32) {
    if threaded {
        let tls = call(f, "os_tls_get", vec![]);
        let (main, zero) = (load(f, tls, crate::runtime::TLS_IS_MAIN), k(f, 0));
        let not_main = cmp(f, Cond::E, main, zero);
        panic_if(f, not_main, "msg_ui_main_thread", loc);
    }
}

/// rt_ui_window(title, w, h, loc) -> window: registers the window and canvas classes, creates the (hidden) window
/// with a w x h client area in 96-DPI pixels, scaled to the system DPI.
fn rt_ui_window(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_ui_window", 4);
    let (title, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (made, zero, one) = (data(&mut f, "ui_window_made"), k(&mut f, 0), k(&mut f, 1));
    main_thread_only(&mut f, threaded, loc);
    let again = load(&mut f, made, 0);
    panic_if(&mut f, again, "msg_ui_one_window", loc);
    f.push(Store(made, 0, one));
    // the classes, registered once as there is only one window
    let (wc, cls) = (data(&mut f, "ui_wndclass"), data(&mut f, CLASS_NAME));
    let inst = f.vreg();
    f.push(CallImport(Some(inst), "kernel32.dll", "GetModuleHandleW", vec![zero]));
    let arrow = k(&mut f, 32512); // IDC_ARROW
    let cursor = user(&mut f, "LoadCursorW", vec![zero, arrow]);
    for (off, v) in [(WC_INSTANCE, inst), (WC_CURSOR, cursor)] {
        f.push(Store(wc, off, v));
    }
    // The canvas repaints all of itself when resized. The window has the colour labels and checkboxes are drawn on
    // (COLOR_3DFACE + 1), the canvas that of a text box (COLOR_WINDOW + 1).
    for (style, wndproc, class, brush) in [(0, "ui_wndproc", CLASS_NAME, 16), (CS_VREDRAW_HREDRAW, "ui_canvas_proc", CANVAS_CLASS, 6)] {
        let (head, proc_, name) = (k(&mut f, WC_SIZE | style << 32), f.vreg(), data(&mut f, class));
        f.push(AddrFunc(proc_, wndproc.into()));
        f.push(Store(wc, 0, head)); // cbSize, and style
        let brush = k(&mut f, brush);
        f.push(Store(wc, WC_PROC, proc_));
        f.push(Store(wc, WC_BACKGROUND, brush));
        f.push(Store(wc, WC_CLASS_NAME, name));
        let atom = user(&mut f, "RegisterClassExW", vec![wc]);
        let low16 = k(&mut f, 0xffff);
        let atom = bin(&mut f, BinOp::And, atom, low16);
        let failed = cmp(&mut f, Cond::E, atom, zero);
        panic_if(&mut f, failed, "msg_ui_create", loc);
    }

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
    let style = k(&mut f, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN); // no erasing under the canvas: no flicker on resize
    let ex = k(&mut f, WS_EX_CONTROLPARENT); // Tab moves through the widgets (IsDialogMessageW in rt_ui_run)
    f.push(CallImport(None, USER32, "AdjustWindowRectExForDpi", vec![r, style, zero, ex, dpi]));
    let (left_top, right_bottom) = (load(&mut f, r, 0), load(&mut f, r, RECT_RIGHT));
    // only the low 32 bits of each difference count: the sizes are ints
    let width = bin(&mut f, BinOp::Sub, right_bottom, left_top);
    let (top, bottom) = (bin(&mut f, BinOp::Shr, left_top, c32), bin(&mut f, BinOp::Shr, right_bottom, c32));
    let height = bin(&mut f, BinOp::Sub, bottom, top);

    let t = call(&mut f, "ui_wstr", vec![title, zero]);
    let default = k(&mut f, 0x8000_0000); // CW_USEDEFAULT
    let hwnd = user(&mut f, "CreateWindowExW", vec![ex, cls, t, style, default, default, width, height, zero, zero, inst, zero]);
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    let failed = cmp(&mut f, Cond::E, hwnd, zero);
    panic_if(&mut f, failed, "msg_ui_create", loc);
    let (widgets, calls) = (call(&mut f, "rt_list_new", vec![zero, one]), call(&mut f, "rt_list_new", vec![zero, one]));
    let (drop, osize, column) = (f.vreg(), k(&mut f, WIDGET_SIZE), k(&mut f, COLUMN));
    f.push(AddrFunc(drop, "ui_window_drop".into()));
    let win = call(&mut f, "rt_alloc", vec![osize, drop]); // zeroed
    for (off, v) in [(HWND, hwnd), (KIND, column), (WIDGETS, widgets), (CALLS, calls)] {
        f.push(Store(win, off, v));
    }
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
    let letter = data(&mut f, "ui_one_letter");
    let line = call(&mut f, "ui_measure", vec![letter, font]);
    let line = bin(&mut f, BinOp::Shr, line, c32);
    f.push(Store(win, LINE, line));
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
    let list = load(&mut f, win, WIDGETS);
    f.push(Call(None, "rt_dec".into(), vec![list]));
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

/// ui_focus(win) -> 1 after giving the keyboard focus to the control that had it last, at first the first text field or what
/// focus() chose; 0 when there is none or it is disabled.
fn ui_focus() -> Func {
    let mut f = FnBuilder::new("ui_focus", 1);
    let (win, zero) = (f.param(0), k(&mut f, 0));
    let h = load(&mut f, win, FOCUS);
    let on = user(&mut f, "IsWindowEnabled", vec![h]); // 0 for no window
    let on = dword(&mut f, on);
    let on = cmp(&mut f, Cond::Ne, on, zero);
    when(&mut f, on, |f| f.push(CallImport(None, USER32, "SetFocus", vec![h])));
    f.push(Ret(Some(on)));
    f.finish()
}

/// rt_ui_focus(w, loc): at once if the window is the active one, else when it becomes that (run() shows it, a message box
/// closes, the user comes back): SetFocus would activate it.
fn rt_ui_focus() -> Func {
    let mut f = FnBuilder::new("rt_ui_focus", 2);
    let (w, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![w, loc]));
    let (h, win) = (load(&mut f, w, HWND), data(&mut f, "ui_window"));
    let win = load(&mut f, win, 0);
    let (hwnd, active) = (load(&mut f, win, HWND), user(&mut f, "GetActiveWindow", vec![]));
    f.push(Store(win, FOCUS, h));
    let now = cmp(&mut f, Cond::E, active, hwnd);
    when(&mut f, now, |f| f.push(Call(None, "ui_focus".into(), vec![win])));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_run(win, loc): shows the window and runs the message loop until it is destroyed; returns at once if it
/// already is (close() before run(), e.g. by a handler run through click()). The loop ends on the
/// closed flag as well as on WM_QUIT, which a message box may have taken (see ui_drop_quit). The MSG buffer is
/// per call: handlers re-enter the loop's callers (nested modal loops, run() itself). The first text field gets the focus.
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
    f.push(Call(None, "ui_focus".into(), vec![win]));
    let size = k(&mut f, MSG_SIZE);
    let msg = call(&mut f, "rt_mem_alloc", vec![size]);
    let (head, get, keys, dispatch, done) = (f.block(), f.block(), f.block(), f.block(), f.block());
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
    f.push(Branch(stop, done, keys));
    // Not IsDialogMessageW: it selects a whole text box when Tab comes to it (the next key would replace the text), makes
    // edits answer Esc by closing their parent, and moves the focus with the arrow keys.
    f.switch_to(keys);
    let used = call(&mut f, "ui_key", vec![win, msg]);
    f.push(Branch(used, head, dispatch));
    f.switch_to(dispatch);
    f.push(CallImport(None, USER32, "TranslateMessage", vec![msg]));
    f.push(CallImport(None, USER32, "DispatchMessageW", vec![msg]));
    f.push(Jump(head));
    f.switch_to(done);
    f.push(Call(None, "rt_mem_free".into(), vec![msg]));
    f.push(Ret(None));
    f.finish()
}

/// ui_try_close(win): destroys the (open) window unless on_close says no or is running already.
fn ui_try_close() -> Func {
    let mut f = FnBuilder::new("ui_try_close", 1);
    let (win, zero, one) = (f.param(0), k(&mut f, 0), k(&mut f, 1));
    let running = load(&mut f, win, CLOSING);
    widgets::ret_when(&mut f, running, None);
    f.push(Call(None, "rt_inc".into(), vec![win]));
    let (cb, yes) = (load(&mut f, win, ON_CLOSE), f.vreg());
    f.push(Copy(yes, one));
    when(&mut f, cb, |f| {
        f.push(Store(win, CLOSING, one));
        f.push(Call(None, "rt_inc".into(), vec![cb]));
        let (code, r) = (load(f, cb, 16), f.vreg());
        f.push(CallInd(Some(r), code, vec![cb]));
        f.push(Call(None, "rt_dec".into(), vec![cb]));
        f.push(Store(win, CLOSING, zero));
        f.push(Bin(BinOp::And, yes, r, one));
    });
    when(&mut f, yes, |f| {
        let hwnd = load(f, win, HWND);
        f.push(CallImport(None, USER32, "DestroyWindow", vec![hwnd]));
    });
    f.push(Call(None, "rt_dec".into(), vec![win]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_close(win, loc): closes the window if on_close allows it; nothing once it is closed. During a paint (on_draw) it only posts
/// WM_CLOSE, so the message loop closes the window once the paint is over.
fn rt_ui_close() -> Func {
    let mut f = FnBuilder::new("rt_ui_close", 2);
    let win = f.param(0);
    let (open, now, later, done) = (f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let (hwnd, painting) = (load(&mut f, win, HWND), data(&mut f, "ui_painting"));
    let painting = load(&mut f, painting, 0);
    f.push(Branch(painting, later, now));
    f.switch_to(now);
    f.push(Call(None, "ui_try_close".into(), vec![win]));
    f.push(Jump(done));
    f.switch_to(later);
    let (close, zero) = (k(&mut f, WM_CLOSE), k(&mut f, 0));
    f.push(CallImport(None, USER32, "PostMessageW", vec![hwnd, close, zero, zero]));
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
/// with lone `\n` made `\r\n` when crlf is 1 (see ui_cstr). Invalid UTF-8 becomes U+FFFD.
fn ui_wstr() -> Func {
    let mut f = FnBuilder::new("ui_wstr", 2);
    let (s, crlf) = (f.param(0), f.param(1));
    let c = call(&mut f, "ui_cstr", vec![s, crlf]);
    // flags 0, not MB_ERR_INVALID_CHARS: bad bytes become U+FFFD; -1: up to and including the NUL
    let (utf8, zero, all, two) = (k(&mut f, 65001), k(&mut f, 0), k(&mut f, -1), k(&mut f, 2));
    let n = f.vreg();
    f.push(CallImport(Some(n), "kernel32.dll", "MultiByteToWideChar", vec![utf8, zero, c, all, zero, zero]));
    let n = dword(&mut f, n); // the units the NUL included; 0 only on failure, leaving the zeroed block empty
    let size = bin(&mut f, BinOp::Mul, n, two);
    let size = bin(&mut f, BinOp::Add, size, two); // room for a NUL even then
    let w = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, "kernel32.dll", "MultiByteToWideChar", vec![utf8, zero, c, all, w, n]));
    f.push(Call(None, "rt_mem_free".into(), vec![c]));
    f.push(Ret(Some(w)));
    f.finish()
}

/// ui_cstr(s, crlf) -> new NUL-terminated copy of str s (rt_mem_alloc block, caller frees). When crlf is 1 each `\n`
/// not preceded by `\r` becomes `\r\n`, the text box's line ending; an existing `\r\n` and a lone `\r` stay.
/// Target-independent IR.
pub(crate) fn ui_cstr() -> Func {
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
pub(crate) fn ui_crlf_to_lf() -> Func {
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

/// The target-independent helpers: the text box's line endings, the canvas's unit scaling, the leak box's
/// widening and doubled `&` (also run by the Linux unit tests).
pub fn add_portable_helpers(m: &mut Module) {
    m.funcs.extend([ui_cstr(), ui_crlf_to_lf(), ui_scale(), ui_widen(), widgets::ui_amp()]);
}

/// ui_panic_box(name, line, msg): rt_panic's `panic at <name>:<line>: <msg>` in an error message box (title
/// `Ruster panic`). From now on the window procedure only calls DefWindowProcW, so no Ruster code runs while the
/// box is up (a handler that panics again, an on_draw panicking on every repaint).
fn ui_panic_box(threaded: bool) -> Func {
    let mut f = FnBuilder::new("ui_panic_box", 3);
    let (name, line, msg) = (f.param(0), f.param(1), f.param(2));
    let (panicking, one, eight, c32) = (data(&mut f, "ui_panicking"), k(&mut f, 1), k(&mut f, 8), k(&mut f, 32));
    f.push(Store(panicking, 0, one));
    let pos = call(&mut f, "rt_fmt_int", vec![line]);
    let nb = crate::runtime::rt_slot(&mut f, threaded, "numbuf", crate::runtime::TLS_NUMBUF);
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
    f.push(CallImport(None, USER32, "ReleaseCapture", vec![])); // a canvas on_click may have failed: the box needs the mouse
    let (zero, title, icon) = (k(&mut f, 0), data(&mut f, "ui_panic_title"), k(&mut f, 0x2010)); // MB_OK | MB_ICONERROR | MB_TASKMODAL
    f.push(CallImport(None, USER32, "MessageBoxW", vec![zero, text, title, icon]));
    f.push(Ret(None));
    f.finish()
}

/// ui_final_box(text, title, flags): a message box shown just before the process exits (out of memory, a leak
/// report). Allocates nothing; from now on the window procedures run no Ruster code (as after a panic), and a pending
/// WM_QUIT (from a window closed before run() ended) is removed first so the box stays up.
fn ui_final_box() -> Func {
    let mut f = FnBuilder::new("ui_final_box", 3);
    let (text, title, flags) = (f.param(0), f.param(1), f.param(2));
    let (panicking, one, zero) = (data(&mut f, "ui_panicking"), k(&mut f, 1), k(&mut f, 0));
    f.push(Store(panicking, 0, one));
    let (buf, quit) = (data(&mut f, "ui_final_msg"), k(&mut f, WM_QUIT)); // written, never read
    f.push(CallImport(None, USER32, "PeekMessageW", vec![buf, zero, quit, quit, one])); // PM_REMOVE
    f.push(CallImport(None, USER32, "ReleaseCapture", vec![]));
    f.push(CallImport(None, USER32, "MessageBoxW", vec![zero, text, title, flags]));
    f.push(Ret(None));
    f.finish()
}

/// ui_oom_box(): `Ruster: out of memory` in an error box.
fn ui_oom_box() -> Func {
    let mut f = FnBuilder::new("ui_oom_box", 0);
    let (text, title, flags) = (data(&mut f, "ui_oom_text"), data(&mut f, "ui_panic_title"), k(&mut f, 0x2010)); // MB_ICONERROR | MB_TASKMODAL
    f.push(Call(None, "ui_final_box".into(), vec![text, title, flags]));
    f.push(Ret(None));
    f.finish()
}

/// ui_leak_box(n): --leak-check's report in a warning box (title `Ruster leak check`): `leak: <n> objects`, or
/// `leak: gdi objects` for n = -1. The text is widened from ASCII into a static buffer.
fn ui_leak_box(threaded: bool) -> Func {
    let mut f = FnBuilder::new("ui_leak_box", 1);
    let n = f.param(0);
    let (text, zero, eight) = (f.vreg(), k(&mut f, 0), k(&mut f, 8));
    let (gdi, count, show) = (f.block(), f.block(), f.block());
    let below = cmp(&mut f, Cond::L, n, zero);
    f.push(Branch(below, gdi, count));
    f.switch_to(gdi);
    let g = data(&mut f, "ui_leak_gdi_text");
    f.push(Copy(text, g));
    f.push(Jump(show));
    f.switch_to(count);
    let pos = call(&mut f, "rt_fmt_int", vec![n]);
    let nb = crate::runtime::rt_slot(&mut f, threaded, "numbuf", crate::runtime::TLS_NUMBUF);
    let c32 = k(&mut f, 32);
    let end = bin(&mut f, BinOp::Add, nb, c32); // rt_fmt_int's digits end at numbuf + 32
    let digits = bin(&mut f, BinOp::Sub, end, pos);
    let (pre, post) = (data(&mut f, "leak_pre"), data(&mut f, "leak_post"));
    let mut pieces = vec![];
    for p in [pre, post] {
        pieces.push((bin(&mut f, BinOp::Add, p, eight), load(&mut f, p, 0))); // length-prefixed
    }
    pieces.insert(1, (pos, digits));
    let one = k(&mut f, 1);
    pieces[2].1 = bin(&mut f, BinOp::Sub, pieces[2].1, one); // not the newline
    let (buf, o) = (data(&mut f, "ui_leak_text"), f.vreg());
    f.push(Copy(text, buf));
    f.push(Copy(o, buf));
    for (src, len) in pieces {
        f.push(Call(Some(o), "ui_widen".into(), vec![o, src, len]));
    }
    f.push(Store8(o, 0, zero)); // the NUL
    f.push(Store8(o, 1, zero));
    f.push(Jump(show));
    f.switch_to(show);
    let (title, flags) = (data(&mut f, "ui_leak_title"), k(&mut f, 0x2030)); // MB_ICONWARNING | MB_TASKMODAL
    f.push(Call(None, "ui_final_box".into(), vec![text, title, flags]));
    f.push(Ret(None));
    f.finish()
}

/// ui_widen(dst, src, n) -> dst + 2n: the n ASCII bytes at src as UTF-16 units at dst. Target-independent IR.
fn ui_widen() -> Func {
    let mut f = FnBuilder::new("ui_widen", 3);
    let (dst, src, n) = (f.param(0), f.param(1), f.param(2));
    let (o, zero, two) = (f.vreg(), k(&mut f, 0), k(&mut f, 2));
    f.push(Copy(o, dst));
    count_loop(&mut f, n, 1, |f, i| {
        let (at, b) = (bin(f, BinOp::Add, src, i), f.vreg());
        f.push(Load8(b, at, 0));
        f.push(Store8(o, 0, b));
        f.push(Store8(o, 1, zero));
        f.push(Bin(BinOp::Add, o, o, two));
    });
    f.push(Ret(Some(o)));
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

/// ui_widget_drop(w): releases its handler closures (normally already released on WM_NCDESTROY) and its font. The native
/// control is gone: it dies with its parent window, whose list holds this object until then.
fn ui_widget_drop() -> Func {
    let mut f = FnBuilder::new("ui_widget_drop", 1);
    let w = f.param(0);
    for off in HANDLERS {
        let cb = load(&mut f, w, off);
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    }
    let font = load(&mut f, w, OWN_FONT);
    f.push(CallImport(None, GDI32, "DeleteObject", vec![font])); // nothing for 0
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_textbox(parent, loc) -> a multi-line text box with a scroll bar and no length limit; a tab stop.
fn rt_ui_textbox() -> Func {
    let mut f = FnBuilder::new("rt_ui_textbox", 2);
    let (parent, loc) = (f.param(0), f.param(1));
    let style = WS_TABSTOP | WS_VSCROLL | ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN;
    let w = widget(&mut f, parent, TEXTBOX, "ui_edit_class", style, WS_EX_CLIENTEDGE, (1, 1), loc);
    let (h, zero) = (load(&mut f, w, HWND), k(&mut f, 0));
    widgets::send(&mut f, h, EM_SETLIMITTEXT, zero, zero); // 0: the maximum
    first_focus(&mut f, h);
    laid_out(f, w)
}

/// rt_ui_click(btn, loc): presses the button from code: sends the window the button's own BN_CLICKED notification
/// (WM_COMMAND, BN_CLICKED in wparam, lparam = button), so the handler runs before this returns.
/// Not BM_CLICK: that goes through mouse capture and focus, which may fail while the window is hidden or inactive.
fn rt_ui_click() -> Func {
    let mut f = FnBuilder::new("rt_ui_click", 2);
    let (btn, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![btn, loc]));
    let h = load(&mut f, btn, HWND);
    let (cur, command, zero) = (data(&mut f, "ui_window"), k(&mut f, WM_COMMAND), k(&mut f, 0));
    let win = load(&mut f, cur, 0);
    let parent = load(&mut f, win, HWND);
    f.push(CallImport(None, USER32, "SendMessageW", vec![parent, command, zero, h])); // BN_CLICKED is 0
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_text / rt_ui_input_text / rt_ui_label_text(tb, loc) -> the control's text as UTF-8, of a text box (`crlf`) with
/// `\n` line endings.
fn rt_ui_text(name: &str, crlf: bool) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (tb, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![tb, loc]));
    let h = load(&mut f, tb, HWND);
    let n = user(&mut f, "GetWindowTextLengthW", vec![h]);
    let (n, one, two) = (dword(&mut f, n), k(&mut f, 1), k(&mut f, 2));
    let room = bin(&mut f, BinOp::Add, n, one);
    let size = bin(&mut f, BinOp::Mul, room, two);
    let w = call(&mut f, "rt_mem_alloc", vec![size]);
    let got = user(&mut f, "GetWindowTextW", vec![h, w, room]);
    let got = dword(&mut f, got);
    let s = call(&mut f, "ui_utf8", vec![w, got]);
    f.push(Call(None, "rt_mem_free".into(), vec![w]));
    if crlf {
        f.push(Call(None, "ui_crlf_to_lf".into(), vec![s]));
    }
    f.push(Ret(Some(s)));
    f.finish()
}

/// ui_utf8(w, n) -> new str from the n UTF-16 units at w. Unpaired surrogates become U+FFFD.
fn ui_utf8() -> Func {
    let mut f = FnBuilder::new("ui_utf8", 2);
    let (w, got, three) = (f.param(0), f.param(1), k(&mut f, 3));
    // each UTF-16 unit is at most 3 UTF-8 bytes; 0 units converts to nothing
    let cap = bin(&mut f, BinOp::Mul, got, three);
    let s = str_new(&mut f, cap);
    let (utf8, zero, c24) = (k(&mut f, 65001), k(&mut f, 0), k(&mut f, 24));
    let dst = bin(&mut f, BinOp::Add, s, c24);
    let len = f.vreg();
    f.push(CallImport(Some(len), "kernel32.dll", "WideCharToMultiByte", vec![utf8, zero, w, got, dst, cap, zero, zero]));
    let len = dword(&mut f, len);
    f.push(Store(s, 16, len));
    f.push(Ret(Some(s)));
    f.finish()
}

/// rt_ui_set_text / rt_ui_input_set_text(tb, s, loc): replaces the text (`\n` shown as line breaks in a text box,
/// `crlf`); the cursor goes to the end of an input, to the start of a text box. QUIET: the edit reports the change with EN_CHANGE, which is not the user's.
fn rt_ui_set_text(name: &str, crlf: bool) -> Func {
    let mut f = FnBuilder::new(name, 3);
    let (tb, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![tb, loc]));
    let (h, line_ends, zero, one) = (load(&mut f, tb, HWND), k(&mut f, crlf as i64), k(&mut f, 0), k(&mut f, 1));
    let w = call(&mut f, "ui_wstr", vec![s, line_ends]);
    f.push(Store(tb, QUIET, one));
    f.push(CallImport(None, USER32, "SetWindowTextW", vec![h, w]));
    f.push(Store(tb, QUIET, zero));
    f.push(Call(None, "rt_mem_free".into(), vec![w]));
    if !crlf { // Windows leaves the cursor at the start
        let n = user(&mut f, "GetWindowTextLengthW", vec![h]);
        let n = dword(&mut f, n);
        widgets::send(&mut f, h, EM_SETSEL, n, n);
        widgets::send(&mut f, h, EM_SCROLLCARET, zero, zero);
    }
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_canvas(parent, loc) -> a drawing area (class RusterCanvas, painted by ui_canvas_proc).
fn rt_ui_canvas() -> Func {
    let mut f = FnBuilder::new("rt_ui_canvas", 2);
    let (parent, loc) = (f.param(0), f.param(1));
    let w = widget(&mut f, parent, CANVAS, CANVAS_CLASS, 0, 0, (1, 1), loc);
    laid_out(f, w)
}

/// rt_ui_on_draw(cv, f, loc): f becomes the canvas's painter, and the canvas is repainted with it.
fn rt_ui_on_draw() -> Func {
    let mut f = FnBuilder::new("rt_ui_on_draw", 3);
    let (cv, cb, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "rt_ui_on_click".into(), vec![cv, cb, loc]));
    f.push(Call(None, "rt_ui_redraw".into(), vec![cv, loc]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_redraw(cv, loc): asks for a paint of all of the canvas, which stays as it is until then; on_draw runs from the
/// message loop.
fn rt_ui_redraw() -> Func {
    let mut f = FnBuilder::new("rt_ui_redraw", 2);
    let (cv, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let (h, zero) = (load(&mut f, cv, HWND), k(&mut f, 0));
    f.push(CallImport(None, USER32, "InvalidateRect", vec![h, zero, zero]));
    f.push(Ret(None));
    f.finish()
}

/// ui_scale(v, num, den) -> v * num / den, truncated toward zero. Canvas units are 96-DPI pixels, like the window
/// size: ui_scale(v, dpi, 96) is device pixels, ui_scale(px, 96, dpi) back. Target-independent IR.
fn ui_scale() -> Func {
    let mut f = FnBuilder::new("ui_scale", 3);
    let (v, num, den, r) = (f.param(0), f.param(1), f.param(2), f.vreg());
    let p = bin(&mut f, BinOp::Mul, v, num);
    f.push(Div(r, p, den));
    f.push(Ret(Some(r)));
    f.finish()
}

/// ui_canvas_dpi(cv) -> the DPI of the (open) canvas's monitor; 96 if Windows gives 0 (it then divides by it).
fn ui_canvas_dpi() -> Func {
    let mut f = FnBuilder::new("ui_canvas_dpi", 1);
    let cv = f.param(0);
    let h = load(&mut f, cv, HWND);
    let dpi = user(&mut f, "GetDpiForWindow", vec![h]);
    let (dpi, zero, none) = (dword(&mut f, dpi), k(&mut f, 0), f.block());
    let (bad, ok) = (cmp(&mut f, Cond::E, dpi, zero), f.block());
    f.push(Branch(bad, none, ok));
    f.switch_to(ok);
    f.push(Ret(Some(dpi)));
    f.switch_to(none);
    let c96 = k(&mut f, 96);
    f.push(Ret(Some(c96)));
    f.finish()
}

/// Each of `vs` (canvas units) in the canvas's device pixels.
fn to_px(f: &mut FnBuilder, cv: V, vs: &[V]) -> Vec<V> {
    let (dpi, c96) = (call(f, "ui_canvas_dpi", vec![cv]), k(f, 96));
    vs.iter().map(|&v| call(f, "ui_scale", vec![v, dpi, c96])).collect()
}

/// v device pixels (not negative) in canvas units, rounded up.
fn units_up(f: &mut FnBuilder, cv: V, v: V) -> V {
    let (dpi, c96, one, units) = (call(f, "ui_canvas_dpi", vec![cv]), k(f, 96), k(f, 1), f.vreg());
    let up = bin(f, BinOp::Sub, dpi, one);
    let v = bin(f, BinOp::Mul, v, c96);
    let v = bin(f, BinOp::Add, v, up);
    f.push(Div(units, v, dpi));
    units
}

/// rt_ui_width / rt_ui_height(cv, loc) -> the canvas's client size in canvas units (96-DPI pixels). Rounded up: the layout
/// gives a canvas the pixels of a whole number of units, which ui_scale truncated (223 units are 334 pixels at 150%).
fn rt_ui_extent(name: &str, shift: i64) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let (cv, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let (h, size) = (load(&mut f, cv, HWND), k(&mut f, RECT_SIZE));
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(CallImport(None, USER32, "GetClientRect", vec![h, r]));
    let right_bottom = load(&mut f, r, RECT_RIGHT); // left and top are 0
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    let shift = k(&mut f, shift);
    let v = bin(&mut f, BinOp::Shr, right_bottom, shift);
    let v = dword(&mut f, v);
    let units = units_up(&mut f, cv, v);
    f.push(Ret(Some(units)));
    f.finish()
}

/// ui_canvas_dc(cv, loc) -> the device context on_draw draws on; panics outside on_draw.
fn ui_canvas_dc() -> Func {
    let mut f = FnBuilder::new("ui_canvas_dc", 2);
    let (cv, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let (dc, zero) = (load(&mut f, cv, DC), k(&mut f, 0));
    let outside = cmp(&mut f, Cond::E, dc, zero);
    panic_if(&mut f, outside, "msg_ui_draw_outside", loc);
    f.push(Ret(Some(dc)));
    f.finish()
}

/// v clamped to 0..=255
fn clamp_byte(f: &mut FnBuilder, v: V) -> V {
    let (r, max, over, done) = (clamp0(f, v), k(f, 255), f.block(), f.block());
    let above = cmp(f, Cond::G, r, max);
    f.push(Branch(above, over, done));
    f.switch_to(over);
    f.push(Copy(r, max));
    f.push(Jump(done));
    f.switch_to(done);
    r
}

/// ui_set_color(cv, dc, colorref) -> the pen dc had: a new pen (solid, THICK pixels wide; CreatePen's wide ones have round
/// ends and joins) and brush of that colour replace the canvas's ones; the pen is selected into dc before the old one is deleted.
fn ui_set_color() -> Func {
    let mut f = FnBuilder::new("ui_set_color", 3);
    let (cv, dc, c) = (f.param(0), f.param(1), f.param(2));
    let (solid, thick) = (k(&mut f, 0), load(&mut f, cv, THICK)); // PS_SOLID
    let pen = gdi(&mut f, "CreatePen", vec![solid, thick, c]);
    let brush = gdi(&mut f, "CreateSolidBrush", vec![c]);
    let had = gdi(&mut f, "SelectObject", vec![dc, pen]);
    for (off, new) in [(PEN, pen), (BRUSH, brush)] {
        let old = load(&mut f, cv, off);
        f.push(CallImport(None, GDI32, "DeleteObject", vec![old])); // nothing for 0 (the paint's first colour)
        f.push(Store(cv, off, new));
    }
    f.push(Store(cv, COLOR, c));
    f.push(Ret(Some(had)));
    f.finish()
}

/// The COLORREF of the parameters 1 to 3 (red, green, blue), each clamped to 0..=255.
fn color_ref(f: &mut FnBuilder) -> V {
    let (c, zero) = (f.vreg(), k(f, 0));
    f.push(Copy(c, zero));
    for (i, shift) in [(1, 0), (2, 8), (3, 16)] {
        let part = f.param(i);
        let part = clamp_byte(f, part);
        let shift = k(f, shift);
        let part = bin(f, BinOp::Shl, part, shift);
        f.push(Bin(BinOp::Or, c, c, part));
    }
    c
}

/// rt_ui_color(cv, r, g, b, loc): lines, outlines, fills and text use it.
fn rt_ui_color() -> Func {
    let mut f = FnBuilder::new("rt_ui_color", 5);
    let (cv, loc) = (f.param(0), f.param(4));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let c = color_ref(&mut f);
    f.push(Call(None, "ui_set_color".into(), vec![cv, dc, c])); // the pen it had is the one it deleted
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_line_width(cv, units, loc): the pen for lines and outlines until the paint ends (1 px at its start).
fn rt_ui_line_width() -> Func {
    let mut f = FnBuilder::new("rt_ui_line_width", 3);
    let (cv, units, loc) = (f.param(0), f.param(1), f.param(2));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let units = widgets::clamp(&mut f, units, 1, 1000);
    let thick = to_px(&mut f, cv, &[units])[0];
    f.push(Store(cv, THICK, thick));
    let c = load(&mut f, cv, COLOR);
    f.push(Call(None, "ui_set_color".into(), vec![cv, dc, c]));
    f.push(Ret(None));
    f.finish()
}

/// ui_font(units) -> a new font (the caller deletes it): the window's, units (clamped to 1..=1000) high, without the
/// space above accents and below (a negative lfHeight), like the size of a font in other programs.
fn ui_font() -> Func {
    let mut f = FnBuilder::new("ui_font", 1);
    let units = f.param(0);
    let units = widgets::clamp(&mut f, units, 1, 1000);
    let (px, zero, size) = (call(&mut f, "ui_px", vec![units]), k(&mut f, 0), k(&mut f, LOGFONT_SIZE));
    let (win, lf, height) = (data(&mut f, "ui_window"), call(&mut f, "rt_mem_alloc", vec![size]), bin(&mut f, BinOp::Sub, zero, px));
    let win = load(&mut f, win, 0);
    let font = load(&mut f, win, FONT);
    f.push(CallImport(None, GDI32, "GetObjectW", vec![font, size, lf]));
    f.push(Store32(lf, 0, height));
    let new = gdi(&mut f, "CreateFontIndirectW", vec![lf]);
    f.push(Call(None, "rt_mem_free".into(), vec![lf]));
    f.push(Ret(Some(new)));
    f.finish()
}

/// rt_ui_text_size(cv, units, loc): the font of text() and text_width() until the paint ends.
fn rt_ui_text_size() -> Func {
    let mut f = FnBuilder::new("rt_ui_text_size", 3);
    let (cv, units, loc) = (f.param(0), f.param(1), f.param(2));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let (font, old) = (call(&mut f, "ui_font", vec![units]), load(&mut f, cv, TEXT_FONT));
    f.push(CallImport(None, GDI32, "SelectObject", vec![dc, font]));
    f.push(CallImport(None, GDI32, "DeleteObject", vec![old])); // nothing for 0
    f.push(Store(cv, TEXT_FONT, font));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_text_width(cv, s, loc) -> how far text() goes to the right: on the paint's device context while on_draw runs, else
/// in the window's font.
fn rt_ui_text_width() -> Func {
    let mut f = FnBuilder::new("rt_ui_text_width", 3);
    let (cv, s, loc) = (f.param(0), f.param(1), f.param(2));
    f.push(Call(None, "ui_check_open".into(), vec![cv, loc]));
    let (zero, eight, painting) = (k(&mut f, 0), k(&mut f, 8), load(&mut f, cv, DC));
    let (t, size, dc, n, cx) = (call(&mut f, "ui_wstr", vec![s, zero]), call(&mut f, "rt_mem_alloc", vec![eight]), f.vreg(), f.vreg(), f.vreg());
    f.push(CallImport(Some(n), "kernel32.dll", "lstrlenW", vec![t]));
    let (n, h, outside) = (dword(&mut f, n), load(&mut f, cv, HWND), cmp(&mut f, Cond::E, painting, zero));
    f.push(Copy(dc, painting));
    when(&mut f, outside, |f| {
        f.push(CallImport(Some(dc), USER32, "GetDC", vec![h]));
        let win = data(f, "ui_window");
        let win = load(f, win, 0);
        let font = load(f, win, FONT);
        f.push(CallImport(None, GDI32, "SelectObject", vec![dc, font]));
    });
    f.push(CallImport(None, GDI32, "GetTextExtentPoint32W", vec![dc, t, n, size]));
    f.push(Load32(cx, size, 0));
    when(&mut f, outside, |f| {
        let font = k(f, 13); // SYSTEM_FONT, the one it had
        let font = gdi(f, "GetStockObject", vec![font]);
        f.push(CallImport(None, GDI32, "SelectObject", vec![dc, font]));
        f.push(CallImport(None, USER32, "ReleaseDC", vec![h, dc]));
    });
    for p in [t, size] { f.push(Call(None, "rt_mem_free".into(), vec![p])); }
    let units = units_up(&mut f, cv, cx);
    f.push(Ret(Some(units)));
    f.finish()
}

// Drawing coordinates are canvas units (96-DPI pixels), scaled to device pixels at the GDI call; the pen is 1 px without line_width.
// shortcut: drawing coordinates go to GDI as 32-bit ints (bigger values wrap); clamp them if a program needs that.
/// rt_ui_line(cv, x1, y1, x2, y2, loc): the current pen from (x1, y1) to (x2, y2), the end point excluded.
fn rt_ui_line() -> Func {
    let mut f = FnBuilder::new("rt_ui_line", 6);
    let (cv, loc) = (f.param(0), f.param(5));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let coords = [f.param(1), f.param(2), f.param(3), f.param(4)];
    let p = to_px(&mut f, cv, &coords);
    let zero = k(&mut f, 0);
    f.push(CallImport(None, GDI32, "MoveToEx", vec![dc, p[0], p[1], zero]));
    f.push(CallImport(None, GDI32, "LineTo", vec![dc, p[2], p[3]]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_rect(cv, x, y, w, h, loc): the outline of that rectangle in the current pen, inside unchanged.
fn rt_ui_rect() -> Func {
    let mut f = FnBuilder::new("rt_ui_rect", 6);
    let (cv, x, y, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let hollow = k(&mut f, 5); // NULL_BRUSH
    let hollow = gdi(&mut f, "GetStockObject", vec![hollow]);
    let (right, bottom) = (bin(&mut f, BinOp::Add, x, w), bin(&mut f, BinOp::Add, y, h));
    let p = to_px(&mut f, cv, &[x, y, right, bottom]); // the corners, so neighbouring rectangles still meet
    let old = gdi(&mut f, "SelectObject", vec![dc, hollow]);
    f.push(CallImport(None, GDI32, "Rectangle", vec![dc, p[0], p[1], p[2], p[3]]));
    f.push(CallImport(None, GDI32, "SelectObject", vec![dc, old]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_fill_rect(cv, x, y, w, h, loc): that rectangle filled with the current colour.
fn rt_ui_fill_rect() -> Func {
    let mut f = FnBuilder::new("rt_ui_fill_rect", 6);
    let (cv, x, y, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let (right, bottom) = (bin(&mut f, BinOp::Add, x, w), bin(&mut f, BinOp::Add, y, h));
    let p = to_px(&mut f, cv, &[x, y, right, bottom]);
    let (size, mask, c32) = (k(&mut f, RECT_SIZE), k(&mut f, 0xffff_ffff), k(&mut f, 32));
    let r = call(&mut f, "rt_mem_alloc", vec![size]);
    for (off, lo, hi) in [(0, p[0], p[1]), (RECT_RIGHT, p[2], p[3])] {
        let lo = bin(&mut f, BinOp::And, lo, mask);
        let hi = bin(&mut f, BinOp::Shl, hi, c32);
        let both = bin(&mut f, BinOp::Or, lo, hi);
        f.push(Store(r, off, both));
    }
    let brush = load(&mut f, cv, BRUSH);
    f.push(CallImport(None, USER32, "FillRect", vec![dc, r, brush]));
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_draw_text(cv, x, y, s, loc): s in the current font (text_size) and colour, top left at (x, y), no background.
fn rt_ui_draw_text() -> Func {
    let mut f = FnBuilder::new("rt_ui_draw_text", 5);
    let (cv, x, y, s, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    let zero = k(&mut f, 0);
    let t = call(&mut f, "ui_wstr", vec![s, zero]);
    let n = f.vreg();
    f.push(CallImport(Some(n), "kernel32.dll", "lstrlenW", vec![t])); // in UTF-16 units
    let (n, color) = (dword(&mut f, n), load(&mut f, cv, COLOR));
    f.push(CallImport(None, GDI32, "SetTextColor", vec![dc, color]));
    let p = to_px(&mut f, cv, &[x, y]); // the font is scaled to the DPI already
    f.push(CallImport(None, GDI32, "TextOutW", vec![dc, p[0], p[1], t, n]));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Ret(None));
    f.finish()
}

/// The canvas's window procedure (Microsoft x64, like ui_wndproc). The mouse goes to ui_mouse. WM_PAINT runs on_draw between BeginPaint and
/// EndPaint, with the device context, a black pen and brush, the window's font and a transparent text background
/// set up on the canvas object, and afterwards puts the dc's own pen and font back and deletes what the paint made.
/// It draws on a white bitmap, which then goes to the window at once: an animation would flicker otherwise.
/// A paint can nest (on_draw -> redraw() -> a modal loop such as alert's): the outer paint's fields are saved in
/// vregs and put back at the end.
/// With `leak_check` the process's GDI object count is taken before BeginPaint and after EndPaint; growth in
/// GDI_GROWN paints in a row sets `ui_gdi_leak`, which `_start` reports. Less proves nothing: gdi32, user32 and the text
/// functions keep caches that fill on first use, whenever that is (fonts for emoji, a new widget, an alert).
fn ui_canvas_proc(leak_check: bool) -> Func {
    let mut f = FnBuilder::new("ui_canvas_proc", 4);
    let (hwnd, msg, wp, lp) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (live, paint, has_cv, draw, end, def) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let (zero, one, idx) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, GWLP_USERDATA));
    let panicking = data(&mut f, "ui_panicking");
    let p = load(&mut f, panicking, 0);
    f.push(Branch(p, def, live));
    f.switch_to(live);
    let (m, wm_paint) = (dword(&mut f, msg), k(&mut f, WM_PAINT)); // a UINT
    let hit = cmp(&mut f, Cond::E, m, wm_paint);
    let (not_paint, mouse, use_mouse) = (f.block(), f.block(), f.block());
    f.push(Branch(hit, paint, not_paint));
    f.switch_to(not_paint);
    let (first, three) = (k(&mut f, 0x200), k(&mut f, 3)); // WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP
    let i = bin(&mut f, BinOp::Sub, m, first);
    let hit = cmp(&mut f, Cond::B, i, three);
    f.push(Branch(hit, mouse, def));
    f.switch_to(mouse);
    let cv = user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]);
    f.push(Branch(cv, use_mouse, def));
    f.switch_to(use_mouse);
    f.push(Call(None, "ui_mouse".into(), vec![cv, m, wp, lp]));
    f.push(Ret(Some(zero)));
    f.switch_to(paint);
    // no object before ui_add sets GWLP_USERDATA
    let cv = user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]);
    f.push(Branch(cv, has_cv, def));
    f.switch_to(has_cv);
    let gdi_count = |f: &mut FnBuilder| {
        let (me, objects) = (k(f, -1), k(f, 0)); // GetCurrentProcess(), GR_GDIOBJECTS
        let n = user(f, "GetGuiResources", vec![me, objects]);
        dword(f, n)
    };
    let before = leak_check.then(|| gdi_count(&mut f));
    let size = k(&mut f, PAINTSTRUCT_SIZE);
    let ps = call(&mut f, "rt_mem_alloc", vec![size]);
    let dc = user(&mut f, "BeginPaint", vec![hwnd, ps]);
    let cb = load(&mut f, cv, HANDLER);
    f.push(Branch(cb, draw, end)); // no on_draw: the class brush has erased the background
    f.switch_to(draw);
    f.push(Call(None, "rt_inc".into(), vec![cv])); // used after on_draw, which may drop every other reference
    let saved: Vec<(i32, V)> = [DC, PEN, BRUSH, COLOR, TEXT_FONT, THICK].into_iter().map(|off| (off, load(&mut f, cv, off))).collect();
    for off in [PEN, BRUSH, TEXT_FONT] {
        f.push(Store(cv, off, zero));
    }
    f.push(Store(cv, THICK, one));
    let (r, white) = (k(&mut f, RECT_SIZE), k(&mut f, 6)); // COLOR_WINDOW + 1
    let r = call(&mut f, "rt_mem_alloc", vec![r]);
    f.push(CallImport(None, USER32, "GetClientRect", vec![hwnd, r]));
    let size = load(&mut f, r, RECT_RIGHT); // left and top are 0
    let c32 = k(&mut f, 32);
    let (width, height) = (dword(&mut f, size), bin(&mut f, BinOp::Shr, size, c32));
    let (screen, dc) = (dc, gdi(&mut f, "CreateCompatibleDC", vec![dc]));
    let bitmap = gdi(&mut f, "CreateCompatibleBitmap", vec![screen, width, height]);
    let own_bitmap = gdi(&mut f, "SelectObject", vec![dc, bitmap]);
    f.push(CallImport(None, USER32, "FillRect", vec![dc, r, white]));
    f.push(Call(None, "rt_mem_free".into(), vec![r]));
    f.push(Store(cv, DC, dc));
    let own_pen = call(&mut f, "ui_set_color", vec![cv, dc, zero]); // black
    let cur = data(&mut f, "ui_window");
    let win = load(&mut f, cur, 0);
    let font = load(&mut f, win, FONT);
    let own_font = gdi(&mut f, "SelectObject", vec![dc, font]);
    f.push(CallImport(None, GDI32, "SetBkMode", vec![dc, one])); // TRANSPARENT
    let painting = data(&mut f, "ui_painting");
    let n = load(&mut f, painting, 0);
    let n = bin(&mut f, BinOp::Add, n, one);
    f.push(Store(painting, 0, n));
    f.push(Call(None, "rt_inc".into(), vec![cb])); // on_draw may replace itself or close the window
    let code = load(&mut f, cb, 16);
    f.push(CallInd(None, code, vec![cb]));
    f.push(Call(None, "rt_dec".into(), vec![cb]));
    let n = load(&mut f, painting, 0);
    let n = bin(&mut f, BinOp::Sub, n, one);
    f.push(Store(painting, 0, n));
    f.push(CallImport(None, GDI32, "SelectObject", vec![dc, own_pen]));
    f.push(CallImport(None, GDI32, "SelectObject", vec![dc, own_font]));
    for off in [PEN, BRUSH, TEXT_FONT] {
        let obj = load(&mut f, cv, off);
        f.push(CallImport(None, GDI32, "DeleteObject", vec![obj]));
    }
    let copy = k(&mut f, 0x00cc_0020); // SRCCOPY
    f.push(CallImport(None, GDI32, "BitBlt", vec![screen, zero, zero, width, height, dc, zero, zero, copy]));
    f.push(CallImport(None, GDI32, "SelectObject", vec![dc, own_bitmap]));
    f.push(CallImport(None, GDI32, "DeleteObject", vec![bitmap]));
    f.push(CallImport(None, GDI32, "DeleteDC", vec![dc]));
    for (off, v) in saved {
        f.push(Store(cv, off, v));
    }
    f.push(Call(None, "rt_dec".into(), vec![cv]));
    f.push(Jump(end));
    f.switch_to(end);
    f.push(CallImport(None, USER32, "EndPaint", vec![hwnd, ps]));
    f.push(Call(None, "rt_mem_free".into(), vec![ps]));
    if let Some(before) = before {
        let after = gdi_count(&mut f);
        let grew = cmp(&mut f, Cond::G, after, before);
        let (grown, flag) = (data(&mut f, "ui_gdi_grown"), data(&mut f, "ui_gdi_leak"));
        let n = load(&mut f, grown, 0);
        let n = bin(&mut f, BinOp::Add, n, one);
        let n = bin(&mut f, BinOp::Mul, n, grew);
        f.push(Store(grown, 0, n));
        let most = k(&mut f, GDI_GROWN);
        let leaked = cmp(&mut f, Cond::Ge, n, most);
        let old = load(&mut f, flag, 0);
        let leaked = bin(&mut f, BinOp::Or, old, leaked);
        f.push(Store(flag, 0, leaked));
    }
    f.push(Ret(Some(zero)));
    f.switch_to(def);
    let r = user(&mut f, "DefWindowProcW", vec![hwnd, msg, wp, lp]);
    f.push(Ret(Some(r)));
    let mut f = f.finish();
    f.abi = Abi::Win64;
    f
}

/// The window procedure, called by Windows (Microsoft x64) as (hwnd, msg, wparam, lparam) -> LRESULT. Messages
/// sent during CreateWindowExW arrive before GWLP_USERDATA is set: no window object then. Handlers can re-enter
/// it (click(), close(), set_text, alert): nothing is kept in globals across those calls.
fn ui_wndproc() -> Func {
    let mut f = FnBuilder::new("ui_wndproc", 4);
    let (hwnd, msg, wp, lp) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (size, command, destroy, ncdestroy, ret0, def) = (f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let (activate, timer, posted, close, paint_text) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let (zero, one, idx) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, GWLP_USERDATA));
    let (panicking, live) = (data(&mut f, "ui_panicking"), f.block());
    let p = load(&mut f, panicking, 0);
    f.push(Branch(p, def, live));
    f.switch_to(live);
    let m = dword(&mut f, msg); // a UINT: rdx's upper half is undefined
    for (code, b) in [(WM_SIZE, size), (WM_COMMAND, command), (WM_DESTROY, destroy), (WM_NCDESTROY, ncdestroy),
        (WM_ACTIVATE, activate), (WM_TIMER, timer), (WM_APP, posted), (WM_CLOSE, close), (WM_CTLCOLORSTATIC, paint_text)] {
        let (next, c) = (f.block(), k(&mut f, code));
        let hit = cmp(&mut f, Cond::E, m, c);
        f.push(Branch(hit, b, next));
        f.switch_to(next);
    }
    f.push(Jump(def));

    f.switch_to(size);
    let (win, lay) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block());
    let known = cmp(&mut f, Cond::Ne, win, zero);
    let open = cmp(&mut f, Cond::Ne, wp, one); // not SIZE_MINIMIZED: no client area, everything keeps its place
    let place = bin(&mut f, BinOp::And, known, open);
    f.push(Branch(place, lay, ret0));
    f.switch_to(lay);
    f.push(Call(None, "ui_layout".into(), vec![]));
    f.push(Jump(ret0));

    // From a control (lparam): its notification is HIWORD(wparam). From a menu lparam is 0 and LOWORD(wparam) the item's
    // id. Closures are held while they run: a handler may replace itself or close the window, which releases it.
    f.switch_to(command);
    let (win, has_win, from_control, from_menu) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block(), f.block(), f.block());
    f.push(Branch(win, has_win, ret0));
    f.switch_to(has_win);
    let (c16, low16) = (k(&mut f, 16), k(&mut f, 0xffff));
    f.push(Branch(lp, from_control, from_menu));
    f.switch_to(from_control);
    let note = bin(&mut f, BinOp::Shr, wp, c16);
    let note = bin(&mut f, BinOp::And, note, low16);
    f.push(Call(None, "ui_command".into(), vec![hwnd, note, lp]));
    f.push(Jump(ret0));
    f.switch_to(from_menu);
    let id = bin(&mut f, BinOp::And, wp, low16);
    f.push(Call(None, "ui_call".into(), vec![id]));
    f.push(Jump(ret0));

    f.switch_to(timer);
    f.push(Call(None, "ui_call".into(), vec![wp]));
    f.push(Jump(ret0));

    f.switch_to(posted);
    f.push(Call(None, "ui_notified".into(), vec![wp, lp]));
    f.push(Jump(ret0));

    // A static control is about to draw on the device context wparam (checkboxes and disabled edits ask too). DefWindowProcW
    // sets the usual colours and gives the brush for the background; a label may want another text colour.
    f.switch_to(paint_text);
    let brush = user(&mut f, "DefWindowProcW", vec![hwnd, msg, wp, lp]);
    let w = user(&mut f, "GetWindowLongPtrW", vec![lp, idx]);
    when(&mut f, w, |f| {
        let (kind, c32) = (load(f, w, KIND), k(f, 32));
        let label = widgets::is(f, Cond::E, kind, LABEL);
        when(f, label, |f| {
            let color = load(f, w, TEXT_COLOR);
            let (set, color) = (bin(f, BinOp::Shr, color, c32), dword(f, color));
            when(f, set, |f| f.push(CallImport(None, GDI32, "SetTextColor", vec![wp, color])));
        });
    });
    f.push(Ret(Some(brush)));

    // Deactivated: remember which control has the focus. Activated (LOWORD(wparam) not WA_INACTIVE) and not minimized
    // (HIWORD 0): it gets it back, e.g. after an alert; without one, DefWindowProcW focuses the window.
    f.switch_to(activate);
    let (win, has_win, active, inactive, restore) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block(), f.block(), f.block(), f.block());
    f.push(Branch(win, has_win, def));
    f.switch_to(has_win);
    let (low16, c16) = (k(&mut f, 0xffff), k(&mut f, 16));
    let (state, minimized) = (bin(&mut f, BinOp::And, wp, low16), bin(&mut f, BinOp::Shr, wp, c16));
    let minimized = bin(&mut f, BinOp::And, minimized, low16);
    f.push(Branch(state, active, inactive));
    f.switch_to(inactive);
    let now = user(&mut f, "GetFocus", vec![]);
    let ours = user(&mut f, "IsChild", vec![hwnd, now]);
    let ours = dword(&mut f, ours);
    when(&mut f, ours, |f| f.push(Store(win, FOCUS, now)));
    f.push(Jump(def));
    f.switch_to(active);
    f.push(Branch(minimized, def, restore));
    f.switch_to(restore);
    let done = call(&mut f, "ui_focus", vec![win]);
    f.push(Branch(done, ret0, def));

    f.switch_to(close); // the user closes the window
    let (win, has_win) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block());
    f.push(Branch(win, has_win, ret0));
    f.switch_to(has_win);
    f.push(Call(None, "ui_try_close".into(), vec![win]));
    f.push(Jump(ret0));

    f.switch_to(destroy);
    f.push(CallImport(None, USER32, "PostQuitMessage", vec![zero]));
    f.push(Jump(ret0));

    // The last message (the widgets are gone already): mark the window and its widgets closed first, so code run by
    // the releases sees it, then release the handler closures (breaking the cycles through them) and the font.
    f.switch_to(ncdestroy);
    let (win, mark) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block());
    f.push(Branch(win, mark, def));
    f.switch_to(mark);
    f.push(Store(win, CLOSED, one));
    let (font, list) = (load(&mut f, win, FONT), load(&mut f, win, WIDGETS));
    let own = [CALLS, ON_KEY, ON_CLOSE].map(|off| load(&mut f, win, off)); // read before a release can free the window
    for off in [CALLS, ON_KEY, ON_CLOSE] {
        f.push(Store(win, off, zero));
    }
    f.push(Call(None, "rt_inc".into(), vec![list])); // the releases could free the window and its list
    let n = load(&mut f, list, 16);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, list, i);
        let w = load(f, a, 0);
        f.push(Store(w, CLOSED, one));
    });
    for v in own {
        f.push(Call(None, "rt_dec".into(), vec![v]));
    }
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, list, i);
        let w = load(f, a, 0);
        for off in HANDLERS {
            let cb = load(f, w, off);
            f.push(Store(w, off, zero));
            f.push(Call(None, "rt_dec".into(), vec![cb]));
        }
    });
    f.push(Call(None, "rt_dec".into(), vec![list]));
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

pub fn add_ui_windows(m: &mut Module, leak_check: bool, threaded: bool) {
    m.funcs.extend([rt_ui_window(threaded), ui_window_drop(), ui_check_open(), ui_focus(), rt_ui_focus(), rt_ui_run(), ui_try_close(), rt_ui_close(), rt_ui_set_title(),
        ui_drop_quit(), ui_wstr(), ui_utf8(), ui_panic_box(threaded), ui_final_box(), ui_oom_box(), ui_leak_box(threaded), ui_wndproc(),
        ui_widget_drop(), rt_ui_textbox(), rt_ui_click(), rt_ui_text("rt_ui_text", true), rt_ui_text("rt_ui_input_text", false), rt_ui_text("rt_ui_label_text", false),
        rt_ui_set_text("rt_ui_set_text", true), rt_ui_set_text("rt_ui_input_set_text", false), rt_ui_canvas(), rt_ui_on_draw(), rt_ui_redraw(),
        rt_ui_extent("rt_ui_width", 0), rt_ui_extent("rt_ui_height", 32), ui_canvas_dpi(), ui_canvas_dc(), ui_set_color(), rt_ui_color(),
        rt_ui_line(), rt_ui_rect(), rt_ui_fill_rect(), rt_ui_draw_text(), rt_ui_line_width(), ui_font(), rt_ui_text_size(), rt_ui_text_width(), ui_canvas_proc(leak_check)]);
    widgets::add_widgets(m, threaded);
    images::add_images(m, threaded);
    add_portable_helpers(m);
    for (n, s) in [("msg_ui_closed", "the window is closed"), ("msg_ui_draw_outside", "draw outside on_draw"),
        ("msg_ui_one_window", "only one window is supported"), ("msg_ui_create", "cannot create the window")] {
        m.rodata.push((n.into(), lp(s.as_bytes())));
    }
    if threaded {
        m.rodata.push(("msg_ui_main_thread".into(), lp(b"ui can only be used on the main thread")));
    }
    for (n, s) in [(CLASS_NAME, "RusterWindow"), ("ui_alert_title", "Ruster"), ("ui_panic_title", "Ruster panic"),
        ("ui_edit_class", "EDIT"), ("ui_button_class", "BUTTON"), (CANVAS_CLASS, "RusterCanvas"),
        ("ui_one_letter", "X"), ("ui_oom_text", "Ruster: out of memory"), ("ui_leak_title", "Ruster leak check"), ("ui_leak_gdi_text", "leak: gdi objects")] {
        m.rodata.push((n.into(), wide(s)));
    }
    for (n, size) in [("ui_window_made", 8), ("ui_window", 8), ("ui_panicking", 8), ("ui_painting", 8), ("ui_wndclass", WC_SIZE),
        ("ui_rect", RECT_SIZE), ("ui_final_msg", MSG_SIZE), ("ui_leak_text", 128)] {
        m.data.push((n.into(), size as u64));
    }
    if leak_check {
        m.rodata.push(("leak_gdi".into(), lp(b"leak: gdi objects\n")));
        m.data.extend([("ui_gdi_leak".into(), 8), ("ui_gdi_grown".into(), 8)]);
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
    struct PAINTSTRUCT { hdc: usize, f_erase: i32, rc_paint: RECT, f_restore: i32, f_inc_update: i32, rgb_reserved: [u8; 32] }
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
        // what the IR writes: cbSize as a 64-bit store also writes style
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
    fn paintstruct_layout() {
        type P = PAINTSTRUCT;
        let offs = [offset_of!(P, hdc), offset_of!(P, f_erase), offset_of!(P, rc_paint), offset_of!(P, f_restore),
            offset_of!(P, f_inc_update), offset_of!(P, rgb_reserved)];
        assert_eq!((size_of::<P>(), offs), (72, [0, 8, 12, 28, 32, 36]));
        assert_eq!(PAINTSTRUCT_SIZE as usize, size_of::<P>());
    }

    #[test]
    fn nonclientmetricsw_layout() {
        type N = NONCLIENTMETRICSW;
        assert_eq!((size_of::<LOGFONTW>(), offset_of!(LOGFONTW, height), offset_of!(LOGFONTW, face_name)), (LOGFONT_SIZE as usize, 0, 28));
        assert_eq!((size_of::<N>(), offset_of!(N, caption_font), offset_of!(N, padded_border_width)), (504, 24, 500));
        assert_eq!((NCM_SIZE as usize, NCM_MESSAGE_FONT as usize), (size_of::<N>(), offset_of!(N, message_font)));
    }

    fn windows_module(gui: bool) -> Module {
        let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
        crate::runtime::add_runtime(&mut m, false, Target::Windows, gui, false);
        m
    }

    /// What follows a jump or return in a block could run in place of the block it falls through to.
    #[test]
    fn blocks_end_with_their_only_jump() {
        for (leak, target, gui, threaded) in [
            (true, Target::Windows, true, true), (false, Target::Windows, true, false), (true, Target::Windows, false, true),
            (true, Target::Linux, false, true), (false, Target::Linux, false, false),
        ] {
            let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
            crate::runtime::add_runtime(&mut m, leak, target, gui, threaded);
            for f in &m.funcs {
                for b in &f.blocks {
                    let end = b.iter().position(|i| matches!(i, Jump(_) | Branch(..) | Ret(_) | Trap));
                    assert!(b.is_empty() || end == Some(b.len() - 1), "{}: {:?}", f.name, b);
                }
            }
        }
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

    /// A handler runs on a reference of its own (it may replace itself or close the window, which releases it), and
    /// WM_NCDESTROY marks everything closed before it releases anything.
    #[test]
    fn handlers_outlive_their_release() {
        let m = windows_module(true);
        let ins = |name: &str| -> Vec<&crate::ir::Inst> { m.funcs.iter().find(|f| f.name == name).unwrap().blocks.iter().flatten().collect() };
        for (name, handlers) in [("ui_command", 1), ("ui_notified", 3), ("ui_mouse", 3), ("ui_key", 3)] {
            let ins = ins(name);
            let calls: Vec<usize> = (0..ins.len()).filter(|&i| matches!(ins[i], CallInd(..))).collect();
            assert_eq!(calls.len(), handlers, "{name}");
            for at in calls {
                let CallInd(None, _, args) = ins[at] else { panic!() };
                assert!(matches!(ins[at - 2], Call(None, n, a) if n == "rt_inc" && a[..] == args[..1]), "{name}: {:?}", &ins[at - 2..at]);
                assert!(matches!(ins[at + 1], Call(None, n, a) if n == "rt_dec" && a[..] == args[..1]), "{name}: {:?}", ins[at + 1]);
            }
        }
        // on_close, whose result decides
        let ins3 = ins("ui_try_close");
        let at = ins3.iter().position(|i| matches!(i, CallInd(Some(_), ..))).unwrap();
        assert!(matches!(ins3[at - 2], Call(None, n, _) if n == "rt_inc") && matches!(ins3[at + 1], Call(None, n, _) if n == "rt_dec"));
        // a menu item's or timer's: taken out of the (held) list while it runs, then put back
        let ins2 = ins("ui_call");
        let at = ins2.iter().position(|i| matches!(i, CallInd(..))).unwrap();
        assert!(ins2[..at].iter().any(|i| matches!(i, Store(_, 0, _))) && ins2[at..].iter().any(|i| matches!(i, Store(_, 0, _))));
        assert!(matches!(ins2[at - 2], Call(None, n, _) if n == "rt_inc"));
        let ins = ins("ui_wndproc");
        let first = |p: &dyn Fn(&crate::ir::Inst) -> bool| ins.iter().position(|i| p(i)).unwrap();
        let closed = first(&|i| matches!(i, Store(_, CLOSED, _)));
        let release = first(&|i| matches!(i, Call(_, n, _) if n == "rt_dec"));
        let font = first(&|i| matches!(i, CallImport(_, _, "DeleteObject", _)));
        assert!(closed < release && release < font, "{closed} {release} {font}");
    }

    /// Every `ui` runtime function the lowering calls exists (none is a stub any more).
    #[test]
    fn every_ui_function_is_implemented() {
        let m = windows_module(true);
        for (name, n, _) in crate::ui::RT {
            let f = m.funcs.iter().find(|f| f.name == *name).unwrap_or_else(|| panic!("{name} missing"));
            assert_eq!(f.params.len() as u32, *n, "{name}");
        }
        assert!(!m.rodata.iter().any(|(n, _)| n == "msg_ui_stub"));
    }

    /// The canvas procedure is entered by Windows too. Its WM_PAINT sets the drawing context before on_draw runs (on a
    /// reference of its own, like a click handler), and puts the original pen back before deleting the ones it made.
    #[test]
    fn paint_sets_up_and_restores_the_context() {
        let m = windows_module(true);
        let cp = m.funcs.iter().find(|f| f.name == "ui_canvas_proc").unwrap();
        assert_eq!((cp.abi, cp.params.len()), (crate::ir::Abi::Win64, 4));
        let ins: Vec<&crate::ir::Inst> = cp.blocks.iter().flatten().collect();
        let pos = |p: &dyn Fn(&crate::ir::Inst) -> bool| ins.iter().position(|i| p(i)).unwrap();
        let import = |sym: &'static str| move |i: &crate::ir::Inst| matches!(i, CallImport(_, _, s, _) if *s == sym);
        let begin = pos(&import("BeginPaint"));
        let dc = pos(&|i| matches!(i, Store(_, DC, _)));
        let at = pos(&|i| matches!(i, CallInd(..)));
        let CallInd(None, _, args) = ins[at] else { panic!() };
        assert!(matches!(ins[at - 2], Call(None, n, a) if n == "rt_inc" && a == &args[..1]), "{:?}", &ins[at - 2..at]);
        assert!(matches!(ins[at + 1], Call(None, n, a) if n == "rt_dec" && a == &args[..1]), "{:?}", ins[at + 1]);
        let after = |p: &dyn Fn(&crate::ir::Inst) -> bool| at + ins[at..].iter().position(|i| p(i)).unwrap();
        let restore = after(&import("SelectObject"));
        let delete = after(&import("DeleteObject"));
        let end = after(&import("EndPaint"));
        assert!(begin < dc && dc < at && restore < delete && delete < end, "{begin} {dc} {at} {restore} {delete} {end}");
        // drawn on a bitmap, shown in one step, and the bitmap given back
        let shown = after(&import("BitBlt"));
        assert!(pos(&import("CreateCompatibleBitmap")) < dc && delete < shown && shown < after(&import("DeleteDC")) && after(&import("DeleteDC")) < end);
    }

    /// With --leak-check, each canvas paint counts the process's GDI objects before BeginPaint and after EndPaint, and
    /// the exit reports growth as a leak; without it, nothing is counted.
    #[test]
    fn gdi_count_only_with_leak_check() {
        for leak in [false, true] {
            let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
            crate::runtime::add_runtime(&mut m, leak, Target::Windows, true, false);
            let cp = m.funcs.iter().find(|f| f.name == "ui_canvas_proc").unwrap();
            let ins: Vec<&crate::ir::Inst> = cp.blocks.iter().flatten().collect();
            let at = |sym: &str| ins.iter().enumerate().filter(|(_, i)| matches!(i, CallImport(_, _, s, _) if *s == sym)).map(|(n, _)| n).collect::<Vec<_>>();
            let (count, begin, end) = (at("GetGuiResources"), at("BeginPaint"), at("EndPaint"));
            if !leak {
                assert!(count.is_empty());
                assert!(!m.rodata.iter().any(|(n, _)| n == "leak_gdi"));
                continue;
            }
            assert!(count.len() == 2 && count[0] < begin[0] && count[1] > end[0], "{count:?} {begin:?} {end:?}");
            // caches of Windows fill in single paints: only growth in many paints in a row is one
            assert!(ins.iter().any(|i| matches!(i, Const(_, GDI_GROWN))) && ins.iter().any(|i| matches!(i, AddrData(_, n) if n == "ui_gdi_grown")));
            let start = m.funcs.iter().find(|f| f.name == "_start").unwrap();
            assert!(start.blocks.iter().flatten().any(|i| matches!(i, AddrData(_, n) if n == "ui_gdi_leak")));
            assert!(m.rodata.iter().any(|(n, b)| n == "leak_gdi" && b.ends_with(b"leak: gdi objects\n")));
        }
    }

    /// Strings go to Win32 through MultiByteToWideChar(CP_UTF8, 0, ...): without MB_ERR_INVALID_CHARS, invalid UTF-8
    /// becomes U+FFFD instead of failing (a text box loaded from a non-UTF-8 file must not come up empty).
    #[test]
    fn wide_strings_are_lossy() {
        let m = windows_module(true);
        let f = m.funcs.iter().find(|f| f.name == "ui_wstr").unwrap();
        let ins: Vec<&crate::ir::Inst> = f.blocks.iter().flatten().collect();
        let consts: std::collections::HashMap<V, i64> = ins.iter().filter_map(|i| match i { Const(v, n) => Some((*v, *n)), _ => None }).collect();
        let conv: Vec<_> = ins.iter().filter_map(|i| match i { CallImport(_, _, "MultiByteToWideChar", a) => Some(a), _ => None }).collect();
        assert_eq!(conv.len(), 2, "size, then convert");
        for a in conv {
            assert_eq!((consts.get(&a[0]), consts.get(&a[1]), consts.get(&a[3])), (Some(&65001), Some(&0), Some(&-1)));
        }
        assert!(!calls(&m, "ui_wstr", "rt_utf8_to_utf16"));
    }

    /// Canvas coordinates are 96-DPI units: every drawing call scales each coordinate to device pixels with the
    /// canvas's DPI (rect/fill_rect scale both corners, so neighbours tile), width()/height() scale back, rounding up.
    #[test]
    fn canvas_units_follow_the_dpi() {
        let m = windows_module(true);
        let scales = |name: &str| {
            let f = m.funcs.iter().find(|f| f.name == name).unwrap();
            f.blocks.iter().flatten().filter(|i| matches!(i, Call(_, n, _) if n == "ui_scale")).count()
        };
        for (name, n) in [("rt_ui_line", 4), ("rt_ui_rect", 4), ("rt_ui_fill_rect", 4), ("rt_ui_draw_text", 2), ("rt_ui_circle", 4), ("rt_ui_fill_circle", 4), ("rt_ui_width", 0), ("rt_ui_height", 0)] {
            assert_eq!(scales(name), n, "{name}");
            assert!(calls(&m, name, "ui_canvas_dpi"), "{name}");
        }
        let f = m.funcs.iter().find(|f| f.name == "ui_canvas_dpi").unwrap();
        assert!(f.blocks.iter().flatten().any(|i| matches!(i, CallImport(_, _, "GetDpiForWindow", _))));
    }

    /// WM_COMMAND with lparam 0 is from a menu (IDOK/IDCANCEL below FIRST_ID are nobody's), else from that control.
    #[test]
    fn command_checks_the_sender() {
        let m = windows_module(true);
        let wp = m.funcs.iter().find(|f| f.name == "ui_wndproc").unwrap();
        let lp = wp.params[3];
        let calls = |b: &u32, name: &str| wp.blocks[*b as usize].iter().any(|i| matches!(i, Call(_, n, _) if n == name));
        assert!(wp.blocks.iter().flatten().any(|i| matches!(i, Branch(v, a, b) if *v == lp && calls(a, "ui_command") && calls(b, "ui_call"))));
        let f = m.funcs.iter().find(|f| f.name == "ui_call").unwrap();
        assert!(f.blocks.iter().flatten().any(|i| matches!(i, Cmp(Cond::Ae, ..))));
        const { assert!(FIRST_ID > 2) };
    }

    /// Keyboard: the window is a control parent, the loop gives keys to ui_key first and dispatches the others, and the
    /// first text field gets the focus when the window is shown or activated.
    #[test]
    fn keyboard_navigation() {
        let m = windows_module(true);
        let func = |name: &str| m.funcs.iter().find(|f| f.name == name).unwrap();
        let consts = |name: &str| -> std::collections::HashMap<V, i64> {
            func(name).blocks.iter().flatten().filter_map(|i| match i { Const(v, n) => Some((*v, *n)), _ => None }).collect()
        };
        let import_args = |name: &str, sym: &str| -> Vec<Vec<V>> {
            func(name).blocks.iter().flatten().filter_map(|i| match i { CallImport(_, _, s, a) if *s == sym => Some(a.clone()), _ => None }).collect()
        };
        let c = consts("rt_ui_window");
        assert_eq!(c[&import_args("rt_ui_window", "CreateWindowExW")[0][0]], WS_EX_CONTROLPARENT);
        assert_eq!(c[&import_args("rt_ui_window", "AdjustWindowRectExForDpi")[0][3]], WS_EX_CONTROLPARENT);
        let c = consts("rt_ui_textbox");
        assert!(c.values().any(|&v| v & WS_TABSTOP != 0 && v & ES_MULTILINE != 0));
        let blocks = &func("rt_ui_run").blocks;
        let keys = blocks.iter().find(|b| b.iter().any(|i| matches!(i, Call(_, n, _) if n == "ui_key"))).unwrap();
        let Some(Branch(_, _, no)) = keys.last() else { panic!("{:?}", keys.last()) };
        for sym in ["TranslateMessage", "DispatchMessageW"] {
            assert!(blocks[*no as usize].iter().any(|i| matches!(i, CallImport(_, _, s, _) if *s == sym)), "{sym}");
        }
        assert!(import_args("rt_ui_run", "IsDialogMessageW").is_empty());
        assert!(calls(&m, "rt_ui_run", "ui_focus") && calls(&m, "ui_wndproc", "ui_focus"));
        assert_eq!(import_args("ui_key", "GetNextDlgTabItem").len(), 1);
        assert!(consts("ui_key").values().any(|&v| v == 0xf060)); // Alt+F4 closes the window whatever has the focus
    }

    /// GUI programs have no console: out of memory and a --leak-check report also show a message box, through
    /// ui_final_box, which allocates nothing (out of memory) and stops Ruster code running from the window procedures
    /// while the box is up.
    #[test]
    fn oom_and_leaks_show_a_box_in_gui_programs() {
        for gui in [false, true] {
            let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
            crate::runtime::add_runtime(&mut m, true, Target::Windows, gui, false);
            assert_eq!(calls(&m, "rt_oom", "ui_oom_box"), gui);
            let start = m.funcs.iter().find(|f| f.name == "_start").unwrap();
            let boxes = start.blocks.iter().flatten().filter(|i| matches!(i, Call(_, n, _) if n == "ui_leak_box")).count();
            assert_eq!(boxes, if gui { 2 } else { 0 }, "object and GDI leaks");
            if !gui { continue }
            for name in ["ui_oom_box", "ui_leak_box", "ui_final_box"] {
                assert!(!calls(&m, name, "rt_mem_alloc") && !calls(&m, name, "ui_drop_quit"), "{name} allocates");
            }
            assert!(calls(&m, "ui_oom_box", "ui_final_box") && calls(&m, "ui_leak_box", "ui_final_box"));
            let f = m.funcs.iter().find(|f| f.name == "ui_final_box").unwrap();
            let ins: Vec<&crate::ir::Inst> = f.blocks.iter().flatten().collect();
            let flag = ins.iter().position(|i| matches!(i, Store(..))).unwrap();
            let shown = ins.iter().position(|i| matches!(i, CallImport(_, _, "MessageBoxW", _))).unwrap();
            assert!(flag < shown);
        }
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

    /// The exception handler of a GUI program lets access violations outside our image (below 4 GiB) pass: Windows handles
    /// some of its own, e.g. in file dialogs. Console programs load no such code.
    #[test]
    fn access_violations_of_windows_pass() {
        for gui in [false, true] {
            let m = windows_module(gui);
            let h = m.funcs.iter().find(|f| f.name == "os_overflow_handler").unwrap();
            assert_eq!(h.blocks.iter().flatten().any(|i| matches!(i, Load(_, _, 16))), gui); // ExceptionAddress
        }
    }

    /// Threads that fail together take turns through rt_panic_enter, which the owner may enter twice: ui_panic_box
    /// allocates, so rt_panic can end in rt_oom. Programs without threads have none of it.
    #[test]
    fn failing_threads_enter_the_panic_once() {
        for threaded in [false, true] {
            let mut m = Module { funcs: vec![], rodata: vec![], rodata_funcs: vec![], data: vec![] };
            crate::runtime::add_runtime(&mut m, true, Target::Windows, true, threaded);
            for f in ["rt_panic", "rt_oom", "os_overflow_handler"] {
                assert_eq!(calls(&m, f, "rt_panic_enter"), threaded, "{f}");
                assert!(!calls(&m, f, "os_mutex_lock"), "{f}");
            }
            assert_eq!(m.funcs.iter().any(|f| f.name == "rt_panic_enter"), threaded);
        }
    }
}
