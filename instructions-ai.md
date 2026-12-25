# Working on Ruster — instructions for AI assistants

Ruster is a small, Python-looking, statically typed language whose compiler (written in Rust, std only, no crates)
writes x86-64 machine code and the executable file itself: static Linux ELF (no libc) and Windows PE32+ (kernel32,
user32, gdi32 imports; bcrypt for `random`, shell32 for `os.args`). Memory is automatic reference counting with iterative freeing; there is no garbage collector
and no `null`. The owner is one person who writes Ruster programs, does not read Rust, and tests Windows builds on
their own PC. Read this whole file before changing anything.

## Where things are

| Path | What it is |
|---|---|
| `docs/superpowers/specs/2026-12-10-ruster-language-design.md` | The design spec: language, memory model, OS access, milestones. The authority. |
| `docs/superpowers/plans/*.md` | One plan per milestone (M1–M8). Each has Global Constraints and a **Decisions** section that fixes syntax/semantics the spec left open — binding. |
| `README.md` | User-facing usage: everyday library, std modules, UI, threads, typo fixer, limits. |
| `docs/ai/working-on-ruster.md` | Guide for changing the compiler: pipeline, layouts, ownership, recipes, debugging, past bugs. |
| `docs/ai/writing-ruster.md` | Self-contained guide for writing Ruster programs. `cargo test` compiles its examples and checks that every built-in name is in it: update it with the language. |
| `src/lexer.rs` → `parser.rs` → `ast.rs` | Source → tokens (INDENT/DEDENT, bracket depth) → AST. An f-string is `FStr` tokens (its texts) with the ordinary tokens of each expression, at their real places, between a `{` and a `}`. Parser pre-scans `enum <Name>` so `Name.Variant` is an enum literal only for declared enums. |
| `src/modules.rs` | `use x` loading (entry folder), qualified names `x.item`; `use fs`/`io`/`ui`/`time`/`random`/`os`/`math` are compiler-built std modules; a file `time.rus`, `random.rus`, `os.rus` or `math.rus` in the folder replaces the last four (`sys::is_std`). Constants (`Program.consts`) are renamed like functions and stored nowhere: `types.rs` and `lower.rs` take the literal at each use. Never give a test program one of these names: it would replace the module for the whole folder. |
| `src/types.rs` | Type checker; fills `Expr.ty` and records implicit wraps (`Expr.wrap`: some/ok/err). All error messages live here. |
| `src/autofix.rs` | Typo matcher: edit distance, alias tables of other languages, which matches are safe to fix (`Match::Fix`) and which only suggested (`Match::Suggest`), message texts. `parser.rs` repairs keywords in the tokens, `types.rs` names in the AST (one per pass), `modules.rs` module names and the positions of the fixes. |
| `src/ui.rs` | `ui` types/methods table (checker side). |
| `src/lower.rs` | Typed AST → IR. Owns the ARC rules (below), closures/capture boxes, match, copy, drop functions. |
| `src/ir.rs` | IR: 64-bit vregs, blocks, `Call`, `CallInd`, `CallImport` (Win64 DLL call), `Syscall` (Linux only), `Abi::{Internal, Win64}`. |
| `src/runtime.rs` | Runtime written as IR built from Rust: allocator, rc, strings, lists, panics, printing, floats, `_start`. |
| `src/map.rs`, `src/fs.rs` | Map runtime; files + stdin runtime. |
| `src/everyday.rs` | Runtime of the everyday `str`/`list` methods: case, trim, replace, comparison, text to float, sorting. Added by `lower` (not `add_runtime`); a table or text only they use goes into its `add_rodata`, which adds it only to programs that kept the function. |
| `src/show.rs` | `print` and `to_str` of whole values: `text#T` and `show#T` per type, made only for the types a program prints, and their runtime `rt_show_*`. A stack of frames instead of recursion; it is also the search for a value inside itself, so it is cut at `MAX_DEPTH` (1000). |
| `src/equal.rs` | `==` by content (`eq#T`, `rt_eq*`) and the search of `in`/`contains` in lists of such values (`has#T`): a worklist, with a union-find for types that can contain themselves. |
| `src/sys.rs` | `time`, `random`, `os`: signatures and runtime (`rt_time_*`, `rt_random_*`, `rt_os_*`); their system calls are in `add_std_os` of the `os_*` files. Data is added only for a module in use, because unused data is not dropped. With `use os` on Linux, `_start` is `start_with_args` and the usual one is `rt_start`. |
| `src/math.rs` | Runtime of `math`: sums of two floats (double-double), only SSE2, so the same bits everywhere; no x87, no `roundsd` (SSE4.1), no FMA. Accuracy: compare with mpmath, see the test program `std_math.rus`. |
| `src/thread.rs` | Threads and channels runtime: `spawn`, `join`, `channel[T]`. The OS threads, locks and thread-local slots are in the `os_*` layer. |
| `src/os_linux.rs`, `src/os_windows.rs` | The `os_*` layer (write/read/exit/alloc/free/open/close/delete/exists/init). Errors are **negative Linux errno numbers on both targets**. |
| `src/ui_windows.rs`, `src/ui_windows_widgets.rs` | Win32 UI runtime: window, message loop, layout, EDIT/BUTTON, canvas + GDI, window procedures (Win64-entered IR functions); the second file has the parts of milestone 9 (labels, inputs, lists, menus, timers, dialogs, mouse, keys). |
| `src/ui_linux.rs` | The same over GTK 3 (System V calls and callbacks). |
| `src/ui_linux_widgets.rs` | Its second part: boxes, labels, inputs, checkboxes, lists, drop-downs, menus, timers, dialogs, mouse and keys. Object layout and box layout are described at the top of `ui_linux.rs`. |
| `src/ui_linux_apps.rs` | Its third part (milestone 10): `set_width`, text sizes and colours, line widths, pictures. |
| `src/x86.rs`, `src/codegen.rs` | Own instruction encoder (every encoding has an objdump-verified byte test) and IR → machine code. |
| `src/opt.rs` | Per function, before codegen: constant folding, dropping `rt_inc`/`rt_dec` pairs that cancel out, block order, liveness, and a register or stack slot for every vreg. The IR is not SSA and nothing can take a vreg's address; keep it that way. |
| `src/elf.rs`, `src/pe.rs` | Executable writers. PE image base is **0x400000** (must stay below 4 GiB, see below). `.rsrc` manifest for GUI builds. |
| `src/main.rs` | CLI: `ruster build|run <file.rus> [-o out] [--leak-check] [--target windows|linux] [-- <program arguments>]`, `ruster check <file.rus>` (errors only; the VS Code extension uses it). |
| `tests/run.rs` | Integration harness (see Testing). |
| `tests/programs`, `tests/panics`, `tests/errors`, `tests/ui` | Test programs (see Testing). |
| `tools/winpack.sh`, `tools/winpack/` | Builds the Windows test pack zip the owner runs on their PC. |
| `tools/vscode/` | The VS Code extension (plain JavaScript, no dependencies); `build.sh` writes `target/ruster-<version>.vsix`. A new keyword, built-in function or type needs a word in `syntaxes/ruster.tmLanguage.json`. |

