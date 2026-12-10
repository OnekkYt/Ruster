# Ruster

A compiler written in Rust (std only) that emits static Linux x86-64 ELF binaries directly, with no libc and no external tools.

## Usage

    cargo build --release
    ./target/release/ruster build app.rus      # writes ./app
    ./target/release/ruster run app.rus        # build and run
    # options: -o <out>, --leak-check (exit 102 and report if objects leak)

Milestone 1 supports `int`, `bool`, `str`, `list[T]`, structs, functions, `if/elif/else`, `while`, `for`, reference-counted heap values, and checked arithmetic and indexing (panics exit 101 with `panic at file:line: msg`; stack overflow prints `panic: stack overflow`). Errors print `file:line:col: error: msg` and exit 1.

    fn main():
        for i in 1..4:
            print(i * i)
        print("hello")

## Measured (hello world)

- Binary size: 14433 bytes
- Elapsed: ~0.3-0.9 ms
- Max RSS: ~20 KiB above the measuring process's own baseline (python's `ru_maxrss` reads 12996 KiB for hello vs 12976 KiB for `/bin/true`; the kernel counts the parent's pre-exec image)

## Next

- M2: enums, `T?`/`T!`/`try`, `match`, maps, closures, modules, `fs`, `read_line`, `weak`, `copy`
- M3-M6: see the project plan
