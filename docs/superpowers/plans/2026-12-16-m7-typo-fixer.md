# Milestone 7: Typo Fixer (`did you mean` + `use autofix`) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every "unknown name / keyword / type / field / method / variant" compile error suggests the closest match (`did you mean '...'?`), and any file beginning with `use autofix` automatically fixes close typos and common foreign-language words in memory during compilation (without touching the source file), printing each fix to stderr and rejecting ambiguous ties.

**Architecture:** All edit-distance matching, foreign-language alias mapping, diagnostic formatting, and top-of-file `use autofix` detection live in a dedicated `src/autofix.rs` module. The frontend runs two clean layers: (1) lexical/syntactic fixups (`lexer.rs`, `parser.rs`, `modules.rs`) catch foreign/typoed keywords (like `def`, `switch`, `True`, `null`, `ret`), generic container constructors (`list`/`map`/`channel`), and module names, while recording every fix at `(file, line, col)`; (2) semantic fixups (`types::check(&mut prog, ...)`) suggest or rewrite unknown local/function names, types, struct fields, widget/container methods, and enum variants/patterns directly in the AST. Without `use autofix`, the exact same matching engine appends ` (did you mean '...'?)` to compile errors; with `use autofix`, unique fixes apply in memory and emit `<file>:<line>:<col>: fixed '<from>' -> '<to>'` to `stderr`, while ambiguous ties fail compilation with an error listing the candidates.

**Tech Stack:** Rust (stable), std only (no external crates). No changes to IR, runtime, codegen, ELF, or PE — all non-`use autofix` programs produce byte-identical executables.

**Spec:** `docs/superpowers/specs/2026-12-10-ruster-language-design.md` §9 milestone 7.

## Global Constraints

- All M1–M6 constraints hold: std-only Rust (no external crates), source files on disk are NEVER modified, every test program passes `--leak-check` (exit 0, zero leaked objects), `cargo test` green with zero warnings after every commit.
- **Byte-identity:** Every valid Ruster program (without `use autofix`) builds to byte-identical Linux ELF and Windows PE `.exe` outputs compared to pre-M7 (`614a936`). Codegen, IR, ELF, PE, and runtime stay untouched.
- **Existing error messages preserved:** Every existing error message format and substring checked by `tests/errors/*.rus` remains intact; suggestions are appended as ` (did you mean '...'?)` or ` (did you mean 'a' or 'b'?)` only when one or more close matches exist.
- **Std output stays clean:** `fixed '...' -> '...'` diagnostics are printed to `stderr` (one line per fix, sorted by file, line, column), never to `stdout`, so program output matches `.expected` cleanly.
- **Shadowing & safety:** Declared variables, parameters, user types, and user functions ALWAYS take priority over autofix aliases/typos (e.g., `let True = 1` binds local `True` instead of rewriting it to `true`). Invalid/missing words on 1-character identifiers (`len <= 1`, e.g., `y`) never guess replacements (`max_dist == 0`).

## Decisions (my calls)

```
use autofix

struct User:
    name: string                # fixed 'string' -> 'str'

def greet(u: User):             # fixed 'def' -> 'fn'
    switch u.nmae:              # fixed 'switch' -> 'match', fixed 'nmae' -> 'name'
        "Ada": println("hi")    # println -> print, etc.
        _:
            let flag = True     # fixed 'True' -> 'true'
            let empty: str? = nil     # fixed 'nil' -> 'none'
            print(flag)
```

| Mode | Unknown / Typo | Tie (multiple equally close candidates) | Too far / no candidate |
|---|---|---|---|
| Normal file | Error + ` (did you mean '<best>'?)` | Error + ` (did you mean 'a' or 'b'?)` | Original error (unchanged) |
| `use autofix` | Fixed in memory; stderr `<file>:<line>:<col>: fixed '<from>' -> '<to>'` | Error `ambiguous typo '<word>': could be 'a' or 'b'` | Original error (unchanged) |