## Commands

```
cargo build                      # compiler at target/debug/ruster
cargo test                       # everything; must stay green with zero warnings
target/debug/ruster run x.rus --leak-check
target/debug/ruster build x.rus --target windows -o x.exe
bash tools/winpack.sh            # → target/winpack/ruster-windows-tests.zip
cargo build --release --target x86_64-pc-windows-gnu      # ruster.exe (needs: rustup target add x86_64-pc-windows-gnu; apt-get install -y gcc-mingw-w64-x86-64)
cargo build --release --target x86_64-unknown-linux-musl  # portable Linux compiler (rustup target add x86_64-unknown-linux-musl)
```

## Testing

- `tests/programs/x.rus` + `x.expected`: run with `--leak-check`, stdout must match exactly, stderr must be empty, exit 0. Optional `x.stdin` is piped in. A subfolder is one test with entry `main.rus` + `main.expected`.
- `tests/panics/x.rus`: first line `# panic: <substring>`; must exit 101 with that substring on stderr.
- `tests/errors/x.rus`: first line `# error: <substring>` (the header counts as line 1); optional `# target: windows`.
- Programs run with cwd = a temp dir, so file tests use relative paths.
- **Windows programs run here under Wine** with `tools/wine.sh app.exe` (window programs: `xvfb-run -a tools/wine.sh app.exe`; drive them with `xdotool`, take pictures with `import -window root`). Before 2026-12-24 Wine crashed in this container; the cause was an environment variable, see the script. Wine is not Windows (its `GetGuiResources` always gives 0, so the GDI check of `--leak-check` never fires there): also keep the unit/IR tests, byte-layout tests (`offset_of!` mirrors of Win32 structs) and structural PE checks (the strict PE walker in tests/run.rs), and say "works under Wine", not "works on Windows", until the owner's run of the pack on their Windows 11 PC.
- The pack (`tools/winpack.sh`): the owner extracts the zip, double-clicks `RUN-ME.bat` and sends back `ALL-RESULTS.txt` (first line `ALL PASSED: n`, `FAILED: n of m` or `NOT FINISHED: ...`). `files/run.ps1` runs everything in `files/tests.csv` (tests/programs, tests/panics, GUI self-tests, threads 20 times each), closes the panic boxes itself, tests `ruster.exe` (also: it must build the same bytes as the Linux compiler) and stops a program after 60 s. `READ-ME.txt` holds the steps and the short by-hand part. New files in tests/programs and tests/panics join by themselves; a new `tools/winpack/ui_*.rus` needs a line in `tools/winpack.sh`.
- After changing `tools/winpack/run.ps1`: `PWSH=<path to pwsh> bash tools/winpack/selftest.sh` (PowerShell 7 for Linux: the `linux-x64.tar.gz` of its GitHub releases, unpacked anywhere). The script must stay ASCII and work with Windows PowerShell 5.1.
- `RUSTER_CODEGEN=slots` (every vreg in memory, no optimisation) and `=poison` (calls destroy every register they may change) in the environment select other codegen modes. They exist for tests only: a program must behave the same in all three. `RUSTER_FUZZ=<seed>,<count> cargo test random_ir` runs more random IR than `cargo test` does; do that after touching `opt.rs` or `codegen.rs`.
- After any change: console programs must stay **byte-identical** unless the change is meant to alter them — build `tests/programs` for both targets from `git archive <base>` in a scratch dir and compare.

