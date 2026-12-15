# Milestone 4: Windows UI — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Ruster program with `use ui` opens a real Windows window with a text box, buttons and a drawing canvas, and the notes app from the spec works as a window.

**Architecture:** `ui` is a compiler-built module like `fs`/`io`: built-in types with built-in methods, lowered to `rt_ui_*` IR runtime functions that call user32/gdi32 through `CallImport`. One window per program. The window procedure is a Win64-entered IR function that dispatches to Ruster closures kept in a runtime registry. Programs that use `ui` are built for the GUI subsystem with a comctl32 v6 manifest and DPI awareness so they look like normal Windows apps.

**Tech Stack:** Rust (stable), std only. Windows 10+ x86-64: kernel32, user32, gdi32.

**Spec:** `docs/superpowers/specs/2026-12-10-ruster-language-design.md` §8 (ui), §9 milestone 4. M3 plan for the Windows conventions: `docs/superpowers/plans/2026-12-14-m3-windows-output.md`.

## Global Constraints

- All M1–M3 constraints hold, except: Windows imports may now come from `kernel32.dll`, `user32.dll` and `gdi32.dll`.
- Microsoft x64 convention for every import; mask every 32-bit return (BOOL, UINT, int, ATOM = 16-bit); HWND/HANDLE/LRESULT/pointers are 64-bit.
- The window procedure receives `msg` as UINT: mask rdx to 32 bits before comparing.
- Strings: UTF-8 in Ruster, UTF-16 at every `...W` call (reuse `rt_utf8_to_utf16` and the M3 `WideCharToMultiByte` path). Text box text: `set_text` converts `\n` → `\r\n`, `text()` converts `\r\n` → `\n`.
- No global scratch slot may be live across a call that can re-enter the window procedure (`SendMessageW`, `SetWindowTextW`, `MessageBoxW`, `DispatchMessageW`, `CreateWindowExW`, `MoveWindow`, `InvalidateRect`/`UpdateWindow`).
- New panic message (exact): `the window is closed` (any widget method after the window was destroyed). `only one window is supported` (second `ui.window`).
- `use ui` on the Linux target → compile error `ui is not available on Linux yet (milestone 5)`.
- Every UI test program also passes `--leak-check` (exit 0, nothing reported).

## Decisions (my calls)

```
use ui

fn main():
    let win = ui.window("Notes", 600, 400)     # title, width, height
    let box = win.textbox()                    # fills the free space
    let save = win.button("Save")
    save.on_click(fn():
        ui.alert("Saved " + box.text().len().to_str() + " bytes")
    )
    win.run()                                  # returns when the window is closed
```

| Type | Made by | Methods |
|---|---|---|
| `ui.Window` | `ui.window(title: str, w: int, h: int)` | `textbox() -> ui.TextBox`, `button(label: str) -> ui.Button`, `canvas() -> ui.Canvas`, `run()`, `close()`, `set_title(s: str)` |
| `ui.TextBox` | `win.textbox()` | `text() -> str`, `set_text(s: str)` |
| `ui.Button` | `win.button(label)` | `on_click(f: fn())`, `click()` (presses it from code, for tests) |
| `ui.Canvas` | `win.canvas()` | `on_draw(f: fn())`, `redraw()`, `width() -> int`, `height() -> int`, `color(r: int, g: int, b: int)`, `line(x1, y1, x2, y2)`, `rect(x, y, w, h)`, `fill_rect(x, y, w, h)`, `text(x: int, y: int, s: str)` (all ints) |
| — | `ui.alert(msg: str)` | message box with OK |