- **Distance metric & thresholds:** Optimal String Alignment (Damerau-Levenshtein: single-character insert, delete, substitute, or adjacent transposition costs `1`). Threshold by identifier length in characters:
  - `len <= 1`: max distance `0` (exact or exact foreign alias only; never fuzzily rewrites 1-letter typos like `y`).
  - `2..=4`: max distance `1` (≤ 1 wrong letter or adjacent swap).
  - `>= 5`: max distance `2` (≤ 2 wrong letters).
- **Only suggested, also with `use autofix`** (ruling after the review: a fix must never silently change what a program does; when unsure, an error with the suggestion). The best match is picked first; then it is a fix only if none of these holds:
  - The word is the target of a plain `=` (`name = ["n"]` with only `names` declared): it may be a forgotten `let`. All locals are candidates, so a closer `let` is found. Compound assignments and fields are still fixed.
  - The digits of the word and the match differ (`price2` ~ `price1`, `w2` ~ `w`).
  - The distance is more than `max_dist` of the match (`jj` ~ `j`, `boxes` ~ `box`).
  - The match is `true`, `false` or `none`, unless the word is an exact alias or has just two neighbouring letters swapped (`one`, `tree`, `value`, `node` may be forgotten variables).
  - The word has a meaning of its own elsewhere (`OTHER_MEANING`): `xor nor nand band bor bnot`, `splice substr Substring top rfind clone cloned closed check weight right set`, `eprint eprintln sprint sprintf perror paint point front prime min max sum`, `catch retry`, or is a typo of such an alias (`subtsr`; a typo of a *declared* `sum` is fixed); it is one of `CALL_HINTS` (`len str int input range`); or it is an alias of something that does not fit there (`to_f` on a `str`).
  - A missing `fn main` with exactly one close function without parameters or result: suggested, never renamed. `main` itself is never offered where a function is called.
  - Not covered, by decision: names two substitutions apart (`minval`/`maxval`) and short names one letter apart (`dy`/`dx`, `gs`/`fs`) are still fixed; README "Limits" of the typo fixer says so.
