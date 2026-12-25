# Working on the Ruster compiler: guide for AI assistants

For an AI that changes this repository. Read `instructions-ai.md` first: it is short, its numbered rules are binding, and this guide refers to them as "rule 1" to
"rule 12" instead of repeating them. This guide explains how the compiler works, how to add things, how to test and how to find bugs. To *write* Ruster programs, read
`docs/ai/writing-ruster.md`, which is also the most exact description of the language.

`lower.rs::val` means the item `val` in `src/lower.rs`. A test (`run.rs::named_code_exists`) checks that every such name exists. Commands and outputs below were run (not those of the Windows pack); addresses
will differ.

Contents: 1 pipeline · 2 the IR · 3 memory layouts · 4 ownership · 5 calls and registers · 6 writing runtime functions · 7 optimizer · 8 operating system layer · 9 windows (ui) ·
10 recipes · 11 testing · 12 debugging · 13 traps and past bugs · 14 limits · 15 working with the owner

## 1. The pipeline, following one program

```text
fn first(xs: list[int], n: int) -> int:
    return xs[0] + n

fn main():
    print(first([40, 1], 2))
```

`main.rs::real_main` reads the arguments and calls `main.rs::front` (everything that can fail with a compile error), then `lower.rs::lower`, then `codegen.rs::compile_image`, and
writes the bytes (`ruster check` stops after `front`). It runs on a thread with a 512 MiB stack, because the parser, checker and lowering recurse once per nesting level.

**Lexer**, `lexer.rs::lex_with`: `&str` to `Vec<Token>`; `lexer.rs::Token` is `{ tok, line, col }`, counted in characters from 1. Line 2 of the program becomes

```text
Newline Indent Kw("return") Ident("xs") Op("[") Int(0) Op("]") Op("+") Ident("n") Newline Dedent
```

Indentation becomes `Indent`/`Dedent`; inside brackets (`depth > 0`) line ends and indentation mean nothing, except after `fn(...):` at the end of a line inside brackets
(`lexer.rs::ends_fn_header`), which opens a real block. This is why the `)` after a closure block stands on its own line. Keywords are in `lexer.rs::KEYWORDS`, operators in `lexer.rs::OPS`,
longest first.

**Modules**, `modules.rs::load`: reads the entry file and every file it names with `use`, lexes and parses each, and merges them into one `ast.rs::Program`. The items of module `m` are renamed
`m.item` (`modules.rs::qualify`), so later stages know only one flat list; `file` in a declaration says which file it came from. Std modules (`modules.rs::STD`) have no file.

**Parser**, `parser.rs::parse`: recursive descent. One function per precedence level: `parser.rs::or`, `and`, `not`, `cmp`, `add`, `mul`, `unary`, `postfix`, `primary`; statements in
`parser.rs::stmt`; types in `parser.rs::type_level`. `parser.rs::deeper` and `wrap` count nesting and give an error past `parser.rs::MAX_DEPTH`. An `ast.rs::Expr` has `kind`, `line`, `col`, and two cells the
checker fills: `ty` and `wrap`. `Name.Variant` is an enum literal only if `Name` was declared with `enum` (the parser scans the tokens for that first). When a declaration does not parse, `parser.rs::repair`
looks for a keyword typo.

**Checker**, `types.rs::check_with_autofix`: walks the AST without changing it and fills `Expr.ty` (`types.rs::Type`). `types.rs::expr` is the big match over expression kinds; `types.rs::coerce` checks an expression
against an expected type and records in `Expr.wrap` when a `T` is used as `T?` or `T!` (`ast.rs::WrapKind`). All type errors come from here, and checking stops at the first. With
`use autofix` a pass ends at the first fix, `types.rs::apply` changes that one name in the AST, and the pass starts again. Struct and enum types are indexes: `Type::Struct(i)` is `prog.structs[i]`.

**Lowering**, `lower.rs::lower`: typed AST to `ir.rs::Module` (functions, read-only data, zeroed data). One `lower.rs::Cx` per function. A user function `f` becomes `u_f`, and `u_f#clo` plus the data item `clo#f` for use as a
value. `lower.rs::expr` lowers and wraps; `lower.rs::expr_unwrapped` is the big match; `lower.rs::stmt` the statements. Then `runtime.rs::add_runtime` and the other `add_*` functions append the runtime, and `ir.rs::retain_reachable`
drops every function `_start` cannot reach. Our function in IR:

```text
0x401000 u_first params [0, 1]
  b0:
    Copy(2, 0)                          the parameter xs gets its own vreg
    Copy(3, 1)
    Copy(4, 2)                          reading xs ...
    Call(None, "rt_inc", [4])           ... gives a new owned reference (rule 1)
    Const(5, 0)
    Const(6, 2)                         location: file 0 << 32 | line 2
    Call(Some(7), "rt_list_get", [4, 5, 6])
    Call(None, "rt_dec", [4])
    AddO(8, 7, 3, 1)                    on overflow jump to b1
    Call(None, "rt_dec", [2])           the callee releases its parameter
    Ret(Some(8))
  b1:
    Const(10, 2)
    AddrData(9, "msg_overflow")
    Call(None, "rt_panic", [9, 10])
    Jump(1)                             never reached; marks the block as cold
```

**Optimizer**, `opt.rs::plan`: per function; here it removes the `rt_inc`/`rt_dec` pair around `rt_list_get`, folds the constants and gives vregs registers (section 7).

**Code generation**, `codegen.rs::generate`: IR to bytes with the encoder in `x86.rs`; then `codegen.rs::compile_mode` lays out code, rodata and data and patches the addresses:

```asm
401008: mov QWORD PTR [rbp-0x8],rsi      ; xs, the first argument
40100c: mov QWORD PTR [rbp-0x10],rdi     ; n, the second
401010: mov rsi,QWORD PTR [rbp-0x8]
401014: mov edi,0x0
401019: mov r8d,0x2
40101f: call 0x40183c                    ; rt_list_get
401024: mov rsi,rax
401027: mov rax,rsi
40102a: add rax,QWORD PTR [rbp-0x10]
40102e: jo 0x401043                      ; to the panic block
```

