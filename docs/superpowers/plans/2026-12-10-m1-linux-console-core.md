# Milestone 1: Linux Console Core — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ruster build x.rus` turns a program using ints, bools, strings, lists, structs, functions and loops into a static Linux x86-64 ELF that runs, frees its memory automatically, and panics cleanly instead of crashing.

**Architecture:** One Rust binary with no crates.io dependencies. Pipeline: lexer → parser (AST) → type checker → lowering to a tiny IR (every value a 64-bit virtual register, ARC inc/dec explicit) → naive x86-64 codegen (every vreg a stack slot) → own instruction encoder → own ELF writer. The runtime (allocator, refcounting, strings, lists, print, panic) is IR built by Rust functions inside the compiler and linked into every program.

**Tech Stack:** Rust (stable, edition 2021), std only. Linux syscalls only, no libc.

**Spec:** `docs/superpowers/specs/2026-12-10-ruster-language-design.md`

## Global Constraints

- Target: Linux x86-64, **static ELF, raw syscalls, no libc**, no outside tools at build time.
- Compiler: Rust, **no external crates**.
- File extension `.rus`; CLI `ruster build app.rus` → `app`; `ruster run app.rus` → build + run.
- Compile errors: `<file>:<line>:<col>: error: <message>` on stderr, compiler exit code 1.
- Panics: `panic at <file>:<line>: <message>` on stderr, program exit code **101**. Stack overflow prints `panic: stack overflow` (no location).
- Panic messages (exact): `index out of bounds`, `integer overflow`, `division by zero`, `pop from empty list`, `stack overflow`.
- `int` = 64-bit signed; `/` and `%` check divisor 0 and `INT_MIN / -1`; `+ - *` and unary `-` check overflow.
- Indentation-based blocks; `#` comments; `let` (no re-assign) / `var` (re-assign); heap values are shared references.
- String literals and other static objects are **immortal**: never inc'd, dec'd or freed.
- Freeing is **iterative** (no recursion), so long chains never overflow the stack.
- Startup target for console hello world: < 10 ms, a few MB RAM.

**Deferred to M2 (spec items not in this milestone):** `float`, list `slice`/`contains`/`join`, `weak` fields and the weak count, `copy(x)`, enums, `T?`, `T!`/`try`, `match`, maps, closures (and the `fn(...):`-in-brackets lexer rule), modules/`use`, `fs`, `read_line`, `str` methods beyond `len`/`+`/`==`.

## Review Focus

1. **Aliasing frees in use** — `f(doc, doc.items)` where `f` does `d.items = [...]` then reads its second param; `for x in d.items:` whose body reassigns `d.items`. Expected: correct output, no crash, no leak. Tests in Task 8.
2. **Long chains / deep nesting freed** — a list nested 100,000 levels deep goes out of scope. Expected: frees without stack overflow, no leak. Test in Task 7.
3. **Integer edge cases** — `-9223372036854775807 - 1` then `/ -1`, `% 0`, negating INT_MIN, int literal `9223372036854775808`. Expected: panics / compile error, never SIGFPE or wrap. Tests in Task 6 and Task 3.
4. **Deep recursion** — unbounded `fn f(n: int) -> int: return f(n + 1) + 1`. Expected: `panic: stack overflow`, exit 101. Test in Task 9.
5. **Mixed indentation / tabs** — a file indented with tabs, or a dedent to a level never opened. Expected: clear compile error with line number, not a panic of the compiler. Tests in Task 2.

---

## File Structure