## Rules that are easy to break

1. **Ownership ("owned everywhere").** Every expression of ref type yields an owned (+1) value; reading a local/field/element incs. User-function args are moved (callee releases ref params at every return). Runtime-helper args are borrowed (lowering releases the temps after the call). Stores: evaluate the new value, swap it in, release the old one. Closures passed to `ui` (`on_click`, `on_draw`) are moved into the runtime. Run every new program with `--leak-check`.
2. **Freeing is iterative** (pending list in `rt_dec`); drop functions only dec, never recurse. Never add recursion over user data structures. `print` and `to_str` keep a stack of frames (`src/show.rs`), and `copy` (and the copy made for `spawn` and `send`) is a worklist: `rt_copy_begin`/`_push`/`_finish` with a `copy#T` (makes the empty copy) and a `copy_fill#T` (fills its children) per type.
3. **Header word `[8]` packs the drop-function address (low 32 bits) with the weak count (high 32).** All code must stay below 4 GiB — that is why the PE image base is 0x400000; codegen asserts it. Read the drop address only through `drop_addr`.
4. **rc sentinels:** `i64::MIN` = freed (poison), `i64::MIN+1` = zombie (weak target gone), `-1` = immortal (rodata), `-2` = `ATOMIC_OBJ` (a channel: shared by threads, its real count is at `[16]` and only changed atomically). Check freed/zombie before any "negative" test. Only threaded programs have a `-2` path in `rt_inc`/`rt_dec`; every other object belongs to one thread, so its count is a plain one.
5. **Microsoft x64 calls (`CallImport`):** 16-byte aligned rsp at the call, 32-byte shadow space, args 5+ at `[rsp+32]…`. Mask every 32-bit return (BOOL/DWORD/UINT/int; ATOM = 16-bit) before using it; HANDLE/HWND/pointers/LRESULT are 64-bit. Win64-entered IR functions (window procedures, the exception handler) save rsi/rdi, because any internal function may write them; every function, of any `Abi`, saves the ones of rbx/r12–r15 it writes; nothing ever writes xmm6+ (`opt::XMM`). `callee_saved_registers_survive` and the random IR test check this.
6. **Re-entrancy:** no global scratch slot may be read after a call that can re-enter Ruster code (SendMessageW, SetWindowTextW, MessageBoxW, DispatchMessageW, CreateWindowExW, DestroyWindow, MoveWindow, InvalidateRect…). Use per-call buffers (`rt_mem_alloc`) or vregs.
7. **Generated symbol names** use `#` separators (`enum#E#V`, `drop#S`, `clo#f`, `u_f#clo`) so they can never collide with user names; codegen asserts uniqueness.
8. **Panic and error texts are exact** and tested; the lists are in the plans' Global Constraints. Keep `file:line:col: error: msg` (exit 1) and `panic at file:line: msg` (exit 101); `--leak-check` leaks exit 102.
9. **UTF-8 everywhere** in Ruster strings; UTF-16 only at `...W` calls (invalid UTF-8 becomes U+FFFD there, never an empty string). Text boxes use `\n` inside Ruster.
10. **Linux console binaries have no libc** and use raw syscalls only through `os_linux.rs`; `Syscall` must never reach a Windows build (asserted).