**Executable**: `elf.rs::write_static` (console programs: two segments, no sections, no symbols), `elf.rs::write_dynamic` (programs with `use ui`: dynamic linking of GTK), or `pe.rs::write` for Windows.
Code starts at 0x401000 in all three.

Files not named above: `everyday.rs`, `map.rs`, `fs.rs`, `sys.rs`, `thread.rs` (runtime by topic), `show.rs` (`print` and `to_str` of whole values), `equal.rs` (`==` by content, `in`), `autofix.rs` (typo matching), `os_linux.rs`, `os_windows.rs` (section 8), `ui.rs`, `ui_linux.rs`, `ui_linux_widgets.rs`, `ui_linux_apps.rs`,
`ui_windows.rs` (section 9). Outside `src`: `tools/wine.sh` runs Windows programs here, `tools/winpack.sh` builds the owner's test pack, `tools/vscode/` is the VS Code extension: plain JavaScript that calls `ruster check` and `ruster run` and reads the error lines, so their format is an interface (rule 8). Its tests:
`node tools/vscode/test.js`.

## 2. The IR

Definitions with comments: `ir.rs::Inst`. What matters:

- Virtual registers (`V`) are 64-bit words without types: ints, pointers, `f64` bits and booleans (0 or 1) alike. Not SSA: a vreg may be written many times. Nothing takes a vreg's address.
- A function is a list of blocks; block 0 is the entry. Every block ends in one of `Jump`, `Branch` (nonzero goes to the first), `Ret`, `Trap`. `AddO`, `SubO`, `MulO`, `NegO` and `FToInt` can also leave from the middle.
- `Bin` wraps silently. `Div`/`Rem` are raw `idiv`: zero and `i64::MIN / -1` must be excluded before. `Shr` is logical. `Cmp` is signed; for unsigned use `Cond::A`, `B` and so on.
- `Call` names a function of the module; `CallInd` calls an address; `CallImport` a Windows DLL function; `CallSysV` a function of a Linux shared library; `Syscall` a Linux system call.
- `AddrFunc` gives a code address, `AddrData` the address of an item in `rodata` or `data`.
- A new instruction needs an arm in `visit_uses` and `visit_def` (both in `ir.rs`), in `codegen.rs::inst`, and perhaps in `opt.rs::clobbers` and `opt.rs::fold`. The compiler complains about missing arms only in the
  matches without `_`: search for the name of a similar instruction.

## 3. Memory layouts

Every heap object starts with the same 16 bytes. Offsets in bytes; every slot is 8 bytes, also a `bool`.

| Object | Layout | Drop function |
|---|---|---|
| any | `[0]` reference count or a sentinel, `[8]` drop function address (low 32 bits) and weak count (high 32), rule 3 | 0 = nothing to do |
| `str` | `[16]` length in bytes, `[24]` the bytes, no NUL at the end | 0 |
| `list` | `[16]` len, `[24]` capacity, `[32]` pointer to the buffer (8 bytes per element) | `rt_list_drop_refs` or `rt_list_drop_plain`; it also tells `slice` whether elements are refs |
| `map` | `[16]` flags (1 = str keys, 2 = ref values), `[24]` len, `[32]` used, `[40]` entries (key, value, live), `[48]` index, `[56]` capacity; see the head of `map.rs` | `rt_map_drop` |
| struct | field i at `[16 + 8i]` in declaration order (`lower.rs::field_off`); a `weak` field holds the bare target or 0 | `drop#Name`, 0 if no field is a ref |
| enum value | `[16]` variant number, payload i at `[24 + 8i]` (`lower.rs::payload_off`) | `drop_enum#Name` |
| enum variant without payload | the immortal data item `enum#Name#Variant`: no allocation | |
| `T?` | like an enum: tag 0 none (always the immortal `opt_none`), 1 some, payload `[24]` | `rt_drop_payload` if the payload is a ref |
| `T!` | tag **0 ok**, **1 err**; payload `[24]`, for err an `error`; the ok of `!` is the immortal `res_ok_void` | the same |
| `error` | `[16]` message | `rt_error_drop` |
| closure | `[16]` code address, box of captured variable i at `[24 + 8i]` (`lower.rs::cap_off`) | `drop#closure#N` |
| box of a captured variable | `[16]` the value | `rt_box_drop_ref` or 0 |
| thread handle | `[16]` handle of the OS layer, 0 after `join` | `rt_thread_drop` |
| channel | `[0]` -2, `[8]` drop, `[16]` atomic count, `[24]` mutex, `[32]` condition, `[40]` ring buffer, `[48]` capacity, `[56]` head, `[64]` len, `[72]` flags; see `thread.rs::OFF_BUF` and its neighbours | `rt_chan_drop` |
| ui window and widgets | different per target: the head comments of `ui_windows.rs` and `ui_linux.rs` | `ui_window_drop`, `ui_widget_drop` |

- `T?` and `T!` are always heap objects or immortal ones, also `int?`. A tag at `[16]` and payload from `[24]` is what lets `lower.rs::match_stmt` treat enums, optionals and results alike.
- Immortal objects live in rodata with count -1: string literals (`strlit_N`), `opt_none`, `res_ok_void`, `enum#..`, `clo#f`. `rt_inc`/`rt_dec` ignore them. **Never write to an object that may be immortal.** Build a
  constant string object with `fs.rs::str_object`, a length-prefixed text for panics and `rt_write` with `runtime.rs::lp`. They are different: a `str` object at `s` is a length-prefixed text at `s + 16`.
- Sentinels in the count: rule 4. Small objects come from per-size free lists filled from 64 KiB chunks, big ones from the OS (comment "heap" above `runtime.rs::SMALL_MAX`). `rt_mem_alloc` gives **zeroed** memory; `rt_alloc(size, drop)` is
  that plus a header with count 1. Freed objects keep `FREED` in the count until reused, so a double release usually ends in `use after free (compiler bug)` instead of silent damage.
