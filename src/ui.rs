//! `ui` std module: checker signatures of its functions, widget types and methods. The runtime is per target
//! (`ui_windows.rs`, `ui_linux.rs`); lowering calls `rt_ui_<name>(recv, args..., loc)` for each.
use crate::types::{Type, UiKind};

/// Every name `signature`, `type_of` and (for some widget) `method` know, for typo suggestions.
pub const FNS: &[&str] = &["ui.window", "ui.alert", "ui.ask", "ui.open_file", "ui.save_file", "ui.load_image", "ui.choose"];
pub const TYPES: &[&str] = &[
    "ui.Window", "ui.TextBox", "ui.Button", "ui.Canvas", "ui.Box", "ui.Label", "ui.Input", "ui.CheckBox", "ui.ListBox", "ui.DropDown", "ui.Menu", "ui.Timer", "ui.Image",
];
pub const METHODS: &[&str] = &[
    "textbox", "button", "canvas", "run", "close", "set_title", "text", "set_text", "on_click", "click", "on_draw",
    "redraw", "width", "height", "color", "line", "rect", "fill_rect",
    "label", "input", "checkbox", "listbox", "dropdown", "row", "column", "menu", "every", "on_key", "item", "separator",
    "on_change", "on_enter", "checked", "set_checked", "set_items", "selected", "select", "on_select", "on_open", "set_enabled",
    "on_drag", "circle", "fill_circle", "on_close", "focus",
    "set_width", "stop", "set_ms", "text_size", "line_width", "text_width", "on_release", "image", "image_scaled", "set_color", "set_size",
];

/// Parameter and result types of the `ui.*` functions.
pub fn signature(name: &str) -> Option<(Vec<Type>, Type)> {
    Some(match name {
        "ui.window" => (vec![Type::Str, Type::Int, Type::Int], Type::Ui(UiKind::Window)),
        "ui.alert" => (vec![Type::Str], Type::Void),
        "ui.ask" => (vec![Type::Str], Type::Bool),
        "ui.open_file" => (vec![], Type::Option(Box::new(Type::Str))),
        "ui.load_image" => (vec![Type::Str], Type::Result(Box::new(Type::Ui(UiKind::Image)))),
        "ui.choose" => (vec![Type::Str, Type::List(Box::new(Type::Str))], Type::Option(Box::new(Type::Int))),
        "ui.save_file" => (vec![Type::Str], Type::Option(Box::new(Type::Str))),
        _ => return None,
    })
}

pub fn type_of(name: &str) -> Option<Type> {
    Some(Type::Ui(match name {
        "ui.Window" => UiKind::Window,
        "ui.TextBox" => UiKind::TextBox,
        "ui.Button" => UiKind::Button,
        "ui.Canvas" => UiKind::Canvas,
        "ui.Box" => UiKind::Box,
        "ui.Label" => UiKind::Label,
        "ui.Input" => UiKind::Input,
        "ui.CheckBox" => UiKind::CheckBox,
        "ui.ListBox" => UiKind::ListBox,
        "ui.DropDown" => UiKind::DropDown,
        "ui.Menu" => UiKind::Menu,
        "ui.Timer" => UiKind::Timer,
        "ui.Image" => UiKind::Image,
        _ => return None,
    }))
}

pub fn type_name(k: UiKind) -> &'static str {
    match k {
        UiKind::Window => "ui.Window",
        UiKind::TextBox => "ui.TextBox",
        UiKind::Button => "ui.Button",
        UiKind::Canvas => "ui.Canvas",
        UiKind::Box => "ui.Box",
        UiKind::Label => "ui.Label",
        UiKind::Input => "ui.Input",
        UiKind::CheckBox => "ui.CheckBox",
        UiKind::ListBox => "ui.ListBox",
        UiKind::DropDown => "ui.DropDown",
        UiKind::Menu => "ui.Menu",
        UiKind::Timer => "ui.Timer",
        UiKind::Image => "ui.Image",
    }
}