11. **Threads** (only in programs that use `spawn` or `channel`; `threaded` in the runtime builders, and without it the runtime must not change):
    - Per-thread runtime state (free lists, pending list, number buffers, leak counter) is reached through `rt_slot`/`os_tls_get`, never through a global.
    - The free lists are per thread. A list that reaches 16 KiB becomes the thread's spare list, and the spare it replaces goes to the global `shared_lists` under `heap_lock`, where a thread that runs dry takes it: a block may be freed on another thread than the one that allocated it.
    - `panic_lock` holds the thread id of its owner and is never released: the first failing thread reports and ends the process, the others sleep. The owner may enter again (a panic can run out of memory or stack while reporting). Every path that reports and exits must call `rt_panic_enter` first.
    - Values cross threads only as deep copies (`rt_send_copy`), except channels and immortal objects.
12. **A typo fix must never silently change what a program does.** When in doubt return `Match::Suggest`. The rules are in the M7 plan's Decisions; `unsafe_fixes_are_only_suggested` in tests/run.rs has one case for each.

## How work is done here

- Each milestone: a plan in `docs/superpowers/plans/` (Goal, Global Constraints, Decisions, Review Focus, tasks with interfaces and tests) → one implementer per task → an independent review per task → fixes → a final whole-milestone review → one fix wave → the owner runs the Windows pack → fast-forward `main`.
- Work on the branch the session names (so far `claude/nice-curie-3z4s5y`); `main` is fast-forwarded only after a milestone passes the owner's Windows run. Commit messages end with the attribution lines the session asks for.
- TDD: write the failing test first (program + `.expected`, a panic header, an error header, or a byte test), see it fail, then implement.
- Prefer the smallest change that fully works; follow the existing pattern in the file you touch (e.g. new std functions follow `fs`/`io`; new `ui` methods follow `src/ui.rs` + `rt_ui_*`).
- Record judgment calls ("rulings") in your report and in the plan or README when users can see them.
- The owner is not a Rust reader: explain results in plain words, give exact steps for anything they must run, and say what was not tested.

