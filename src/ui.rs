//! `ui` std module: checker signatures of its functions, widget types and methods. The runtime is per target
//! (`ui_windows.rs`, `ui_linux.rs`); lowering calls `rt_ui_<name>(recv, args..., loc)` for each.
use crate::types::{Type, UiKind};

/// Every name `signature`, `type_of` and (for some widget) `method` know, for typo suggestions.
pub const FNS: &[&str] = &["ui.window", "ui.alert"];
pub const TYPES: &[&str] = &["ui.Window", "ui.TextBox", "ui.Button", "ui.Canvas"];
pub const METHODS: &[&str] = &[
    "textbox", "button", "canvas", "run", "close", "set_title", "text", "set_text", "on_click", "click", "on_draw",
    "redraw", "width", "height", "color", "line", "rect", "fill_rect",
];

/// Parameter and result types of `ui.window` / `ui.alert`.
pub fn signature(name: &str) -> Option<(Vec<Type>, Type)> {
    Some(match name {
        "ui.window" => (vec![Type::Str, Type::Int, Type::Int], Type::Ui(UiKind::Window)),
        "ui.alert" => (vec![Type::Str], Type::Void),
        _ => return None,
    })
}

pub fn type_of(name: &str) -> Option<Type> {
    Some(Type::Ui(match name {
        "ui.Window" => UiKind::Window,
        "ui.TextBox" => UiKind::TextBox,
        "ui.Button" => UiKind::Button,
        "ui.Canvas" => UiKind::Canvas,
        _ => return None,
    }))
}

pub fn type_name(k: UiKind) -> &'static str {
    match k { UiKind::Window => "ui.Window", UiKind::TextBox => "ui.TextBox", UiKind::Button => "ui.Button", UiKind::Canvas => "ui.Canvas" }
}

/// Parameter types, result and runtime function of method `name` on widget `k`.
pub fn method(k: UiKind, name: &str) -> Option<(Vec<Type>, Type, &'static str)> {
    use Type::{Int, Str, Void};
    let ui = |k| Type::Ui(k);
    let ints = |n| vec![Int; n];
    let cb = || Type::Fn(vec![], Box::new(Void));
    Some(match (k, name) {
        (UiKind::Window, "textbox") => (vec![], ui(UiKind::TextBox), "rt_ui_textbox"),
        (UiKind::Window, "button") => (vec![Str], ui(UiKind::Button), "rt_ui_button"),
        (UiKind::Window, "canvas") => (vec![], ui(UiKind::Canvas), "rt_ui_canvas"),
        (UiKind::Window, "run") => (vec![], Void, "rt_ui_run"),
        (UiKind::Window, "close") => (vec![], Void, "rt_ui_close"),
        (UiKind::Window, "set_title") => (vec![Str], Void, "rt_ui_set_title"),
        (UiKind::TextBox, "text") => (vec![], Str, "rt_ui_text"),
        (UiKind::TextBox, "set_text") => (vec![Str], Void, "rt_ui_set_text"),
        (UiKind::Button, "on_click") => (vec![cb()], Void, "rt_ui_on_click"),
        (UiKind::Button, "click") => (vec![], Void, "rt_ui_click"),
        (UiKind::Canvas, "on_draw") => (vec![cb()], Void, "rt_ui_on_draw"),
        (UiKind::Canvas, "redraw") => (vec![], Void, "rt_ui_redraw"),
        (UiKind::Canvas, "width") => (vec![], Int, "rt_ui_width"),
        (UiKind::Canvas, "height") => (vec![], Int, "rt_ui_height"),
        (UiKind::Canvas, "color") => (ints(3), Void, "rt_ui_color"),
        (UiKind::Canvas, "line") => (ints(4), Void, "rt_ui_line"),
        (UiKind::Canvas, "rect") => (ints(4), Void, "rt_ui_rect"),
        (UiKind::Canvas, "fill_rect") => (ints(4), Void, "rt_ui_fill_rect"),
        (UiKind::Canvas, "text") => (vec![Int, Int, Str], Void, "rt_ui_draw_text"),
        _ => return None,
    })
}

/// Every runtime function: (name, parameters including the trailing `loc`, returns a value).
pub const RT: &[(&str, u32, bool)] = &[
    ("rt_ui_window", 4, true), ("rt_ui_textbox", 2, true), ("rt_ui_button", 3, true), ("rt_ui_canvas", 2, true),
    ("rt_ui_run", 2, false), ("rt_ui_close", 2, false), ("rt_ui_set_title", 3, false), ("rt_ui_text", 2, true),
    ("rt_ui_set_text", 3, false), ("rt_ui_on_click", 3, false), ("rt_ui_click", 2, false), ("rt_ui_on_draw", 3, false),
    ("rt_ui_redraw", 2, false), ("rt_ui_width", 2, true), ("rt_ui_height", 2, true), ("rt_ui_color", 5, false),
    ("rt_ui_line", 6, false), ("rt_ui_rect", 6, false), ("rt_ui_fill_rect", 6, false), ("rt_ui_draw_text", 5, false),
    ("rt_ui_alert", 2, false),
];
