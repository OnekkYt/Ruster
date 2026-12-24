//! `ui` runtime for the Linux target, second part (milestone 9): boxes, labels, inputs, checkboxes, list boxes,
//! drop-downs, menus, timers, dialogs, mouse and keyboard, circles. The objects and the layout are described in
//! `ui_linux.rs`.
//! GTK emits "changed" and "toggled" for changes made by code too; the setters count up `ui_quiet` around such a call,
//! and `signal_cb` does nothing meanwhile (the signals come before the GTK function returns).
use crate::ir::{Abi, BinOp, FOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, bytes, call, cmp, count_loop, data, elem_at, k, load, lp, panic_if, ret_int_opt, str_new};
use crate::ui_linux::*;
use crate::x86::Cond;

pub(crate) const GDK: &str = "libgdk-3.so.0";

const GTK_SELECTION_BROWSE: i64 = 2;
const GTK_TREE_VIEW_COLUMN_FIXED: i64 = 2;
const GTK_DIALOG_MODAL: i64 = 1;
const GTK_DIALOG_DESTROY_WITH_PARENT: i64 = 2;
const GTK_MESSAGE_INFO: i64 = 0;
const GTK_MESSAGE_QUESTION: i64 = 2;
const GTK_BUTTONS_OK: i64 = 1;
const GTK_BUTTONS_YES_NO: i64 = 4;
const GTK_RESPONSE_ACCEPT: i64 = -3;
const GTK_RESPONSE_YES: i64 = -8;
const GTK_FILE_CHOOSER_ACTION_OPEN: i64 = 0;
const GTK_FILE_CHOOSER_ACTION_SAVE: i64 = 1;
pub(crate) const GTK_STYLE_PROVIDER_PRIORITY_APPLICATION: i64 = 600;
pub(crate) const PANGO_ELLIPSIZE_END: i64 = 3;
const G_TYPE_STRING: i64 = 16 << 2;
const G_PRIORITY_DEFAULT_IDLE: i64 = 200;
const G_PRIORITY_HIGH: i64 = -100;
const GDK_BUTTON_PRESS: i64 = 4;
const GDK_BUTTON_RELEASE: i64 = 7;
const GDK_CONTROL_MASK: i64 = 1 << 2;
const GDK_MOD1_MASK: i64 = 1 << 3; // Alt
const GDK_BUTTON1_MASK: i64 = 1 << 8;
/// GDK_BUTTON1_MOTION_MASK | GDK_BUTTON_PRESS_MASK | GDK_BUTTON_RELEASE_MASK
pub(crate) const CANVAS_EVENTS: i64 = 1 << 5 | 1 << 8 | 1 << 9;

/// Return, KP_Enter, ISO_Enter
const ENTER: [i64; 3] = [0xff0d, 0xff8d, 0xfe34];
/// `on_key` names of the keys that type no character: (name, key symbols). F1 to F12 follow each other from 0xffbe.
const KEYS: &[(&str, &[i64])] = &[
    ("Left", &[0xff51, 0xff96]), ("Up", &[0xff52, 0xff97]), ("Right", &[0xff53, 0xff98]), ("Down", &[0xff54, 0xff99]),
    ("PageUp", &[0xff55, 0xff9a]), ("PageDown", &[0xff56, 0xff9b]), ("End", &[0xff57, 0xff9c]), ("Home", &[0xff50, 0xff95]),
    ("Enter", &ENTER), ("Backspace", &[0xff08]), ("Delete", &[0xffff, 0xff9f]), ("Escape", &[0xff1b]),
];
const F1: i64 = 0xffbe;

/// A new function and its parameters.
pub(crate) fn func(name: &str, nparams: u32) -> (FnBuilder, Vec<V>) {
    let f = FnBuilder::new(name, nparams);
    let params = (0..nparams).map(|i| f.param(i)).collect();
    (f, params)
}

/// The same for one whose first parameter is a window or widget and whose last is `loc`: panics when the window is closed.
pub(crate) fn method(name: &str, nparams: u32) -> (FnBuilder, Vec<V>) {
    let (mut f, p) = func(name, nparams);
    f.push(Call(None, "ui_check_open".into(), vec![p[0], p[p.len() - 1]]));
    (f, p)
}

pub(crate) fn end(mut f: FnBuilder, r: Option<V>) -> Func {
    f.push(Ret(r));
    f.finish()
}

pub(crate) fn callback(f: FnBuilder, r: Option<V>) -> Func {
    let mut f = end(f, r);
    f.abi = Abi::SysV;
    f
}

fn add_quiet(f: &mut FnBuilder, step: i64) {
    let (quiet, step) = (data(f, "ui_quiet"), k(f, step));
    let n = load(f, quiet, 0);
    let n = bin(f, BinOp::Add, n, step);
    f.push(Store(quiet, 0, n));
}

/// Runs `body`, which changes a widget, with its signals ignored.
pub(crate) fn quietly(f: &mut FnBuilder, body: impl FnOnce(&mut FnBuilder)) {
    add_quiet(f, 1);
    body(f);
    add_quiet(f, -1);
}

/// Calls `body` with s as a C string and frees that afterwards.
pub(crate) fn with_cstr<R>(f: &mut FnBuilder, s: V, body: impl FnOnce(&mut FnBuilder, V) -> R) -> R {
    let c = call(f, "ui_utf8_cstr", vec![s]);
    let r = body(f, c);
    sysv_void(f, GLIB, "g_free", vec![c]);
    r
}

fn new_widget(f: &mut FnBuilder, parent: V, gw: V, outer: V, share: i64) -> V {
    let share = k(f, share);
    call(f, "ui_attach_widget", vec![parent, gw, outer, share])
}

/// rt_ui_row / rt_ui_column(parent, loc) -> box object. Packed but hidden: an empty box takes no space.
fn rt_ui_box(name: &str, orient: i64) -> Func {
    let (mut f, p) = method(name, 2);
    let orientation = k(&mut f, orient);
    let b = call(&mut f, "ui_box_new", vec![orientation]);
    let outer = load(&mut f, p[0], BOX);
    f.push(Call(None, "ui_pack".into(), vec![outer, b]));
    if orient == GTK_ORIENTATION_VERTICAL {
        let one = k(&mut f, 1);
        sysv_void(&mut f, GTK, "gtk_widget_set_hexpand", vec![b, one]);
    }
    let w = call(&mut f, "ui_new_widget", vec![b]);
    f.push(Store(w, BOX, b));
    end(f, Some(w))
}

fn rt_ui_label() -> Func {
    let (mut f, p) = method("rt_ui_label", 3);
    let gw = with_cstr(&mut f, p[1], |f, c| sysv(f, GTK, "gtk_label_new", vec![c]));
    let (left, dots) = (k(&mut f, 0), k(&mut f, PANGO_ELLIPSIZE_END)); // left: also the bits of 0.0f
    f.push(CallSysV(None, GTK, "gtk_label_set_xalign", vec![gw], vec![left]));
    sysv_void(&mut f, GTK, "gtk_label_set_ellipsize", vec![gw, dots]); // else a long line would widen the window
    let w = new_widget(&mut f, p[0], gw, gw, 0);
    f.push(Call(None, "ui_label_height".into(), vec![gw]));
    end(f, Some(w))
}