/// Parameter types, result and runtime function of method `name` on widget `k`.
pub fn method(k: UiKind, name: &str) -> Option<(Vec<Type>, Type, &'static str)> {
    use Type::{Bool, Int, Str, Void};
    let ui = |k| Type::Ui(k);
    let ints = |n| vec![Int; n];
    let cb = || Type::Fn(vec![], Box::new(Void));
    let with = |args| Type::Fn(args, Box::new(Void)); // a handler with arguments
    let strs = || Type::List(Box::new(Str));
    let index = || Type::Option(Box::new(Int));
    Some(match (k, name) {
        (UiKind::Window | UiKind::Box, "textbox") => (vec![], ui(UiKind::TextBox), "rt_ui_textbox"),
        (UiKind::Window | UiKind::Box, "button") => (vec![Str], ui(UiKind::Button), "rt_ui_button"),
        (UiKind::Window | UiKind::Box, "canvas") => (vec![], ui(UiKind::Canvas), "rt_ui_canvas"),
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
        (UiKind::Window | UiKind::Box, "label") => (vec![Str], ui(UiKind::Label), "rt_ui_label"),
        (UiKind::Window | UiKind::Box, "input") => (vec![], ui(UiKind::Input), "rt_ui_input"),
        (UiKind::Window | UiKind::Box, "checkbox") => (vec![Str], ui(UiKind::CheckBox), "rt_ui_checkbox"),
        (UiKind::Window | UiKind::Box, "listbox") => (vec![], ui(UiKind::ListBox), "rt_ui_listbox"),
        (UiKind::Window | UiKind::Box, "dropdown") => (vec![strs()], ui(UiKind::DropDown), "rt_ui_dropdown"),
        (UiKind::Window | UiKind::Box, "row") => (vec![], ui(UiKind::Box), "rt_ui_row"),
        (UiKind::Window | UiKind::Box, "column") => (vec![], ui(UiKind::Box), "rt_ui_column"),
        (UiKind::Window, "menu") => (vec![Str], ui(UiKind::Menu), "rt_ui_menu"),
        (UiKind::Window, "every") => (vec![Int, cb()], ui(UiKind::Timer), "rt_ui_every"),
        (UiKind::Window, "on_key") => (vec![with(vec![Str])], Void, "rt_ui_on_key"),
        (UiKind::Button | UiKind::Input | UiKind::TextBox | UiKind::DropDown | UiKind::ListBox | UiKind::Canvas | UiKind::Box, "set_width") => (vec![Int], Void, "rt_ui_set_width"),
        (UiKind::Timer, "stop") => (vec![], Void, "rt_ui_timer_stop"),
        (UiKind::Timer, "set_ms") => (vec![Int], Void, "rt_ui_timer_set_ms"),
        (UiKind::Canvas, "text_size") => (vec![Int], Void, "rt_ui_text_size"),
        (UiKind::Canvas, "line_width") => (vec![Int], Void, "rt_ui_line_width"),
        (UiKind::Canvas, "text_width") => (vec![Str], Int, "rt_ui_text_width"),
        (UiKind::Canvas, "on_release") => (vec![with(vec![Int, Int])], Void, "rt_ui_on_release"),
        (UiKind::Canvas, "image") => (vec![ui(UiKind::Image), Int, Int], Void, "rt_ui_image"),
        (UiKind::Canvas, "image_scaled") => (vec![ui(UiKind::Image), Int, Int, Int, Int], Void, "rt_ui_image_scaled"),
        (UiKind::Image, "width") => (vec![], Int, "rt_ui_image_width"),
        (UiKind::Image, "height") => (vec![], Int, "rt_ui_image_height"),
        (UiKind::Label, "set_color") => (ints(3), Void, "rt_ui_label_color"),
        (UiKind::Label, "set_size") => (vec![Int], Void, "rt_ui_label_size"),
        (UiKind::Window, "on_close") => (vec![Type::Fn(vec![], Box::new(Bool))], Void, "rt_ui_on_close"),
        (UiKind::TextBox, "on_change") => (vec![cb()], Void, "rt_ui_textbox_on_change"),
        (UiKind::Button | UiKind::Input | UiKind::TextBox | UiKind::CheckBox | UiKind::ListBox | UiKind::DropDown, "focus") => (vec![], Void, "rt_ui_focus"),
        (UiKind::Menu, "item") => (vec![Str, cb()], Void, "rt_ui_menu_item"),
        (UiKind::Menu, "separator") => (vec![], Void, "rt_ui_menu_separator"),
        (UiKind::Label, "text") => (vec![], Str, "rt_ui_label_text"),
        (UiKind::Label, "set_text") => (vec![Str], Void, "rt_ui_label_set_text"),
        (UiKind::Input, "text") => (vec![], Str, "rt_ui_input_text"),
        (UiKind::Input, "set_text") => (vec![Str], Void, "rt_ui_input_set_text"),
        (UiKind::Input, "on_change") => (vec![cb()], Void, "rt_ui_input_on_change"),
        (UiKind::Input, "on_enter") => (vec![cb()], Void, "rt_ui_input_on_enter"),
        (UiKind::CheckBox, "checked") => (vec![], Bool, "rt_ui_checked"),
        (UiKind::CheckBox, "set_checked") => (vec![Bool], Void, "rt_ui_set_checked"),
        (UiKind::CheckBox, "on_change") => (vec![cb()], Void, "rt_ui_check_on_change"),
        (UiKind::ListBox, "set_items") => (vec![strs()], Void, "rt_ui_list_set_items"),
        (UiKind::ListBox, "selected") => (vec![], index(), "rt_ui_list_selected"),
        (UiKind::ListBox, "select") => (vec![Int], Void, "rt_ui_list_select"),
        (UiKind::ListBox, "on_select") => (vec![cb()], Void, "rt_ui_list_on_select"),
        (UiKind::ListBox, "on_open") => (vec![cb()], Void, "rt_ui_list_on_open"),
        (UiKind::DropDown, "set_items") => (vec![strs()], Void, "rt_ui_drop_set_items"),
        (UiKind::DropDown, "selected") => (vec![], index(), "rt_ui_drop_selected"),
        (UiKind::DropDown, "select") => (vec![Int], Void, "rt_ui_drop_select"),
        (UiKind::DropDown, "on_select") => (vec![cb()], Void, "rt_ui_drop_on_select"),
        (UiKind::Button, "set_text") => (vec![Str], Void, "rt_ui_button_set_text"),
        (UiKind::Button, "set_enabled") => (vec![Bool], Void, "rt_ui_set_enabled"),
        (UiKind::Canvas, "on_click") => (vec![with(vec![Int, Int])], Void, "rt_ui_canvas_on_click"),
        (UiKind::Canvas, "on_drag") => (vec![with(vec![Int, Int])], Void, "rt_ui_on_drag"),
        (UiKind::Canvas, "circle") => (ints(3), Void, "rt_ui_circle"),
        (UiKind::Canvas, "fill_circle") => (ints(3), Void, "rt_ui_fill_circle"),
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
    ("rt_ui_ask", 2, true), ("rt_ui_open_file", 1, true), ("rt_ui_save_file", 2, true), ("rt_ui_label", 3, true),
    ("rt_ui_input", 2, true), ("rt_ui_checkbox", 3, true), ("rt_ui_listbox", 2, true), ("rt_ui_dropdown", 3, true),
    ("rt_ui_row", 2, true), ("rt_ui_column", 2, true), ("rt_ui_menu", 3, true), ("rt_ui_every", 4, true),
    ("rt_ui_on_key", 3, false), ("rt_ui_menu_item", 4, false), ("rt_ui_menu_separator", 2, false),
    ("rt_ui_label_text", 2, true), ("rt_ui_label_set_text", 3, false), ("rt_ui_input_text", 2, true),
    ("rt_ui_input_set_text", 3, false), ("rt_ui_input_on_change", 3, false), ("rt_ui_input_on_enter", 3, false),
    ("rt_ui_checked", 2, true), ("rt_ui_set_checked", 3, false), ("rt_ui_check_on_change", 3, false),
    ("rt_ui_list_set_items", 3, false), ("rt_ui_list_selected", 2, true), ("rt_ui_list_select", 3, false),
    ("rt_ui_list_on_select", 3, false), ("rt_ui_list_on_open", 3, false), ("rt_ui_drop_set_items", 3, false),
    ("rt_ui_drop_selected", 2, true), ("rt_ui_drop_select", 3, false), ("rt_ui_drop_on_select", 3, false),
    ("rt_ui_button_set_text", 3, false), ("rt_ui_set_enabled", 3, false), ("rt_ui_canvas_on_click", 3, false),
    ("rt_ui_on_drag", 3, false), ("rt_ui_circle", 5, false), ("rt_ui_fill_circle", 5, false),
    ("rt_ui_on_close", 3, false), ("rt_ui_textbox_on_change", 3, false), ("rt_ui_focus", 2, false),
    ("rt_ui_load_image", 2, true), ("rt_ui_choose", 3, true), ("rt_ui_set_width", 3, false), ("rt_ui_timer_stop", 2, false),
    ("rt_ui_timer_set_ms", 3, false), ("rt_ui_text_size", 3, false), ("rt_ui_line_width", 3, false), ("rt_ui_text_width", 3, true),
    ("rt_ui_on_release", 3, false), ("rt_ui_image", 5, false), ("rt_ui_image_scaled", 7, false), ("rt_ui_image_width", 2, true),
    ("rt_ui_image_height", 2, true), ("rt_ui_label_color", 5, false), ("rt_ui_label_size", 3, false),
];
