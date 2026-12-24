# Ruster — language and compiler design

Date: 2026-12-10 · Status: draft, reviewed, awaiting approval

## 1. Intent

A personal programming language for one user to write **desktop apps on Windows and Linux**.
The apps must **start instantly, use little RAM, and be easy to write**. The language takes the
easy parts of other languages (Python/Nim-like syntax, Go's simplicity, Rust's memory safety,
Swift's automatic memory) and leaves out the hard parts (borrow checker, lifetimes, templates,
inheritance, macros).

The first real program it must build: **a notes app** — a window with a text box and a Save
button, and possibly some drawn graphics.

## 2. Goals, non-goals, anti-goals

**Goals**
- Simple to learn and write; small feature set.
- Native executables: `.exe` (Windows) and ELF (Linux), x86-64.
- Memory-safe in normal code: no use-after-free, no buffer overflow, no null crash, no data race.
- Automatic memory without a garbage collector (reference counting).
- The compiler writes machine code and the executable file itself — no gcc, clang, LLVM,
  assembler or linker needed, on either OS.
- A standard library that can open a window with a text box, buttons and a drawing canvas,
  and read/write files.

**Non-goals (v1)**
- ARM, macOS, 32-bit.
- An optimiser. Correct, simple code generation first.
- User-defined generics, inheritance/classes, macros, operator overloading, async/await.
- Package manager, IDE plugin, debugger info (DWARF/PDB).
- Self-hosting (compiler written in Ruster) — possible later, not planned.

**Anti-goals** (failure even if it technically works)
- The language needs lifetimes/borrow annotations or otherwise feels like Rust to write.
- Normal (non-std) code can corrupt memory or crash on null.
- A program needs an outside toolchain or runtime installed to build or run.
- Console "hello world" is noticeably slow (target: < 10 ms) or uses more than a few MB RAM.
- The notes app uses much more RAM or starts slower than a plain native app on the same OS
  (targets: Windows < 10 MB / < 100 ms; Linux with GTK < 40 MB / < 300 ms).

## 3. Constraints

- Host and target: Windows 10+ and Linux, x86-64.
- Compiler implementation language: Rust (my call: safe, fast, good for compilers).
- Development happens in a Linux container; Windows output is checked structurally there (objdump,
  byte-level tests; Wine does not run in it) and run on the user's PC through a Windows test pack.

## 4. Approaches considered

**Back end** — the user picked **B**.
| | Option | Trade-off |
|---|---|---|
| A | Emit C, let gcc/clang/MSVC finish | Fastest to build, C-speed output; needs a C compiler installed |
| **B** | **Emit x86-64 machine code + write ELF/PE ourselves** | Fully self-contained, no outside tools; most work (two file formats, two calling conventions), output slower than gcc's until optimised |
| C | LLVM | Fast output; huge, painful dependency |

**Memory safety** — the user picked **automatic reference counting (ARC)**.
- Rust-style borrow checker: zero-cost, but it is exactly the "complicated" part. Rejected.
- Tracing GC (Go): simple, but pauses and higher RAM. Rejected.
- **ARC + bounds checks + no null + no raw pointers + message-passing threads**: Rust-level
  safety guarantees, a few % runtime cost, cycles need `weak`.

**UI** — user said "choose yourself"; my pick is **A**.
| | Option | Trade-off |
|---|---|---|
| **A** | **Native widgets: Win32 on Windows, GTK 3 on Linux; graphics on a canvas widget** | Text editing, selection, clipboard, scrolling come free; native look; two OS bindings to write |
| B | Self-drawn UI in a raw window | Identical look, but text rendering/cursor/selection/clipboard built from scratch (months) |
| C | Mix | Worst of both |

## 5. The language (decided shape)