/// ui_label_height(gw): in a row, a label of one line is as high as the other one-line widgets, one of several lines has
/// its own height and does not stretch the others.
fn ui_label_height() -> Func {
    let (mut f, p) = func("ui_label_height", 1);
    let (gw, key, newline) = (p[0], data(&mut f, "ui_line"), k(&mut f, '\n' as i64));
    let (row, several, done) = (f.block(), f.block(), f.block());
    let b = sysv(&mut f, GTK, "gtk_widget_get_parent", vec![gw]);
    let sg = sysv(&mut f, GOBJECT, "g_object_get_data", vec![b, key]);
    f.push(Branch(sg, row, done));
    f.switch_to(row);
    sysv_void(&mut f, GTK, "gtk_size_group_add_widget", vec![sg, gw]); // does nothing when it is in it
    let text = sysv(&mut f, GTK, "gtk_label_get_text", vec![gw]);
    let found = sysv(&mut f, LIBC, "strchr", vec![text, newline]);
    f.push(Branch(found, several, done));
    f.switch_to(several);
    sysv_void(&mut f, GTK, "gtk_size_group_remove_widget", vec![sg, gw]);
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

fn rt_ui_label_set_text() -> Func {
    let (mut f, p) = method("rt_ui_label_set_text", 3);
    let gw = load(&mut f, p[0], GTK_WIDGET);
    with_cstr(&mut f, p[1], |f, c| sysv_void(f, GTK, "gtk_label_set_text", vec![gw, c]));
    f.push(Call(None, "ui_label_height".into(), vec![gw]));
    end(f, None)
}

fn rt_ui_input() -> Func {
    let (mut f, p) = method("rt_ui_input", 2);
    let gw = sysv(&mut f, GTK, "gtk_entry_new", vec![]);
    let (zero, few, prop, on) = (k(&mut f, 0), k(&mut f, 4), data(&mut f, "ui_prop_one_line"), k(&mut f, 1));
    sysv_void(&mut f, GTK, "gtk_entry_set_width_chars", vec![gw, few]); // may be narrower than GTK's usual 150 px
    sysv_void(&mut f, GOBJECT, "g_object_set", vec![gw, prop, on, zero]);
    let w = new_widget(&mut f, p[0], gw, gw, WIDE);
    f.push(Call(None, "ui_first_text".into(), vec![gw]));
    connect(&mut f, gw, "ui_sig_changed", "ui_on_click_cb", w);
    connect(&mut f, gw, "ui_sig_activate", "ui_second_cb", w);
    end(f, Some(w))
}

fn rt_ui_checkbox() -> Func {
    let (mut f, p) = method("rt_ui_checkbox", 3);
    let gw = with_cstr(&mut f, p[1], |f, c| sysv(f, GTK, "gtk_check_button_new_with_label", vec![c]));
    // Enter does nothing to a checkbox on Windows; GTK would take it for Space. It has the focus already.
    let (class, zero, nothing) = (load(&mut f, gw, 0), k(&mut f, 0), data(&mut f, "ui_sig_grab_focus"));
    let keys = sysv(&mut f, GTK, "gtk_binding_set_by_class", vec![class]);
    for sym in ENTER {
        let sym = k(&mut f, sym);
        sysv_void(&mut f, GTK, "gtk_binding_entry_add_signal", vec![keys, sym, zero, nothing, zero]);
    }
    let w = new_widget(&mut f, p[0], gw, gw, 0);
    connect(&mut f, gw, "ui_sig_toggled", "ui_on_click_cb", w);
    end(f, Some(w))
}

/// `name(w, loc) -> str`: the text GTK keeps for the widget.
fn text_getter(name: &str, sym: &'static str) -> Func {
    let (mut f, p) = method(name, 2);
    let gw = load(&mut f, p[0], GTK_WIDGET);
    let c = sysv(&mut f, GTK, sym, vec![gw]);
    let s = call(&mut f, "ui_str", vec![c]);
    end(f, Some(s))
}

fn rt_ui_button_set_text() -> Func {
    let (mut f, p) = method("rt_ui_button_set_text", 3);
    let gw = load(&mut f, p[0], GTK_WIDGET);
    with_cstr(&mut f, p[1], |f, c| sysv_void(f, GTK, "gtk_button_set_label", vec![gw, c]));
    f.push(Call(None, "ui_button_dots".into(), vec![gw]));
    end(f, None)
}

/// rt_ui_input_set_text(w, s, loc): the cursor goes to the end.
fn rt_ui_input_set_text() -> Func {
    let (mut f, p) = method("rt_ui_input_set_text", 3);
    let (gw, end_pos) = (load(&mut f, p[0], GTK_WIDGET), k(&mut f, -1));
    with_cstr(&mut f, p[1], |f, c| quietly(f, |f| sysv_void(f, GTK, "gtk_entry_set_text", vec![gw, c])));
    sysv_void(&mut f, GTK, "gtk_editable_set_position", vec![gw, end_pos]);
    end(f, None)
}

/// `name(w, b, loc)`: sym(gw, b).
fn bool_setter(name: &str, sym: &'static str) -> Func {
    let (mut f, p) = method(name, 3);
    let (gw, b) = (load(&mut f, p[0], GTK_WIDGET), p[1]);
    quietly(&mut f, |f| sysv_void(f, GTK, sym, vec![gw, b]));
    end(f, None)
}

fn rt_ui_checked() -> Func {
    let (mut f, p) = method("rt_ui_checked", 2);
    let gw = load(&mut f, p[0], GTK_WIDGET);
    let b = sysv(&mut f, GTK, "gtk_toggle_button_get_active", vec![gw]);
    let b = u32_mask(&mut f, b);
    end(f, Some(b))
}

/// rt_ui_listbox(parent, loc): a GtkTreeView with one text column in a scrolled window. All rows have one height, so
/// that GTK need not measure each of many thousands.
fn rt_ui_listbox() -> Func {
    let (mut f, p) = method("rt_ui_listbox", 2);
    let (zero, one, policy, shadow, browse, fixed, dots) = (
        k(&mut f, 0), k(&mut f, 1), k(&mut f, GTK_POLICY_AUTOMATIC), k(&mut f, GTK_SHADOW_IN), k(&mut f, GTK_SELECTION_BROWSE),
        k(&mut f, GTK_TREE_VIEW_COLUMN_FIXED), k(&mut f, PANGO_ELLIPSIZE_END),
    );
    let sw = sysv(&mut f, GTK, "gtk_scrolled_window_new", vec![zero, zero]);
    sysv_void(&mut f, GTK, "gtk_scrolled_window_set_policy", vec![sw, policy, policy]);
    sysv_void(&mut f, GTK, "gtk_scrolled_window_set_shadow_type", vec![sw, shadow]);
    let tv = sysv(&mut f, GTK, "gtk_tree_view_new", vec![]);
    let cell = sysv(&mut f, GTK, "gtk_cell_renderer_text_new", vec![]);
    let (title, attr, prop) = (data(&mut f, "ui_empty"), data(&mut f, "ui_prop_text"), data(&mut f, "ui_prop_ellipsize"));
    sysv_void(&mut f, GOBJECT, "g_object_set", vec![cell, prop, dots, zero]);
    let col = sysv(&mut f, GTK, "gtk_tree_view_column_new_with_attributes", vec![title, cell, attr, zero, zero]);
    sysv_void(&mut f, GTK, "gtk_tree_view_column_set_sizing", vec![col, fixed]);
    sysv_void(&mut f, GTK, "gtk_tree_view_append_column", vec![tv, col]);
    sysv_void(&mut f, GTK, "gtk_tree_view_set_fixed_height_mode", vec![tv, one]);
    sysv_void(&mut f, GTK, "gtk_tree_view_set_headers_visible", vec![tv, zero]);
    sysv_void(&mut f, GTK, "gtk_tree_view_set_enable_search", vec![tv, zero]); // its popup would take the keys from on_key
    let (class, space) = (load(&mut f, tv, 0), k(&mut f, ' ' as i64));
    let keys = sysv(&mut f, GTK, "gtk_binding_set_by_class", vec![class]);
    sysv_void(&mut f, GTK, "gtk_binding_entry_remove", vec![keys, space, zero]); // it would "open" the row like Enter
    let sel = sysv(&mut f, GTK, "gtk_tree_view_get_selection", vec![tv]);
    sysv_void(&mut f, GTK, "gtk_tree_selection_set_mode", vec![sel, browse]);
    sysv_void(&mut f, GTK, "gtk_container_add", vec![sw, tv]);
    let w = new_widget(&mut f, p[0], tv, sw, WIDE | HIGH);
    let none = k(&mut f, -1);
    f.push(Store(w, LAST_INDEX, none));
    connect(&mut f, sel, "ui_sig_changed", "ui_list_changed_cb", w);
    connect(&mut f, tv, "ui_sig_row_activated", "ui_row_activated_cb", w);
    end(f, Some(w))
}

/// ui_list_index(w) -> index of the selected row or -1.
fn ui_list_index() -> Func {
    let (mut f, p) = func("ui_list_index", 1);
    let (tv, size) = (load(&mut f, p[0], GTK_WIDGET), k(&mut f, 64));
    let sel = sysv(&mut f, GTK, "gtk_tree_view_get_selection", vec![tv]);
    let buf = call(&mut f, "rt_mem_alloc", vec![size]); // [0] GtkTreeModel*, [8] GtkTreeIter (32 bytes)
    let (eight, r, none, some, done) = (k(&mut f, 8), f.vreg(), k(&mut f, -1), f.block(), f.block());
    let iter = bin(&mut f, BinOp::Add, buf, eight);
    f.push(Copy(r, none));
    let any = sysv(&mut f, GTK, "gtk_tree_selection_get_selected", vec![sel, buf, iter]);
    let any = u32_mask(&mut f, any);
    f.push(Branch(any, some, done));
    f.switch_to(some);
    let model = load(&mut f, buf, 0);
    let path = sysv(&mut f, GTK, "gtk_tree_model_get_path", vec![model, iter]);
    let at = sysv(&mut f, GTK, "gtk_tree_path_get_indices", vec![path]);
    f.push(Load32(r, at, 0));
    sysv_void(&mut f, GTK, "gtk_tree_path_free", vec![path]);
    f.push(Jump(done));
    f.switch_to(done);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    end(f, Some(r))
}

/// ui_list_changed_cb(selection, w) (Abi::SysV): on_select, but only when the index is a new one, because GTK also
/// emits "changed" when nothing changed.
fn ui_list_changed_cb() -> Func {
    let (mut f, p) = func("ui_list_changed_cb", 2);
    let (w, open, run, done) = (p[1], f.block(), f.block(), f.block());
    let closed = load(&mut f, w, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let (i, last) = (call(&mut f, "ui_list_index", vec![w]), load(&mut f, w, LAST_INDEX));
    f.push(Store(w, LAST_INDEX, i));
    let new = cmp(&mut f, Cond::Ne, i, last);
    f.push(Branch(new, run, done));
    f.switch_to(run);
    f.push(Call(None, "ui_first_handler".into(), vec![w]));
    f.push(Jump(done));
    f.switch_to(done);
    callback(f, None)
}

/// ui_store(items) -> new GtkListStore with a text in column 0 of each row (GtkComboBoxText wants a second one). The
/// widgets get a whole new store because they do much work for each change of the one they show.
fn ui_store() -> Func {
    let (mut f, p) = func("ui_store", 1);
    let items = p[0];
    let (zero, two, text, append) = (k(&mut f, 0), k(&mut f, 2), k(&mut f, G_TYPE_STRING), k(&mut f, -1));
    let n = load(&mut f, items, 16);
    let store = sysv(&mut f, GTK, "gtk_list_store_new", vec![two, text, text]);
    count_loop(&mut f, n, 1, |f, i| {
        let a = elem_at(f, items, i);
        let s = load(f, a, 0);
        with_cstr(f, s, |f, c| sysv_void(f, GTK, "gtk_list_store_insert_with_values", vec![store, zero, append, zero, c, append]));
    });
    end(f, Some(store))
}

/// rt_ui_list_set_items(w, items, loc): the new rows, with nothing selected.
fn rt_ui_list_set_items() -> Func {
    let (mut f, p) = method("rt_ui_list_set_items", 3);
    let (w, zero, none) = (p[0], k(&mut f, 0), k(&mut f, -1));
    let (tv, store) = (load(&mut f, w, GTK_WIDGET), call(&mut f, "ui_store", vec![p[1]]));
    quietly(&mut f, |f| {
        sysv_void(f, GTK, "gtk_tree_view_set_model", vec![tv, store]);
        // With a cursor, though unselected, GTK does not select the first row when the list gets the focus.
        let path = sysv(f, GTK, "gtk_tree_path_new_first", vec![]);
        sysv_void(f, GTK, "gtk_tree_view_set_cursor", vec![tv, path, zero, zero]);
        sysv_void(f, GTK, "gtk_tree_path_free", vec![path]);
        let sel = sysv(f, GTK, "gtk_tree_view_get_selection", vec![tv]);
        sysv_void(f, GTK, "gtk_tree_selection_unselect_all", vec![sel]);
    });
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![store]);
    f.push(Store(w, LAST_INDEX, none));
    end(f, None)
}

fn rt_ui_list_selected() -> Func {
    let (mut f, p) = method("rt_ui_list_selected", 2);
    let (i, zero) = (call(&mut f, "ui_list_index", vec![p[0]]), k(&mut f, 0));
    let some = cmp(&mut f, Cond::Ge, i, zero);
    ret_int_opt(&mut f, i, some);
    f.finish()
}

/// Panics unless 0 <= i < number of rows of the GtkTreeModel* `model` (0 for none).
fn check_index(f: &mut FnBuilder, model: V, i: V, loc: V) {
    let (zero, n, count, done) = (k(f, 0), f.vreg(), f.block(), f.block());
    f.push(Copy(n, zero));
    f.push(Branch(model, count, done));
    f.switch_to(count);
    let rows = sysv(f, GTK, "gtk_tree_model_iter_n_children", vec![model, zero]);
    let rows = u32_mask(f, rows);
    f.push(Copy(n, rows));
    f.push(Jump(done));
    f.switch_to(done);
    let (neg, past) = (cmp(f, Cond::L, i, zero), cmp(f, Cond::Ge, i, n));
    let bad = bin(f, BinOp::Or, neg, past);
    panic_if(f, bad, "msg_bounds", loc);
}

fn rt_ui_list_select() -> Func {
    let (mut f, p) = method("rt_ui_list_select", 3);
    let (w, i, loc) = (p[0], p[1], p[2]);
    let (tv, zero, stop) = (load(&mut f, w, GTK_WIDGET), k(&mut f, 0), k(&mut f, -1));
    let model = sysv(&mut f, GTK, "gtk_tree_view_get_model", vec![tv]);
    check_index(&mut f, model, i, loc);
    let path = sysv(&mut f, GTK, "gtk_tree_path_new_from_indices", vec![i, stop]);
    quietly(&mut f, |f| {
        sysv_void(f, GTK, "gtk_tree_view_set_cursor", vec![tv, path, zero, zero]);
        // its last two arguments are floats (0 has the bits of 0.0f)
        f.push(CallSysV(None, GTK, "gtk_tree_view_scroll_to_cell", vec![tv, path, zero, zero], vec![zero, zero]));
    });
    sysv_void(&mut f, GTK, "gtk_tree_path_free", vec![path]);
    f.push(Store(w, LAST_INDEX, i));
    end(f, None)
}

fn rt_ui_dropdown() -> Func {
    let (mut f, p) = method("rt_ui_dropdown", 3);
    let gw = sysv(&mut f, GTK, "gtk_combo_box_text_new", vec![]);
    // Its items in a scrolling list instead of a menu, which needs seconds for thousands of them.
    let (css, all, prio) = (data(&mut f, "ui_css_list"), k(&mut f, -1), k(&mut f, GTK_STYLE_PROVIDER_PRIORITY_APPLICATION));
    let provider = sysv(&mut f, GTK, "gtk_css_provider_new", vec![]);
    let none = k(&mut f, 0);
    sysv_void(&mut f, GTK, "gtk_css_provider_load_from_data", vec![provider, css, all, none]);
    let style = sysv(&mut f, GTK, "gtk_widget_get_style_context", vec![gw]);
    sysv_void(&mut f, GTK, "gtk_style_context_add_provider", vec![style, provider, prio]);
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![provider]);
    // Its text may be cut: else the longest item would set the width of the window.
    let (zero, dots, prop) = (k(&mut f, 0), k(&mut f, PANGO_ELLIPSIZE_END), data(&mut f, "ui_prop_ellipsize"));
    let cells = sysv(&mut f, GTK, "gtk_cell_layout_get_cells", vec![gw]);
    let cell = load(&mut f, cells, 0);
    sysv_void(&mut f, GOBJECT, "g_object_set", vec![cell, prop, dots, zero]);
    sysv_void(&mut f, GLIB, "g_list_free", vec![cells]);
    let w = new_widget(&mut f, p[0], gw, gw, WIDE);
    f.push(Call(None, "rt_ui_drop_set_items".into(), vec![w, p[1], p[2]]));
    connect(&mut f, gw, "ui_sig_changed", "ui_on_click_cb", w);
    end(f, Some(w))
}

