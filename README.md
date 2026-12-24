# Ruster

A compiler written in Rust (std only) that emits Linux x86-64 ELF (static with no libc for console programs; dynamic with GTK 3 for `use ui`) and Windows x86-64 PE executables directly, with no external tools.

## Usage

    cargo build --release
    ./target/release/ruster build app.rus      # writes ./app
    ./target/release/ruster run app.rus        # build and run
    ./target/release/ruster build --target windows app.rus   # writes ./app.exe
    # options: -o <out>, --leak-check (exit 102 and report if objects leak), --target linux|windows

## Supported now

- Milestone 1: `int`, `bool`, `str`, `list[T]`, structs, functions, `if/elif/else`, `while`, `for`, reference-counted heap values, and checked arithmetic and indexing (panics exit 101 with `panic at file:line: msg`; stack overflow prints `panic: stack overflow`). Errors print `file:line:col: error: msg` and exit 1.
- Milestone 2: `float`; enums and `match`; optionals `T?` (`none`, `if let`, `.unwrap()`); errors `T!` with `error(msg)`, `try` and `ok`/`err` arms; `map[K, V]` (int or str keys, insertion order); closures that capture variables; modules (`use helpers` loads `helpers.rus`); std modules `fs` (`read`, `write`, `exists`) and `io` (`read_line`); `str` methods (`slice`, `split`, `find`, `contains`, `to_int`) and list `slice`/`contains`/`join`; `weak` struct fields (parent/child cycles do not leak); `copy(x)` for deep copies that keep shared and cyclic shapes.
- `+=`, `-=`, `*=` and `/=` work on `int` and `float`, `%=` on `int`, and `+=` also joins `str`.
- `match` also works on `int`, `str` and `bool` values, with literal arms such as `1:`, `-5:`, `"Ada":` or `true:`. For `int` and `str` the last arm must be `_:`, which takes all other values; for `bool` it can be left out if both `true:` and `false:` are there.
- `for x in xs:` goes over a list, over the keys of a map in insertion order (the keys the map had when the loop started, even if the loop changes the map), or over the characters of a `str`: each one is a `str` with one Unicode character, so `"żółw"` gives 4. In text that is not valid UTF-8 (possible in a file), each byte that belongs to no valid character comes as a `str` of that one byte. `len`, `slice` and `find` still count bytes.

An excerpt of [tests/programs/notes.rus](tests/programs/notes.rus), a small note editor that reads commands from stdin and keeps the list in a file:

    use fs

    enum Cmd:
        Add(text: str)
        Del(n: int)
        List
        Quit
        Bad(line: str)

    fn parse(line: str) -> Cmd:
        if line == "list":
            return Cmd.List
        if line == "quit":
            return Cmd.Quit
        if let sp = line.find(" "):
            let word = line.slice(0, sp)
            let rest = line.slice(sp + 1, line.len())
            if word == "add":
                return Cmd.Add(text: rest)
            if word == "del":
                if let n = rest.to_int():
                    return Cmd.Del(n: n)
        return Cmd.Bad(line: line)

    fn load(path: str) -> list[str]!:
        var notes: list[str] = []
        if fs.exists(path):
            let text = try fs.read(path)
            if text.len() > 0:
                notes = text.split("\n")
        return notes

## UI (Windows and Linux)

`use ui` gives a program one window with text boxes, buttons and drawing canvases. It works identically on both
Windows (Win32) and Linux (GTK 3) from the same source (`ruster build app.rus` or `--target windows`). On Linux,
programs that `use ui` dynamically link GTK 3 (`libgtk-3.so.0`), while console programs stay static with no libc.

    use ui
    use fs

    fn main():
        let win = ui.window("Notes", 600, 400)     # title, width, height
        let box = win.textbox()                    # text boxes and canvases share the free height
        let load = win.button("Load")
        let save = win.button("Save")
        load.on_click(fn():
            match fs.read("notes.txt"):
                ok s: box.set_text(s)
                err e: ui.alert("No notes yet")
        )
        save.on_click(fn():
            match fs.write("notes.txt", box.text()):
                ok: ui.alert("Saved")
                err e: ui.alert("Could not save")
        )
        win.run()                                  # returns when the window is closed

| Type | Made by | Methods |
|---|---|---|
| `ui.Window` | `ui.window(title: str, w: int, h: int)` | `textbox() -> ui.TextBox`, `button(label: str) -> ui.Button`, `canvas() -> ui.Canvas`, `run()`, `close()`, `set_title(s: str)` |
| `ui.TextBox` | `win.textbox()` | `text() -> str`, `set_text(s: str)` |
| `ui.Button` | `win.button(label)` | `on_click(f: fn())`, `click()` (presses it from code) |
| `ui.Canvas` | `win.canvas()` | `on_draw(f: fn())`, `redraw()`, `width() -> int`, `height() -> int`, `color(r, g, b)`, `line(x1, y1, x2, y2)`, `rect(x, y, w, h)`, `fill_rect(x, y, w, h)`, `text(x, y, s: str)` |
| — | `ui.alert(msg: str)` | a message box with OK |

