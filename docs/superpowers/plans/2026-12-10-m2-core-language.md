# Milestone 2: Rest of the Core Language — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the rest of the core language — floats, enums + `match`, optional values `T?`, errors `T!`/`try`, maps, str/list methods, closures, modules, files/stdin, `weak` fields and `copy(x)` — so a real command-line program (read a file, edit it, save it) can be written in Ruster.

**Architecture:** Extends the milestone-1 pipeline in place (lexer → parser → checker → lower → IR → codegen → ELF). `T?` and `T!` are built-in enums using the same heap representation as user enums. Closures are heap objects holding a code address plus boxes for captured variables. All new runtime code is IR built in `src/runtime.rs`, as in M1. Ownership follows M1's "owned everywhere" rule throughout.

**Tech Stack:** Rust (stable), std only. Linux x86-64 syscalls, no libc.

**Spec:** `docs/superpowers/specs/2026-12-10-ruster-language-design.md` (sections 5, 6, 8). M1 plan for existing conventions: `docs/superpowers/plans/2026-12-10-m1-linux-console-core.md`.

## Global Constraints

- Everything from the M1 plan's Global Constraints still holds (static ELF, no crates, error/panic formats, exit codes 1/101/102, immortal statics, iterative freeing, `--leak-check` on every test program with empty stderr).
- New panic messages (exact): `unwrapped a missing value`, `key not found`, `float out of range`, `out of memory` (exists), `called unwrap on an error: <message>`.
- No null in user code: missing values are only `T?`.
- Map keys: `int` and `str` only (`map key must be int or str`).
- Cycles through `weak` fields do not leak; other cycles leak (documented v1 limit).
- `match` must be exhaustive or end with `_:` (`match is missing 'X'`).
- No implicit int↔float conversion (`expected float, found int`).

## Decisions (syntax and semantics fixed by this plan — my calls, the spec left them open)

```
enum Shape:                          # variants: positional-free named fields, like structs
    Circle(r: float)
    Rect(w: float, h: float)
    Empty

let s = Shape.Circle(r: 2.0)         # construction is qualified
match s:                             # match is a statement
    Circle(r): print(r)              # an arm body is a block or one statement after ':'
    Rect(w, h):                      # payload binds positionally, by declaration order
        print(w * h)
    _: print("other")

let a: int? = 5                      # T auto-wraps into T?
let b: int? = none
if let x = a:                        # binds x only when present
    print(x)
match b:
    some x: print(x)
    none: print("nothing")
print(a.unwrap())                    # panics `unwrapped a missing value` on none

fn half(n: int) -> int!:             # value or error
    if n % 2 == 1:
        return error("odd")          # error(msg) makes an error; `error` type has .message
    return n / 2                     # T auto-wraps into ok
fn twice(n: int) -> int!:
    let h = try half(n)              # on error: return it from twice
    return h * 2
match half(3):
    ok v: print(v)                   # `ok:` (no binding) for `-> !` functions
    err e: print(e.message)

let m: map[str, int] = {}            # literal {"a": 1, "b": 2}; empty needs a declared type
m["a"] = 1; print(m["a"])            # m[k] panics `key not found`; m.get(k) -> V?
for k in m: print(k)                 # keys in insertion order

let add = fn(a: int, b: int) -> int: return a + b    # closures; type `fn(int, int) -> int`
var count = 0
let inc = fn():                      # a block inside brackets/args also works
    count += 1                       # closures capture variables (not values)
inc(); print(count)                  # 1
let f: fn(int) -> int = double      # a named function is a value too

use helpers                          # top of file; loads helpers.rus from the same folder
helpers.greet("x")                   # module items are always qualified
use fs                               # std modules: fs, io
let text = try fs.read("notes.txt")  # fs.read -> str!, fs.write(path, text) -> !, fs.exists -> bool
let line = io.read_line()            # -> str? (none at end of input), no trailing newline

struct Node:
    kids: list[Node]
    weak parent: Node                # reads as Node?; does not keep the parent alive
let c = copy(n)                      # deep copy, handles cycles
```