fn rt_ui_drop_set_items() -> Func {
    let (mut f, p) = method("rt_ui_drop_set_items", 3);
    let (gw, store, zero) = (load(&mut f, p[0], GTK_WIDGET), call(&mut f, "ui_store", vec![p[1]]), k(&mut f, 0));
    quietly(&mut f, |f| {
        sysv_void(f, GTK, "gtk_combo_box_set_model", vec![gw, store]);
        sysv_void(f, GTK, "gtk_combo_box_set_active", vec![gw, zero]); // nothing when there are no items
    });
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![store]);
    end(f, None)
}

fn rt_ui_drop_selected() -> Func {
    let (mut f, p) = method("rt_ui_drop_selected", 2);
    let gw = load(&mut f, p[0], GTK_WIDGET);
    let i = sysv(&mut f, GTK, "gtk_combo_box_get_active", vec![gw]);
    let (i, none) = (u32_mask(&mut f, i), k(&mut f, 0xffff_ffff)); // the int -1
    let some = cmp(&mut f, Cond::Ne, i, none);
    ret_int_opt(&mut f, i, some);
    f.finish()
}

fn rt_ui_drop_select() -> Func {
    let (mut f, p) = method("rt_ui_drop_select", 3);
    let (i, loc) = (p[1], p[2]);
    let gw = load(&mut f, p[0], GTK_WIDGET);
    let model = sysv(&mut f, GTK, "gtk_combo_box_get_model", vec![gw]);
    check_index(&mut f, model, i, loc);
    quietly(&mut f, |f| sysv_void(f, GTK, "gtk_combo_box_set_active", vec![gw, i]));
    end(f, None)
}

