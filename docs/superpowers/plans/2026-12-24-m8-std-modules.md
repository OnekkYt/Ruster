# Milestone 8: small std modules (`time`, `random`, `os`, more `fs`)

**Goal:** the few operating system functions that ordinary programs need, in the pattern of `fs` and `io`.

| Function | Result |
|---|---|
| `time.now() -> float` | seconds since 1970 (UTC), with fractions |
| `time.ticks() -> int` | milliseconds of a clock that never jumps; only differences mean something |
| `time.sleep(ms: int)` | waits; 0 or less does not wait |
| `random.int(lo: int, hi: int) -> int` | both ends included; `lo > hi` panics `random.int needs lo <= hi` |
| `random.float() -> float` | 0 <= x < 1 |
| `random.seed(n: int)` | starts the sequence that belongs to `n` |
| `os.args() -> list[str]` | the arguments, without the program name |
| `os.env(name: str) -> str?` | an environment variable |
| `os.exit(code: int)` | ends the program at once |
| `fs.append(path, text) -> !`, `fs.delete(path) -> !` | like `fs.write`; a folder is an error `is a directory` |

## Global Constraints

- Programs that use none of this stay byte-identical to 2c071e6 on both targets. Unreached functions are dropped anyway; data and rodata are not, so `sys.rs` adds them only for a used module.
- Everything passes `--leak-check`: static, threaded, `use ui`. Syscalls and Win32 calls stay in the `os_*.rs` files.

## Decisions

- **Name clash.** `time.rus`, `random.rus` and `os.rus` may exist already, so a file of that name in the program's folder wins over the new std module (`fs`, `io` and `ui` always mean the std module, as before). The error for a missing function then says which file was used. A file never means itself: `use random` inside the entry file `random.rus` is the std module. Without `use`, the names are ordinary names. An empty file counts as none.
- `time.x()` without `use` says `'time' is not imported` only if the std function exists; else a variable typo (`time` for `times`) keeps its suggestion.
- **ticks** on Windows is QueryPerformanceCounter: GetTickCount64 moves in steps of about 16 ms. **sleep** on Windows is Sleep, which may return a few ms early; on Linux nanosleep, going on with the rest after a signal.
- **random** is SplitMix64: one 64-bit word, moved on by one atomic add, so threads need no lock and never get the same draw. A seeded sequence repeats only if one thread draws. `random.int` masks to the range's bits and draws again if too large: no bias, any range up to all 64 bits. Not for passwords.
- **OS seed:** getrandom; on Windows `BCryptGenRandom` (bcrypt.dll), the documented function for this; kernel32 has none. Only programs that call `random.int` or `random.float` import it. The clock is the seed if the call fails.
- **os.args** on Windows is `CommandLineToArgvW` (shell32.dll, imported only by programs that call it): Windows' own rules rather than a copy that cannot be tried here. On Linux the kernel's argv, saved by `_start`, which becomes a SysV function with (argc, argv) in programs with `use os`; envp follows argv.
- **os.exit** keeps the low 8 bits of the code on both targets (Linux has no more). No leak report: the program did not end by itself. With threads it takes `panic_lock` first, so it cannot cut off another thread's panic.
- **os.env** ignores case on Windows, as Windows does. A name with a NUL is never set.
- `ruster run x.rus -- a b` passes what follows `--`; `ruster build` refuses it.
- **fs.list** (added after the everyday library, whose sort it uses): names only, sorted by bytes, without `.` and `..`. A path that is a file: `not a directory`; otherwise the errors of `fs.read`. Linux getdents64, Windows FindFirstFileW with `path\*`. Half a surrogate pair in a Windows name becomes U+FFFD.
- Not added: `os.exit` as the end of a function with a result (`missing return` still wants a `return`), dates, `random.choice`.

## Tasks (test first, one commit each)

1. Name resolution and `time`. 2. `random`. 3. `os` and `ruster run ... --`. 4. `fs.append`, `fs.delete`. 5. README, instructions-ai.md, Windows pack.

## Review Focus

Win32 calls (masked returns, buffers per call), a folder with its own `time.rus`, byte identity, `random` with threads.