```
Cargo.toml                      package `ruster`, binary `ruster`
src/main.rs                     CLI: build / run / --leak-check; wires the pipeline; prints errors
src/error.rs                    CompileError { line, col, msg } + Display
src/lexer.rs                    source → Vec<Token> (INDENT/DEDENT/NEWLINE)
src/ast.rs                      AST types
src/parser.rs                   Vec<Token> → ast::Program
src/types.rs                    Type enum + type checker → typed AST (types filled in)
src/ir.rs                       IR types + FnBuilder helper
src/lower.rs                    typed AST → IR (ARC inc/dec, panic checks)
src/runtime.rs                  runtime functions as IR (alloc, free, rc, str, list, print, panic, _start)
src/x86.rs                      x86-64 instruction encoder (Asm)
src/codegen.rs                  IR → machine code via Asm; labels + relocations
src/elf.rs                      static ELF64 writer
tests/run.rs                    integration harness over tests/programs, tests/panics, tests/errors
tests/programs/*.rus + .expected   run, compare stdout exactly, exit 0, no leaks
tests/panics/*.rus              first line `# panic: <substring>`: exit 101, stderr contains substring
tests/errors/*.rus              first line `# error: <substring>`: compiler exit 1, stderr contains substring
```

---

### Task 1: Encoder + ELF writer produce a running binary

**Files:**
- Create: `Cargo.toml`, `src/main.rs` (stub `fn main(){}` plus `mod` lines), `src/x86.rs`, `src/elf.rs`

**Interfaces:**
- Produces:
  - `pub enum Reg { Rax=0, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11 }`
  - `pub enum Cond { O, E, Ne, L, Le, G, Ge }` (cc nibbles 0,4,5,C,E,F,D)
  - `pub struct Asm { pub code: Vec<u8> }` with methods (all memory operands are `[base + disp32]`, always the disp32 form; `[rip + disp32]` via `lea_rip`):
    `mov_rr(dst, src)`, `mov_ri(dst, i64)` (always `REX.W B8+r imm64`), `load(dst, base, disp:i32)`, `store(base, disp, src)`, `load8(dst, base, disp)` (movzx), `store8(base, disp, src)`,
    `add_rr`, `sub_rr`, `imul_rr`, `cmp_rr`, `test_rr`, `and_ri32`, `add_ri32(reg, i32)`, `sub_ri32(reg, i32)`, `neg(reg)`, `cqo()`, `idiv(reg)`, `setcc(cond, reg)` (+ `movzx reg, reg8`),
    `push(reg)`, `pop(reg)`, `call_reg(reg)`, `ret()`, `syscall()`, `leave()`, `ud2()`,
    `jmp_rel32() -> usize`, `jcc_rel32(cond) -> usize`, `call_rel32() -> usize`, `lea_rip(dst) -> usize` — each returns the offset of its 4-byte displacement for later patching,
    `patch_rel32(at: usize, target: usize)` — writes `target - (at + 4)`.
  - `elf::write_static(code: &[u8], rodata: &[u8], data_size: u64, entry_off: usize) -> Vec<u8>` plus `pub const CODE_VADDR: u64 = 0x401000;` and `elf::rodata_vaddr(code_len) -> u64`, `elf::data_vaddr(code_len, rodata_len) -> u64`.

Layout: ELF header + 2 program headers in page 0; `PT_LOAD` R+X at file offset 0x1000 / vaddr 0x401000 containing code then rodata (rodata 16-byte aligned); `PT_LOAD` R+W, `p_filesz = 0`, `p_memsz = data_size`, at the next page-aligned vaddr after code+rodata (zero-filled by the kernel). No section headers.

- [ ] **Step 1: Write failing encoder tests** in `src/x86.rs` `#[cfg(test)]`:
  - `mov_rr(Rax, Rcx)` → `48 89 c8`; `mov_rr(R8, Rax)` → `49 89 c0`
  - `push(Rbp)` → `55`; `mov_rr(Rbp, Rsp)` → `48 89 e5`; `ret()` → `c3`; `syscall()` → `0f 05`
  - `load(Rax, Rbp, -8)` → `48 8b 85 f8 ff ff ff`; `store(Rbp, -16, Rcx)` → `48 89 8d f0 ff ff ff`
  - `load(Rax, Rsp, 8)` → `48 8b 84 24 08 00 00 00` (rsp base needs SIB); `call_reg(Rax)` → `ff d0`
  - `mov_ri(Rdi, 42)` → `48 bf 2a 00 00 00 00 00 00 00`
  - `idiv(Rcx)` → `48 f7 f9`; `cqo()` → `48 99`; `imul_rr(Rax, Rcx)` → `48 0f af c1`
- [ ] **Step 2: Run** `cargo test x86` — expected: compile failure / FAIL.
- [ ] **Step 3: Implement `Asm`** in `src/x86.rs`. REX.W always; REX.R/REX.B for r8–r11; base `Rsp` needs SIB `0x24`; base `Rbp` with disp32 uses mod=10 (fine, always disp32).
- [ ] **Step 4: Run** `cargo test x86` — expected: PASS.
- [ ] **Step 5: Write failing test** `tests/run.rs::elf_exits_42`: build code `mov_ri(Rax, 60); mov_ri(Rdi, 42); syscall()` with `elf::write_static(&code, &[], 0, 0)`, write to a temp file, chmod 755, run it, assert exit code 42.
- [ ] **Step 6: Implement `elf::write_static`** in `src/elf.rs` (ELF64, `ET_EXEC`, `EM_X86_64`=62).
- [ ] **Step 7: Run** `cargo test elf_exits_42` — expected: PASS. Also `readelf -lh` on the file shows 2 LOAD segments.
- [ ] **Step 8: Commit** `feat: x86-64 encoder and static ELF writer`

### Task 2: Lexer

**Files:** Create `src/error.rs`, `src/lexer.rs`

**Interfaces:**
- Produces:
  - `pub struct CompileError { pub line: u32, pub col: u32, pub msg: String }` and `fn err<T>(line, col, msg) -> Result<T, CompileError>`
  - `pub enum Tok { Int(u64), Str(String), Ident(String), Kw(&'static str), Op(&'static str), Newline, Indent, Dedent, Eof }`
  - Keywords: `fn struct let var if elif else while for in return break continue and or not true false`
  - Ops: `( ) [ ] , : . .. -> + - * / % = += -= == != < <= > >=`
  - `pub struct Token { pub tok: Tok, pub line: u32, pub col: u32 }`
  - `pub fn lex(src: &str) -> Result<Vec<Token>, CompileError>`

Rules: indent unit is spaces only (a tab in leading whitespace → error `tabs are not allowed for indentation`); blank and comment-only lines produce nothing; inside `()`/`[]` newlines and indentation are ignored; a dedent to a column not on the indent stack → error `inconsistent indentation`; at EOF emit `Newline` (if needed), all pending `Dedent`s, `Eof`. String escapes `\n \t \\ \"`; unknown escape → error. Ints lex as `u64` (overflowing u64 → error `integer literal too large`); the parser turns `-` directly followed by `Int(9223372036854775808)` into `i64::MIN` and rejects any other value > `i64::MAX` with `integer literal too large`.

- [ ] **Step 1: Failing tests** in `src/lexer.rs`:
  - `"fn main():\n    print(1)\n"` → `Kw(fn) Ident(main) Op(() Op()) Op(:) Newline Indent Ident(print) Op(() Int(1) Op()) Newline Dedent Eof`
  - `"x = [1,\n  2]\n"` → no Indent/Newline between `,` and `2`
  - `"if a:\n\tb\n"` → Err containing `tabs are not allowed`
  - `"if a:\n    b\n  c\n"` → Err containing `inconsistent indentation`, line 3
  - `"\"a\\nb\""` → `Str("a\nb")`; `"# c\n\nx\n"` → `Ident(x) Newline Eof`
- [ ] **Step 2: Run** `cargo test lexer` — FAIL.
- [ ] **Step 3: Implement `lex`.**
- [ ] **Step 4: Run** `cargo test lexer` — PASS.
- [ ] **Step 5: Commit** `feat: lexer with indentation tokens`

### Task 3: Parser

**Files:** Create `src/ast.rs`, `src/parser.rs`

**Interfaces:**
- Consumes: `lexer::{Token, Tok}`, `CompileError`
- Produces (`src/ast.rs`; every node carries `line: u32, col: u32`; `ty: Option<Type>` slots are filled by Task 4 — declare `ty` as `std::cell::RefCell<Option<types::Type>>` on `Expr` only):
  - `Program { structs: Vec<StructDecl>, fns: Vec<FnDecl> }`
  - `StructDecl { name, fields: Vec<(String, TypeExpr)> }`, `FnDecl { name, params: Vec<(String, TypeExpr)>, ret: Option<TypeExpr>, body: Vec<Stmt> }`
  - `TypeExpr::{ Name(String), List(Box<TypeExpr>) }` (`int`, `bool`, `str`, `list[T]`, struct name)
  - `StmtKind::{ Let{mutable: bool, name, ty: Option<TypeExpr>, value: Expr}, Assign{target: Expr, op: Option<BinOp>, value: Expr}, If{branches: Vec<(Expr, Vec<Stmt>)>, els: Option<Vec<Stmt>>}, While{cond, body}, ForIn{var, iter: Expr, body}, ForRange{var, start: Expr, end: Expr, body}, Return(Option<Expr>), Break, Continue, Expr(Expr) }`
  - `ExprKind::{ Int(i64), Str(String), Bool(bool), Name(String), List(Vec<Expr>), Unary(UnOp, Box<Expr>), Binary(BinOp, Box<Expr>, Box<Expr>), Call{name: String, args: Vec<Expr>}, StructLit{name, fields: Vec<(String, Expr)>}, Field(Box<Expr>, String), Index(Box<Expr>, Box<Expr>), Method{recv: Box<Expr>, name: String, args: Vec<Expr>} }`
  - `BinOp::{Add, Sub, Mul, Div, Rem, Eq, Ne, Lt, Le, Gt, Ge, And, Or}`, `UnOp::{Neg, Not}`
  - `pub fn parse(tokens: &[Token]) -> Result<ast::Program, CompileError>`

Precedence low→high: `or`, `and`, `not`, comparisons (non-chaining), `+ -`, `* / %`, unary `-`, postfix (`.f`, `.m(...)`, `[i]`, call), primary. `Name(...)` is `StructLit` when `Name` starts with an uppercase letter and args are `field: expr`, else `Call`. Assignment target must be `Name`, `Field` or `Index` (else error `cannot assign to this`). `for i in a..b:` → `ForRange`.

- [ ] **Step 1: Failing tests** in `src/parser.rs` (assert on the debug-printed shape or a few fields):
  - fizzbuzz-like fn with `if/elif/else`, `%`, `==` parses; `1 + 2 * 3` → `Add(1, Mul(2,3))`
  - `struct P:\n    x: int\n` + `let p = P(x: 1)` → `StructLit`
  - `xs[0].y = 3` → `Assign{target: Field(Index(..), "y")}`
  - `for i in 0..10:` → `ForRange`
  - `-9223372036854775808` → `Int(i64::MIN)`; `9223372036854775808` alone → Err `integer literal too large`
  - `1 = 2` → Err `cannot assign to this`
- [ ] **Step 2: Run** `cargo test parser` — FAIL.
- [ ] **Step 3: Implement** recursive-descent `parse`.
- [ ] **Step 4: Run** `cargo test parser` — PASS.
- [ ] **Step 5: Commit** `feat: parser`

### Task 4: Type checker + CLI errors + harness

**Files:** Create `src/types.rs`, `tests/run.rs` harness, `tests/errors/*.rus`; Modify `src/main.rs`

**Interfaces:**
- Produces:
  - `pub enum Type { Int, Bool, Str, Void, List(Box<Type>), Struct(usize) }` (`usize` = index into `Program.structs`); `Type::is_ref()` = Str | List | Struct.
  - `pub fn check(prog: &ast::Program) -> Result<(), CompileError>` — fills every `Expr.ty`.
  - `main.rs`: `ruster build <file> [--leak-check]` and `ruster run <file> [--leak-check]`; on `CompileError` prints `<file>:<line>:<col>: error: <msg>` and exits 1. Until Task 6 the build step after checking may `unimplemented!()`.
  - `tests/run.rs` helpers: `fn compile(path) -> (exit_code, stderr)`, `fn run_program(path) -> (exit_code, stdout, stderr)` (always passes `--leak-check`), and three tests `programs`, `panics`, `errors` that walk their folders (empty folder = pass). `programs` also asserts stderr is empty (no leak report).

Rules: `main` must exist with no params and no return type (`missing fn main`). Locals: block-scoped; `let` re-assign → `cannot assign to let variable 'x'`; unknown name → `unknown name 'x'`; mismatch → `expected int, found str`. Empty `[]` needs a declared type (`cannot infer type of empty list`). `==`/`!=` only on int/bool/str (`cannot compare list[int]`). `+` on int or str. `print(x)` built-in: one arg of int/bool/str, returns Void. Methods: `list.len() -> int`, `list.push(T)`, `list.pop() -> T`, `str.len() -> int`, `int.to_str() -> str`. Non-void fn whose body can end without `return` → `missing return`. `break`/`continue` outside loop → error. Function call arity/type check. Struct literal must give every field exactly once.

- [ ] **Step 1: Failing tests:** `tests/errors/` files, one per rule above (≈10 files), e.g. `let_assign.rus`:
  ```
  # error: :3:5: error: cannot assign to let variable 'x'
  fn main():
      let x = 1
      x = 2
  ```
- [ ] **Step 2: Run** `cargo test --test run errors` — FAIL.
- [ ] **Step 3: Implement** `types::check`, CLI error printing, harness.
- [ ] **Step 4: Run** `cargo test --test run errors` — PASS.
- [ ] **Step 5: Commit** `feat: type checker and test harness`

### Task 5: IR + codegen

**Files:** Create `src/ir.rs`, `src/codegen.rs`

**Interfaces:**
- Produces (`src/ir.rs`):
  - `pub type V = u32` (virtual register, 64-bit); `pub type BlockId = u32`
  - `pub enum Inst { Const(V, i64), Copy(V, V), Bin(BinOp, V, V, V) /* dst,a,b; wrapping */, AddO(V, V, V, BlockId) /* overflow → jump */, SubO(..), MulO(..), NegO(V, V, BlockId), Div(V, V, V), Rem(V, V, V) /* raw idiv; lowering guarantees safe operands */, Cmp(Cond, V, V, V), Load(V, V, i32) /* dst = [base+off] */, Store(V, i32, V), Load8(V, V, i32), Store8(V, i32, V), Call(Option<V>, String, Vec<V>), CallInd(Option<V>, V, Vec<V>) /* call through address */, AddrFunc(V, String), Syscall(V, Vec<V>) /* nr, args… up to 6 */, AddrData(V, String) /* rodata or data symbol */, Jump(BlockId), Branch(V, BlockId, BlockId) /* nonzero → first */, Ret(Option<V>) }`
  - `BinOp` here is IR-level: `Add, Sub, And, Or, Xor, Shl, Shr` (wrapping, used by runtime)
  - `pub struct Func { pub name: String, pub params: Vec<V>, pub blocks: Vec<Vec<Inst>>, pub nvregs: u32 }`
  - `pub struct Module { pub funcs: Vec<Func>, pub rodata: Vec<(String, Vec<u8>)>, pub data: Vec<(String, u64)> /* zeroed, size */ }`
  - `pub struct FnBuilder` with `new(name, nparams)`, `param(i) -> V`, `vreg() -> V`, `block() -> BlockId`, `switch_to(BlockId)`, `push(Inst)`, `finish() -> Func`.
  - `codegen::compile(m: &ir::Module, entry: &str) -> Vec<u8>` — returns the finished ELF bytes (calls `elf::write_static`).

Calling convention (internal, all Ruster and runtime functions): caller pushes args right-to-left, `call`, then `add rsp, 8*n`; callee reads arg i at `[rbp + 16 + 8*i]`; return in `rax`. Every vreg lives at `[rbp - 8*(v+1)]`. Prologue: `push rbp; mov rbp,rsp; sub rsp, frame` with frame rounded to 16. Blocks and functions are resolved by recording rel32 patch sites and patching after emission. `Syscall`: load nr→rax, args→rdi,rsi,rdx,r10,r8,r9, `syscall`, store rax.

- [ ] **Step 1: Failing test** `tests/run.rs::ir_exit_code`: hand-build a module with `fn add(a,b) -> a+b` and `_start` calling `add(40, 2)` then `Syscall(60, [result])`; `codegen::compile(&m, "_start")`, run, assert exit 42. Second test `ir_branch_loop`: loop summing 1..10 then exit with sum (55).
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** `ir.rs` and `codegen.rs`.
- [ ] **Step 4: Run** `cargo test --test run ir_` — PASS.
- [ ] **Step 5: Commit** `feat: IR and x86-64 codegen`

### Task 6: Ints, bools, functions, control flow end-to-end

**Files:** Create `src/lower.rs`, `src/runtime.rs`; Modify `src/main.rs`; Create `tests/programs/{arith,control,recursion,bools}.rus+.expected`, `tests/panics/{overflow_add,overflow_mul,neg_min,div_zero,rem_zero,div_min_neg1}.rus`

**Interfaces:**
- Consumes: typed AST (Task 4), `FnBuilder`/`Module` (Task 5)
- Produces:
  - `lower::lower(prog: &ast::Program, file: &str, leak_check: bool) -> ir::Module` — user fn `foo` becomes IR func `u_foo`.
  - `runtime::add_runtime(m: &mut ir::Module, leak_check: bool)` adds: `_start` (calls `u_main`, then leak report if enabled, then `exit_group(0)`), `rt_print_int(n)`, `rt_print_bool(b)`, `rt_panic(msg_sym_addr, line)` (writes `panic at <file>:<line>: <msg>\n` to fd 2, `exit_group(101)`). The file name is a rodata symbol `file_name`.
  - Panic message rodata symbols: `msg_overflow`, `msg_divzero`, `msg_bounds`, `msg_pop_empty` (length-prefixed: 8-byte len then bytes).

Lowering: `and`/`or` short-circuit; `/` and `%` emit: divisor==0 → panic `division by zero`; dividend==INT_MIN && divisor==-1 → panic `integer overflow`; then `Div`/`Rem`. Checked `+ - *` and unary `-` use `AddO/SubO/MulO/NegO` jumping to a block that calls `rt_panic(msg_overflow, line)`.

- [ ] **Step 1: Failing tests**, e.g. `tests/programs/control.rus`:
  ```
  fn fact(n: int) -> int:
      if n <= 1:
          return 1
      return n * fact(n - 1)

  fn main():
      var i = 0
      while i < 3:
          i += 1
          if i == 2:
              continue
          print(i)
      for j in 0..2:
          print(j)
      print(fact(20))
      print(-7 / 2)
      print(-7 % 2)
      print(true and not false)
  ```
  expected: `1\n3\n0\n1\n2432902008176640000\n-3\n-1\ntrue\n` (truncating division, like C/Rust). `tests/panics/div_min_neg1.rus`: `# panic: :4: integer overflow` with `let a = -9223372036854775807 - 1` / `let b = -1` / `print(a / b)` on line 4.