- Layout: widgets stack top to bottom in the order created; buttons and other fixed-height widgets keep their height (28 px at 96 DPI, scaled), text boxes and canvases share the remaining height equally; everything is full width with 8 px margins; re-laid out on resize.
- Drawing calls are valid only inside `on_draw`; elsewhere they panic `draw outside on_draw`. `redraw()` asks for a new `on_draw`.
- Lifetime (breaks the callback cycle): when the window is destroyed (`WM_NCDESTROY`), the runtime releases every stored callback and marks every widget closed; later widget calls panic `the window is closed`. `run()` then returns. Each native window maps to its Ruster object through `GWLP_USERDATA` (non-owning); closed-ness is a flag on the object, never `IsWindow`.
- Programs that `use ui` are built with subsystem 2 (GUI), a `.rsrc` section holding an application manifest (comctl32 v6 visual styles, `PerMonitorV2` DPI awareness), and `rt_panic` additionally shows the panic text in a `MessageBoxW` (title `Ruster panic`). Console programs are unchanged.
- Text box: multi-line with scroll bar (`ES_MULTILINE|ES_AUTOVSCROLL|ES_WANTRETURN|WS_VSCROLL`), `EM_SETLIMITTEXT` 0 (max), `WM_SETFONT` with the system message font from `SystemParametersInfoW(SPI_GETNONCLIENTMETRICS)` on every control.
- `(fn())?` syntax is not needed: callbacks are plain `fn()`.
- Not in M4: canvas mouse input, menus, file dialogs, more widget kinds, several windows.

## Review Focus

1. **Re-entrancy** — a click handler that calls `set_text`, `ui.alert`, `click()` on another button, or `win.close()`; expected: no corrupted state, close from inside a handler returns from `run()`.
2. **Callback cycles** — closures capturing the window and widgets; expected: `--leak-check` clean after the window closes.
3. **Use after close** — widget methods after `run()` returns; expected: `the window is closed` panic, never a crash.
4. **Text round trip** — `set_text` then `text()` with multi-line Polish text and emoji, 100 KB of text; expected: identical string back.
5. **Struct offsets** — `WNDCLASSEXW` 80 bytes, `MSG` 48, `PAINTSTRUCT` 72, `RECT` 16, `NONCLIENTMETRICSW` 504; each layout checked by a test.

---

### Task 1: `ui` in the checker and lowering

**Files:** Modify `src/types.rs`, `src/lower.rs`, `src/modules.rs` (std module list), `src/main.rs` (target error); Create `tests/errors/{ui_linux,ui_bad_method,ui_wrong_arg}.rus`

**Interfaces:** `Type::Ui(UiKind)` with `UiKind::{Window, TextBox, Button, Canvas}` (ref types; `==`/print are type errors); type names `ui.Window` etc. in annotations; every function/method in the Decisions table type-checked; lowering emits calls to `rt_ui_window(title, w, h, loc)`, `rt_ui_textbox(win, loc)`, `rt_ui_button(win, label, loc)`, `rt_ui_canvas(win, loc)`, `rt_ui_run(win, loc)`, `rt_ui_close(win, loc)`, `rt_ui_set_title(win, s, loc)`, `rt_ui_text(tb, loc) -> str`, `rt_ui_set_text(tb, s, loc)`, `rt_ui_on_click(btn, f, loc)`, `rt_ui_click(btn, loc)`, `rt_ui_on_draw(cv, f, loc)`, `rt_ui_redraw(cv, loc)`, `rt_ui_width/height(cv, loc) -> int`, `rt_ui_color(cv, r, g, b, loc)`, `rt_ui_line(cv, x1, y1, x2, y2, loc)`, `rt_ui_rect`/`rt_ui_fill_rect(cv, x, y, w, h, loc)`, `rt_ui_draw_text(cv, x, y, s, loc)`, `rt_ui_alert(msg, loc)` — args borrowed, `f` closures moved into the runtime. For this task the Windows runtime functions may be stubs that panic `ui not implemented yet` so programs type-check and build.
- [ ] Failing error tests (Linux target error; unknown method `win.foo()`; `box.set_text(5)`), plus a Windows-target build of the Decisions example that succeeds.
- [ ] Implement; full `cargo test` green; commit `feat: ui types and methods`.

### Task 2: Window, message loop, GUI build

**Files:** Create `src/ui_windows.rs`; Modify `src/pe.rs` (subsystem choice, `.rsrc` manifest), `src/os_windows.rs` (panic message box hook), `src/codegen.rs`/`src/main.rs` (pass "uses ui" to the PE writer)