- Widgets stack top to bottom in the order they are made, full width; buttons keep their height, text boxes and
  canvases share the rest. Tab moves between the text box and the buttons.
- On Windows, a program that uses `ui` is a GUI program with no console, so `print` output is not visible; a panic,
  running out of memory and a `--leak-check` report also show a message box (a stack overflow only ends the
  program with exit code 101 and no box). On Linux, `use ui` programs still have stdout and stderr, so `print`,
  panics, out of memory and `--leak-check` write there and exit 101/102 without a blocking dialog.
- One window per program: a second `ui.window` panics with `only one window is supported`.
- After the window is closed, every widget method panics with `the window is closed`.
- Handlers are plain `fn()` closures, so they cannot use `try`: handle errors with `match`, as above.
- Text boxes use `\n` line endings: `set_text` shows `\n` (and `\r\n`) as line breaks, `text()` gives `\r\n` back
  as `\n`. Strings can also hold `\r` (the `"\r"` escape); a lone `\r` stays as it is.
- Canvas coordinates, sizes and `width()`/`height()` are in 96-DPI units, like the window size: on a display scaled
  to 150%, `fill_rect(0, 0, 100, 100)` covers 150 x 150 pixels, so drawings keep their size next to the text. Lines
  are 1 pixel wide.
- Drawing methods work only inside `on_draw` (elsewhere they panic `draw outside on_draw`); `redraw()` asks for a new
  `on_draw`. `close()` called inside `on_draw` takes effect when that paint ends.
- Handlers that capture the window or its widgets form a cycle, which closing the window breaks. A window that is
  made but never run or closed keeps that cycle, so `--leak-check` reports it as a leak; call `win.close()`.

## Threads and channels

`spawn` runs a function concurrently on a background thread, and typed `channel[T]` queues pass values safely across threads:

    fn worker(ch: channel[int], items: list[int]):
        var sum = 0
        for x in items:
            sum += x
        ch.send(sum)
        ch.close()

    fn main():
        let ch: channel[int] = channel()
        let data = [10, 20, 30]
        let t = spawn(fn():
            worker(ch, data)         # `data` is deep-copied; `ch` is shared
        )
        data.push(999)               # does not affect the worker
        while true:
            match ch.recv():
                some total: print(total)
                none: break
        t.join()

| Type / Built-in | Made by | Methods / Behaviour |
|---|---|---|
| `channel[T]` | `channel()` (type from context) | `send(v: T)`, `recv() -> T?`, `try_recv() -> T?`, `close()` |
| `thread` | `spawn(fn(): ...)` or `spawn(top_fn)` | `join()` |

- Values sent over a channel or captured by `spawn` are deep-copied automatically (mortal heap strings are cloned, internal weak cycles stay connected, and weak fields pointing outside the copied graph become `none`, except to an enum value without a payload, which every thread shares). Channels themselves share one synchronized queue across threads via atomic reference counts.
- `channel[T]` cannot hold `T?` or `T!` directly (wrap them in a struct or enum), and cannot contain `ui.*`, `fn(...)`, or `thread`.
- `spawn` closures cannot capture outer `var` variables or values containing `ui.*`, `fn(...)`, or `thread`.
- `t.join()` waits for thread `t` to finish (a second `join()` is a no-op). Dropping a `thread` handle detaches it without blocking, and returning from `main` waits for all spawned threads before exiting and running `--leak-check`.
- `ui.window` and `ui.alert` can only be called on the main thread (calling them on a spawned thread panics with `ui can only be used on the main thread`).
- Linux console programs with threads remain static ELFs (no libc); `use ui` programs with threads remain dynamic ELFs using GTK 3 and `libc.so.6`.

## Limits

- Calls work only on names: `fs[1]()` and `b.on_click(3)` are not supported; put the function in a local first (`let f = fs[1]` then `f()`).
- A closure argument that spans several lines needs the call's closing `)` on its own line.
- A thread waiting in `recv()` on a channel that nobody closes keeps the program alive after `main` returns, so close your channels.
- A finished thread keeps its resources (such as its stack) while you hold its handle without calling `join()`; join it or let go of the handle.
- Brackets, blocks and chains like `a + b + c` may nest at most 6000 levels deep in one function; deeper source is an error.

## Measured (hello world)

- Binary size: 41601 bytes (the whole runtime is linked in; no dead-code removal yet)
- Elapsed: ~0.2 ms
- Max RSS: ~50 KiB above the measuring process's own baseline (python's `ru_maxrss` reads 12964 KiB for hello vs 12916 KiB for `/bin/true`; the kernel counts the parent's pre-exec image)

## Next

- M7: typo fixer (see the project plan)