- `ThreadState`, one 8 KiB page per thread, only in programs with threads: offsets in `runtime.rs::TLS_SELF` and following (free lists, pending list, number buffers, live object count). `runtime.rs::rt_slot` gives the address of such a slot, or of the plain
  global when the program has no threads. Reached through `fs:[0]` in static Linux programs, `pthread_getspecific` with ui, `TlsGetValue` on Windows (`os_tls_get` in each OS file).

## 4. Ownership in lowering

Rule 1 in practice: **`lower.rs::val` returns a value you own.** If its type is a ref you must do exactly one of: store it somewhere that owns it, return it, pass it to something that takes ownership, or `dec` it.

| Who gets it | What happens to the reference |
|---|---|
| a user function, a closure call | moves in; the callee releases it at every return |
| a runtime helper | borrowed; the caller releases it after the call |
| `rt_list_push`, `rt_list_insert`, `rt_list_set`, `rt_map_insert`, `rt_chan_send`, `rt_spawn` | the element, value or closure moves in |
| `rt_ui_*` | strings, lists and widgets borrowed; a closure moves in (`lower.rs::ui_call`) |
| `rt_list_get`, `rt_map_slot` | the result is **borrowed**: `inc` it before you release the container |
| `rt_list_pop`, `rt_list_remove`, `rt_str_*`, `rt_list_new` and other makers | the result is owned |

Correct: reading a struct field (`lower.rs::expr_unwrapped`, last arm).

```rust
let o = self.val(x);                       // owned struct
let v = self.f.vreg();
self.push(Load(v, o, off));                // borrowed: the struct still owns it
if ty(e).is_ref() { self.inc(v); }         // now ours, before the struct may go
self.dec(o);
```

Wrong versions, and what you see:

- No `inc`: the first read works, the struct is freed later and releases the field again: `use after free (compiler bug)`, or garbage.
- `dec(o)` before `inc(v)`: works in most tests, fails for `make().name`, where `o` is the last reference.
- No `dec(o)`: a leak report, with more objects than you expect, since what the struct holds leaks too.

Several parts, one of which may leave the function through `try`: owned temporaries must be registered while later parts are lowered. `lower.rs::vals` does it for argument lists. By hand: `mark`, `val_held` or `hold`, lower the rest,
`unhold(mark)`:

```rust
let mark = self.mark();
let l = self.val_held(x);                  // released if `try` in i returns
let iv = self.val(i);
self.unhold(mark);                         // from here on it is yours again
```

Assignments: evaluate the new value first, swap it in, release the old value last (`lower.rs::store`), because releasing can run a drop and because the new value may use the old one (`s = s + "x"`). Compound assignment reads the old value
**before** the right side runs and holds it (`lower.rs::compound`).

Captured variables live in boxes (`lower.rs::declare`). Always go through `read_var`, `read_box` and `store`; a slot in `Cx::boxes` holds the box, not the value. A loop variable gets a new box per iteration.

**Helpers per type.** `copy`, `print`/`to_str` and `==` need code for each type: `copy#T`, `text#T` and `show#T`, `eq#T`, `has#T`. They are IR functions generated on first use, remembered in `Out::made`, by `lower.rs::copy_fn`, `show.rs::text_fn`, `equal.rs::equal` and
`equal.rs::has_fn`. None recurses over the data: each keeps a worklist or a stack of frames in a list (rule 2); the head comments of `show.rs` and `equal.rs` describe theirs. Arguments are borrowed. A new kind of type needs an arm in each of them, and in
`types.rs::type_name`, `resolve`, `incomparable`, `check_sendable` and `Type::is_ref`.

Leaving a scope early (`return`, `break`, `continue`, `try`) calls `lower.rs::release_scopes` and then continues in `lower.rs::dead_block`. A vreg you own that is neither in a scope nor held is invisible to it.

## 5. Calls and registers

| | Internal | Microsoft x64 (`CallImport`, `Abi::Win64`) | System V (`CallSysV`, `Abi::SysV`) |
|---|---|---|---|
| integer arguments | rsi, rdi, r8, r9, r10, r11 (`opt.rs::ARGS`), then pushed right to left | rcx, rdx, r8, r9, then `[rsp+32]`.. | rdi, rsi, rdx, rcx, r8, r9, then the stack |
| float arguments | as bits in the same registers | not supported | xmm0 to xmm7, count in `al` |
| result | rax | rax | rax (a float result in xmm0 is not supported) |
| kept by the callee | rbx, rbp, r12 to r15 | also rsi, rdi, xmm6 to xmm15 | rbx, rbp, r12 to r15 |

- rax, rcx and rdx are scratch in codegen: no vreg lives there. xmm0 and xmm1 are scratch, xmm2 to xmm5 hold float vregs that live across no call.
- Functions the OS calls (window procedures, GTK callbacks, thread entries, the exception handler) are ordinary IR functions whose `abi` is changed after `finish()`. They must not be the target of an internal `Call` (asserted).
- A location argument (`loc`) is `file index << 32 | line`; `rt_panic(msg, loc)` prints it. `lower.rs::loc` makes it.

## 6. Writing a runtime function

Runtime functions are IR built by Rust code with `ir.rs::FnBuilder`. You choose blocks and fill them with `switch_to` and `push`. Helpers, all in `runtime.rs`:

| Helper | Emits |
|---|---|
| `k(f, 5)` | a constant |
| `bin(f, BinOp::Add, a, b)`, `cmp(f, Cond::L, a, b)` | an operation, a comparison (0 or 1) |
| `load(f, p, 16)` | `[p + 16]`; stores are `f.push(Store(p, 16, v))` |
| `call(f, "rt_alloc", vec![a, b])` | a call with a result; without one: `f.push(Call(None, "..".into(), vec![..]))` |
| `data(f, "name")` | address of a rodata or data item |
| `panic_if(f, bad, "msg_x", loc)` | panic when `bad` is nonzero, else go on in a new block |
| `count_loop(f, n, 1, \|f, i\| ..)` | `for i in 0..n`; the body may make blocks of its own |
| `elem_at(f, list, i)`, `elem_addr(f, list, i, loc)` | address of an element, unchecked and checked |
| `str_new(f, len)`, `bytes(f, s)` | a new `str` of that length to be filled, the address of its bytes |
| `fs.rs::result` | a new `ok`, `err` or `some` object |

A complete one, with everything typical in it (`"ab".repeat(3)`; the real one in `everyday.rs` gives `""` for a negative `n` instead of the panic shown here):

```rust
/// rt_str_repeat(s, n, line) -> new str: s, n times; a negative `n` panics.
fn rt_str_repeat() -> Func {
    let mut f = FnBuilder::new("rt_str_repeat", 3);
    let (s, n, line) = (f.param(0), f.param(1), f.param(2));
    let zero = k(&mut f, 0);
    let bad = cmp(&mut f, Cond::L, n, zero);
    panic_if(&mut f, bad, "msg_repeat_negative", line);
    let (len, total, oom, fits) = (load(&mut f, s, 16), f.vreg(), f.block(), f.block());
    f.push(MulO(total, len, n, oom)); // `Bin(Mul, ..)` would wrap
    f.push(Jump(fits));
    f.switch_to(oom);
    f.push(Call(None, "rt_oom".into(), vec![]));
    f.push(Jump(oom)); // rt_oom never returns
    f.switch_to(fits);
    let r = str_new(&mut f, total);
    count_loop(&mut f, n, 1, |f, i| {
        let (off, from) = (bin(f, BinOp::Mul, i, len), bytes(f, s));
        let to = bytes(f, r);
        let to = bin(f, BinOp::Add, to, off);
        f.push(Call(None, "rt_memcpy".into(), vec![to, from, len]));
    });
    f.push(Ret(Some(r)));
    f.finish()
}
```

- The borrow checker refuses `bin(&mut f, .., k(&mut f, 1), ..)`: make the parts first. That is why the code uses tuples of `let`.
- A vreg must be written on every path that reads it. An unwritten one holds garbage, and only sometimes.
- A block that ends in a call that never returns jumps to itself, so that `opt.rs::cold` moves it out of the way.
- Changing a loop variable: `f.push(Bin(BinOp::Add, i, i, one))`.
- No recursion over user data (rule 2). No scratch globals across calls that can run user code (rule 6). In programs with threads no scratch globals at all: `runtime.rs::rt_slot`.
- Where to put it: `everyday.rs` (str and list), `sys.rs` (std functions without system calls), `fs.rs`, `map.rs`, `thread.rs`, or the `os_*` files. Add it to the list in the file's `add_*` function. Unused functions are dropped, **unused data is
  not**: a new text or table goes into `everyday.rs::add_rodata` (added only if its function was kept), or every program grows.

## 7. The optimizer

`opt.rs::plan` works on a copy of one function: `opt.rs::thread_jumps`, `drop_rc_pairs`, `skip_copies`, `fold` (constants, unused pure instructions), `write_directly`, `order` (block order, cold blocks last), `Liveness`, `assign` (registers), then
stack slots for the rest. It returns an `opt.rs::Plan`: for each vreg an `opt.rs::Loc`.

- `opt.rs::drop_rc_pairs` removes an `rt_inc` and its `rt_dec` if nothing between them can release anything. The runtime functions known to be harmless are in its `NO_RC` list. If you change one of those so that it can release or call user code, take it out.
- `opt.rs::clobbers` tells which instructions change the caller-saved registers. A new instruction that calls something must be in it.
- `codegen.rs::Mode`: `Opt` is what users get. `Slots` keeps every vreg in memory and skips the optimizer; `Poison` fills the caller-saved registers with garbage after each call. `RUSTER_CODEGEN=slots` or `poison` selects them.

## 8. The operating system layer

`os_linux.rs` and `os_windows.rs` define the same `os_*` functions with the same meaning; the contract is the head comment of `os_linux.rs`. Errors are negative Linux errno numbers on both (`os_windows.rs::os_win_error` translates). `fs.rs::rt_fs_fail` turns them into
messages. Linux: `os_linux.rs::sys` emits a system call. Windows: `os_windows.rs::imp` calls a kernel32 function and `os_windows.rs::dword` masks a 32-bit result, which you must do (rule 5).

`_start` (in `runtime.rs::add_runtime`) calls `os_init`, `u_main`, waits for threads, checks for leaks and calls `os_exit`. A stack overflow is a fault in the guard page, caught by `os_linux.rs::overflow_handler` on its own stack, on Windows by a vectored exception handler.

Threads (`thread.rs`): `rt_spawn` starts `rt_thread_run` on an OS thread through `os_thread_spawn`. In static Linux programs that is a raw `clone` with an 8 MiB stack (`os_linux.rs::static_thread_spawn`), with ui `pthread_create`, on Windows `CreateThread`. Locks are futexes or
SRWLocks behind `os_mutex_lock` and `os_cond_wait`. `lower.rs::uses_threads` decides per program whether any of this exists; the builders take `threaded: bool`, and without it the runtime must stay byte for byte as it was.

## 9. Windows (ui)

`ui.rs` is the contract: `ui.rs::signature`, `type_of`, `method` for the checker, and `ui.rs::RT` with every runtime function, its number of parameters (with `loc`) and whether it returns a value. `lower.rs::ui_call` calls `rt_ui_<name>(recv, args.., loc)`. Each backend
implements all of `RT`; the unit test `every_ui_function_is_implemented` in both files checks it.