/// rt_ui_menu(win, title, loc) -> menu object holding the GtkMenu; the first one makes the menu bar.
fn rt_ui_menu() -> Func {
    let (mut f, p) = method("rt_ui_menu", 3);
    let win = p[0];
    let (bar, zero, make, have) = (f.vreg(), k(&mut f, 0), f.block(), f.block());
    f.push(Load(bar, win, MENU_BAR));
    f.push(Branch(bar, have, make));
    f.switch_to(make);
    let new = sysv(&mut f, GTK, "gtk_menu_bar_new", vec![]);
    let outer = load(&mut f, win, OUTER);
    sysv_void(&mut f, GTK, "gtk_box_pack_start", vec![outer, new, zero, zero, zero]);
    sysv_void(&mut f, GTK, "gtk_box_reorder_child", vec![outer, new, zero]);
    sysv_void(&mut f, GTK, "gtk_widget_show", vec![new]);
    f.push(Store(win, MENU_BAR, new));
    f.push(Copy(bar, new));
    f.push(Jump(have));
    f.switch_to(have);
    let item = with_cstr(&mut f, p[1], |f, c| sysv(f, GTK, "gtk_menu_item_new_with_label", vec![c]));
    let menu = sysv(&mut f, GTK, "gtk_menu_new", vec![]);
    let w = call(&mut f, "ui_new_widget", vec![menu]);
    sysv_void(&mut f, GTK, "gtk_menu_item_set_submenu", vec![item, menu]);
    sysv_void(&mut f, GTK, "gtk_menu_shell_append", vec![bar, item]);
    sysv_void(&mut f, GTK, "gtk_widget_show", vec![item]);
    end(f, Some(w))
}

/// rt_ui_menu_item(menu, label, cb, loc): cb moves into a widget object of its own.
fn rt_ui_menu_item() -> Func {
    let (mut f, p) = method("rt_ui_menu_item", 4);
    let menu = load(&mut f, p[0], GTK_WIDGET);
    let item = with_cstr(&mut f, p[1], |f, c| sysv(f, GTK, "gtk_menu_item_new_with_label", vec![c]));
    sysv_void(&mut f, GTK, "gtk_menu_shell_append", vec![menu, item]);
    sysv_void(&mut f, GTK, "gtk_widget_show", vec![item]);
    let w = call(&mut f, "ui_new_widget", vec![item]);
    f.push(Store(w, HANDLER, p[2]));
    connect(&mut f, item, "ui_sig_activate", "ui_on_click_cb", w);
    f.push(Call(None, "rt_dec".into(), vec![w])); // the window's children list keeps it
    end(f, None)
}

fn rt_ui_menu_separator() -> Func {
    let (mut f, p) = method("rt_ui_menu_separator", 2);
    let menu = load(&mut f, p[0], GTK_WIDGET);
    let line = sysv(&mut f, GTK, "gtk_separator_menu_item_new", vec![]);
    sysv_void(&mut f, GTK, "gtk_menu_shell_append", vec![menu, line]);
    sysv_void(&mut f, GTK, "gtk_widget_show", vec![line]);
    end(f, None)
}

/// rt_ui_every(win, ms, cb, loc): a timer object around the window's GtkWindow, stopped by `ui_on_destroy`.
fn rt_ui_every() -> Func {
    let (mut f, p) = method("rt_ui_every", 4);
    f.push(Call(None, "ui_timer_check".into(), vec![p[1], p[3]]));
    let gw = load(&mut f, p[0], GTK_WIDGET);
    let w = call(&mut f, "ui_new_widget", vec![gw]);
    f.push(Store(w, HANDLER, p[2]));
    f.push(Call(None, "ui_timer_start".into(), vec![w, p[1]]));
    end(f, Some(w))
}

/// ui_timer_check(ms, loc): panics if the interval is too short.
fn ui_timer_check() -> Func {
    let (mut f, p) = func("ui_timer_check", 2);
    let one = k(&mut f, 1);
    let bad = cmp(&mut f, Cond::L, p[0], one);
    panic_if(&mut f, bad, "msg_ui_timer", p[1]);
    end(f, None)
}

/// ui_timer_start(w, ms)
fn ui_timer_start() -> Func {
    let (mut f, p) = func("ui_timer_start", 2);
    let t = clamp(&mut f, p[1], 1, i32::MAX as i64);
    // Below the priority of drawing: a handler slower than its interval must not stop the window from painting.
    let (prio, cb, zero) = (k(&mut f, G_PRIORITY_DEFAULT_IDLE), f.vreg(), k(&mut f, 0));
    f.push(AddrFunc(cb, "ui_timer_cb".into()));
    let id = sysv(&mut f, GLIB, "g_timeout_add_full", vec![prio, t, cb, p[0], zero]);
    let id = u32_mask(&mut f, id);
    f.push(Store(p[0], SOURCE, id));
    end(f, None)
}

