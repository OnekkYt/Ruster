//! `ui` runtime for the Linux target, third part (milestone 10): set_width, text sizes, line widths, looks of labels.
//! The objects and the layout are described in `ui_linux.rs`.
//! set_width: GTK knows only a smallest width, and asks each widget for it through its class. So a widget with a width of
//! its own gets a copy of its class whose two functions for the width answer with that, the data "ui_width" of the
//! widget (`ui_width_cb`). The columns around it get one too, which answers 1: their children may be wider than they are,
//! and then the window cuts them off instead of growing.
use crate::ir::{BinOp, FnBuilder, Func, Inst::*, Module, V};
use crate::runtime::{bin, call, cmp, data, k, load};
use crate::ui_linux::*;
use crate::ui_linux_widgets::*;
use crate::x86::Cond;

/// GtkWidgetClass (GTK 3): get_preferred_width_for_height, get_preferred_width
const CLASS_WIDTH_FOR_HEIGHT: i32 = 312;
const CLASS_WIDTH: i32 = 320;
const TYPE_QUERY_SIZE: i64 = 24; // GTypeQuery: [16] class_size (32 bits)
const MAX_WIDTH: i64 = 32767; // of a window in X11
const MAX_SIZE: i64 = 1000; // of a text or line

/// The two class functions `name(gw, [height,] min*, natural*)` (Abi::SysV): both are the data "ui_width", or 1.
fn ui_width_cb(name: &str, nparams: u32) -> Func {
    let (mut f, p) = func(name, nparams);
    let (key, one, set, done) = (data(&mut f, "ui_width"), k(&mut f, 1), f.block(), f.block());
    let w = sysv(&mut f, GOBJECT, "g_object_get_data", vec![p[0], key]);
    f.push(Branch(w, done, set));
    f.switch_to(set);
    f.push(Copy(w, one));
    f.push(Jump(done));
    f.switch_to(done);
    for at in &p[p.len() - 2..] { f.push(Store32(*at, 0, w)); }
    callback(f, None)
}

