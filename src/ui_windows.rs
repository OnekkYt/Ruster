//! `ui` runtime for the Windows target: one top-level window (user32) and its message loop. Only programs that
//! `use ui` get it (`add_runtime`'s `gui`), and they are built as GUI images.
//! Window object (rt_alloc, drop fn `ui_window_drop`): [16] HWND, [24] closed (set on WM_NCDESTROY, never cleared),
//! [32] list of child widgets, for layout. Callbacks never live in it, so closures capturing the window make no
//! cycle. The HWND leads back to it through GWLP_USERDATA, and `ui_window` holds the current one: both non-owning.
//! shortcut: textbox, button and canvas functions are still stubs that panic `ui not implemented yet` (next tasks).
use crate::ir::{Abi, BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::os_windows::dword;
use crate::runtime::{bin, call, cmp, data, k, load, lp, panic_if};
use crate::x86::Cond;

const USER32: &str = "user32.dll";
/// Rodata symbol of the window class name; its presence marks a GUI program.
pub const CLASS_NAME: &str = "ui_class_name";
// window object fields
const HWND: i32 = 16;
const CLOSED: i32 = 24;
const CHILDREN: i32 = 32;
const WINDOW_SIZE: i64 = 40;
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
/// NONCLIENTMETRICSW (for the system message font, next task): its size and lfMessageFont's offset.
#[allow(dead_code)]
const NCM_SIZE: i64 = 504;
#[allow(dead_code)]
const NCM_MESSAGE_FONT: i32 = 408;

const GWLP_USERDATA: i64 = -21;
const WS_OVERLAPPEDWINDOW: i64 = 0x00cf_0000;
const WM_DESTROY: i64 = 0x2;
const WM_SIZE: i64 = 0x5;
const WM_QUIT: i64 = 0x12;
const WM_NCDESTROY: i64 = 0x82;

/// Functions of `crate::ui::RT` implemented here; the rest are stubs.
const DONE: &[&str] = &["rt_ui_window", "rt_ui_run", "rt_ui_close", "rt_ui_set_title", "rt_ui_alert"];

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
    f.push(CallImport(None, USER32, "AdjustWindowRectEx", vec![r, style, zero, zero]));
    let (left_top, right_bottom) = (load(&mut f, r, 0), load(&mut f, r, RECT_RIGHT));
    // only the low 32 bits of each difference count: the sizes are ints
    let width = bin(&mut f, BinOp::Sub, right_bottom, left_top);
    let (top, bottom) = (bin(&mut f, BinOp::Shr, left_top, c32), bin(&mut f, BinOp::Shr, right_bottom, c32));
    let height = bin(&mut f, BinOp::Sub, bottom, top);

    let t = call(&mut f, "ui_wstr", vec![title]);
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

/// rt_ui_run(win, loc): shows the window and runs the message loop until it is destroyed. The loop ends on the
/// closed flag as well as on WM_QUIT, which a message box may have taken (see ui_drop_quit). The MSG buffer is
/// per call: handlers re-enter the loop's callers (nested modal loops, run() itself).
fn rt_ui_run() -> Func {
    let mut f = FnBuilder::new("rt_ui_run", 2);
    let (win, loc) = (f.param(0), f.param(1));
    f.push(Call(None, "ui_check_open".into(), vec![win, loc]));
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
    let (hwnd, t) = (load(&mut f, win, HWND), call(&mut f, "ui_wstr", vec![s]));
    f.push(CallImport(None, USER32, "SetWindowTextW", vec![hwnd, t]));
    f.push(Call(None, "rt_mem_free".into(), vec![t]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_alert(msg, loc): an OK message box, modal to the window while it is open.
fn rt_ui_alert() -> Func {
    let mut f = FnBuilder::new("rt_ui_alert", 2);
    let msg = f.param(0);
    let (t, owner, zero) = (call(&mut f, "ui_wstr", vec![msg]), f.vreg(), k(&mut f, 0));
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
/// a modal loop that sees it ends at once, so the message box would vanish. `ui_quit_msg` is written, never read,
/// so re-entry through PeekMessageW cannot hurt.
fn ui_drop_quit() -> Func {
    let mut f = FnBuilder::new("ui_drop_quit", 0);
    let (buf, zero, quit, remove) = (data(&mut f, "ui_quit_msg"), k(&mut f, 0), k(&mut f, WM_QUIT), k(&mut f, 1)); // PM_REMOVE
    f.push(CallImport(None, USER32, "PeekMessageW", vec![buf, zero, quit, quit, remove]));
    f.push(Ret(None));
    f.finish()
}

/// ui_wstr(s) -> new NUL-terminated UTF-16 copy of s up to its first NUL (rt_mem_alloc block, caller frees);
/// empty when s is not valid UTF-8.
fn ui_wstr() -> Func {
    let mut f = FnBuilder::new("ui_wstr", 1);
    let s = f.param(0);
    let (len, one, c24) = (load(&mut f, s, 16), k(&mut f, 1), k(&mut f, 24));
    let n = bin(&mut f, BinOp::Add, len, one);
    let (c, src) = (call(&mut f, "rt_mem_alloc", vec![n]), bin(&mut f, BinOp::Add, s, c24));
    f.push(Call(None, "rt_memcpy".into(), vec![c, src, len])); // rt_mem_alloc zeroes: the NUL is there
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
    let (zero, title, icon) = (k(&mut f, 0), data(&mut f, "ui_panic_title"), k(&mut f, 0x10)); // MB_OK | MB_ICONERROR
    f.push(CallImport(None, USER32, "MessageBoxW", vec![zero, text, title, icon]));
    f.push(Ret(None));
    f.finish()
}

/// ui_layout(win): places the child widgets in the client area. shortcut: there are no widgets yet (next task).
fn ui_layout() -> Func {
    let mut f = FnBuilder::new("ui_layout", 1);
    f.push(Ret(None));
    f.finish()
}

/// The window procedure, called by Windows (Microsoft x64) as (hwnd, msg, wparam, lparam) -> LRESULT. Messages
/// sent during CreateWindowExW arrive before GWLP_USERDATA is set: no window object then.
fn ui_wndproc() -> Func {
    let mut f = FnBuilder::new("ui_wndproc", 4);
    let (hwnd, msg, wp, lp) = (f.param(0), f.param(1), f.param(2), f.param(3));
    let (size, destroy, ncdestroy, ret0, def) = (f.block(), f.block(), f.block(), f.block(), f.block());
    let (zero, one, idx) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, GWLP_USERDATA));
    let (panicking, live) = (data(&mut f, "ui_panicking"), f.block());
    let p = load(&mut f, panicking, 0);
    f.push(Branch(p, def, live));
    f.switch_to(live);
    let m = dword(&mut f, msg); // a UINT: rdx's upper half is undefined
    for (code, b) in [(WM_SIZE, size), (WM_DESTROY, destroy), (WM_NCDESTROY, ncdestroy)] {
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

    f.switch_to(destroy);
    f.push(CallImport(None, USER32, "PostQuitMessage", vec![zero]));
    f.push(Jump(ret0));

    // the last message: mark the object closed. shortcut: no callbacks to release until on_click/on_draw exist.
    f.switch_to(ncdestroy);
    let (win, mark) = (user(&mut f, "GetWindowLongPtrW", vec![hwnd, idx]), f.block());
    f.push(Branch(win, mark, def));
    f.switch_to(mark);
    f.push(Store(win, CLOSED, one));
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
        rt_ui_alert(), ui_drop_quit(), ui_wstr(), ui_panic_box(), ui_layout(), ui_wndproc()]);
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
    for (n, s) in [(CLASS_NAME, "RusterWindow"), ("ui_alert_title", "Ruster"), ("ui_panic_title", "Ruster panic")] {
        m.rodata.push((n.into(), wide(s)));
    }
    for (n, size) in [("ui_window_made", 8), ("ui_window", 8), ("ui_panicking", 8), ("ui_wndclass", WC_SIZE),
        ("ui_rect", RECT_SIZE), ("ui_quit_msg", MSG_SIZE)] {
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