/// rt_ui_timer_stop(w, loc), rt_ui_timer_set_ms(w, ms, loc): nothing once the window is closed. A stopped timer has SOURCE 0.
fn rt_ui_timer_change(name: &str, stop: bool) -> Func {
    let (mut f, p) = func(name, if stop { 2 } else { 3 });
    let (w, zero, open, running, done) = (p[0], k(&mut f, 0), f.block(), f.block(), f.block());
    let closed = load(&mut f, w, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    if !stop { f.push(Call(None, "ui_timer_check".into(), vec![p[1], p[2]])); }
    let id = load(&mut f, w, SOURCE);
    f.push(Branch(id, running, done));
    f.switch_to(running);
    f.push(Store(w, SOURCE, zero));
    sysv_void(&mut f, GLIB, "g_source_remove", vec![id]); // also while its callback runs
    if stop {
        let cb = load(&mut f, w, HANDLER);
        f.push(Store(w, HANDLER, zero));
        f.push(Call(None, "rt_dec".into(), vec![cb]));
    } else {
        f.push(Call(None, "ui_timer_start".into(), vec![w, p[1]]));
    }
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

/// ui_timer_cb(w) -> TRUE (Abi::SysV). GLib does not run a source again while its callback runs, and plans the next
/// call from the start of this one, so calls never pile up. w may be gone after the handler.
fn ui_timer_cb() -> Func {
    let (mut f, p) = func("ui_timer_cb", 1);
    f.push(Call(None, "ui_first_handler".into(), vec![p[0]]));
    let one = k(&mut f, 1);
    callback(f, Some(one))
}

/// ui_text_changed_cb(buffer, w) (Abi::SysV): on_change of a text box runs from the main loop, before the next key:
/// GTK goes on with the buffer after this signal, so the handler may not change it here. Typing over a selection sends two.
fn ui_text_changed_cb() -> Func {
    let (mut f, p) = func("ui_text_changed_cb", 2);
    let (w, quiet) = (p[1], data(&mut f, "ui_quiet"));
    let (quiet, pending, plan, done) = (load(&mut f, quiet, 0), load(&mut f, w, SOURCE), f.block(), f.block());
    let (skip, closed) = (bin(&mut f, BinOp::Or, quiet, pending), load(&mut f, w, CLOSED));
    let skip = bin(&mut f, BinOp::Or, skip, closed);
    f.push(Branch(skip, done, plan));
    f.switch_to(plan);
    let (prio, cb, zero) = (k(&mut f, G_PRIORITY_HIGH), f.vreg(), k(&mut f, 0));
    f.push(AddrFunc(cb, "ui_text_idle_cb".into()));
    let id = sysv(&mut f, GLIB, "g_idle_add_full", vec![prio, cb, w, zero]);
    let id = u32_mask(&mut f, id);
    f.push(Store(w, SOURCE, id)); // ui_on_destroy removes it
    f.push(Jump(done));
    f.switch_to(done);
    callback(f, None)
}

/// ui_text_idle_cb(w) -> FALSE (Abi::SysV). w may be gone after the handler.
fn ui_text_idle_cb() -> Func {
    let (mut f, p) = func("ui_text_idle_cb", 1);
    let zero = k(&mut f, 0);
    f.push(Store(p[0], SOURCE, zero));
    f.push(Call(None, "ui_first_handler".into(), vec![p[0]]));
    callback(f, Some(zero))
}

/// ui_dialog_parent(loc) -> GtkWindow* of the open window or 0; starts GTK if nothing did.
fn ui_dialog_parent() -> Func {
    let (mut f, p) = func("ui_dialog_parent", 1);
    f.push(Call(None, "ui_gtk_init".into(), vec![p[0]]));
    let (r, has, own, done, cur) = (f.vreg(), f.block(), f.block(), f.block(), data(&mut f, "ui_window"));
    let win = load(&mut f, cur, 0);
    f.push(Copy(r, win));
    f.push(Branch(win, has, done));
    f.switch_to(has);
    let (closed, zero) = (load(&mut f, win, CLOSED), k(&mut f, 0));
    f.push(Copy(r, zero));
    f.push(Branch(closed, done, own));
    f.switch_to(own);
    f.push(Load(r, win, GTK_WIDGET));
    f.push(Jump(done));
    f.switch_to(done);
    end(f, Some(r))
}

/// ui_message(msg, type, buttons, options, loc) -> response (low 32 bits): a GtkMessageDialog, modal to the open window if any.
/// options: a list of more buttons, whose responses are 0, 1, ..., or 0.
fn ui_message() -> Func {
    let (mut f, p) = func("ui_message", 5);
    let parent = call(&mut f, "ui_dialog_parent", vec![p[4]]);
    let (flags, fmt, yes) = (k(&mut f, GTK_DIALOG_MODAL | GTK_DIALOG_DESTROY_WITH_PARENT), data(&mut f, "ui_fmt_s"), k(&mut f, GTK_RESPONSE_YES));
    let (kind, buttons) = (p[1], p[2]);
    let dlg = with_cstr(&mut f, p[0], |f, c| sysv(f, GTK, "gtk_message_dialog_new", vec![parent, flags, kind, buttons, fmt, c]));
    sysv_void(&mut f, GOBJECT, "g_object_ref", vec![dlg]); // a timer may close the window, and the dialog with it
    let (title, own, titled) = (data(&mut f, "ui_dialog_title"), f.block(), f.block());
    f.push(Branch(parent, own, titled));
    f.switch_to(own);
    f.push(CallSysV(Some(title), GTK, "gtk_window_get_title", vec![parent], vec![]));
    f.push(Jump(titled));
    f.switch_to(titled);
    sysv_void(&mut f, GTK, "gtk_window_set_title", vec![dlg, title]);
    sysv_void(&mut f, GTK, "gtk_dialog_set_default_response", vec![dlg, yes]); // nothing when it has no such button
    let (more, run, zero) = (f.block(), f.block(), k(&mut f, 0));
    f.push(Branch(p[3], more, run));
    f.switch_to(more);
    let n = load(&mut f, p[3], 16);
    count_loop(&mut f, n, 1, |f, i| {
        let at = elem_at(f, p[3], i);
        let s = load(f, at, 0);
        let button = with_cstr(f, s, |f, c| sysv(f, GTK, "gtk_dialog_add_button", vec![dlg, c, i]));
        sysv_void(f, GTK, "gtk_button_set_use_underline", vec![button, zero]); // else "a_b" would lose its line
    });
    sysv_void(&mut f, GTK, "gtk_dialog_set_default_response", vec![dlg, zero]);
    f.push(Jump(run));
    f.switch_to(run);
    let r = sysv(&mut f, GTK, "gtk_dialog_run", vec![dlg]);
    sysv_void(&mut f, GTK, "gtk_widget_destroy", vec![dlg]);
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![dlg]);
    let r = u32_mask(&mut f, r);
    end(f, Some(r))
}

fn rt_ui_message(name: &str, threaded: bool, kind: i64, buttons: i64) -> Func {
    let (mut f, p) = func(name, 2);
    let (msg, loc) = (p[0], p[1]);
    main_thread_only(&mut f, threaded, loc);
    let (kind, buttons, yes) = (k(&mut f, kind), k(&mut f, buttons), k(&mut f, GTK_RESPONSE_YES & 0xffff_ffff));
    let none = k(&mut f, 0);
    let r = call(&mut f, "ui_message", vec![msg, kind, buttons, none, loc]);
    let r = cmp(&mut f, Cond::E, r, yes);
    end(f, (name == "rt_ui_ask").then_some(r))
}

/// rt_ui_choose(msg, options, loc) -> `int?`
fn rt_ui_choose(threaded: bool) -> Func {
    let (mut f, p) = func("rt_ui_choose", 3);
    main_thread_only(&mut f, threaded, p[2]);
    let (n, zero, kind) = (load(&mut f, p[1], 16), k(&mut f, 0), k(&mut f, GTK_MESSAGE_QUESTION));
    let empty = cmp(&mut f, Cond::E, n, zero);
    panic_if(&mut f, empty, "msg_ui_choose", p[2]);
    let r = call(&mut f, "ui_message", vec![p[0], kind, zero, p[1], p[2]]); // zero: GTK_BUTTONS_NONE
    let some = cmp(&mut f, Cond::L, r, n); // GTK's own responses are negative: as 32 bits without a sign more than any index
    ret_int_opt(&mut f, r, some);
    f.finish()
}

/// rt_ui_open_file(loc), rt_ui_save_file(name, loc) -> `str?`, starting in the current folder.
fn rt_ui_file(name: &str, threaded: bool, save: bool) -> Func {
    let (mut f, p) = func(name, if save { 2 } else { 1 });
    let loc = p[save as usize];
    main_thread_only(&mut f, threaded, loc);
    let parent = call(&mut f, "ui_dialog_parent", vec![loc]);
    let (title, action, zero, one, here) = (
        data(&mut f, if save { "ui_save_title" } else { "ui_open_title" }),
        k(&mut f, if save { GTK_FILE_CHOOSER_ACTION_SAVE } else { GTK_FILE_CHOOSER_ACTION_OPEN }),
        k(&mut f, 0), k(&mut f, 1), data(&mut f, "ui_here"),
    );
    let dlg = sysv(&mut f, GTK, "gtk_file_chooser_native_new", vec![title, parent, action, zero, zero]); // default button names
    sysv_void(&mut f, GTK, "gtk_native_dialog_set_modal", vec![dlg, one]);
    sysv_void(&mut f, GTK, "gtk_file_chooser_set_current_folder", vec![dlg, here]);
    if save {
        sysv_void(&mut f, GTK, "gtk_file_chooser_set_do_overwrite_confirmation", vec![dlg, one]);
        with_cstr(&mut f, p[0], |f, c| sysv_void(f, GTK, "gtk_file_chooser_set_current_name", vec![dlg, c]));
    }
    let shown = data(&mut f, "ui_file_dialog"); // for ui_on_destroy: a timer may close the window meanwhile
    let before = load(&mut f, shown, 0);
    f.push(Store(shown, 0, dlg));
    let r = sysv(&mut f, GTK, "gtk_native_dialog_run", vec![dlg]);
    f.push(Store(shown, 0, before));
    let (path, accept, pick, out) = (f.vreg(), k(&mut f, GTK_RESPONSE_ACCEPT & 0xffff_ffff), f.block(), f.block());
    f.push(Copy(path, zero));
    let r = u32_mask(&mut f, r);
    let ok = cmp(&mut f, Cond::E, r, accept);
    f.push(Branch(ok, pick, out));
    f.switch_to(pick);
    f.push(CallSysV(Some(path), GTK, "gtk_file_chooser_get_filename", vec![dlg], vec![]));
    f.push(Jump(out));
    f.switch_to(out);
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![dlg]);
    let (some, none) = (f.block(), f.block());
    f.push(Branch(path, some, none)); // null too for a place that is not a file on this computer
    f.switch_to(none);
    let nv = data(&mut f, "opt_none");
    f.push(Ret(Some(nv)));
    f.switch_to(some);
    let s = call(&mut f, "ui_str", vec![path]);
    sysv_void(&mut f, GLIB, "g_free", vec![path]);
    let r = crate::fs::result(&mut f, 1, s);
    end(f, Some(r))
}