## Status and what's next

- Done: M1 Linux console core, M2 core language (floats, enums/match, `T?`, `T!`/try, maps, closures, modules, files/stdin, weak, copy), M3 Windows `.exe` output + `ruster.exe`, M4 Windows UI (window, text box, buttons, canvas), M5 Linux UI (GTK 3, dynamic ELF; plan `docs/superpowers/plans/2026-12-15-m5-linux-ui.md`), M6 threads + channels and M7 typo fixer (`use autofix`), M8 everyday library (`print` with several values, more `str`/`list` methods, `min`/`max`/`abs`, exponent floats; plan `docs/superpowers/plans/2026-12-24-m8-everyday-library.md`) and std modules `time`, `random`, `os`, `fs.append`, `fs.delete`, `fs.list`; M6 to M8 only on this branch.
- **Run on Windows 11:** everything up to `2a16ac1` (M1–M8 and the optimizer in `src/opt.rs`), 281 of 281 pack tests on 2026-12-24. `main` is there. Later, and so far only on Linux and under Wine: M9 (window parts, plan `docs/superpowers/plans/2026-12-24-m9-ui-widgets.md`), `print`/`to_str` of whole values, `==` by content, `in`, `ruster check`, M10 (plan `docs/superpowers/plans/2026-12-24-m10-apps.md`). Next: the owner runs a new pack, then `main` is fast-forwarded. No further milestone is planned.
- Known limits are listed in README "Limits" and the plans' deferred items (e.g. Windows paths > 260 chars, decimal printing 15 digits, moving an open window to a monitor with another scale).

## Notes from the M5 handoff (M5 is done; kept for reference)


- This container has GTK 3 (`/usr/lib/x86_64-linux-gnu/libgtk-3.so.0`) and `Xvfb`/`xvfb-run`, so Linux GUI programs can be **run and tested here** headless (`xvfb-run target/debug/ruster run x.rus`) — unlike Windows. They may be missing in a fresh container: `apt-get install -y libgtk-3-0t64 xvfb`.
- Needed pieces (spec §7–§8): a dynamic ELF writer for programs that `use ui` (PT_INTERP `/lib64/ld-linux-x86-64.so.2`, PT_DYNAMIC, DT_NEEDED `libgtk-3.so.0` `libgobject-2.0.so.0` `libglib-2.0.so.0` `libcairo.so.2` `libc.so.6`, symbols bound through a GOT; console programs must stay static and byte-identical); a System V C-call IR instruction next to `CallImport` (args rdi rsi rdx rcx r8 r9 then stack, rsp 16-aligned, `al` = number of vector args for varargs, **double args in xmm0–7** — cairo needs them); an `Abi::SysV` entry for GTK signal callbacks (callee-saved rbx rbp r12–r15; codegen does not touch them); entry through `__libc_start_main` and exit through `exit()` for GUI programs.
- Suggested mapping keeping the same `ui` API: GtkWindow + vertical GtkBox (text views and drawing areas expand, buttons don't), GtkTextView in a GtkScrolledWindow, GtkButton "clicked", GtkDrawingArea "draw" with cairo (`cairo_set_source_rgb`, `move_to/line_to/stroke`, `rectangle/fill`, `show_text`), GtkMessageDialog for `ui.alert`, `gtk_main`/`gtk_main_quit` on "destroy". GTK already uses logical (96-DPI) units, matching the M4 canvas-unit ruling. Keep the M4 lifetime rule: on destroy set closed flags first, then release callbacks; `g_object_ref_sink`/`g_object_unref` for native objects.
- Reuse the M4 self-test programs in `tools/winpack/ui_*.rus` as Linux tests run under `xvfb-run` in `cargo test`; the notes program must build and behave the same on both targets.
