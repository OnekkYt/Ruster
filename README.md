# Ruster

A compiler written in Rust (std only) that emits Linux x86-64 ELF (static with no libc for console programs; dynamic with GTK 3 for `use ui`) and Windows x86-64 PE executables directly, with no external tools.

## Usage

    cargo build --release
    ./target/release/ruster build app.rus      # writes ./app
    ./target/release/ruster run app.rus        # build and run
    ./target/release/ruster run app.rus -- a b # the same with arguments for the program
    ./target/release/ruster build --target windows app.rus   # writes ./app.exe
    ./target/release/ruster check app.rus      # only looks for errors, writes nothing
    # options: -o <out>, --leak-check (exit 102 and report if objects leak), --target linux|windows

For AI assistants: paste [docs/ai/writing-ruster.md](docs/ai/writing-ruster.md) into a chat (Claude, Gemini, ChatGPT, ...) and it can write Ruster programs.
An AI that changes the compiler reads [instructions-ai.md](instructions-ai.md) and [docs/ai/working-on-ruster.md](docs/ai/working-on-ruster.md).

Colours, a Run button and red underlines for errors in VS Code: `bash tools/vscode/build.sh` makes the extension, see [its README](tools/vscode/README.md).

## Supported now

- Milestone 1: `int`, `bool`, `str`, `list[T]`, structs, functions, `if/elif/else`, `while`, `for`, reference-counted heap values, and checked arithmetic and indexing (panics exit 101 with `panic at file:line: msg`; stack overflow prints `panic: stack overflow`). Errors print `file:line:col: error: msg` and exit 1.
- Milestone 2: `float`; enums and `match`; optionals `T?` (`none`, `if let`, `.unwrap()`); errors `T!` with `error(msg)`, `try` and `ok`/`err` arms; `map[K, V]` (int or str keys, insertion order); closures that capture variables; modules (`use helpers` loads `helpers.rus`); std modules `fs` and `io`, see [Std modules](#std-modules); `str` methods (`slice`, `split`, `find`, `contains`, `to_int`) and list `slice`/`contains`/`join`; `weak` struct fields (parent/child cycles do not leak); `copy(x)` for deep copies that keep shared and cyclic shapes.
- Milestone 3: Windows `.exe` output (`--target windows`). Milestones 4 and 5: windows, text boxes, buttons and drawing with `use ui` on Windows and Linux, see [UI](#ui-windows-and-linux). Milestone 6: [threads and channels](#threads-and-channels). Milestone 7: the [typo fixer](#typo-fixer). Milestone 8: the [everyday library](#everyday-library), the [std modules](#std-modules) `time`, `random` and `os`, `fs.append`, `fs.delete` and `fs.list`. Milestone 9: [more window parts](#ui-windows-and-linux), `print`, `==` and `in` for whole values, `ruster check` and a VS Code extension (`tools/vscode`). Milestone 10: `f"..."` texts, `to_fixed`, constants, `use math`, folders (`fs.make_dir`, `fs.is_dir`, `fs.rename`), `io.write`, more list, map and text methods, pictures and more for windows. Milestones 1 to 8 passed their tests on a Windows 11 PC; milestones 9 and 10 have run on Linux and under Wine only.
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

## Constants

    let WIDTH = 640
    let TITLE = "Snake"
    let GRAVITY: float = -9.81

    fn main():
        print(f"{TITLE} is {WIDTH} wide")

A `let` at the left edge is a constant: one number, text, `true` or `false`, seen in the whole file, also above its line, and as `game.WIDTH` in a file that says
`use game`. Variables and parameters of the same name win where they are declared. Calculations, lists and `var` are not possible there: write a function, or pass a struct.

## Everyday library

    fn main():
        let names = " Zoe, ada,Łukasz ".split(",")
        let clean: list[str] = []
        for n in names: clean.push(n.trim().upper())
        clean.sort()
        print(clean.len(), "names:", clean.join(" "))    # 3 names: ADA ZOE ŁUKASZ
        print(max(3, 7), abs(-2.5), 1e3)                 # 7 2.5 1000.0

`print(a, b, ...)` writes its values on one line with a space between them; `print()` writes an empty line. It takes every
value, and `x.to_str()` gives the same text as a `str`:

    struct Point:
        x: int
        y: int

    fn main():
        let p = Point(x: 1, y: 2)
        print([1, 2], ["a", "b"], {"k": 1.5})            # [1, 2] ["a", "b"] {"k": 1.5}
        print(p, "4".to_int(), "four".to_int())          # Point(x: 1, y: 2) 4 none
        print("points: " + [p, p].to_str())              # points: [Point(x: 1, y: 2), Point(x: 1, y: 2)]

`f"..."` puts values into a text. Between `{` and `}` stands any expression, and its value looks as `print` shows it:

        let score = 12
        print(f"Score: {score}, twice that is {score * 2}")   # Score: 12, twice that is 24
        print(f"{p}: {[p.x, p.y].len()} numbers, {{braces}}") # Point(x: 1, y: 2): 2 numbers, {braces}

- `{{` and `}}` are single braces; `\n`, `\"` and the other escapes work as in every text. Inside the braces quotes need no `\`: `f"{ages["Ada"]}"`.
- The expressions are worked out from left to right. There are no format codes (`{x.to_fixed(2)}` gives 2 digits after the point), no line breaks inside the braces, and an f-string cannot be a `match` arm.
- `f` must stand right before the quote and be a small letter. A text without it stays as it is: `"{score}"` prints `{score}`.

| Value | Text |
|---|---|
| list, map | `[1, 2, 3]`, `{"a": 1, "b": 2}`, `[]`, `{}` |
| struct, enum | `Point(x: 1, y: 2)`, `Shape.Circle(r: 2.0)`, `Shape.Empty`; types of a module without the module's name |
| `T?` | the value itself, or `none` |
| `T!` | the value itself, or `error("message")`; a `-> !` function that went well gives `ok` |
| `error` | `error("message")` |
| `weak` field | `weak Node` or `none`, never what is in it |
| function, thread, channel, window parts | `fn`, `thread`, `channel`, `ui.Button`, ... |

- A `str` on its own prints as it is. Inside a list, map, struct, enum or error it is in quotes, with `\n`, `\t`, `\r`, `\"` and `\\`
  for those characters.
- Where a value turns up again inside itself, the text has `...`. The same value twice side by side is printed twice.
- Values print up to 1000 deep inside each other, then `...` stands for the rest (a chain of 200,000 nodes shows its first
  1000). A list may be as long as you like.

`==` and `!=` compare lists, maps, structs, enums and optionals by what is in them, and `in` looks for a value:

    if Point(x: 1, y: 2) == p and p in points: print("found")
    if "ab" in "cable" and "k" not in {"key": 1}: print("a part of a str, a key of a map")
    if "x".to_int() == none: print("not a number")

- Two maps are equal if they have the same keys with equal values, in any order. Fields that are `weak` are equal if they
  point at the same object (or both at none).
- `x == none` and `x != none` work on every optional. To compare an optional with a plain value, compare it with another
  optional, or use `if let`: `"5".to_int() == 5` is an error.
- Values that contain functions, threads, channels, window parts, errors or `T!` cannot be compared.
- Values that contain themselves are equal if no difference can be reached from them. A list, map, struct or enum value is
  always equal to itself, even with a NaN in it.
- `in` and `not in` stand on the level of the comparisons: `a + b in xs and c not in ys`. `x in xs` and `xs.contains(x)` are
  the same, but `x in xs` works out `x` first.

| On | Methods |
|---|---|
| every value | `to_str()`, the text that `print` writes |
| `str` | `len()`, `slice(a, b)`, `split(sep)`, `find(s) -> int?`, `count(s) -> int`, `repeat(n)`, `contains(s)`, `starts_with(s)`, `ends_with(s)`, `replace(old, new)`, `trim()`, `upper()`, `lower()`, `to_int() -> int?`, `to_float() -> float?` |
| `list[T]` | `len()`, `push(v)`, `pop()`, `insert(i, v)`, `remove(i) -> T`, `reverse()`, `sort()`, `sort_by(f)`, `slice(a, b)`, `contains(v)`, `find(v) -> int?`, `count(v) -> int`, `extend(ys)`, `clear()`, `sum()` (`int` and `float`), `join(sep)` (`list[str]`); `xs + ys` is a new list |
| `map[K, V]` | `len()`, `keys()`, `values()`, `clear()`, `contains(k)`, `get(k) -> V?`, `remove(k) -> bool` |
| `int`, `float` | `int.to_float()`, `float.to_int()`, `float.to_fixed(n) -> str` |
| `int`, `float` | functions `min(a, b)`, `max(a, b)`, `abs(x)`; a function or variable of yours with such a name is used instead |

- `upper` and `lower` change ASCII letters and the letters from `À` to `ž` (U+00C0 to U+017F: Polish, Czech, German, French,
  Spanish, Nordic, Baltic, ...). `ß`, `ı`, `İ`, `ŉ`, `ſ` and `ĸ` have no single counterpart there and stay, like all other alphabets.
- `trim` removes spaces, tabs and line ends at both ends. `replace` changes every occurrence; an empty `old` panics.
- `<`, `<=`, `>` and `>=` on `str` compare by character code: `"Z" < "a" < "ą"`. That is not the order of a dictionary: `sort()`
  puts `Łukasz` after `Zoe`.
- `to_float` takes what a float literal looks like, or a whole number: `"-2.5"`, `"3"`, `"1e-3"`, but not `"+1"`, `" 1"` or `".5"`.
- `find` and `count` compare like `==`. `str.count` does not count overlaps (`"aaa".count("aa")` is 1) and panics for `""`;
  `repeat` of 0 or a negative number gives `""`. `sum()` of an empty list is 0 and panics on overflow.
- `x.to_fixed(2)` is the number as text with exactly 2 digits after the point: `3.14159` gives `3.14`, `1234.5` gives `1234.50`. 0 to 15 digits are possible,
  another number panics. It rounds the exact value, so `2.675.to_fixed(2)` is `2.67` (the nearest `float` is a little less than 2.675); a number exactly in the middle goes to the
  even digit, as in Python: `0.125` gives `0.12`. There is no `-0.00`.
- `list.remove(i)` takes an **index** and gives the item back; it does not look for a value as in Python.
- `sort()` works on `int`, `float` and `str`, in place, smallest first; NaNs go last. For anything else, or another order, say
  what comes first: `people.sort_by(fn(a: Person, b: Person) -> bool: return a.age < b.age)`. Equal items keep their order. Changes that the function
  makes to the list while it is being sorted are lost.
- `min` and `max` of two floats give NaN if either is NaN.
- `1e5` and `2.5e-3` are `float` literals.

## Std modules

    use time
    use random
    use os

    fn main():
        for name in os.args():                 # ruster run app.rus -- Ada Bob
            print(name + " rolls " + random.int(1, 6).to_str())
            time.sleep(500)
        if os.args().len() == 0:
            print("give me some names")
            os.exit(1)

| Function | What it does |
|---|---|
| `fs.read(path) -> str!`, `fs.write(path, text) -> !` | the whole file; `read` leaves out a byte order mark (BOM) at the start, `write` makes the file or starts it again |
| `fs.append(path, text) -> !` | adds to the end, makes the file if needed |
| `fs.delete(path) -> !`, `fs.exists(path) -> bool` | `delete` removes a file or an **empty** folder |
| `fs.make_dir(path) -> !`, `fs.is_dir(path) -> bool` | makes a folder, and the folders before it if they are missing; one that is there already is fine |
| `fs.rename(from, to) -> !` | renames or moves a file or folder. A file at `to` is replaced, a folder there is an error. On Linux both must be on the same disk |
| `fs.list(path) -> list[str]!` | the names of the files and folders in a folder (`"."` is the current one), sorted like `sort()` does, without `.` and `..` |
| `io.read_line() -> str?` | the next line of input, `none` at its end |
| `io.write(text: str)` | prints without a line end, at once: `io.write("Name: ")` |
| `time.now() -> float` | seconds since 1 January 1970 (UTC) |
| `time.ticks() -> int` | milliseconds for measuring: subtract two values. The clock never goes back; a single value means nothing |
| `time.sleep(ms: int)` | waits; 0 or less does not. Other threads go on. On Windows it may wake a few milliseconds early |
| `random.int(lo, hi) -> int` | a number from `lo` to `hi`, both included, each equally likely; panics if `lo > hi` |
| `random.float() -> float` | from 0 up to, but never, 1 |
| `random.seed(n: int)` | from here on the same numbers for the same `n`, on Windows and Linux |
| `os.args() -> list[str]` | the arguments of the program, without its name |
| `os.env(name) -> str?` | an environment variable, `none` if it is not set. Windows ignores upper and lower case in the name |
| `math.pi()`, `math.sqrt(x)`, `math.pow(x, y)`, `math.exp(x)`, `math.ln(x)`, `math.log10(x)` | all of `math` takes and gives `float`. `ln` is the natural logarithm |
| `math.sin(x)`, `math.cos(x)`, `math.tan(x)`, `math.asin(x)`, `math.acos(x)`, `math.atan(x)`, `math.atan2(y, x)` | angles in radians; `atan2` is the angle of the point (x, y) |
| `math.floor(x)`, `math.ceil(x)`, `math.round(x)` | down, up, to the nearest (halves away from 0); add `.to_int()` for an `int` |
| `os.exit(code: int)` | ends the program at once, all threads too; only the low 8 bits of `code` count (0 to 255). There is no `--leak-check` report then |

- Without `random.seed` every run gets other numbers. Threads share one sequence, so a seeded one repeats only if a
  single thread draws. Do not use `random` for passwords or keys.
- `math` gives the same digits on every computer, Windows or Linux, and is at most 0.55 units off in the last of the 16 digits.
  What has no result, like `math.sqrt(-1.0)`, gives `nan`; too large ones give `inf`.
- The compiler does not know that `os.exit` never returns: a function with a result still needs its `return`.
- Without `use`, `time`, `random`, `os` and `math` are ordinary names. If the program's folder has a file `time.rus`,
  `random.rus`, `os.rus` or `math.rus`, `use` of that name means the file, not the std module (only inside that file itself, when it
  is the program, it means the std module). `fs`, `io` and `ui` always are the std modules.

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
| `ui.Window` | `ui.window(title: str, w: int, h: int)` | `run()`, `close()`, `set_title(s)`, `menu(title) -> ui.Menu`, `every(ms: int, f: fn()) -> ui.Timer`, `on_key(f: fn(str))`, `on_close(f: fn() -> bool)`, and everything a box makes |
| `ui.Box` | `row()`, `column()` of a window or box | makes parts inside itself: `textbox()`, `button(label)`, `canvas()`, `label(text)`, `input()`, `checkbox(label)`, `listbox()`, `dropdown(items: list[str])`, `row()`, `column()`; `set_width(w: int)` |
| `ui.Label` | `label(text)` | `text()`, `set_text(s)`, `set_color(r, g, b)`, `set_size(px: int)` |
| `ui.Button` | `button(label)` | `on_click(f: fn())`, `click()` (presses it from code), `set_text(s)`, `set_enabled(b: bool)`, `focus()`, `set_width(w: int)` |
| `ui.Input` | `input()`, one line of text | `text()`, `set_text(s)`, `on_change(f: fn())`, `on_enter(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.TextBox` | `textbox()`, many lines | `text()`, `set_text(s)`, `on_change(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.CheckBox` | `checkbox(label)` | `checked() -> bool`, `set_checked(b: bool)`, `on_change(f: fn())`, `focus()` |
| `ui.ListBox` | `listbox()` | `set_items(items: list[str])`, `selected() -> int?`, `select(i: int)`, `on_select(f: fn())`, `on_open(f: fn())` (double click or Enter), `focus()`, `set_width(w: int)` |
| `ui.DropDown` | `dropdown(items)` | `set_items(items)`, `selected() -> int?`, `select(i: int)`, `on_select(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.Menu` | `win.menu(title)` | `item(label, f: fn())`, `separator()` |
| `ui.Timer` | `win.every(ms, f)` | `stop()`, `set_ms(ms: int)` |
| `ui.Image` | `ui.load_image(path: str) -> ui.Image!` | `width()`, `height()` in pixels |
| `ui.Canvas` | `canvas()` | `on_draw(f: fn())`, `redraw()`, `width()`, `height()`, `color(r, g, b)`, `line(x1, y1, x2, y2)`, `rect(x, y, w, h)`, `fill_rect(x, y, w, h)`, `circle(x, y, r)`, `fill_circle(x, y, r)`, `text(x, y, s: str)`, `on_click(f: fn(int, int))`, `on_drag(f: fn(int, int))`, `on_release(f: fn(int, int))`, `text_size(px)`, `text_width(s: str)`, `line_width(px)`, `image(img, x, y)`, `image_scaled(img, x, y, w, h)`, `set_width(w: int)` |
| — | `ui.alert(msg)`, `ui.ask(msg) -> bool`, `ui.choose(msg, options: list[str]) -> int?`, `ui.open_file() -> str?`, `ui.save_file(name: str) -> str?` | a message; a Yes/No question; a question with a button for each option, `none` if it was closed; the file the user picked, `none` if they cancelled |

- A window and a `column()` stack their parts top to bottom, full width, in the order they are made; text boxes, canvases and
  lists share the free height. A `row()` puts its parts side by side: buttons, labels and checkboxes are as wide as their
  text, the rest shares the free width. `set_width(200)` makes a part of a row exactly that wide (also a button), `0` goes
  back to the rule; in a column it does nothing. Boxes can hold boxes. `tools/winpack/widgets_demo.rus` shows every part.
- Changes made by code (`set_text`, `set_checked`, `select`, `set_items`) do not call the handlers. `set_items` copies the list
  and clears a list's selection; a drop-down then shows its first item. `select(i)` out of range panics.
- `on_close` runs when the user closes the window or the program calls `close()`: give back `false` to keep it open. Ask there
  about unsaved work, the parts still work: `win.on_close(fn() -> bool: return ui.ask("Close without saving?"))`.
- `focus()` gives a part the keyboard; before `run()` it chooses the part that has it first (else the first text box or
  input). After `set_text` the cursor is at the end of an input and at the start of a text box. A click on a canvas takes
  the keyboard from the part that had it, so that `on_key` gets the keys.
- `on_key` gets the typed character (`"a"`, `"ż"`, `" "`), a name (`Left Right Up Down Home End PageUp PageDown Enter Escape
  Backspace Delete F1`..`F12`) or `Ctrl+S`. While the user types into a text box or input, only `Escape`, `F1`..`F12` and Ctrl
  combinations other than C, V, X, A, Z arrive. Tab moves between the parts.
- `every(ms, f)` runs `f` again and again until the window closes; that is also how to look for messages from a thread
  (`try_recv()`), since only the main thread may touch the window. It gives back a timer: `stop()` ends it for good,
  `set_ms(100)` starts a new interval.
- `ui.load_image` reads PNG, JPEG, BMP and GIF (the first picture) files, or says `cat.png: file not found` or
  `cat.png: not a picture`. `image` draws one pixel per unit, `image_scaled` stretches it to `w` x `h`; transparent parts
  stay transparent. Pictures more than 32767 pixels wide or high are not read.
- `text_size` and `line_width` (for `line`, `rect` and `circle`, with round ends) hold until the end of the `on_draw`.
  `text_width` measures in the size set now, outside `on_draw` in the usual one.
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
  are 1 pixel wide unless `line_width` says more.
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

## Typo fixer

An error about an unknown word names the closest word that fits there:

    app.rus:3:11: error: unknown name 'cuont' (did you mean 'count'?)
    app.rus:4:11: error: expected end of line, found `x` (did you mean 'match' instead of 'swich'?)

With `use autofix` among the `use` lines at the top of a file, the compiler corrects such typos itself and goes on:

    use autofix

    struct User:
        name: string

    def greet(u: User):
        switch u.nmae:
            "Ada": println("hi")
            _: print(u.name.length())

    fn main():
        greet(User(name: "Ada"))

It corrects keywords, names of variables, functions, types, fields, methods, enum variants and modules, and common
words of other languages (`def`, `switch`, `null`, `println`, `string`, `append`, ...). Every fix is one line on stderr,
`file:line:col: fixed '<written>' -> '<used>'`, sorted by position, and printed even if an error follows:

    app.rus:4:11: fixed 'string' -> 'str'
    app.rus:6:1: fixed 'def' -> 'fn'
    app.rus:7:5: fixed 'switch' -> 'match'
    app.rus:7:14: fixed 'nmae' -> 'name'
    app.rus:8:16: fixed 'println' -> 'print'
    app.rus:9:25: fixed 'length' -> 'len'

The source file is never changed: correct it yourself when you see the lines. `use autofix` counts only for the file it
is in; a module needs its own. Words that are declared are never touched, so `let switch = 1` stays `switch`.

A word is close enough with one wrong, missing, extra or swapped letter, or two from 5 letters on; one-letter words are
never guessed. If several words are equally close, that is an error: `ambiguous typo 'iu': could be 'io' or 'ui'`.

A fix must not change what your program does, so these stay errors with a suggestion, also with `use autofix`:

| Written | Why it is not fixed |
|---|---|
| `name = ["n"]` when only `names` exists | You may have forgotten `let`, and the fix would overwrite `names`. `totla += 1` is fixed, because `+=` needs an existing variable. |
| `price2` when only `price1` or `price` exists | Names with different digits are different things. |
| `jj` when only `j` exists, `boxes` when only `box` exists | Too many changed letters for a name that short. |
| `tree` for `true`, `one` for `none` | It may be a variable you forgot to declare. For `true`, `false` and `none` only two swapped letters (`ture`) and the words of other languages (`True`, `null`) are fixed. |
| `a xor b`, `xs.top()`, `s.splice(..)`, `s.substr(..)`, `eprintln(x)`, `retry`, ... | They mean something else in other languages (`substr` takes a length, `slice` an end). |
| `xs.sorted()`, `s.lstrip()`, `s.isupper()`, `xs.delete(1)` on a list, ... | They are close to `sort`, `trim`, `upper` and `remove`, but do something else (`delete` may mean the item or its index). |
| `mid(a, b)`, `tax(a, b)` | Close to `min` and `max`, but probably a function you forgot to write. |
| `len(x)`, `str(x)`, `int(x)`, `float(x)`, `sorted(xs)`, `input()`, `range(n)` | The error says what to write instead, such as `x.len()`. |
| `fn mian():` without a `main` | Which function starts the program is your choice. |

Limits: the fixer compares letters, not meaning. If you forget to declare `dy` and there is a `dx`, or call `decode` when
only `encode` exists, it is fixed to that name. Read the `fixed` lines, and leave `use autofix` out of programs where such
a mix-up matters. A file with thousands of typos in one function compiles slowly.

## Limits

- `print` and `to_str` write a part as often as it is reached: a few values that all list each other, or 60 levels that each
  hold the one below twice, make a text too long for the memory. Print the parts, or make such fields `weak`.
- Calls work only on names: `fs[1]()` and `b.on_click(3)` are not supported; put the function in a local first (`let f = fs[1]` then `f()`).
- A closure argument that spans several lines needs the call's closing `)` on its own line.
- A thread waiting in `recv()` on a channel that nobody closes keeps the program alive after `main` returns, so close your channels.
- A finished thread keeps its resources (such as its stack) while you hold its handle without calling `join()`; join it or let go of the handle.
- Brackets, blocks and chains like `a + b + c` may nest at most 6000 levels deep in one function; deeper source is an error.

## Measured (hello world)

- Binary size: 10513 bytes for Linux, 8704 bytes for Windows (only the runtime functions the program uses are linked in)
- Elapsed: ~0.2 ms
- Max RSS: ~50 KiB above the measuring process's own baseline (python's `ru_maxrss` reads 12964 KiB for hello vs 12916 KiB for `/bin/true`; the kernel counts the parent's pre-exec image)