- One statement may follow `:` on the same line anywhere a block is expected (`if x: print(1)`).
- A `for` loop variable is a fresh binding per iteration (a closure made in iteration i sees i's value).
- Float literals: `digits.digits` (e.g. `1.0`, `0.25`); `print`/`to_str` use up to 15 significant digits, trailing zeros trimmed but at least one decimal (`2.0`, `0.1`, `1.5e20` when exponent ≥ 15 or < -5), `inf`, `-inf`, `nan`. `int.to_float()`, `float.to_int()` (truncates; panics `float out of range` for NaN/±inf/out of i64).
- `str` methods: `len`, `slice(a, b)` (byte offsets; out of range → `index out of bounds`), `contains(t)`, `split(sep) -> list[str]` (empty `sep` → panic `empty separator`), `to_int() -> int?`, `find(t) -> int?`. `list[str].join(sep) -> str`. `list[T].slice(a, b)`, `list[T].contains(x)` for T in int/bool/str/float.
- Equality `==` stays limited to int, bool, str, float.

**Deferred to later milestones:** Windows output (M3), UI (M4–M5), threads (M6), user generics, methods on user types, `match` as an expression, string indexing by character.

## Review Focus

1. **Ownership of bound match/if-let payloads** — a `str`/list payload bound in an arm, used, then the arm ends via `return`/`break`; expected: no leak, no use-after-free. Tests in Tasks 2–4.
2. **`try` early return** inside nested loops with live ref locals; expected: all locals released, error propagated intact. Test in Task 4.
3. **Map churn** — 10,000 inserts, removes of every other key, re-inserts; expected: correct lookups, insertion order of live keys preserved, no leak. Test in Task 6.
4. **Closures and loops** — closures made in a `for` loop each see their own loop value; a closure stored in a list outlives the function that made it; expected: correct values, no leak. Test in Task 7.
5. **Float edge cases** — `0.0 / 0.0` compared with itself (`==` false, `!=` true), `-0.0` printing (`-0.0`), repeated `* 10.0` overflowing to print `inf`, `(0.1 + 0.2).to_str()` == `0.3`. Test in Task 1.

---

## File Structure

Existing files grow; new files only where a unit is new:
```
src/lexer.rs      float literals, `none`/`match`/`enum`/`use`/`some`/`ok`/`err`/`try`/`weak` keywords, `{ }`, blocks inside brackets
src/ast.rs        new nodes (see each task)
src/parser.rs     new syntax
src/types.rs      new Type variants and rules
src/lower.rs      lowering for new constructs
src/runtime.rs    float print, enum/option/result helpers, str/list methods, closures, weak, copy
src/map.rs        NEW: runtime IR for the hash map (large enough to stand alone)
src/fs.rs         NEW: runtime IR for files and stdin
src/modules.rs    NEW: loading `use`d files into one Program
src/x86.rs, src/ir.rs, src/codegen.rs   SSE float instructions
tests/...         new programs/panics/errors per task
```

`Type` gains: `Float, Enum(usize), Option(Box<Type>), Result(Box<Type>) /* Result(Void) = "!" */, Error, Map(Box<Type>, Box<Type>), Fn(Vec<Type>, Box<Type>)`. `is_ref()` is true for every new variant except `Float`.

---

### Task 1: Floats

**Files:** Modify `src/lexer.rs`, `src/parser.rs`, `src/ast.rs`, `src/types.rs`, `src/x86.rs`, `src/ir.rs`, `src/codegen.rs`, `src/lower.rs`, `src/runtime.rs`; Create `tests/programs/floats.rus+.expected`, `tests/panics/float_to_int_nan.rus`, `tests/errors/mix_int_float.rus`

**Interfaces:**
- Produces: `Tok::Float(f64)`, `ExprKind::Float(f64)`, `Type::Float`. Floats travel as raw IEEE bits in the normal 64-bit vregs.
- IR: `FBin(FOp, V, V, V)` with `FOp::{Add, Sub, Mul, Div}`, `FCmp(FCond, V, V, V)` with `FCond::{Eq, Ne, Lt, Le, Gt, Ge}` (any comparison with NaN is false except `Ne`, which is true), `IntToF(V, V)`, `FToInt(V, V, BlockId)` (jumps to the block when NaN/inf/out of i64 range), `FNeg(V, V)` (flips the sign bit; `-0.0` prints `-0.0`).
- Encoder: `movq_xr(xmm, reg)`, `movq_rx(reg, xmm)`, `addsd/subsd/mulsd/divsd(xmm, xmm)`, `ucomisd(xmm, xmm)`, `cvtsi2sd(xmm, reg)`, `cvttsd2si(reg, xmm)` — each with an objdump-verified byte test; `Cond` gains `A=7, Ae=3, B=2, Be=6, P=0xA, Np=0xB`.
- Runtime: `rt_float_to_str(bits) -> str`, `rt_print_float(bits)`; methods `int.to_float()`, `float.to_int()`, `float.to_str()`.

- [ ] **Step 1: Failing tests.** `floats.rus` prints, one per line: `1.5 + 2.25` → `3.75`; `10.0 / 4.0` → `2.5`; `2.0` → `2.0`; `0.1 + 0.2` → `0.3`; `-0.0` → `-0.0`; `100000000000000000000.0 * 10.0` → `1e21`; starting from `1.0`, multiplying by `10.0` 400 times → `inf`; `let n = 0.0 / 0.0` then `n == n` → `false`, `n != n` → `true`, `n.to_str()` → `nan`; `7.9.to_int()` → `7`; `(-7.9).to_int()` → `-7`; `3.to_float() / 2.0` → `1.5`; `0.000001` → `1e-6`; `123456.789` → `123456.789`. `float_to_int_nan.rus`: `# panic: float out of range`. `mix_int_float.rus`: `1 + 1.0` → `# error: cannot add int and float`.
- [ ] **Step 2: Run** `cargo test` — FAIL.
- [ ] **Step 3: Implement** lexing (`1.5`; `1.` and `.5` are not floats), checking (arith/compare only same type; unary `-` on float), IR + encoder + codegen, lowering, runtime printing. Printing algorithm: handle nan/inf/sign; scale |x| by powers of ten into [1e14, 1e15) counting the decimal exponent, round to an integer (15 significant digits), strip trailing zeros, then place the decimal point or use `e` form (`<digits>e<exp>`, mantissa with a `.` only if it has more than one digit).
- [ ] **Step 4: Run** `cargo test` — PASS.
- [ ] **Step 5: Commit** `feat: floats`

### Task 2: Enums, match, one-line blocks

**Files:** Modify lexer, parser, ast, types, lower, runtime; Create `tests/programs/{enums,inline_blocks}.rus+.expected`, `tests/errors/{match_missing,enum_unknown_variant}.rus`

**Interfaces:**
- AST: `EnumDecl { name, variants: Vec<(String, Vec<(String, TypeExpr)>)>, line, col }` in `Program.enums`; `StmtKind::Match { subject: Expr, arms: Vec<MatchArm> }`; `MatchArm { pat: Pattern, body: Vec<Stmt> }`; `Pattern::{ Variant { name: String, binds: Vec<String> }, Wildcard }` (Task 3/4 add `Some(String)`, `None`, `Ok(Option<String>)`, `Err(String)`); `ExprKind::EnumLit { enum_name, variant, fields: Vec<(String, Expr)> }` parsed from `Name.Variant(...)` / `Name.Variant` when `Name` is uppercase.
- Representation (shared by Tasks 3–4): enum object = header + `[16] tag: int` (variant index in declaration order) + `[24 + 8*i]` payload field i. Payload-less variants are one immortal rodata object each, symbol `enum_<E>_<V>`. One drop fn `drop_enum_<E>` that switches on tag and decs that variant's ref fields.
- Match lowering: evaluate subject into an owned hidden local; load tag; jump per arm; each bound name is an owned local (inc'd payload) in the arm's scope; subject released after the match.

- [ ] **Step 1: Failing tests.** `enums.rus`: the `Shape` example with `area(s: Shape) -> float` via match, a list of shapes summed, an enum with a `str` payload matched and printed, `_` arm, arm ending in `return` with a bound str (no leak). `inline_blocks.rus`: `if true: print(1)`, `while i < 2: i += 1`, `for x in xs: print(x)`. Errors: missing arm → `match is missing 'Empty'`; `Shape.Square` → `enum 'Shape' has no variant 'Square'`; wrong bind count → `variant 'Rect' has 2 fields`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — PASS.
- [ ] **Step 5: Commit** `feat: enums and match`

### Task 3: Optional values `T?`

**Files:** Modify lexer, parser, ast, types, lower, runtime; Create `tests/programs/optionals.rus+.expected`, `tests/panics/unwrap_none.rus`, `tests/errors/{optional_misuse,none_untyped}.rus`

**Interfaces:**
- `TypeExpr::Option(Box<TypeExpr>)` from `T?`; `Type::Option`. `ExprKind::None`; `StmtKind::IfLet { name, value: Expr, then: Vec<Stmt>, els: Option<Vec<Stmt>> }`; `Pattern::Some(String)`, `Pattern::None`.
- Representation: built-in enum, tag 0 = none (one shared immortal rodata object `opt_none`), tag 1 = some with payload at `[24]`. Drops: `rt_opt_drop_ref` (decs payload), plain options use drop 0.
- Implicit wrap: wherever a `T?` is expected and a `T` is given (let with type, assignment, argument, return, field, list element), the checker records it and lowering wraps (`rt_alloc` + tag 1 + move payload). `none` needs an expected `T?` type (`cannot infer the type of none`).
- Method `.unwrap()` on `T?` → owned payload or panic `unwrapped a missing value`.

- [ ] **Step 1: Failing tests.** `optionals.rus`: `find(xs: list[str], s: str) -> int?` returning index or none; `if let`/`else`; `match some/none`; optional str field in a struct set to none and to a value; `list[int?]`; unwrap of some. Panic: `none.unwrap()` via a typed local. Errors: `let x: int? = 5` then `x + 1` → `cannot add int? and int`; `let y = none` → `cannot infer the type of none`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — PASS.
- [ ] **Step 5: Commit** `feat: optional values`

### Task 4: Errors `T!`, `try`

**Files:** Modify lexer, parser, ast, types, lower, runtime; Create `tests/programs/errors_try.rus+.expected`, `tests/panics/unwrap_err.rus`, `tests/errors/{try_outside,ignored_result}.rus`

**Interfaces:**
- `TypeExpr::Result(Box<TypeExpr>)` from `T!` and `-> !` (`Result(Void)`); `Type::Error` = built-in object `[16] message: str` made by `error(msg: str) -> error` (a built-in function). `ExprKind::Try(Box<Expr>)`; `Pattern::Ok(Option<String>)`, `Pattern::Err(String)`.
- Representation: built-in enum, tag 0 = ok (payload `[24]`, absent for `!`; `ok` of `!` is the immortal `res_ok_void`), tag 1 = err (payload = error object). Drops: `rt_res_drop_ref`, `rt_res_drop_plain` (err payload is always a ref).
- Implicit wrap of `T` into ok on return; `return error(...)` makes err. A `-> !` function falling off its end returns ok.
- `try e`: only inside a function returning `U!` (`try needs a function that returns '!'`); on err, release all live locals and return the same error; on ok, yields the owned payload.
- `.unwrap()` on `T!` → payload or panic `called unwrap on an error: <message>`.
- An expression statement whose value is `T!` is an error `result is ignored (use try, match or unwrap)` — prevents silently dropped errors.

- [ ] **Step 1: Failing tests.** `errors_try.rus`: `half`/`twice` from Decisions; `try` inside a `for` loop with a live str local and a list local, propagating out (no leak); `match` ok/err printing the message; a `-> !` function using `ok:` in match. Panic: `half(3).unwrap()` → `# panic: called unwrap on an error: odd`. Errors: `try` in `main` → `try needs a function that returns '!'`; bare `half(3)` statement → `result is ignored`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — PASS.
- [ ] **Step 5: Commit** `feat: errors and try`

### Task 5: str and list methods

**Files:** Modify `src/types.rs`, `src/lower.rs`, `src/runtime.rs`; Create `tests/programs/{str_methods,list_methods}.rus+.expected`, `tests/panics/{slice_oob,split_empty}.rus`

**Interfaces:** methods exactly as listed in Decisions. Runtime: `rt_str_slice(s, a, b, loc)`, `rt_str_find(s, t) -> int` (-1 if absent; lowering wraps into `int?`), `rt_str_split(s, sep, loc) -> list[str]`, `rt_str_to_int(s, out_ok_ptr)` or equivalent returning int + found flag (lowering builds `int?`; accepts optional leading `-`, digits only, overflow → none), `rt_list_join(l, sep) -> str`, `rt_list_slice(l, a, b, loc) -> list` (incs ref elements), `rt_list_contains(l, x, kind) -> bool` (kind: int/bool/float compare bits — floats compare with `==` semantics, so NaN is never contained; str compares content).

- [ ] **Step 1: Failing tests** covering every method incl. `"a,b,,c".split(",")` → 4 parts with an empty one, `"".split(",")` → `[""]`, `"-42".to_int()` → some(-42), `"4x".to_int()` → none, `"99999999999999999999".to_int()` → none, `["a","b"].join(", ")` → `a, b`, `[].join` on an empty `list[str]` → empty string, `xs.slice(1, 1)` → empty list. Panics: `"abc".slice(2, 5)`; `"abc".split("")`.
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: str and list methods`

### Task 6: Maps

**Files:** Create `src/map.rs`; Modify lexer (`{` `}`), parser, ast, types, lower, runtime (register map runtime); Create `tests/programs/{maps,map_churn}.rus+.expected`, `tests/panics/map_missing_key.rus`, `tests/errors/map_bad_key.rus`

**Interfaces:**
- `TypeExpr::Map(K, V)` from `map[K, V]`; `ExprKind::MapLit(Vec<(Expr, Expr)>)`; `{}` needs a declared type (`cannot infer type of empty map`).
- Runtime (`src/map.rs`, `pub fn add_map_runtime(m: &mut Module)`): object `[16] flags` (bit0 = str keys, bit1 = ref values) + implementation fields of the builder's choice (a compact insertion-ordered entry array + open-addressing index is recommended). Functions: `rt_map_new(flags) -> map`; `rt_map_slot(m, k) -> address of the value slot or 0` (borrowed, no inc); `rt_map_insert(m, k, v)` (key not present; moves `k` and `v` in); `rt_map_remove(m, k) -> bool` (releases key and value); `rt_map_len(m)`; `rt_map_keys(m) -> list[K]` (insertion order, keys inc'd). Hash: str = FNV-1a 64; int = `k * 0x9E3779B97F4A7C15`. Grows by doubling at 2/3 load; tombstones cleared on growth.
- Lowering: `m[k]` read = slot or panic `key not found` (+ inc if ref); `m[k] = v` = slot ? swap-and-release-old : insert; `m.get(k) -> V?`; `m.contains(k)`; `m.remove(k) -> bool`; `m.len()`; `m.keys()`; `for k in m:` iterates `rt_map_keys(m)`.

- [ ] **Step 1: Failing tests.** `maps.rus`: word count over a split sentence, `get`/`contains`/`remove`, `map[int, list[str]]` with pushes through `m[k].push(...)`, overwrite a str value (old one released), keys order after removes. `map_churn.rus`: Review Focus 3. Panic: missing key line-numbered. Error: `map[float, int]` → `map key must be int or str`.
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: maps`

### Task 7: Closures and function values

**Files:** Modify lexer (blocks inside brackets), parser, ast, types, lower, runtime; Create `tests/programs/{closures,closure_loops}.rus+.expected`, `tests/errors/{call_non_fn,closure_arity}.rus`

**Interfaces:**
- Lexer rule (spec §5): `fn(...)[-> T]:` at end of a line inside brackets opens an indented block; the lexer pushes a new indentation context and pops it at the matching DEDENT before the closing bracket. A one-statement body may follow `:` on the same line.
- AST: `ExprKind::Closure { params, ret, body }`; `TypeExpr::Fn(Vec<TypeExpr>, Option<Box<TypeExpr>>)` from `fn(int, str) -> int` / `fn()`. `ExprKind::Call { name, args }` now also calls a local of `Fn` type; a top-level fn name used as a value has `Fn` type.
- Representation: closure object = header + `[16] code address` + `[24 + 8*i]` captured box i. A box = header + `[16] value` (drops: `rt_box_drop_ref` / plain). Calling: `CallInd(code, [closure, args...])` — the closure is passed borrowed, args moved. A named fn used as a value is a static immortal closure `clo_<fn>` whose code is a generated wrapper `u_<fn>__clo(self, args...)`.
- Capture analysis (per function, before lowering): every local referenced inside a nested closure lives in a box for its whole life, in the declaring function and every closure; `for` loop variables get a fresh box per iteration.

- [ ] **Step 1: Failing tests.** `closures.rus`: `add` lambda; counter closure mutating a captured `var` (prints 1, 2, 3 and the outer var sees it); passing `fn(int) -> int` to `apply(f, x)`; named fn `double` as a value; a closure capturing a str and a list (no leak); a closure stored in a struct field called via a local; a callback block written across lines inside a call's parentheses. `closure_loops.rus`: Review Focus 4. Errors: calling an int local → `'x' is not a function`; wrong arg count → `expected 2 arguments, found 1`.
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: closures and function values`

### Task 8: Modules

**Files:** Create `src/modules.rs`; Modify `src/main.rs`, parser (`use`), types (qualified names), lower, runtime (`rt_panic` location); Create `tests/programs/modules/main.rus+.expected` with `tests/programs/modules/helpers.rus`, `tests/errors/module_missing.rus`

**Interfaces:**
- `pub fn load(entry: &Path) -> Result<(ast::Program, Vec<String> /* file names */), (String /* file */, CompileError)>`: parses the entry file and each `use`d file once (cycles allowed), and merges them into one Program where module items are named `<module>.<item>` and references inside a module to its own items are resolved to the qualified names. `use fs` / `use io` are std modules handled by the checker, not files.
- Panic locations: `rt_panic(msg, loc)` where `loc = (file_index << 32) | line`, file names in a rodata table; all existing panic sites updated. Compile errors in a module print that module's path.
- The harness treats a subfolder of `tests/programs` as one test whose entry is `main.rus`.

- [ ] **Step 1: Failing tests.** `modules/main.rus` uses `helpers` (a struct, an enum and two fns), calls them qualified, and triggers no panic; a second program checks a panic inside `helpers.rus` reports `helpers.rus:<line>`. `module_missing.rus`: `use nothere` → `cannot find module 'nothere'`.
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: modules`

### Task 9: Files and stdin

**Files:** Create `src/fs.rs`; Modify types (std module signatures), lower, runtime registration, `tests/run.rs` (optional `<name>.stdin` piped to the program); Create `tests/programs/{files,stdin_lines}.rus+.expected+(.stdin)`

**Interfaces:**
- `fs.read(path: str) -> str!`, `fs.write(path: str, text: str) -> !` (create/truncate, mode 0644), `fs.exists(path: str) -> bool`, `io.read_line() -> str?` (reads stdin through a buffer; strips `\n` and a preceding `\r`; returns none at EOF with nothing read).
- Syscalls: open 2 (`O_RDONLY` 0; write: `O_WRONLY|O_CREAT|O_TRUNC` 0x241), read 0, write 1, close 3, access 21. Paths are copied into a NUL-terminated buffer. Error messages: ENOENT → `<path>: file not found`, EACCES → `<path>: permission denied`, EISDIR → `<path>: is a directory`, other → `<path>: error <errno>`. Partial reads/writes loop until done.
- `shortcut: file contents are not UTF-8 validated, add validation if strings gain character-level operations`.

- [ ] **Step 1: Failing tests.** `files.rus`: write a temp file under `/tmp` (name from the test, e.g. `/tmp/ruster_files_test.txt`), read it back, `exists` true/false, read of a missing path matched as `err e` printing `e.message`. `stdin_lines.rus` + `.stdin` with 3 lines (last without `\n`, one with `\r\n`) → echoes them numbered, then `done` at EOF.
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: files and stdin`

### Task 10: `weak` fields

**Files:** Modify parser (`weak` before a struct field), ast (`StructDecl.fields` entries gain `weak: bool`), types, lower, runtime; Create `tests/programs/weak.rus+.expected`

**Interfaces:**
- A `weak f: T` field (T a struct/enum/list/map/closure type) reads as `T?` and accepts `T`, `T?` or `none` on assignment.
- Header change: word `[8]` holds `drop address (low 32 bits) | weak count << 32`; every reader of the drop address masks it. Strong count reaching zero runs the drop and, if the weak count is non-zero, keeps the memory with `rc = ZOMBIE (i64::MIN + 1)` instead of freeing; freed when the last weak reference goes. `rt_inc`/`rt_dec` check `FREED`, then `ZOMBIE` (both are compiler bugs → `use after free`), then immortal.
- Runtime: `rt_weak_set(obj, field_off, target_or_0)` (inc new weak, dec old weak, free a zombie whose weak count reaches 0), `rt_weak_get(obj, field_off) -> target or 0` (0 if zombie; otherwise inc'd), and struct drop fns release weak fields with the weak-dec path.

- [ ] **Step 1: Failing tests.** `weak.rus`: parent/children tree where each child has `weak parent: Node`; read `c.parent` while the tree lives (some), drop the tree and a child kept alive separately reads `none`; 10,000-node parent/child structure freed with no leak (this was a leak in M1).
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: weak fields`

### Task 11: `copy(x)` and acceptance

**Files:** Modify types (built-in `copy`), lower, runtime; Create `tests/programs/{copy,notes}.rus+.expected+(.stdin)`; Modify `README.md`

**Interfaces:**
- `copy(x: T) -> T` for every type: int/bool/float/str/closure return the same value (str is immutable; closures are shared); list/map/struct/enum/option/result/error copy deeply via generated `copy_<type>` functions that take a visited `map[int, <ref>]` (keyed by object address) so shared and cyclic graphs copy once and keep their shape; weak fields in the copy point at the copied target if it was copied, else at the original.

- [ ] **Step 1: Failing tests.** `copy.rus`: changing a copied list/struct/map does not change the original; a list containing the same struct twice copies to a list whose two entries are the same new struct; a parent/child cycle built through a `weak` field copies with the same shape (the copy's child points at the copy's parent) and no leak. `notes.rus` + `.stdin`: the acceptance program — reads `/tmp/ruster_notes_test.txt` if it exists (`fs.exists` + `try`/`match`), splits lines, reads commands from stdin (`add <text>`, `del <n>`, `list`, `quit`), parses each command into an enum and handles it with `match`, writes the file back with `join`, and prints the final list.
- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** `cargo test` — PASS.
- [ ] **Step 5:** Update README "supported now" + an example using enums/optionals/errors; rebuild the hello/size numbers if they changed.
- [ ] **Step 6: Commit** `feat: copy and M2 acceptance`