Linux: `ui_linux.rs` has the window, text box, button, canvas and the life cycle; `ui_linux_widgets.rs` everything else (boxes, labels, inputs, lists, menus, timers, dialogs, mouse, keys); `ui_linux_apps.rs` widths set by the program (a copy of the widget's GTK class, see its head comment), text attributes, pictures. Windows: `ui_windows.rs`. The object layouts and how rows and columns share space are in their head comments.

The life of a widget: the window object owns a flat list of everything in it, nested parts, boxes, menu items and timers too. A widget owns its handler closures (up to three slots on Linux: `HANDLER`, `HANDLER2`, `HANDLER3`), the window its `on_key` and `on_close`. Closures often capture the window: a cycle on purpose. Closing the window
breaks it (`ui_linux.rs::ui_on_destroy`, the `WM_NCDESTROY` part of `ui_windows.rs::ui_wndproc`) in a fixed order: first mark the window and every widget closed, then take the handlers out and release them and stop the timers, because a release can run code that uses the widgets. `ui_check_open` at the start of every method
panics after that. A new handler slot, timer or dialog must be in this clean-up.

Changes made by the program must not call handlers, but GTK emits its signals for them too: wrap such a call in `ui_linux_widgets.rs::quietly`.

Calling a handler: load the closure, `rt_inc` it, `CallInd(code, [closure, args..])`, `rt_dec` it. The handler may replace itself or close the window, which releases it, while it runs.

Any Win32 or GTK call that can send messages or signals can run user code before it returns (rule 6). Assume all of them can. Read what you need from the object before the call, check `closed` after it.

## 10. Recipes

Work test first. After each recipe: `cargo test`, byte comparison (section 11), README, and the tables in `docs/ai/writing-ruster.md` (tests fail until a new name is documented there).

### A method of `str` or `list`

As done for `repeat(n) -> str` above. All places:

1. `tests/programs/str_repeat.rus` and `.expected`; for the panic `tests/panics/str_repeat.rus` with the first line `# panic: cannot repeat a str less than 0 times`. Run `cargo test`, see `no method 'repeat' on str`.
2. `types.rs::methods`: add the name to the list of the type (a unit test compares it with the next step).
3. `types.rs::expr`, the `(type, name)` match in the `Method` arm: `(Type::Str, "repeat") => { self.args(&[Type::Int], args, l, c)?; Type::Str }`.
4. `lower.rs::expr_unwrapped`, the arm for methods of `Type::Str` (a list method: the last `Method` arm): `"repeat" => self.call("rt_str_repeat", vec![vs[0], vs[1], line]),`. Both arms get their parts from `lower.rs::vals`, all owned. The str arm releases every ref part after the match. The list arm releases only the list
   itself (`self.dec(l)`): in your line release the other ref arguments the helper borrowed, as `"join"` does, but not an element that moved in, as in `"push"`.
   A helper that copies elements must `rt_inc` them, and only if they are refs: pass `et.is_ref()` as a constant, as `rt_list_new` gets it. The list may be given to its own method (`xs.extend(xs)`).
5. `everyday.rs`: the function of section 6, its name in `everyday.rs::add_everyday_runtime`, its text in `everyday.rs::add_rodata`: `add("rt_str_repeat", "msg_repeat_negative", || lp(b"cannot repeat a str less than 0 times"));`. The `use` line at the top needs `bytes`.
6. `autofix.rs::METHOD_ALIASES` or `OTHER_MEANING`, if other languages have the word with this or another meaning.

### A function of a std module

As done for `os.pid() -> int`:

1. `sys.rs::FNS` and `sys.rs::signature` (for `fs`/`io` the same two in `fs.rs`).
2. Runtime name = `rt_` + module + `_` + function, one parameter more than declared: the trailing `loc` (`fs` and `io` functions have none).
3. If it needs the OS: one version in each `os_*` file, added to `os_linux.rs::add_std_os` and `os_windows.rs::add_std_os`; else in `sys.rs::add_sys_runtime`, which adds things only for modules in use.

```rust
fn rt_os_pid() -> Func {                                  // os_linux.rs
    let mut f = FnBuilder::new("rt_os_pid", 1);
    let r = sys(&mut f, 39, &[]);
    f.push(Ret(Some(r)));
    f.finish()
}
fn rt_os_pid() -> Func {                                  // os_windows.rs
    let mut f = FnBuilder::new("rt_os_pid", 1);
    let r = imp(&mut f, "GetCurrentProcessId", vec![]);
    let r = dword(&mut f, r);                             // rule 5
    f.push(Ret(Some(r)));
    f.finish()
}
```

4. A test program for both targets if the output is fixed, else a test in `tests/run.rs` next to `run.rs::args_env_and_exit_code`. `run.rs::std_modules_import_only_what_they_call` lists the Windows imports.

### A method of a ui widget

As done for `ui.Button.text() -> str`:

1. `ui.rs::method`: `(UiKind::Button, "text") => (vec![], Str, "rt_ui_button_text"),`; `ui.rs::RT`: `("rt_ui_button_text", 2, true)`; a name no widget had before also goes into `ui.rs::METHODS`. A new widget type: `types.rs::UiKind`, `ui.rs::TYPES`, `type_of`, `type_name`.
2. `ui_linux_widgets.rs`: one line in `ui_linux_widgets.rs::add_widgets`: `text_getter("rt_ui_button_text", "gtk_button_get_label"),`. There are such builders for the common shapes: `text_getter`, `bool_setter`, `set_handler`. By hand: `ui_linux_widgets.rs::method` (it checks for a closed window),
   load the GTK widget from the object, `sysv(..)`, `ui_str` to copy a C string into a `str`, `g_free` only for what GTK says you own.
3. `ui_windows.rs`: the same in `ui_windows.rs::add_ui_windows`. Strings go through `ui_wstr` (UTF-16) and come back like in `ui_windows.rs::rt_ui_text`.
4. Lowering needs nothing. A handler (`fn(..)` parameter) moves in: store it, release the one it replaces, and release it when the window closes (both `ui_on_destroy` and `WM_NCDESTROY`, if it has its own slot).
5. A self-test `tools/winpack/ui_<name>.rus` that needs no person: it writes `ok` or what went wrong into a file. One line in `tools/winpack.sh`, one test like `run.rs::linux_ui_click`. Run it on Linux under xvfb and on Windows through Wine (section 11), and look at a screenshot.

### Syntax: an operator or keyword

As done for `a implies b` on `bool`, one level below `or`:

1. `lexer.rs::KEYWORDS` (or `OPS`). A new keyword breaks programs that use the word as a name: search `tests/` and `tools/` first, and say so in the report.
2. `ast.rs::BinOp`.
3. `parser.rs`: a function for its level, called from `parser.rs::expr`; copy `parser.rs::or`, which uses `parser.rs::bin` so nesting is counted.
4. `cargo build` now lists matches without that variant: `types.rs::expr` and `lower.rs::expr_unwrapped`. It does not list those with a `_` arm: the verbs ("combine", "compare") in `types.rs::expr` and `lower.rs::arith`.
5. Lower it. `and`/`or` show how the right side runs only when needed; `in` (`lower.rs::contains`) shows operands that are refs.
6. A new keyword also needs a word in `tools/vscode/syntaxes/ruster.tmLanguage.json`, and so does a new built-in function or type.

A new **statement or expression kind** has to be handled in every walk over the AST: `parser.rs::stmt` or `primary`, `types.rs::stmt` or `expr`, the `Apply` walk in `types.rs`, `types.rs::terminates` and `types.rs::breaks`, the `Q` walk in `modules.rs`, and in `lower.rs`: `expr_threads` or
`stmt_threads`, the `Scan` walk (free names of closures: forget a binding here and closures capture wrongly), `stmt` or `expr_unwrapped`. The compiler finds these, except `terminates` and `breaks`. If the new thing can be written with existing AST nodes, let the parser build those.

### An x86 instruction

1. Method in `x86.rs`. `rr`, `mem`, `ext` and `imm` cover most forms: `pub fn not(&mut self, r: Reg) { self.ext(0xF7, 2, r) }`.
2. Get the truth from objdump, with a high register (r12, r13: they need extra bits), then write the byte test into `x86.rs::objdump_verified_optimizer_forms`:

```sh
printf '\x49\xf7\xd4' > n.bin && objdump -D -b binary -mi386:x86-64 -Mintel n.bin | tail -1
#   0:	49 f7 d4             	not    r12
```

3. Memory operands: test bases rbp, r13 (no form without displacement), rsp, r12 (SIB byte), and displacements 0, 127, 128. Byte registers: rsi and rdi need a REX prefix, or you get dh and bh.
4. Use it in `codegen.rs::inst` through `reg`, `dst` and `st`; never write the destination before the last operand is read. Run the random test with more seeds.

### A panic

Text in rodata (`runtime.rs::lp`; `everyday.rs::add_rodata` if only one function uses it), `panic_if` in the runtime or `lower.rs::panic_block` in lowering, a file in `tests/panics`, the text in README and in section 18 of the other guide. Existing texts are part of the
language (rule 8).

### A compile error or hint

1. `tests/errors/x.rus` with the first line `# error: <text>`.
2. In the parser `err(line, col, "..")` or `self.unexpected("a name")` ("expected a name, found ..."). In the checker `err(..)`, with types shown through `types.rs::show`. For an unknown name use `types.rs::unknown` with the pool of names that would be valid: it adds "did you mean" and the autofix.
3. Say what to write, not only what is wrong: `(write 'x.len()')`. Hints for foreign functions such as `len(x)` are the table `autofix.rs::CALL_HINTS`.
4. New lines in section 17 of the other guide are compiled and compared exactly.

### A typo-fixer alias

A pair (foreign word, our word) in one of the `*_ALIASES` tables in `autofix.rs`: only if both mean exactly the same (rule 12). `strip` to `trim` is right; `substr` to `slice` is not, since the second number means something else: such words go into `OTHER_MEANING`, which suggests but never fixes. A declared name always wins over an alias.
Tests: a line in `run.rs::TYPOS` (used by `run.rs::each_typo_is_suggested_or_fixed`), `unsafe_fixes_are_only_suggested`.

## 11. Testing

`cargo test` takes about 25 seconds and must be green without warnings. While other agents build on the same machine, run one cargo command at a time.

| What | Where |
|---|---|
| programs with expected output, panics, errors | `tests/programs`, `tests/panics`, `tests/errors`; the first two run in all three codegen modes with `--leak-check` |
| encoder bytes, optimizer plan, struct sizes, pools | unit tests in `src/*.rs` |
| IR, PE and ELF structure, threads, ui under xvfb, typo fixer | modules in `tests/run.rs` |
| the examples of `docs/ai/writing-ruster.md` | `run.rs::blocks_do_what_the_guide_says` |

**Leak check.** Always `ruster run x.rus --leak-check`. It counts allocator blocks: a list counts two (object and buffer).

**Random oracle.** For a new method or operator compare with Python on random inputs, from a small alphabet so that matches happen. Mind the differences: `/` and `%` cut toward zero, lengths are bytes, floats print 15 digits. Run it with several seeds:

```python
import random, subprocess, sys
random.seed(int(sys.argv[1]))
word = lambda n: "".join(random.choice("aab,") for _ in range(random.randint(0, n)))
src, want = ["fn main():"], []
for _ in range(500):
    s, t, u = word(12), word(3) or "a", word(2)
    a = random.randint(0, len(s)); b = random.randint(a, len(s))
    src.append(f'    print("{s}".replace("{t}", "{u}") + "|" + "{s}".split("{t}").join("_") + "|" + "{s}".slice({a}, {b}))')
    want.append(s.replace(t, u) + "|" + "_".join(s.split(t)) + "|" + s[a:b])
open("o.rus", "w").write("\n".join(src) + "\n")
r = subprocess.run(["target/debug/ruster", "run", "o.rus", "--leak-check"], capture_output=True, text=True)
got = r.stdout.split("\n")[:-1]
for line, g, w in zip(src[1:], got, want):
    if g != w: print(line.strip(), "->", g, "instead of", w); break
else: print("ok" if len(got) == len(want) and r.returncode == 0 else r.stderr)
```

**Random IR.** After changing `opt.rs`, `codegen.rs` or `x86.rs`:

```sh
RUSTER_FUZZ=1000,400 cargo test random_ir        # first seed, number of seeds; about 10 s
```

**Byte comparison.** A change that should not alter other programs must not alter a byte. Build the base commit elsewhere, then build all test programs with both compilers for both targets, with and without `--leak-check`:

```sh
mkdir -p /tmp/base && git archive <base commit> | tar x -C /tmp/base && (cd /tmp/base && cargo build)
for f in tests/programs/*.rus tests/programs/*/main.rus tests/panics/*.rus tests/panics/*/main.rus tools/winpack/*.rus; do for t in linux windows; do for l in "" --leak-check; do
  /tmp/base/target/debug/ruster build $f --target $t $l -o /tmp/a 2>/dev/null; target/debug/ruster build $f --target $t $l -o /tmp/b 2>/dev/null
  cmp -s /tmp/a /tmp/b || echo "differs: $f $t $l"
done; done; done
```

(A test program that the base cannot compile is reported too.) The four additions above (`repeat`, `os.pid`, `button.text`, `implies`) together change no byte of the existing programs.

**Window programs on Linux** run on a virtual screen. A script for `xvfb-run` can press keys and buttons and take a picture; look at the picture:

```sh
cat > drive.sh <<'EOF'
"$@" & p=$!
sleep 1
w=$(xdotool search --name '^click$' | tail -1)       # by window title
xdotool windowfocus $w; xdotool type --window $w "hi"
sleep 0.3
import -window root shot.png
xdotool mousemove --window $w 150 180 click 1
sleep 0.5
wait $p; echo "exit $?"
EOF
xvfb-run -a -s "-screen 0 800x600x24" bash drive.sh ./click
```

**Windows programs** run under Wine: `tools/wine.sh app.exe`, with a window `xvfb-run -a tools/wine.sh app.exe`. Always use the script: it removes environment variables that make this Wine crash. Set `WINEPREFIX` to a folder of your own; the first start makes it. Wine is not Windows: report "works under Wine".

**The Windows pack**: `bash tools/winpack.sh` (needs the target `x86_64-pc-windows-gnu`) writes the zip for the owner; only their run of it proves that something works on Windows. New files in `tests/programs` and `tests/panics` join by themselves; a new `tools/winpack/ui_*.rus` needs a line in the
script. `bash tools/winpack.sh linux` builds the same pack with Linux programs. After changing `tools/winpack/run.ps1` run its self-test, `PWSH=<path to pwsh> bash tools/winpack/selftest.sh`; "Testing" in `instructions-ai.md` says where to get PowerShell and what the owner sends back.

## 12. Debugging

Programs have no symbols. Save this as `examples/dump.rs` in a throwaway copy (do not commit it); it prints addresses and IR:

```rust
//! cargo run -q --example dump -- file.rus [linux|windows] [part of a function name]
use ruster::{codegen, lower, modules, types};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (mut prog, files, mut fixes, autofix, _) = modules::load(std::path::Path::new(&a[1])).map_err(|e| e.3).unwrap();
    types::check_with_autofix(&mut prog, &autofix, &mut fixes).unwrap();
    let target = if a.get(2).is_some_and(|t| t == "windows") { codegen::Target::Windows } else { codegen::Target::Linux };
    let m = lower::lower(&prog, &files, true, target); // true: as with --leak-check
    let code = codegen::generate(&m, codegen::Mode::Opt);
    for f in m.funcs.iter().filter(|f| a.get(3).is_none_or(|n| f.name.contains(n.as_str()))) {
        println!("{:#x} {} params {:?}", 0x401000 + code.func_off[&f.name], f.name, f.params);
        if a.len() < 4 { continue }
        for (b, insts) in f.blocks.iter().enumerate() {
            println!("  b{b}:");
            for i in insts { println!("    {i:?}"); }
        }
    }
}
```

Disassemble one function. The file has no sections, so `objdump -d` shows nothing; `-b binary` does (file offset 0x1000 is address 0x401000). For a `.exe`, `objdump -d -Mintel app.exe` works directly.

```sh
ruster build x.rus --leak-check -o x
cargo run -q --example dump -- x.rus linux > x.syms          # address, name
A=$(awk '$2=="u_sum"{print $1}' x.syms)
objdump -D -b binary -mi386:x86-64 -Mintel --adjust-vma=0x400000 --start-address=$A --stop-address=$((A+0x70)) x
```

Stop at a function. The first argument is in rsi, the second in rdi; `x/4gx $rsi` shows an object, here a list with count 1, a drop function, length 2 and capacity 4. `bt` works through functions that keep a frame.

```sh
gdb -q -batch -ex "break *$A" -ex run -ex 'x/4gx $rsi' -ex bt ./x
# 0x7ffff7fd7068:	0x0000000000000001	0x0000000000401969
# 0x7ffff7fd7078:	0x0000000000000002	0x0000000000000004
```

**A miscompile** (wrong output, crash). First `RUSTER_CODEGEN=slots ruster run x.rus`. Right with `slots`, wrong without: the optimizer or register allocation; try `poison` too, then compare the IR with the assembly of the smallest function that differs. Wrong in both: lowering or the runtime; read the IR. A test of random IR
that fails prints its seed: `RUSTER_FUZZ=<seed>,1`.

**`panic: stack overflow` may be any crash**: `os_linux.rs::overflow_handler` reports every SIGSEGV that way. Without recursion in the program, it is a wild pointer: `gdb -q -batch -ex run -ex bt -ex 'x/i $rip' -ex 'info registers' ./x` stops at the real place. SIGILL is a `Trap`: a state lowering said cannot happen.

**`use after free (compiler bug)`**: a missing `inc` or a second `dec`. It is reported at the next use, not at the mistake. Read the IR of the function and count: each vreg with a ref needs one release per reference on every path.

**A leak**: make the program small, then list the objects that stay. This prints every allocation that is never freed, with its drop function (what kind of object it is) and the caller:

```sh
at() { awk -v n=$1 '$2==n{print $1}' x.syms; }
A=$(at rt_alloc); N=$(awk 'p{print $1;exit} $2=="rt_alloc"{p=1}' x.syms)
RET=0x$(objdump -D -b binary -mi386:x86-64 --adjust-vma=0x400000 --start-address=$A --stop-address=$N x | awk '$NF=="ret"{sub(":","",$1);print $1}')
cat > x.gdb <<EOF
set pagination off
break *$RET
commands
silent
printf "alloc %#lx drop %#lx from %#lx\n", \$rax, *(long*)(\$rax+8), *(long*)\$rsp
continue
end
break *$(at rt_mem_free)
commands
silent
printf "free %#lx\n", \$rsi
continue
end
run
EOF
gdb -q -batch -x x.gdb ./x 2>/dev/null | awk '$1=="alloc"{a[$2]=$0} $1=="free"{delete a[$2]} END{for(k in a)print a[k]}'
# alloc 0x7ffff7fd7158 drop 0x401000 from 0x401123        -> 0x401000 is drop#Node in x.syms
```

A leak in the *user's* program (a cycle without `weak`) looks the same as one of the compiler. Check the program first.

**A compiler panic** (`unknown function`, `duplicate symbol`, `(compiler bug)` in the text) names a broken invariant: usually a runtime function not added to its `add_*` list or data missing for one target.

## 13. Traps and past bugs

Each of these happened here (see `git log --grep=fix`):

- **Order of evaluation.** `x += f()` where `f` changes `x`; `xs[i] = g()` where `g` shrinks `xs`; the end of `for i in 0..n` evaluated each time. The rules: left to right, the value of a plain `=` first, places looked up again after the right side ran.
- **Aliasing.** `for` over a list that the body changes; a list in itself; `sort_by` with a function that changes the list (it sorts a copy). Runtime functions that call user code must not keep pointers into a buffer across the call.
- **Sentinels.** The mark of a freed object was once a number that a live count could reach; now it is negative, so it must be tested before "negative means immortal". `weak` to an immortal enum value sent to another thread became `none`.
- **Symbols.** A user function named like a generated one: hence rule 7.
- **Lexer.** A `[`, `(` or `-` at the start of the line after a closure block was glued to the closure (`parser.rs::block_ended`). Tabs on empty lines. A byte order mark from Windows editors.
- **Checker speed.** Checking a literal's first element twice doubled the work per nesting level. Deep nesting crashed the compiler: `parser.rs::MAX_DEPTH`.
- **Output.** `write` may write less than asked, or fail with EAGAIN on a non-blocking pipe: `runtime.rs::rt_write_all`.
- **Threads.** Memory freed by another thread never came back to the one that allocates; two threads that fail at once mixed their messages; workers had small stacks. A test that passes once proves little here: run it 100 times with `timeout`.
- **Win32.** 32-bit results with garbage in the upper half; messages that arrive during `CreateWindowExW`; ids like `IDCANCEL` from keys, taken for a button; Esc closing the window through a multi-line edit; `WM_QUIT` eaten by a message box; invalid UTF-8 giving an empty string.
- **GTK.** Floating references need `g_object_ref_sink`; destroying a window inside its own draw callback must wait (`ui_linux.rs::ui_close_idle_cb`).
- **Fixer.** Fixes that changed what a program did (`names = []` for a new variable `name`). Hence rule 12.
- **The environment, not the compiler.** `xvfb-run` sometimes cannot delete its temporary folder and exits with 5 although the program was fine: write the program's own exit code to a file, as `run.rs::run_xvfb` does. `wineserver` died with `free(): invalid pointer` whenever `XDG_RUNTIME_DIR` or `TMPDIR` was set; for a long time
  that was taken for "Wine does not work here". When a tool fails for every program, also for `hello.rus`, look at the environment first.
- **Tests.** Never name a test program after a std module (see `modules.rs` in the table of `instructions-ai.md`).

## 14. Known limits

- Floats print 15 digits, and the last can be off by one (`runtime.rs::rt_float_to_str`). There is no exact shortest form.
- `len`, `slice`, `find` count bytes. Files are not checked to be UTF-8.
- Cycles leak without `weak`; also a closure that captures the variable it is stored in.
- A checker stops at the first error. `types.rs::expr` clones all scopes for each closure body: deep nests of closures in huge functions are slow.
- Functions of tens of thousands of lines keep more vregs in memory (`opt.rs::MAX_BITS`).
- Windows paths over 260 characters fail. Win64 calls with float arguments are not supported by `CallImport`.
- `shortcut:` comments in the source mark further ones with the condition for improving them: `grep -rn "shortcut:" src`.

## 15. Working with the owner

- The owner writes Ruster programs, does not read Rust and tests on a Windows PC. Report in plain words what now works, what was not tested, and exact steps for anything they must do. Never ask them to read a diff.
- Order of authority: the owner's words, the numbered rules, the Decisions in the plan of the milestone, the design spec, this guide. A plan's list of names and texts is exact.
- When something is not decided, choose the option that surprises a beginner least, and write the ruling into your report and, if users can see it, into README and the plan.
- Say "works under Wine" for Windows results until the pack has run on the owner's PC. Do not write "done" about something you did not run.
- Smallest complete change, in the style of the file you are in: dense lines, a comment only for what the code cannot say. No new dependencies: the compiler uses only the standard library.
- Several agents often work at once in separate worktrees: stay in yours, commit small steps, do not push unless told to, add to shared files (`tests/run.rs`, README) at the end so that merges stay easy.
- Nothing personal about the owner goes into the repository.