File extension `.rus` (my call; `.rs` is Rust's). Indentation-based blocks, no semicolons.

```
use ui
use fs

struct Note:
    title: str
    body: str

fn main():
    let win = ui.window("Notes", 600, 400)
    let box = win.textbox()
    let save = win.button("Save")
    save.on_click(fn():
        match fs.write("notes.txt", box.text()):
            ok: ui.alert("Saved")
            err e: ui.alert("Could not save: " + e.message)
    )
    win.run()
```

**Values and types**
- Built-in: `int` (64-bit), `float` (64-bit), `bool`, `str` (UTF-8, immutable), `list[T]`,
  `map[K, V]`. Generic only for built-ins.
- User types: `struct` (fields) and `enum` (variants that may carry data, like Rust).
- `T?` = maybe-missing value. There is no null. Must be unwrapped with `if let x = maybe:` or `match`.
- A function with no `->` returns nothing. `-> !` = returns nothing but can fail.
- `T!` = value or error (functions that can fail). `try expr` returns the error to the caller.
  `error` is a built-in struct with `message: str`.
- Static types with local inference: `let x = 5` infers `int`. Function parameters and return
  types are written out.
- `let` = the name cannot be re-assigned; `var` = it can. `let` does not freeze the object itself
  (my call: like Python/JS, simplest to implement and explain).
- **Everything on the heap is a shared reference** (str is immutable, so this only shows for
  list, map, struct): `var b = a` makes both names point at one object; a function receiving a
  list or struct can change it. `copy(x)` makes an independent deep copy. No copy-on-write (my call).
- Functions are values. **Closures capture variables, not values** (my call): a closure sees and
  can change a captured `var`, so a click-counter in a UI callback works as expected. Captured
  variables are moved into a refcounted heap box by the compiler.
- `use name` imports `name.rus` from the same folder, or a std module.

**Indentation inside brackets**: like Python, newlines/indentation are ignored inside `()[]{}`,
**except** that `fn(...):` at end of line opens an indented block even inside brackets; the
lexer pushes a new indentation context and pops it at the matching DEDENT before the `)`.

**Control flow**: `if/elif/else`, `while`, `for x in list` (also a map's keys or a `str`'s
characters), `for i in 0..n`, `match` (enums, `T?`, `T!`, and `int`/`str`/`bool` with literal arms), `return`,
`break`, `continue`.

**Whole values**: `print` and `.to_str()` take every value (`...` where a value contains itself), `==` compares lists, maps,
structs, enums and optionals by content, `x in xs` / `x not in xs` look in a list, a map's keys or a `str`. The rules are in
README "Everyday library".

**Errors at runtime ("panic")**: out-of-bounds index, integer overflow, division by zero,
unwrapping a missing value, **stack overflow** → print message + location, exit code 101.
Never undefined behaviour. Required to make that true:
- Before every `idiv` (`/` and `%`), test for divisor 0 and for `INT_MIN / -1`; branch to panic.
- Stack overflow is caught: Linux `sigaltstack` + SIGSEGV handler; Windows vectored exception
  handler. Frames larger than 4 KB get stack probes (touch each page, like `__chkstk`) on both OSes.
- Freeing a long chain (e.g. a linked list built from an enum) is done iteratively, not recursively.

## 6. Memory model

- `int/float/bool` are copied. Everything else (str, list, map, struct, enum with data, closure)
  lives on the heap with a reference count; the object is freed when the count hits zero.
- **Retain rule** (prevents use-after-free through aliasing): a value read from a heap location
  (field, list element, map value, captured box) and then used as a call argument, method
  receiver or `for` source is retained for the whole call/loop and released after. Every store
  retains the new value before releasing the old one.
- String literals and other static objects are **immortal**: a reserved count value makes
  inc/dec skip them (they live in read-only memory).
- Object header: strong count + weak count. A `weak` field reads as missing once the strong count
  hits zero; the memory is freed only when both counts are zero.
- `copy(x)` keeps a visited map, so cyclic graphs copy correctly instead of recursing forever.
- Counts are **non-atomic** (fast), which is safe because heap objects never cross threads (below).
- Cycles: a struct field can be marked `weak`; a weak field reads as `T?` and does not keep the
  object alive. Cycles without `weak` leak (documented limit, no cycle collector in v1).
- Threads (later milestone): `spawn(fn)` + typed channels. Values sent over a channel **and
  everything a `spawn` closure captures** are deep-copied (my call), so no two threads ever see
  the same object and counts can stay non-atomic. A `spawn` closure that captures a `var` is a
  compile error (the copy would silently stop sharing). UI widget types cannot be sent to or
  captured by another thread (compile error), since GTK/Win32 must be called from the UI thread.
- Raw memory access, syscalls and calls into OS libraries exist only inside the standard
  library (`std/`), never in user code. Std-only features:
  - OS library calls: an IR import call (`CallImport`) made by the Rust-built std modules; the PE
    import table is built from these. (Planned as `extern fn` declarations and a `ptr` type in Ruster
    source; dropped in M3, Ruling E, since std modules are IR, not Ruster.)
  - Compiler-generated C-ABI trampolines so a Ruster closure can be passed as an OS callback
    (WndProc, `g_signal_connect_data`), with the closure pointer as the user-data argument.

## 7. Compiler architecture

One Rust binary, `ruster`:
- `ruster build app.rus` → `app` (Linux) or `app.exe` (Windows); `--target windows|linux` to cross-compile.
- `ruster run app.rus` → build + run.

Pipeline:
1. Lexer (with indentation → INDENT/DEDENT tokens)
2. Parser → AST
3. Name resolution + type checking (errors with file:line:col and a plain-English message)
4. Lowering → a small IR (functions, basic blocks, virtual registers), with refcount inc/dec
   inserted explicitly
5. x86-64 code generation (simple: virtual registers spilled to stack slots; register allocation is later work)
6. Built-in x86-64 instruction encoder
7. Executable writer: ELF64 (Linux) / PE32+ (Windows), with the right calling convention
   (System V on Linux, Microsoft x64 on Windows)

**Runtime** (allocator, refcounting, string/list/map ops, panic): **generated by the compiler**
(built as IR from Rust code inside the compiler), not written in Ruster (my call: keeps M1 small
and avoids needing generics/pointers in the language). `list[T]`/`map[K,V]` operations are emitted
per element type used. Map keys in v1: `int` and `str` only. Allocator sits on `mmap` (Linux) /
`VirtualAlloc` (Windows). The std modules (fs, io, later ui) are built as IR in the compiler, like the runtime.

**OS access**
- Linux console/file programs: **static ELF using raw syscalls**, no libc.
- Linux UI programs: **dynamic ELF** with PT_INTERP `/lib64/ld-linux-x86-64.so.2`, DT_NEEDED
  `libgtk-3.so.0` and `libc.so.6` (not `libgtk-3.so`, which only exists with -dev packages),
  GOT relocations. Entry goes through `__libc_start_main` and exit through `exit()` so libc/GLib
  start-up and shutdown run. Only programs that `use ui` become dynamic.
- Windows: PE with an import table for `kernel32.dll` (always), `user32.dll` + `gdi32.dll`
  (when `use ui`). Programs that `use ui` set the WINDOWS_GUI subsystem (no extra console window). Windows does not allow direct syscalls, so all OS access goes through imports.

## 8. Standard library v1

- `io`: `print`, `read_line`
- `fs`: `read(path) -> str!`, `write(path, text) -> !`, `exists(path) -> bool`
- `ui`: `window(title, w, h)`, `.textbox()`, `.button(label)`, `.canvas()`, `.on_click(fn)`,
  `.text()`, `.set_text(s)`, `alert(msg)`, `.run()`; canvas: `line`, `rect`, `fill_rect`, `text`, `color`,
  redraw callback.
  - Widget handles own a reference to the native object (GTK: `g_object_ref_sink`, released with
    `g_object_unref` when the Ruster count hits zero). Using a widget whose window was destroyed
    panics with a clear message instead of touching freed memory.
  - Strings are UTF-8 in Ruster; converted to/from UTF-16 at every Win32 `...W` call.
  - Text from text boxes is normalised to `\n` line endings on both OSes.
  - Windows text box: send `EM_SETLIMITTEXT` so it is not capped at ~30,000 characters.
  Layout v1: widgets stacked vertically, canvas/textbox fill remaining space (my call).
- `str`, `list`, `map` methods: length, index, slice, push, pop, contains, split, join, to_int, to_str.

## 9. Milestones (each ends with working, tested programs)

1. **Linux console core** — int/bool/str, let/var, functions, if/while/for, lists, structs,
   `print`, ARC, panics. Static ELF. Test: fizzbuzz, list-sorting program.
2. **Rest of the core language** — enums, `T?`, `T!`/`try`, `match`, maps, closures, modules,
   `fs`. Test: a program that reads, edits and writes a file.
3. **Windows output + OS calls** — PE writer, Win64 calling convention, IR import calls,
   C-ABI callback entry, kernel32 imports. Same test suite passes on Windows, run from a test
   pack on the user's PC.
4. **UI on Windows** — `ui` module on user32/gdi32. Test: the notes app.
5. **UI on Linux** — dynamic ELF + GTK 3. Test: the same notes app source, unchanged.
6. **Threads + channels.**
7. **Typo fixer** (user request, after the language is done) — every "unknown name/keyword"
   error suggests the closest match (`did you mean 'count'?`); a file starting with `use autofix`
   gets close typos fixed automatically (≤1 wrong letter for words up to 4 letters, ≤2 for
   longer; keywords, names, fields, methods, types), each fix printed as
   `<file>:<line>:<col>: fixed 'swich' -> 'match'`; ties are an error listing the options;
   common words from other languages map too (`switch`→`match`, `def`/`func`→`fn`,
   `null`/`nil`→`none`, `True`/`False`→`true`/`false`); the source file is never modified.

## 10. Testing

`cargo test` runs every `tests/*.rus` program and compares stdout/exit code with an
`*.expected` file next to it; compile-error tests compare the error message. Windows builds of
the same suite are packed by `tools/winpack.sh` and run on the user's Windows PC. UI milestones: a smoke test that opens the window and exits
after a timer, plus a manual check on the user's PC.

## 11. Left to the builder

- Exact grammar details not shown above (operator precedence, string escapes, comments `#`).
- IR design, stack-frame layout, the allocator's design.
- Crate structure inside the compiler, error-message wording.
- How GTK symbols are bound (hand-written declarations in `std/ui_linux.rus` is fine).