- **Order of errors:** without `use autofix`, a word that parses as a name but looks like a keyword (`braek` alone on a line) does not end parsing. The parser hands its better text to `modules::with_hint`, which uses it if the checker's first error is about that word.
- **Context-filtered foreign aliases:** Common foreign-language names map automatically (both as exact aliases with distance 0 and as close typos via edit distance, filtered to canonicals valid in the current syntactic/semantic context and deduplicated by canonical target so multiple aliases like `def`/`func`/`function` targeting `fn` never self-tie):
  - Keywords: `def`/`func`/`function`/`fun` → `fn`, `switch` → `match`, `elseif`/`elsif` → `elif`, `const`/`val` → `let`, `mut` → `var`, `import`/`include`/`require` → `use`, `class`/`record` → `struct`, `ret` → `return`.
  - Expression literals: `null`/`nil`/`None`/`nullptr` → `none`, `True` → `true`, `False` → `false`.
  - Built-in calls: `println`/`printf`/`echo` → `print`.
  - Types: `string`/`String`/`Str` → `str`, `integer`/`i64`/`i32`/`Int`/`number` → `int`, `f64`/`f32`/`double`/`Float` → `float`, `boolean`/`Boolean`/`Bool` → `bool`, `Thread` → `thread`, `Error`/`err` → `error`.
  - Generic type constructors (before `[`): `vec`/`Vec`/`array`/`Array`/`List` → `list`, `dict`/`Dict`/`HashMap`/`Map` → `map`, `chan`/`Chan`/`Channel` → `channel`.
  - Methods (filtered by receiver type's real methods): `length`/`size`/`count` → `len`, `append`/`add` → `push`, `to_string`/`to_s`/`str` → `to_str`, `includes`/`has`/`has_key` → `contains`, `index_of`/`indexOf` → `find`, `delete`/`del`/`erase` → `remove`, `substring` → `slice` (`substr` only suggested), `parse_int`/`to_i` → `to_int`, `to_f` → `to_float`.
- **Per-file `use autofix`:** Putting `use autofix` in a file's `use` header enables autofixing only for that file (in multi-file projects, module `m.rus` opts in independently of `main.rus`). `autofix` is treated as a built-in module directive like `fs`/`io`/`ui` (looks for no `autofix.rus` file, prints no unresolved-module error).
- **Diagnostic formatting:** An error at another place than the misspelled word names it: ``expected end of line, found `x` (did you mean 'match' instead of 'swich'?)``. `format_options` formats `['a']` as `'a'`, `['a', 'b']` as `'a' or 'b'`, and `['a', 'b', 'c']` as `'a', 'b' or 'c'`. Fix lines print to stderr as `<file>:<line>:<col>: fixed '<from>' -> '<to>'` in deterministic `(file, line, col)` order before compilation outputs executables.

## Review Focus

1. **Zero regressions & byte-identity:** All 124 pre-M7 Linux/Windows/Windows-UI binaries stay 100% byte-identical across Tasks 1–4.
2. **Exact edit distance & alias semantics:** Optimal String Alignment handles transpositions cleanly (`reutrn`→`return` = 1, `pritn`→`print` = 1, `fi`→`if` = 1); length thresholds match `<=1`→`0`, `2..=4`→`1`, `>=5`→`2`; foreign aliases deduplicate cleanly and only trigger when valid in context (`switch` only in statement position, `null` only in expressions, etc.).
3. **Preservation of declared names:** Local variables/params/functions/types with uppercase or foreign names (`let A = ...`, `let True = 1`, `struct None: ...`) are never clobbered by autofix when in scope.
4. **End-to-end AST + token consistency:** Rewritten tokens (keywords, `for..in`, closures, enum/variant patterns, generic container names) and AST nodes (types, names, calls, structs, fields, methods, enum variants, match patterns) pass full `types::check` and `lower::lower` and pass `--leak-check` on Linux and Windows.

---

### Task 1: Core typo matcher, alias tables, and `use autofix` detector (`src/autofix.rs`)

**Files:** Create `src/autofix.rs`; Modify `src/lib.rs`

**Interfaces (produced):**
- `pub struct Fix { pub file: usize, pub line: u32, pub col: u32, pub from: String, pub to: String }`
- `pub enum Match { Exact, Fix(String), Tie(Vec<String>), None }`
- `pub fn distance(a: &str, b: &str) -> usize` (Optimal String Alignment over Unicode `char`s)
- `pub fn max_dist(word: &str) -> usize` (`0` for `len <= 1`, `1` for `2..=4`, `2` for `>= 5`)
- `pub fn best_match(word: &str, candidates: &[&str], aliases: &[(&str, &str)]) -> Match`
- `pub fn format_options(opts: &[String]) -> String`, `pub fn suggest_suffix(m: &Match) -> String`, `pub fn tie_error(word: &str, opts: &[String]) -> String`
- `pub fn has_use_autofix(src: &str) -> bool`
- Alias tables: `KW_ALIASES`, `EXPR_ALIASES`, `TYPE_ALIASES`, `GENERIC_TYPE_ALIASES`, `METHOD_ALIASES`, `BUILTIN_FN_ALIASES`.
- [ ] Failing tests first: unit tests in `src/autofix.rs` covering `distance` (insert/delete/substitute/transpose/Unicode), `max_dist`, `best_match` (exact, close typo, alias exact, alias typo like `swich`→`match`, deduplication of aliases to same target, context filtering, genuine tie, 1-char guard, every common keyword typo having a unique fix), formatting helpers, and `has_use_autofix`.
- [ ] Implement `src/autofix.rs`; `cargo test` green with zero warnings; commit `feat: core typo matcher and foreign-language alias engine`.

### Task 2: Lexer, parser, module loader, and CLI autofix integration

**Files:** Modify `src/lexer.rs`, `src/parser.rs`, `src/modules.rs`, `src/main.rs`, `tests/run.rs`

**Interfaces (produced):**
- `lexer::lex_with(src, keywords) -> Result<Vec<Token>, CompileError>` (plus `autofix` pre-pass / token keyword normalization helpers) or token-stream typo/alias fixer integrated into `parser.rs` & `modules.rs`:
  - `modules::STD` recognizes `"autofix"` so `use autofix` loads cleanly without looking for `autofix.rus`, and `modules::load` fixes or suggests unknown module names (`use foo` -> `did you mean 'fs'?` or `fixed 'htlp' -> 'help'`), collecting `Vec<Fix>`.
  - `parser::parse` / `parser::uses` (with `autofix: bool`):
    - Top-level starter typos (`def`/`func`/`class`/`strcut`/`enmu`) suggested or fixed to `fn`/`struct`/`enum`.
    - Statement keyword typos (`switch`/`swich`, `elseif`/`elsif`, `const`/`val`/`lte`, `mut`/`vra`, `whlie`, `fro`, `reutrn`/`ret`, `braek`, `contineu`) and modifier/pattern keywords (`weak`, `in`, `and`, `or`, `not`, `some`, `none`, `ok`, `err`, `try`) suggested or fixed to the right keyword; ties error (`ambiguous typo ...`) when `autofix` is on, or suggest `did you mean ...` when `autofix` is off.
    - Generic type constructors before `[` (`vec[int]`, `dict[str, int]`, `chan[int]`, `lsit[int]`) suggested or fixed to `list`, `map`, `channel`.
    - `use` not at top suggests/fixes non-top `import`/`include`/`require` only as `use must be at the top of the file`.
  - `main.rs` prints every recorded `Fix` (sorted by `(file, line, col)`) to stderr (`<file>:<line>:<col>: fixed '<from>' -> '<to>'`) before compilation finishes (even if a later error aborts compilation!).
- [ ] Failing tests first: parser/lexer unit & integration tests for keyword typos (`def`, `switch`, `swich`, `elseif`, `const`, `mut`, `class`, `ret`, `whlie`, `fro`), generic container typos (`vec[int]`, `dict[str, int]`, `chan[int]`, `lsit[int]`), module typo (`use fss`), both with and without `use autofix`.
- [ ] Implement; `cargo test` green with zero warnings; all 124 pre-M7 binaries byte-identical; commit `feat: keyword, container, and module typo suggestions and autofix`.

### Task 3: Semantic typo suggestions & AST autofix in `types.rs`

**Files:** Modify `src/types.rs`, `src/fs.rs`, `src/ui.rs`, `tests/run.rs`

**Interfaces (produced):**
- `types::check_with_autofix(prog: &mut Program, autofix: &[bool]) -> Result<Vec<Fix>, (usize, CompileError)>` (keeping `types::check(&Program)` wrapper or updating callers cleanly):
  - Collects candidate pools accurately per context:
    - **Types:** `["int", "float", "bool", "str", "error", "thread", "list", "map", "channel"]` + `ui.Window`/`ui.TextBox`/`ui.Button`/`ui.Canvas` (when `"ui"` is imported in that file) + user structs and enums visible in that file!
    - **Expressions / names (`ExprKind::Name`):** all locals in `self.scopes`, user functions in `self.fns`, literal keywords `true`/`false`/`none` (matching `True`, `False`, `null`, `nil`, `None`, `nullptr`). Rewrites `ExprKind::Name` to `ExprKind::Bool`/`ExprKind::None` in AST when fixing to a literal! Declared locals (`let True = 1`) take precedence before autofix.
    - **Calls (`ExprKind::Call`):** built-ins (`print`, `error`, `copy`, `channel`, `spawn`), std fns (`fs.*`, `io.*` when imported; `ui.*` when imported), local fn-typed vars, and user fns in `self.fns`. Fixes `println`/`printf`/`echo`/`pritn` to `print`, `fs.raed` to `fs.read`, etc.
    - **Struct literals (`ExprKind::StructLit`) & Enum literals (`ExprKind::EnumLit`)**: unknown struct/enum names and missing/unknown named fields!
    - **Field access (`ExprKind::Field`):** struct fields (`u.nmae` -> `u.name`) and `error.message`! Also check assignment `target` fields (`Assign { target, .. }`).
    - **Methods (`ExprKind::Method`):** valid methods of the exact receiver type (`int`, `float`, `bool`, `str`, `list[T]`, `map[K, V]`, `channel[T]`, `thread`, `ui.*`, `T?`/`T!`) with `METHOD_ALIASES` (plus catching foreign std method calls on unimported/typoed names or valid `ui`/`str`/`list`/`map`/`channel` methods). Also catches when user wrote `std.fn` (like `fs.raed`)!
    - **Enum variants & match patterns (`Pattern::Variant`):** unknown variant name in `EnumLit` (`Shape.Cicrle`) and in `match` arms (`Cicrle` -> `Circle`, or `smoe`/`nnoe` if parsed as variant pattern!).
  - Every `unknown ...` error without `use autofix` gets `suggest_suffix`, and with `use autofix` applies the unique AST rewrite + records `Fix`, or returns `tie_error` on ties.
- [ ] Failing tests first: error-suggestion tests (unknown var, fn, method, struct, field, type, enum variant, foreign words without `use autofix`) AND autofix runnable tests (all AST categories working end-to-end with `--leak-check`).
- [ ] Implement; `cargo test` green with zero warnings; all 124 pre-M7 binaries byte-identical; commit `feat: semantic type, name, field, method, and variant autofix`.

### Task 4: End-to-end tests, Windows test pack (`tools/winpack.sh`), documentation (`README.md`, `instructions-ai.md`), and PR

**Files:** Create `tests/programs/autofix_tour.{rus,expected}`, `tests/errors/did_you_mean_*.rus`, `tests/errors/autofix_tie*.rus`, `tools/winpack/autofix_demo.rus`; Modify `tests/run.rs`, `tools/winpack.sh`, `README.md`, `instructions-ai.md`

**Interfaces / Deliverables:**
- End-to-end `tests/programs/autofix_tour.rus` (with `use autofix`) exercising foreign keywords (`def`, `switch`, `elseif`, `const`, `mut`, `class`, `ret`), foreign types (`string`, `integer`, `boolean`, `vec[...]`, `dict[...]`), foreign literals (`True`, `False`, `null`), `println`, method aliases (`append`, `length`, `to_string`, `has`), typoed fields/variants/fns/modules, verified under `--leak-check` with exact stdout (`stderr` fix lines verified separately in `tests/run.rs` without changing `programs()`'s empty-stderr invariant — place autofix fix-line & source-unmodified assertions cleanly in `tests/run.rs` or handle autofix-test flag carefully so `tests/programs/` keeps empty stderr!). Note: keeping `tests/programs/` strictly empty-stderr means putting `use autofix` fix-printing integration tests in `tests/run.rs` (e.g., `autofix_programs`) while putting clean runnable/self-test or `tools/winpack.sh` support for Windows! Let's make sure `tools/winpack.sh` builds & verifies `autofix_demo.rus` (`use autofix`) checking stdout matches, exit 0, AND stderr contains `fixed '` lines!
- Error suggestion tests in `tests/errors/` verifying `did you mean '...'?` for names, keywords, types, fields, methods, enum variants, plus `autofix_tie` (`ambiguous typo ...`) and source-file immutability check.
- Update `README.md` (`## Typo fixer` section, remove M7 from `## Next`) and `instructions-ai.md` (status M1–M7 done).
- Build and verify `target/winpack/ruster-windows-tests.zip` via `bash tools/winpack.sh`.
- [ ] Implement; full `cargo test` green with zero warnings; 124/124 pre-M7 binaries byte-identical; commit; push `gemini/m7-typo-fixer`; deliver Windows test pack instructions and open PR into `main` (merge only after review / Windows pass).