/// What a mouse handler of a canvas waits for.
#[derive(Clone, Copy, PartialEq)]
enum Mouse { Press, Drag, Release }

/// ui_press_cb / ui_drag_cb / ui_release_cb(gw, event, cv) -> FALSE (Abi::SysV): calls the closure in `slot` with the mouse
/// position when the left button goes down (once for a double click), when the mouse moves with it down, or when it goes
/// up again: GTK sends that to the widget where it went down. A click takes the keyboard from the widget that had it.
fn ui_mouse_cb(name: &str, slot: i32, what: Mouse) -> Func {
    let (mut f, p) = func(name, 3);
    let (ev, cv) = (p[1], p[2]);
    let (zero, size, eight) = (k(&mut f, 0), k(&mut f, 16), k(&mut f, 8));
    let (open, ours, run, done) = (f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, cv, CLOSED);
    f.push(Branch(closed, done, open));
    f.switch_to(open);
    let x_at = call(&mut f, "rt_mem_alloc", vec![size]);
    let y_at = bin(&mut f, BinOp::Add, x_at, eight);
    let free = f.block();
    f.push(Store(x_at, 0, zero));
    let ours_now = if what != Mouse::Drag {
        let (want, left) = (k(&mut f, if what == Mouse::Press { GDK_BUTTON_PRESS } else { GDK_BUTTON_RELEASE }), k(&mut f, 1));
        let kind = sysv(&mut f, GDK, "gdk_event_get_event_type", vec![ev]);
        let kind = u32_mask(&mut f, kind);
        let single = cmp(&mut f, Cond::E, kind, want);
        sysv_void(&mut f, GDK, "gdk_event_get_button", vec![ev, x_at]);
        let button = load(&mut f, x_at, 0);
        let is_left = cmp(&mut f, Cond::E, button, left);
        bin(&mut f, BinOp::And, single, is_left)
    } else {
        let held = k(&mut f, GDK_BUTTON1_MASK);
        sysv_void(&mut f, GDK, "gdk_event_get_state", vec![ev, x_at]);
        let state = load(&mut f, x_at, 0);
        bin(&mut f, BinOp::And, state, held)
    };
    f.push(Branch(ours_now, ours, free));
    f.switch_to(free);
    f.push(Call(None, "rt_mem_free".into(), vec![x_at]));
    f.push(Jump(done));

    f.switch_to(ours);
    sysv_void(&mut f, GDK, "gdk_event_get_coords", vec![ev, x_at, y_at]);
    // Round down, also left of and above the canvas, where FToInt alone would round towards 0.
    let (shift, shift_f, far) = (k(&mut f, 1 << 20), f64_k(&mut f, (1 << 20) as f64), f.block());
    let [x, y] = [0, 8].map(|off| {
        let (v, i) = (load(&mut f, x_at, off), f.vreg());
        let v = fbin(&mut f, FOp::Add, v, shift_f);
        f.push(FToInt(i, v, far));
        bin(&mut f, BinOp::Sub, i, shift)
    });
    f.push(Call(None, "rt_mem_free".into(), vec![x_at]));
    if what == Mouse::Press {
        let top = sysv(&mut f, GTK, "gtk_widget_get_toplevel", vec![p[0]]);
        sysv_void(&mut f, GTK, "gtk_window_set_focus", vec![top, zero]);
    }
    let cb = load(&mut f, cv, slot);
    f.push(Branch(cb, run, done));
    f.switch_to(far);
    f.push(Trap); // no screen is that large
    f.switch_to(run);
    run_handler(&mut f, cb, &[x, y]);
    f.push(Jump(done));
    f.switch_to(done);
    callback(f, Some(zero))
}