- [ ] **Step 2: Run** `cargo test --test run` — FAIL.
- [ ] **Step 3: Implement** `lower.rs` (ints/bools/control/calls), `runtime.rs` (above), wire `main.rs` build: write ELF to `<file stem>` next to the source, chmod 755; `run` executes it and forwards its exit code.
- [ ] **Step 4: Run** `cargo test --test run` — PASS.
- [ ] **Step 5: Commit** `feat: ints, bools, functions and control flow compile to ELF`

### Task 7: Heap runtime, ARC and strings

**Files:** Modify `src/runtime.rs`, `src/lower.rs`; Create `tests/programs/{strings,str_loop_noleak}.rus+.expected`

**Interfaces:**
- Produces (runtime IR functions; all take/return 64-bit values):
  - `rt_mem_alloc(size) -> ptr` / `rt_mem_free(p)`: raw zeroed memory; the allocator keeps the block size in the 8 bytes just before `p`.
  - Object header (16 bytes): `[0] rc: i64`, `[8] drop: u64` (address of the type's drop function via `AddrFunc`, 0 = nothing to release). Immortal objects have `rc = -1`.
  - `rt_alloc(size, drop) -> ptr` (size includes header; `rt_mem_alloc` + rc=1 + drop), `rt_inc(p)`, `rt_dec(p)` (both no-op when `p` is 0 or `rc < 0`).
  - `rt_str_concat(a, b) -> str`, `rt_str_eq(a, b) -> bool`, `rt_str_len(s) -> int`, `rt_int_to_str(n) -> str`, `rt_print_str(s)`.
  - String layout: header, `[16] len: i64`, `[24..] bytes`. Literals are emitted to rodata as immortal strings (rc=-1, drop=0).
  - Leak check (only with `--leak-check`): data symbol `live_objects` incremented in `rt_alloc`, decremented on free; at exit, if non-zero, print `leak: <n> objects\n` to fd 2 and exit 102. Freed objects get `rc = 0x0BAD` written; `rt_inc`/`rt_dec` seeing `0x0BAD` call `rt_panic` with rodata message `msg_uaf` = `use after free (compiler bug)`.

Allocator: size classes of 16-byte steps up to 4096 bytes, each with a singly linked free list (data symbols); refills by `mmap`ing 64 KiB chunks and bump-allocating from them; sizes > 4096 use their own `mmap`/`munmap` (store the mapping size in the block). Freed memory goes back to its free list.

Freeing algorithm (iterative, no recursion):
```
rt_dec(p): if p==0 or rc<0: return; rc -= 1; if rc != 0: return
           p.rc = pending; pending = p          # reuse rc field as link
           if freeing: return                   # outer loop will handle it
           freeing = 1
           while pending != 0:
               q = pending; pending = q.rc
               if q.drop != 0: CallInd(q.drop, [q])  # decs children → may push more
               rt_mem_free(q)
           freeing = 0
```

ARC lowering rule ("owned everywhere"): every expression of ref type yields an **owned (+1)** value. Reading a local, field or element does `rt_inc`. A `let/var` binding takes ownership; scope exit, `return`, `break`, `continue` `rt_dec` every owned local of the scopes being left. Assigning `x = e` / `a.f = e` / `xs[i] = e`: evaluate `e` (owned), load old, store new, `rt_dec(old)`. User-function args are **moved** into the callee (callee decs its params at return). Runtime helper args are **borrowed**: lowering decs those temps right after the call. Expression statements dec their result.

- [ ] **Step 1: Failing tests**, `tests/programs/strings.rus`:
  ```
  fn greet(name: str) -> str:
      return "hi " + name

  fn main():
      let s = greet("bob")
      print(s)
      print(s.len())
      print(s == "hi bob")
      print((12 * -3).to_str() + "!")
      var acc = ""
      for i in 0..1000:
          acc = acc + "x"
      print(acc.len())
  ```
  expected `hi bob\n6\ntrue\n-36!\n1000\n`, and no leak report (harness asserts empty stderr).
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** allocator, rc functions, string runtime, ARC lowering.
- [ ] **Step 4: Run** `cargo test --test run` — PASS.
- [ ] **Step 5: Commit** `feat: allocator, ARC and strings`

### Task 8: Lists, structs, for-in, bounds

**Files:** Modify `src/runtime.rs`, `src/lower.rs`, `src/types.rs` (if needed); Create `tests/programs/{lists,structs,alias_call,alias_loop,deep_nest}.rus+.expected`, `tests/panics/{index_oob,index_neg,pop_empty}.rus`

**Interfaces:**
- Produces:
  - List layout: header, `[16] len`, `[24] cap`, `[32] buf` (raw block from `rt_mem_alloc`, 8 bytes per element; element = int/bool value or object pointer). Two drop fns: `rt_list_drop_plain` (frees buf) and `rt_list_drop_refs` (decs each element, frees buf).
  - `rt_list_new(cap, refs: bool) -> list`, `rt_list_get(l, i, line) -> elem` (bounds-checked, does NOT inc — lowering incs if ref), `rt_list_set(l, i, v, line)` (returns old elem for lowering to dec), `rt_list_push(l, v)` (doubles cap), `rt_list_pop(l, line) -> elem` (ownership moves to caller), `rt_list_len(l)`.
  - Structs: header + 8 bytes per field in declaration order; lowering emits one drop fn `drop_<Struct>` per struct that has ref fields (decs them), else drop=0.
  - `for x in e:` → evaluate `e` once into a hidden owned local, iterate by index re-reading `len` each step.

- [ ] **Step 1: Failing tests.** `alias_call.rus` (Review Focus 1):
  ```
  struct Doc:
      items: list[str]

  fn f(d: Doc, xs: list[str]):
      d.items = ["new"]
      print(xs[0])
      print(d.items[0])

  fn main():
      let doc = Doc(items: ["old"])
      f(doc, doc.items)
      print(doc.items[0])
  ```
  expected `old\nnew\nnew\n`. `alias_loop.rus`: `for x in d.items:` body does `d.items = []` and prints `x`; all original elements print. `deep_nest.rus` (Review Focus 2): `struct Node:` / `    kids: list[Node]`; build a chain 100,000 deep (each node's `kids` holds the previous node), let it go out of scope, print `done`; expected `done\n`, no leak, no crash. (The type checker must allow a struct to contain itself through `list`.) `lists.rus`: push/pop/len/index set, bubble sort of `[5, 3, 9, 1]` prints `1 3 5 9` one per line. `index_neg.rus`: `xs[-1]` → `# panic: :3: index out of bounds`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --test run` — PASS.
- [ ] **Step 5: Commit** `feat: lists and structs with ARC`

### Task 9: Stack overflow, probes, acceptance

**Files:** Modify `src/runtime.rs`, `src/codegen.rs`; Create `tests/panics/stack_overflow.rus`, `tests/programs/{fizzbuzz,sort,big_frame,hello}.rus+.expected`, `README.md`

**Interfaces:**
- Produces: `_start` now first calls `sigaltstack` (64 KiB stack from `mmap`) and `rt_sigaction(SIGSEGV=11, …)` with flags `SA_SIGINFO|SA_ONSTACK|SA_RESTORER` (0x4|0x08000000|0x04000000) and a restorer stub (`mov rax, 15; syscall`). The handler writes `panic: stack overflow\n` to fd 2 and `exit_group(101)`. `// shortcut: every SIGSEGV is reported as stack overflow; distinguish via si_addr vs stack bounds if compiler bugs start hiding behind it.`
- Codegen: if frame > 4096 bytes, the prologue touches each 4 KiB page top-down (`sub rsp, 4096; mov [rsp], 0` repeated, then the remainder).

- [ ] **Step 1: Failing tests.** `stack_overflow.rus`: `# panic: stack overflow` with `fn f(n: int) -> int: return f(n + 1) + 1`. `big_frame.rus`: a function with 700 `let` locals (generate the file with a short script and commit it), called recursively 1,000 times, prints the sum. `fizzbuzz.rus` 1..15 classic; `sort.rus` insertion sort of 20 fixed ints. `hello.rus` prints `hello`.
- [ ] **Step 2: Run** — FAIL (stack overflow test exits by SIGSEGV).
- [ ] **Step 3: Implement** handler, alt stack, probes.
- [ ] **Step 4: Run** `cargo test` — all PASS.
- [ ] **Step 5: Verify targets:** `ruster build tests/programs/hello.rus`; `ls -l` size < 64 KiB; `/usr/bin/time -v ./tests/programs/hello` → max RSS < 2 MB, elapsed < 0.01 s. Record numbers in `README.md` with a 10-line usage section (`ruster build`, `ruster run`, what M1 supports).
- [ ] **Step 6: Commit** `feat: stack overflow panics, stack probes, M1 acceptance`
