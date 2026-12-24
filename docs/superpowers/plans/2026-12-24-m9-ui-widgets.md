# Milestone 9: more window parts

**Goal:** `use ui` programs get side-by-side layout, labels, one-line inputs, checkboxes, lists, drop-downs, menus, timers,
yes/no and file dialogs, and mouse and keyboard input, the same on Windows (Win32) and Linux (GTK 3).

The checker side (`src/ui.rs`, `UiKind`) is fixed first and is the contract; each backend implements every new `rt_ui_*`.

## API

| Type | Made by | Methods |
|---|---|---|
| `ui.Window`, `ui.Box` | `ui.window(..)`; `row()`, `column()` of a window or box | `textbox()`, `button(label)`, `canvas()`, `label(text)`, `input()`, `checkbox(label)`, `listbox()`, `dropdown(items: list[str])`, `row() -> ui.Box`, `column() -> ui.Box` |
| `ui.Window` also | | `menu(title) -> ui.Menu`, `every(ms: int, f: fn())`, `on_key(f: fn(str))` |
| `ui.Menu` | `win.menu(title)` | `item(label, f: fn())`, `separator()` |
| `ui.Label` | `label(text)` | `text()`, `set_text(s)` |
| `ui.Input` | `input()` | `text()`, `set_text(s)`, `on_change(f: fn())`, `on_enter(f: fn())` |
| `ui.CheckBox` | `checkbox(label)` | `checked() -> bool`, `set_checked(b)`, `on_change(f: fn())` |
| `ui.ListBox` | `listbox()` | `set_items(items: list[str])`, `selected() -> int?`, `select(i)`, `on_select(f: fn())`, `on_open(f: fn())` (double click, or Enter on the list) |
| `ui.DropDown` | `dropdown(items)` | `set_items(items)`, `selected() -> int?`, `select(i)`, `on_select(f: fn())` |
| `ui.Button` also | | `set_text(s)`, `set_enabled(b)` |
| `ui.Canvas` also | | `on_click(f: fn(int, int))`, `on_drag(f: fn(int, int))`, `circle(x, y, r)`, `fill_circle(x, y, r)` |
| functions | | `ui.ask(msg) -> bool` (Yes/No), `ui.open_file() -> str?`, `ui.save_file(name: str) -> str?` (`none` = cancelled) |

## Decisions

1. **Column** (the window itself and `column()`): as before, top to bottom, full width; one-line widgets keep their height;
   text boxes, canvases and list boxes, and boxes that contain one, share the free height equally.
2. **Row:** left to right, 8 px apart, no extra margin around nested boxes. Buttons, labels and checkboxes have their natural
   width (a button at least 75 px); inputs, drop-downs, text boxes, canvases, list boxes and columns share the rest equally.
   With nothing to share, the row is left-aligned. One-line widgets in a tall row stay at the top, at their own height.
   An empty box takes no space.
3. A label may hold `\n`: its height is its number of lines. It is never cut in a column; long lines are clipped, not wrapped.
4. **Changes made by code never call handlers** (`set_text`, `set_checked`, `select`, `set_items`). `button.click()` does, as before.
5. `set_items` clears the selection of a list box; a drop-down then selects item 0. A drop-down starts at item 0.
   `selected()` is `none` when nothing is selected. `select(i)` out of range panics `index out of bounds`. The items are
   copied: changing the list later does not change the widget.
6. `on_key` gets the typed character (`"a"`, `"A"`, `"ż"`, `" "`) or one of `Left Right Up Down Home End PageUp PageDown Enter
   Escape Backspace Delete F1`..`F12`. It runs for every key press (repeats too) while the window is active, except in text
   boxes and inputs, where the key goes to the text (there only `Escape` and `F1`..`F12` arrive). Tab always moves the focus.
   With Ctrl held the name is `Ctrl+S` (letter upper case), and that arrives everywhere except for C, V, X, A, Z in a
   text box or input. Enter and Space on a focused button press the button and do not arrive.
7. `on_click` is the left button going down, `on_drag` the mouse moving while it is held (also outside the canvas; coordinates
   may then be negative). Units as in drawing. A click gives the canvas no special redraw: call `redraw()`.
8. `every`: any number of timers, first call after `ms`; `ms < 1` panics `timer needs at least 1 ms`. No calls pile up while a
   handler runs. Timers stop when the window closes.
9. Menus appear in a bar at the top, in creation order. Handlers run like button clicks.
10. Dialogs block until answered; `ui.ask` without an answer (closed) is `false`. They work without a window too, like `ui.alert`,
    and only on the main thread. `save_file` asks before overwriting.
11. Setting a handler again replaces the old one. Every handler is released when the window closes (cycles are broken as in M4).
    After that every method panics `the window is closed`. A handler may close the window, replace itself, and make new widgets.
12. Order of tab stops = order of creation inside each box, depth first.
13. Not in M9: images, colours and fonts of widgets, several windows, scrolling boxes, tables, progress bars.

14. Added after building the example apps: `win.on_close(f: fn() -> bool)` runs when the user closes the window (X, Alt+F4) or code
    calls `close()`; `false` keeps the window open, and nothing else changes. While it runs, every widget still works, and it may
    use `ui.ask`; closing again from inside it does nothing. `TextBox.on_change(f: fn())` as for inputs (not for changes by code).
    `focus()` on Button, Input, TextBox, CheckBox, ListBox, DropDown gives it the keyboard; before `run()` it decides the first focus.
15. `set_text` on an input or text box puts the cursor at the end of an input, at the start of a text box. A click on a canvas takes
    the keyboard from whatever had it. `ui.alert`/`ui.ask` have the window's title, or `Ruster` without a window.

## Runtime contract

`rt_ui_<name>(recv, args.., loc)`, listed in `src/ui.rs` `RT`. Strings and lists are borrowed, closures move in (owned). A container
argument is a Window or a Box object: both backends must accept either. A closure is called as `CallInd(code, [closure, args..])`;
a `str` given to a handler is owned by the handler. `T?` results are owned option objects, as `os.env` returns.
Rules 5 and 6 of `instructions-ai.md` (ABI, re-entrancy) hold for every new callback.

## Tests

Self-tests in `tools/winpack/ui_*.rus` (exit code + result file), run on Linux under xvfb by `cargo test` and in the Windows pack;
real mouse and keyboard through `xdotool` on both (Windows programs under Wine); screenshots looked at by a person or agent.