/// rt_ui_circle / rt_ui_fill_circle(cv, x, y, r, loc): from x-r to x+r inclusive; nothing when r < 1.
fn rt_ui_circle(name: &str, fill: bool) -> Func {
    let (mut f, p) = func(name, 5);
    let (r, one, draw, done) = (p[3], k(&mut f, 1), f.block(), f.block());
    let cr = call(&mut f, "ui_canvas_cr", vec![p[0], p[4]]);
    let ok = cmp(&mut f, Cond::Ge, r, one);
    f.push(Branch(ok, draw, done));
    f.switch_to(draw);
    let (half, from, to) = (f64_k(&mut f, 0.5), f64_k(&mut f, 0.0), f64_k(&mut f, std::f64::consts::TAU));
    let [x, y, r] = [p[1], p[2], r].map(|v| int_to_f(&mut f, v));
    let (x, y) = (fbin(&mut f, FOp::Add, x, half), fbin(&mut f, FOp::Add, y, half));
    let r = if fill { fbin(&mut f, FOp::Add, r, half) } else { r };
    cairo_void(&mut f, "cairo_new_path", vec![cr], vec![]); // text() leaves a point that would be joined to the circle
    cairo_void(&mut f, "cairo_arc", vec![cr], vec![x, y, r, from, to]);
    cairo_void(&mut f, "cairo_close_path", vec![cr], vec![]); // a thick line would show where its ends meet
    cairo_void(&mut f, if fill { "cairo_fill" } else { "cairo_stroke" }, vec![cr], vec![]);
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

/// rt_ui_on_key(win, cb, loc): sees every key press before the widget that has the focus.
fn rt_ui_on_key() -> Func {
    let (mut f, p) = method("rt_ui_on_key", 3);
    let (win, first, set) = (p[0], f.block(), f.block());
    let old = load(&mut f, win, ON_KEY);
    f.push(Branch(old, set, first));
    f.switch_to(first);
    let gw = load(&mut f, win, GTK_WIDGET);
    connect(&mut f, gw, "ui_sig_key", "ui_key_cb", win);
    f.push(Jump(set));
    f.switch_to(set);
    f.push(Store(win, ON_KEY, p[1]));
    f.push(Call(None, "rt_dec".into(), vec![old]));
    end(f, None)
}

/// ui_key_name(keyval, ctrl) -> immortal name of a key that types no character, else an owned one-character string,
/// else 0. A letter with Ctrl is an upper case one.
fn ui_key_name() -> Func {
    let (mut f, p) = func("ui_key_name", 2);
    let (key, ctrl, zero) = (p[0], p[1], k(&mut f, 0));
    let f_keys: Vec<(String, Vec<i64>)> = (0..12).map(|i| (format!("F{}", i + 1), vec![F1 + i])).collect();
    for (name, syms) in KEYS.iter().map(|(n, s)| (n.to_string(), s.to_vec())).chain(f_keys) {
        let (hit, next) = (f.block(), f.block());
        for s in syms {
            let (s, other) = (k(&mut f, s), f.block());
            let same = cmp(&mut f, Cond::E, key, s);
            f.push(Branch(same, hit, other));
            f.switch_to(other);
        }
        f.push(Jump(next));
        f.switch_to(hit);
        let n = data(&mut f, &format!("ui_key_{name}"));
        f.push(Ret(Some(n)));
        f.switch_to(next);
    }
    let (sym, upper, conv) = (f.vreg(), f.block(), f.block());
    f.push(Copy(sym, key));
    f.push(Branch(ctrl, upper, conv));
    f.switch_to(upper);
    let up = sysv(&mut f, GDK, "gdk_keyval_to_upper", vec![key]);
    let up = u32_mask(&mut f, up);
    f.push(Copy(sym, up));
    f.push(Jump(conv));
    f.switch_to(conv);
    let c = sysv(&mut f, GDK, "gdk_keyval_to_unicode", vec![sym]);
    let c = u32_mask(&mut f, c);
    let (first, del, char, none) = (k(&mut f, 32), k(&mut f, 127), f.block(), f.block());
    let (low, is_del) = (cmp(&mut f, Cond::L, c, first), cmp(&mut f, Cond::E, c, del));
    let control = bin(&mut f, BinOp::Or, low, is_del); // Tab, or a key like Shift that types nothing
    f.push(Branch(control, none, char));
    f.switch_to(none);
    f.push(Ret(Some(zero)));
    f.switch_to(char);
    let six = k(&mut f, 6);
    let s = str_new(&mut f, six); // the most g_unichar_to_utf8 writes
    let at = bytes(&mut f, s);
    let n = sysv(&mut f, GLIB, "g_unichar_to_utf8", vec![c, at]);
    let n = u32_mask(&mut f, n);
    f.push(Store(s, 16, n));
    end(f, Some(s))
}

/// ui_key_cb(gw, event, win) -> TRUE to keep the key from the window's widgets (Abi::SysV): calls on_key.
fn ui_key_cb() -> Func {
    let (mut f, p) = func("ui_key_cb", 3);
    let (gw, ev, win) = (p[0], p[1], p[2]);
    let (zero, one, size, four) = (k(&mut f, 0), k(&mut f, 1), k(&mut f, 8), k(&mut f, 4));
    let (open, no_alt, pass, taken) = (f.block(), f.block(), f.block(), f.block());
    let closed = load(&mut f, win, CLOSED);
    f.push(Branch(closed, pass, open));
    f.switch_to(pass);
    f.push(Ret(Some(zero)));
    f.switch_to(taken);
    f.push(Ret(Some(one)));

    f.switch_to(open);
    let buf = call(&mut f, "rt_mem_alloc", vec![size]);
    f.push(Store(buf, 0, zero));
    let state_at = bin(&mut f, BinOp::Add, buf, four);
    sysv_void(&mut f, GDK, "gdk_event_get_keyval", vec![ev, buf]);
    sysv_void(&mut f, GDK, "gdk_event_get_state", vec![ev, state_at]);
    let (key, state) = (f.vreg(), f.vreg());
    f.push(Load32(key, buf, 0));
    f.push(Load32(state, buf, 4));
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    let (alt, ctrl) = (k(&mut f, GDK_MOD1_MASK), k(&mut f, GDK_CONTROL_MASK));
    let alt = bin(&mut f, BinOp::And, state, alt);
    f.push(Branch(alt, pass, no_alt)); // Alt+key is for the menus and the window manager
    f.switch_to(no_alt);
    let ctrl = bin(&mut f, BinOp::And, state, ctrl);

    // What has the focus: the exact type decides, so the button inside a drop-down is not a button here.
    let (kind, typed, known) = (f.vreg(), f.block(), f.block());
    f.push(Copy(kind, zero));
    let focus = sysv(&mut f, GTK, "gtk_window_get_focus", vec![gw]);
    f.push(Branch(focus, typed, known));
    f.switch_to(typed);
    let class = load(&mut f, focus, 0);
    f.push(Load(kind, class, 0));
    f.push(Jump(known));
    f.switch_to(known);
    let is = |f: &mut FnBuilder, sym| {
        let t = sysv(f, GTK, sym, vec![]);
        cmp(f, Cond::E, kind, t)
    };
    let one_of = |f: &mut FnBuilder, syms: &[i64]| {
        let r = k(f, 0);
        syms.iter().fold(r, |r, &s| {
            let s = k(f, s);
            let same = cmp(f, Cond::E, key, s);
            bin(f, BinOp::Or, r, same)
        })
    };
    let button = is(&mut f, "gtk_button_get_type");
    let (view, entry) = (is(&mut f, "gtk_text_view_get_type"), is(&mut f, "gtk_entry_get_type"));
    let text = bin(&mut f, BinOp::Or, view, entry);

    // Enter and Space press a button; a text widget gets all but Escape, F1 to F12 and what is typed
    // with Ctrl, except copying, pasting, cutting, selecting all and undoing.
    let (not_press, in_text, plain, name_it) = (f.block(), f.block(), f.block(), f.block());
    let press = one_of(&mut f, &[0xff0d, 0xff8d, 0xfe34, 0x20, 0xff80]);
    let press = bin(&mut f, BinOp::And, press, button);
    f.push(Branch(press, pass, not_press));
    f.switch_to(not_press);
    f.push(Branch(text, in_text, name_it));
    f.switch_to(in_text);
    let (f1, f12) = (k(&mut f, F1), k(&mut f, F1 + 11));
    let (from, to, esc) = (cmp(&mut f, Cond::Ge, key, f1), cmp(&mut f, Cond::Le, key, f12), one_of(&mut f, &[0xff1b]));
    let f_key = bin(&mut f, BinOp::And, from, to);
    let special = bin(&mut f, BinOp::Or, f_key, esc);
    f.push(Branch(special, name_it, plain));
    f.switch_to(plain);
    let with_ctrl = f.block();
    f.push(Branch(ctrl, with_ctrl, pass));
    f.switch_to(with_ctrl);
    let edits: Vec<i64> = b"cvxazCVXAZ".iter().map(|&c| c as i64).collect();
    let edit = one_of(&mut f, &edits);
    f.push(Branch(edit, pass, name_it));

    f.switch_to(name_it);
    let (name, prefix, go) = (f.vreg(), f.block(), f.block());
    let n = call(&mut f, "ui_key_name", vec![key, ctrl]);
    f.push(Copy(name, n));
    let has = f.block();
    f.push(Branch(name, has, pass));
    f.switch_to(has);
    f.push(Branch(ctrl, prefix, go));
    f.switch_to(prefix);
    let pre = data(&mut f, "ui_key_Ctrl+");
    let full = call(&mut f, "rt_str_concat", vec![pre, n]);
    f.push(Call(None, "rt_dec".into(), vec![n]));
    f.push(Copy(name, full));
    f.push(Jump(go));
    f.switch_to(go);
    f.push(Call(None, "rt_inc".into(), vec![win]));
    let cb = load(&mut f, win, ON_KEY); // set: this signal handler is connected with the first one
    run_handler(&mut f, cb, &[name]);
    let closed = load(&mut f, win, CLOSED);
    let focus_now = sysv(&mut f, GTK, "gtk_window_get_focus", vec![gw]);
    let moved = cmp(&mut f, Cond::Ne, focus, focus_now); // by focus(): the widget must not get the key that did it
    f.push(Call(None, "rt_dec".into(), vec![win]));

    // An arrow must not move the focus from button to button, or into a text box, in a program that uses arrows.
    let arrow = one_of(&mut f, &[0xff51, 0xff52, 0xff53, 0xff54, 0xff96, 0xff97, 0xff98, 0xff99]);
    let (check, nothing) = (is(&mut f, "gtk_check_button_get_type"), cmp(&mut f, Cond::E, kind, zero));
    let idle = bin(&mut f, BinOp::Or, button, check);
    let idle = bin(&mut f, BinOp::Or, idle, nothing);
    let arrow = bin(&mut f, BinOp::And, arrow, idle);
    let f10 = one_of(&mut f, &[F1 + 9]); // else it would open the menu too
    let keep = bin(&mut f, BinOp::Or, closed, arrow);
    let keep = bin(&mut f, BinOp::Or, keep, f10);
    let keep = bin(&mut f, BinOp::Or, keep, moved);
    f.push(Branch(keep, taken, pass)); // the last instruction: after it a Ret would run instead of `taken`
    let mut f = f.finish();
    f.abi = Abi::SysV;
    f
}

pub(crate) fn add_widgets(m: &mut Module, threaded: bool) {
    let mut first_handler = signal_cb("ui_first_handler", 1, HANDLER); // the same for calls from the runtime
    first_handler.abi = Abi::Internal;
    m.funcs.extend([
        first_handler, signal_cb("ui_second_cb", 2, HANDLER2), signal_cb("ui_row_activated_cb", 4, HANDLER2),
        rt_ui_box("rt_ui_row", GTK_ORIENTATION_HORIZONTAL), rt_ui_box("rt_ui_column", GTK_ORIENTATION_VERTICAL),
        rt_ui_label(), text_getter("rt_ui_label_text", "gtk_label_get_text"), ui_label_height(), rt_ui_label_set_text(),
        rt_ui_input(), text_getter("rt_ui_input_text", "gtk_entry_get_text"), rt_ui_input_set_text(),
        set_handler("rt_ui_input_on_change", HANDLER), set_handler("rt_ui_textbox_on_change", HANDLER), set_handler("rt_ui_input_on_enter", HANDLER2),
        rt_ui_checkbox(), rt_ui_checked(), bool_setter("rt_ui_set_checked", "gtk_toggle_button_set_active"),
        set_handler("rt_ui_check_on_change", HANDLER),
        rt_ui_button_set_text(), bool_setter("rt_ui_set_enabled", "gtk_widget_set_sensitive"),
        rt_ui_listbox(), ui_list_index(), ui_list_changed_cb(), ui_store(), rt_ui_list_set_items(), rt_ui_list_selected(), rt_ui_list_select(),
        set_handler("rt_ui_list_on_select", HANDLER), set_handler("rt_ui_list_on_open", HANDLER2),
        rt_ui_dropdown(), rt_ui_drop_set_items(), rt_ui_drop_selected(), rt_ui_drop_select(),
        set_handler("rt_ui_drop_on_select", HANDLER),
        rt_ui_menu(), rt_ui_menu_item(), rt_ui_menu_separator(), rt_ui_every(), ui_timer_check(), ui_timer_start(), ui_timer_cb(),
        rt_ui_timer_change("rt_ui_timer_stop", true), rt_ui_timer_change("rt_ui_timer_set_ms", false), ui_text_changed_cb(), ui_text_idle_cb(),
        ui_dialog_parent(), ui_message(),
        rt_ui_message("rt_ui_alert", threaded, GTK_MESSAGE_INFO, GTK_BUTTONS_OK),
        rt_ui_message("rt_ui_ask", threaded, GTK_MESSAGE_QUESTION, GTK_BUTTONS_YES_NO),
        rt_ui_choose(threaded), rt_ui_file("rt_ui_open_file", threaded, false), rt_ui_file("rt_ui_save_file", threaded, true),
        set_handler("rt_ui_canvas_on_click", HANDLER2),
        set_handler("rt_ui_on_drag", HANDLER3),
        set_handler("rt_ui_on_release", HANDLER4),
        ui_mouse_cb("ui_press_cb", HANDLER2, Mouse::Press), ui_mouse_cb("ui_drag_cb", HANDLER3, Mouse::Drag), ui_mouse_cb("ui_release_cb", HANDLER4, Mouse::Release),
        rt_ui_circle("rt_ui_circle", false), rt_ui_circle("rt_ui_fill_circle", true),
        rt_ui_on_key(), ui_key_name(), ui_key_cb(), set_handler("rt_ui_on_close", ON_CLOSE),
    ]);
    m.rodata.push(("msg_ui_timer".into(), lp(b"timer needs at least 1 ms")));
    m.rodata.push(("msg_ui_choose".into(), lp(b"choose needs at least one option")));
    for (n, s) in [
        ("ui_dialog_title", &b"Ruster\0"[..]), ("ui_open_title", b"Open\0"), ("ui_save_title", b"Save\0"), ("ui_here", b".\0"),
        ("ui_fmt_s", b"%s\0"), ("ui_empty", b"\0"), ("ui_css_list", b"* { -GtkComboBox-appears-as-list: 1; }\0"), ("ui_prop_text", b"text\0"), ("ui_prop_ellipsize", b"ellipsize\0"),
        ("ui_prop_one_line", b"truncate-multiline\0"), ("ui_sig_changed", b"changed\0"), ("ui_sig_activate", b"activate\0"),
        ("ui_sig_toggled", b"toggled\0"), ("ui_sig_row_activated", b"row-activated\0"), ("ui_sig_press", b"button-press-event\0"),
        ("ui_sig_motion", b"motion-notify-event\0"), ("ui_sig_key", b"key-press-event\0"), ("ui_sig_delete", b"delete-event\0"), ("ui_sig_grab_focus", b"grab-focus\0"),
    ] {
        m.rodata.push((n.into(), s.to_vec()));
    }
    let names = KEYS.iter().map(|(n, _)| n.to_string()).chain((1..=12).map(|i| format!("F{i}"))).chain(["Ctrl+".into()]);
    for n in names {
        let immortal = [(-1i64).to_le_bytes(), [0; 8]].concat(); // the header of a string that is never freed
        m.rodata.push((format!("ui_key_{n}"), [immortal, lp(n.as_bytes())].concat()));
    }
}
