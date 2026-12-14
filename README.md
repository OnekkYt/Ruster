# Ruster

A compiler written in Rust (std only) that emits static Linux x86-64 ELF binaries directly, with no libc and no external tools.

## Usage

    cargo build --release
    ./target/release/ruster build app.rus      # writes ./app
    ./target/release/ruster run app.rus        # build and run
    # options: -o <out>, --leak-check (exit 102 and report if objects leak)

## Supported now

- Milestone 1: `int`, `bool`, `str`, `list[T]`, structs, functions, `if/elif/else`, `while`, `for`, reference-counted heap values, and checked arithmetic and indexing (panics exit 101 with `panic at file:line: msg`; stack overflow prints `panic: stack overflow`). Errors print `file:line:col: error: msg` and exit 1.
- Milestone 2: `float`; enums and `match`; optionals `T?` (`none`, `if let`, `.unwrap()`); errors `T!` with `error(msg)`, `try` and `ok`/`err` arms; `map[K, V]` (int or str keys, insertion order); closures that capture variables; modules (`use helpers` loads `helpers.rus`); std modules `fs` (`read`, `write`, `exists`) and `io` (`read_line`); `str` methods (`slice`, `split`, `find`, `contains`, `to_int`) and list `slice`/`contains`/`join`; `weak` struct fields (parent/child cycles do not leak); `copy(x)` for deep copies that keep shared and cyclic shapes.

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

## Limits

- Calls work only on names: `fs[1]()` and `b.on_click(3)` are not supported; put the function in a local first (`let f = fs[1]` then `f()`).
- A closure argument that spans several lines needs the call's closing `)` on its own line.

## Measured (hello world)

- Binary size: 41601 bytes (the whole runtime is linked in; no dead-code removal yet)
- Elapsed: ~0.2 ms
- Max RSS: ~50 KiB above the measuring process's own baseline (python's `ru_maxrss` reads 12964 KiB for hello vs 12916 KiB for `/bin/true`; the kernel counts the parent's pre-exec image)

## Next

- M3-M6: see the project plan