/// ui_own_class(gw): gives gw its own class with the functions above, until it is destroyed: GObject only frees what has the real one.
fn ui_own_class() -> Func {
    let (mut f, p) = func("ui_own_class", 1);
    let (gw, class, cb) = (p[0], load(&mut f, p[0], 0), f.vreg());
    f.push(AddrFunc(cb, "ui_width_cb".into()));
    let (now, make, done) = (load(&mut f, class, CLASS_WIDTH), f.block(), f.block());
    let has = cmp(&mut f, Cond::E, now, cb);
    f.push(Branch(has, done, make));
    f.switch_to(make);
    let (ty, size) = (load(&mut f, class, 0), k(&mut f, TYPE_QUERY_SIZE));
    let query = call(&mut f, "rt_mem_alloc", vec![size]);
    sysv_void(&mut f, GOBJECT, "g_type_query", vec![ty, query]);
    let (size, for_height, zero) = (f.vreg(), f.vreg(), k(&mut f, 0));
    f.push(Load32(size, query, 16));
    f.push(Call(None, "rt_mem_free".into(), vec![query]));
    let own = sysv(&mut f, GLIB, "g_memdup", vec![class, size]);
    f.push(AddrFunc(for_height, "ui_width_for_height_cb".into()));
    f.push(Store(own, CLASS_WIDTH, cb));
    f.push(Store(own, CLASS_WIDTH_FOR_HEIGHT, for_height));
    f.push(Store(gw, 0, own));
    connect(&mut f, gw, "ui_sig_destroy", "ui_real_class_cb", zero);
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

/// ui_real_class_cb(gw, 0) (Abi::SysV) on "destroy", which may come twice.
fn ui_real_class_cb() -> Func {
    let (mut f, p) = func("ui_real_class_cb", 2);
    f.push(Call(None, "ui_real_class".into(), vec![p[0]]));
    callback(f, None)
}

/// ui_real_class(gw): gives gw back the class of its type.
fn ui_real_class() -> Func {
    let (mut f, p) = func("ui_real_class", 1);
    let (gw, class, own, done) = (p[0], load(&mut f, p[0], 0), f.block(), f.block());
    let ty = load(&mut f, class, 0);
    let real = sysv(&mut f, GOBJECT, "g_type_class_peek", vec![ty]);
    let same = cmp(&mut f, Cond::E, class, real);
    f.push(Branch(same, done, own));
    f.switch_to(own);
    f.push(Store(gw, 0, real));
    sysv_void(&mut f, GLIB, "g_free", vec![class]);
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

/// ui_share_again(gw, row): whether gw shares the free width of the row may have changed.
fn ui_share_again() -> Func {
    let (mut f, p) = func("ui_share_again", 2);
    let (gw, b, zero, key) = (p[0], p[1], k(&mut f, 0), data(&mut f, "ui_share"));
    let group = sysv(&mut f, GOBJECT, "g_object_get_data", vec![b, key]);
    let shares = sysv(&mut f, GTK, "gtk_widget_compute_expand", vec![gw, zero]); // GTK_ORIENTATION_HORIZONTAL
    let shares = u32_mask(&mut f, shares);
    let (add, other, remove, done) = (f.block(), f.block(), f.block(), f.block());
    f.push(Branch(shares, add, other));
    f.switch_to(add);
    sysv_void(&mut f, GTK, "gtk_size_group_add_widget", vec![group, gw]); // does nothing when it is in it
    f.push(Jump(done));
    f.switch_to(other);
    let all = sysv(&mut f, GTK, "gtk_size_group_get_widgets", vec![group]);
    let there = sysv(&mut f, GLIB, "g_slist_find", vec![all, gw]);
    f.push(Branch(there, remove, done));
    f.switch_to(remove);
    sysv_void(&mut f, GTK, "gtk_size_group_remove_widget", vec![group, gw]);
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

/// ui_button_dots(btn): the text of a button with a width ends in "..." when it does not fit. GTK makes a new label for each text.
fn ui_button_dots() -> Func {
    let (mut f, p) = func("ui_button_dots", 1);
    let (key, mode, dots, done) = (data(&mut f, "ui_width"), f.vreg(), f.block(), f.block());
    let w = sysv(&mut f, GOBJECT, "g_object_get_data", vec![p[0], key]);
    let (zero, at_end) = (k(&mut f, 0), k(&mut f, PANGO_ELLIPSIZE_END));
    f.push(Copy(mode, zero));
    f.push(Branch(w, dots, done));
    f.switch_to(dots);
    f.push(Copy(mode, at_end));
    f.push(Jump(done));
    f.switch_to(done);
    let label = sysv(&mut f, GTK, "gtk_bin_get_child", vec![p[0]]);
    sysv_void(&mut f, GTK, "gtk_label_set_ellipsize", vec![label, mode]);
    end(f, None)
}

/// 1 when gw is exactly a widget of the type that `type_of` gives.
fn is(f: &mut FnBuilder, gw: V, type_of: &'static str) -> V {
    let class = load(f, gw, 0);
    let (ty, want) = (load(f, class, 0), sysv(f, GTK, type_of, vec![]));
    cmp(f, Cond::E, ty, want)
}

fn is_vertical(f: &mut FnBuilder, b: V) -> V {
    let v = sysv(f, GTK, "gtk_orientable_get_orientation", vec![b]);
    u32_mask(f, v)
}

/// Runs `body` if c is not 0.
fn when(f: &mut FnBuilder, c: V, body: impl FnOnce(&mut FnBuilder)) {
    let (yes, done) = (f.block(), f.block());
    f.push(Branch(c, yes, done));
    f.switch_to(yes);
    body(f);
    f.push(Jump(done));
    f.switch_to(done);
}

/// ui_fix_width(gw, width): gw, in a row, shares nothing any more (hexpand off).
fn ui_fix_width() -> Func {
    let (mut f, p) = func("ui_fix_width", 2);
    let (gw, key, zero, any) = (p[0], data(&mut f, "ui_width"), k(&mut f, 0), k(&mut f, -1));
    let width = clamp(&mut f, p[1], 1, MAX_WIDTH);
    sysv_void(&mut f, GOBJECT, "g_object_set_data", vec![gw, key, width]);
    f.push(Call(None, "ui_own_class".into(), vec![gw]));
    sysv_void(&mut f, GTK, "gtk_widget_set_size_request", vec![gw, any, any]);
    sysv_void(&mut f, GTK, "gtk_widget_set_hexpand", vec![gw, zero]);
    // GTK leaves up to 17 beside the text of a button or input: more than a small one has.
    let (button, min) = (is(&mut f, gw, "gtk_button_get_type"), k(&mut f, MIN_BUTTON));
    let small = cmp(&mut f, Cond::L, width, min);
    let small = bin(&mut f, BinOp::Or, small, button);
    when(&mut f, small, |f| {
        let (at, rules, prio) = (data(f, "ui_narrow"), data(f, "ui_css_narrow"), k(f, GTK_STYLE_PROVIDER_PRIORITY_APPLICATION));
        let (made, zero) = (load(f, at, 0), k(f, 0));
        let new = cmp(f, Cond::E, made, zero);
        when(f, new, |f| {
            let css = sysv(f, GTK, "gtk_css_provider_new", vec![]);
            sysv_void(f, GTK, "gtk_css_provider_load_from_data", vec![css, rules, any, zero]);
            f.push(Store(at, 0, css));
        });
        let css = load(f, at, 0);
        let style = sysv(f, GTK, "gtk_widget_get_style_context", vec![gw]);
        sysv_void(f, GTK, "gtk_style_context_add_provider", vec![style, css, prio]);
    });
    end(f, None)
}

/// ui_free_width(gw): takes back what ui_fix_width did.
fn ui_free_width() -> Func {
    let (mut f, p) = func("ui_free_width", 1);
    let (gw, key, zero, one) = (p[0], data(&mut f, "ui_width"), k(&mut f, 0), k(&mut f, 1));
    sysv_void(&mut f, GOBJECT, "g_object_set_data", vec![gw, key, zero]);
    let css = data(&mut f, "ui_narrow");
    let css = load(&mut f, css, 0);
    when(&mut f, css, |f| {
        let style = sysv(f, GTK, "gtk_widget_get_style_context", vec![gw]);
        sysv_void(f, GTK, "gtk_style_context_remove_provider", vec![style, css]);
    });
    let (box_, no_box, row, column, button, wide, real, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let boxed = is(&mut f, gw, "gtk_box_get_type");
    f.push(Branch(boxed, box_, no_box));
    f.switch_to(box_);
    let vertical = is_vertical(&mut f, gw);
    f.push(Branch(vertical, column, row));
    f.switch_to(column); // keeps its own class: a part in it may have a width
    sysv_void(&mut f, GTK, "gtk_widget_set_hexpand", vec![gw, one]);
    f.push(Jump(done));
    f.switch_to(row); // its parts decide whether it shares
    sysv_void(&mut f, GTK, "gtk_widget_set_hexpand_set", vec![gw, zero]);
    f.push(Jump(real));
    f.switch_to(no_box);
    let is_button = is(&mut f, gw, "gtk_button_get_type");
    f.push(Branch(is_button, button, wide));
    f.switch_to(button);
    let (min, any) = (k(&mut f, MIN_BUTTON), k(&mut f, -1));
    sysv_void(&mut f, GTK, "gtk_widget_set_size_request", vec![gw, min, any]);
    f.push(Jump(real));
    f.switch_to(wide);
    sysv_void(&mut f, GTK, "gtk_widget_set_hexpand", vec![gw, one]);
    f.push(Jump(real));
    f.switch_to(real);
    f.push(Call(None, "ui_real_class".into(), vec![gw]));
    f.push(Jump(done));
    f.switch_to(done);
    end(f, None)
}

fn rt_ui_set_width() -> Func {
    let (mut f, p) = method("rt_ui_set_width", 3);
    // gw is what stands in the box: for a text box or list the scrolled window around it
    let gw = f.vreg();
    f.push(Load(gw, p[0], GTK_WIDGET));
    let around = sysv(&mut f, GTK, "gtk_widget_get_parent", vec![gw]);
    let scrolled = is(&mut f, around, "gtk_scrolled_window_get_type");
    when(&mut f, scrolled, |f| f.push(Copy(gw, around)));
    let (row, fix, free, had, up, head, column, next, share, share_done, done) =
        (f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block(), f.block());
    let b = sysv(&mut f, GTK, "gtk_widget_get_parent", vec![gw]);
    let in_column = is_vertical(&mut f, b);
    f.push(Branch(in_column, done, row));
    f.switch_to(row);
    f.push(Branch(p[1], fix, free));
    f.switch_to(fix);
    f.push(Call(None, "ui_fix_width".into(), vec![gw, p[1]]));
    f.push(Jump(up));
    f.switch_to(free);
    let key = data(&mut f, "ui_width");
    let was = sysv(&mut f, GOBJECT, "g_object_get_data", vec![gw, key]);
    f.push(Branch(was, had, done));
    f.switch_to(had);
    f.push(Call(None, "ui_free_width".into(), vec![gw]));
    f.push(Jump(up));

    f.switch_to(up);
    let button = is(&mut f, gw, "gtk_button_get_type");
    when(&mut f, button, |f| f.push(Call(None, "ui_button_dots".into(), vec![gw])));
    sysv_void(&mut f, GTK, "gtk_widget_queue_resize", vec![gw]);
    let (win, cur) = (data(&mut f, "ui_window"), f.vreg());
    let win = load(&mut f, win, 0);
    let root = load(&mut f, win, BOX);
    f.push(Copy(cur, gw));
    f.push(Jump(head));
    f.switch_to(head); // for cur and each box around it
    let b = sysv(&mut f, GTK, "gtk_widget_get_parent", vec![cur]);
    let in_column = is_vertical(&mut f, b);
    f.push(Branch(in_column, column, share));
    f.switch_to(share);
    f.push(Call(None, "ui_share_again".into(), vec![cur, b]));
    f.push(Jump(share_done));
    f.switch_to(column);
    f.push(Call(None, "ui_own_class".into(), vec![b]));
    f.push(Jump(share_done));
    f.switch_to(share_done);
    let top = cmp(&mut f, Cond::E, b, root);
    f.push(Branch(top, done, next));
    f.switch_to(next);
    f.push(Copy(cur, b));
    f.push(Jump(head));
    f.switch_to(done);
    end(f, None)
}

/// ui_text_attrs(w) -> new PangoAttrList* with the size and colour set for w, a canvas or label.
fn ui_text_attrs() -> Func {
    let (mut f, p) = func("ui_text_attrs", 1);
    let list = sysv(&mut f, PANGO, "pango_attr_list_new", vec![]);
    let (size, color) = (load(&mut f, p[0], TEXT_SIZE), load(&mut f, p[0], COLOR));
    when(&mut f, size, |f| {
        let ten = k(f, 10); // PANGO_SCALE is 1024
        let units = bin(f, BinOp::Shl, size, ten);
        let a = sysv(f, PANGO, "pango_attr_size_new_absolute", vec![units]);
        sysv_void(f, PANGO, "pango_attr_list_insert", vec![list, a]);
    });
    when(&mut f, color, |f| {
        let rgb = [16, 8, 0].map(|shift| {
            let (shift, byte, wide) = (k(f, shift), k(f, 255), k(f, 257)); // 255 becomes 65535
            let c = bin(f, BinOp::Shr, color, shift);
            let c = bin(f, BinOp::And, c, byte);
            bin(f, BinOp::Mul, c, wide)
        });
        let a = sysv(f, PANGO, "pango_attr_foreground_new", rgb.to_vec());
        sysv_void(f, PANGO, "pango_attr_list_insert", vec![list, a]);
    });
    end(f, Some(list))
}

/// rt_ui_text_size(cv, px, loc): for the rest of this on_draw.
fn rt_ui_text_size() -> Func {
    let (mut f, p) = func("rt_ui_text_size", 3);
    call(&mut f, "ui_canvas_cr", vec![p[0], p[2]]);
    let px = clamp(&mut f, p[1], 1, MAX_SIZE);
    f.push(Store(p[0], TEXT_SIZE, px));
    end(f, None)
}

fn rt_ui_text_width() -> Func {
    let (mut f, p) = method("rt_ui_text_width", 3);
    let (layout, size, zero) = (call(&mut f, "ui_text_layout", vec![p[0], p[1]]), k(&mut f, 8), k(&mut f, 0));
    let at = call(&mut f, "rt_mem_alloc", vec![size]);
    sysv_void(&mut f, PANGO, "pango_layout_get_pixel_size", vec![layout, at, zero]);
    let w = f.vreg();
    f.push(Load32(w, at, 0));
    f.push(Call(None, "rt_mem_free".into(), vec![at]));
    sysv_void(&mut f, GOBJECT, "g_object_unref", vec![layout]);
    end(f, Some(w))
}

/// rt_ui_line_width(cv, px, loc): for the rest of this on_draw, with round ends and joins.
fn rt_ui_line_width() -> Func {
    let (mut f, p) = func("rt_ui_line_width", 3);
    let (cr, round) = (call(&mut f, "ui_canvas_cr", vec![p[0], p[2]]), k(&mut f, 1)); // CAIRO_LINE_CAP_ROUND, _JOIN_ROUND
    let px = clamp(&mut f, p[1], 1, MAX_SIZE);
    let px = int_to_f(&mut f, px);
    cairo_void(&mut f, "cairo_set_line_width", vec![cr], vec![px]);
    cairo_void(&mut f, "cairo_set_line_cap", vec![cr, round], vec![]);
    cairo_void(&mut f, "cairo_set_line_join", vec![cr, round], vec![]);
    end(f, None)
}

/// ui_label_look(w): GTK keeps it when the text changes.
fn ui_label_look() -> Func {
    let (mut f, p) = func("ui_label_look", 1);
    let (gw, attrs) = (load(&mut f, p[0], GTK_WIDGET), call(&mut f, "ui_text_attrs", vec![p[0]]));
    sysv_void(&mut f, GTK, "gtk_label_set_attributes", vec![gw, attrs]);
    sysv_void(&mut f, PANGO, "pango_attr_list_unref", vec![attrs]);
    end(f, None)
}

fn rt_ui_label_size() -> Func {
    let (mut f, p) = method("rt_ui_label_size", 3);
    let px = clamp(&mut f, p[1], 1, MAX_SIZE);
    f.push(Store(p[0], TEXT_SIZE, px));
    f.push(Call(None, "ui_label_look".into(), vec![p[0]]));
    end(f, None)
}

fn rt_ui_label_color() -> Func {
    let (mut f, p) = method("rt_ui_label_color", 5);
    let (mut rgb, eight) = (k(&mut f, 1), k(&mut f, 8)); // the 1 ends up as 1 << 24
    for &c in &p[1..4] {
        let c = clamp(&mut f, c, 0, 255);
        rgb = bin(&mut f, BinOp::Shl, rgb, eight);
        rgb = bin(&mut f, BinOp::Or, rgb, c);
    }
    f.push(Store(p[0], COLOR, rgb));
    f.push(Call(None, "ui_label_look".into(), vec![p[0]]));
    end(f, None)
}

pub(crate) fn add_apps(m: &mut Module) {
    m.funcs.extend([
        ui_width_cb("ui_width_cb", 3), ui_width_cb("ui_width_for_height_cb", 4), ui_own_class(), ui_real_class(), ui_real_class_cb(),
        ui_share_again(), ui_button_dots(), ui_fix_width(), ui_free_width(), rt_ui_set_width(),
        ui_text_attrs(), rt_ui_text_size(), rt_ui_text_width(), rt_ui_line_width(), ui_label_look(), rt_ui_label_size(), rt_ui_label_color(),
    ]);
    for (n, s) in [("ui_width", &b"ui_width\0"[..]), ("ui_css_narrow", b"button, entry { padding-left: 2px; padding-right: 2px; }\0")] {
        m.rodata.push((n.into(), s.to_vec()));
    }
    m.data.push(("ui_narrow".into(), 8));
}