**Interfaces:** `pub fn add_ui_windows(m: &mut Module)`; `rt_ui_window` (RegisterClassExW once, CreateWindowExW, `SetWindowLongPtrW(GWLP_USERDATA)`), `rt_ui_run` (ShowWindow + GetMessageW/TranslateMessage/DispatchMessageW until WM_QUIT; returns), `rt_ui_close`, `rt_ui_set_title`, `rt_ui_alert`; window procedure `ui_wndproc` (Abi::Win64): WM_SIZE → layout, WM_DESTROY → PostQuitMessage(0), WM_NCDESTROY → release callbacks + mark closed, else DefWindowProcW. `pe::write` gains a `gui: bool` (subsystem 2 + `.rsrc` with RT_MANIFEST id 1) — console builds byte-identical to today.
- [ ] Failing tests: byte-layout tests for WNDCLASSEXW/MSG/RECT/NONCLIENTMETRICSW offsets; a PE test that a `use ui` build has subsystem 2, a `.rsrc` section whose resource directory resolves to the manifest bytes (parse it), and imports from user32; console builds unchanged.
- [ ] Implement; commit `feat: Windows window and message loop`.

### Task 3: Text box, button, layout, callbacks, lifetime

**Files:** Modify `src/ui_windows.rs`; Create `tools/winpack/ui_*.rus` self-tests

**Interfaces:** `rt_ui_textbox`/`rt_ui_button` (child windows `EDIT`/`BUTTON` with a control id, font set), layout on WM_SIZE (Decisions), `rt_ui_on_click` stores the closure in the registry by control id, WM_COMMAND/BN_CLICKED dispatches it (CallInd, internal ABI, nested from the Win64 window procedure), `rt_ui_click` sends BM_CLICK, `rt_ui_text`/`rt_ui_set_text` with UTF-16 + line-ending conversion, closed check on every widget call.
- [ ] Self-test programs (built with `--leak-check`, GUI): `ui_click.rus` (button handler sets text, `click()` it, read `text()`, `close()`, write result to `ui_click.txt`), `ui_reentry.rus` (handler calls set_text, alert-free re-entry via another `click()`, close from inside a handler), `ui_closed.rus` (widget call after `run()` → panic, exit 101), `ui_text.rus` (100 KB multi-line Polish + emoji round trip). Linux side: unit tests for the line-ending conversion helpers (target-independent IR).
- [ ] Implement; commit `feat: text box and button`.

### Task 4: Windows UI test pack round 1

**Files:** Modify `tools/winpack.sh`; Create `tools/winpack/notes_window.rus`, `tools/winpack/ui-tests.bat`

- `ui-tests.bat` runs each self-test with `start "" /wait`, checks `%ERRORLEVEL%` and the result files, prints PASS/FAIL and writes `ui-results.txt`. `notes_window.exe` is the manual test: text box + Save/Load buttons storing `notes.txt` next to the exe.
- [ ] Generate, commit `test: Windows UI pack`. Controller sends the zip; failures become fix tasks.

### Task 5: Canvas

**Files:** Modify `src/ui_windows.rs`, `tools/winpack.sh`; Create `tools/winpack/ui_canvas.rus`, `tools/winpack/canvas_demo.rus`

**Interfaces:** canvas child window with its own class; WM_PAINT → BeginPaint, set the drawing context on the canvas object, call the `on_draw` closure, EndPaint, clear the context; `color` (CreatePen + CreateSolidBrush, old objects restored and deleted — no GDI leaks), `line` (MoveToEx/LineTo), `rect` (hollow: SelectObject(NULL_BRUSH) + Rectangle), `fill_rect` (FillRect), `text` (SetBkMode TRANSPARENT, SetTextColor, TextOutW), `width/height` (GetClientRect), `redraw` (InvalidateRect). Drawing outside `on_draw` panics `draw outside on_draw`.
- [ ] Self-test `ui_canvas.rus`: on_draw counts calls and draws every primitive, `redraw()` + a GDI object count check via `GetGuiResources(GetCurrentProcess(), 0)` staying flat over 200 redraws; `canvas_demo.rus` manual visual test (shapes + text + a button that changes colour). Commit `feat: canvas`. Pack round 2.
