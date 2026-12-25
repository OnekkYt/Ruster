# Writing Ruster programs: guide for AI assistants

Ruster is a small, statically typed, compiled language that looks like Python but is not Python. You have not seen it in
your training data: do not guess syntax or functions from Python or Rust. Everything that exists is in this file; what is
not here does not exist. The compiler `ruster` turns `app.rus` into a native Linux or Windows program. A program is text
(console) or, with `use ui`, a window program. Memory is managed automatically (reference counting).

How to read the examples: a block with `fn main` is a whole program. In a block without it, the lines are statements
that belong inside `fn main():`. `# -> x` shows what `print` of that expression writes, `# error: x` the exact compile error, `# fix: x` the correct line, `# panic: x` the exact message
of a program that fails while running. A test of the compiler builds every one of these blocks, runs those that build, and compares the texts.

## 1. The rules that prevent most mistakes

1. Only `use` lines (first), `struct`, `enum`, `fn` and constants may stand at the left edge. A constant is `let MAX_SIZE = 100` with a plain number, text, `true` or
   `false`: no calculation, no list. No global variables (`var`) or statements. The program starts in `fn main():`, which takes no parameters and returns nothing.
2. A new variable needs `let` (never assigned again) or `var` (may be assigned again): `let a = 1`, `var n = 0`, then
   `n = 5` or `n += 1`. `x = 5` alone does not create `x`. There is no `n++`.
3. Parameters, loop variables and names bound by `match` or `if let` cannot be assigned. Copy them: `var m = n`.
4. `let` only protects the name. `let xs = [1]` may still do `xs.push(2)`, `xs[0] = 5`, `p.age = 3`.
5. `int` and `float` never mix, not even in `==`: write `n.to_float() / 2.0`, `2.0 * x`, not `n / 2.0` or `2 * x`.
6. `/` on two `int` gives an `int`, cut toward zero: `7 / 2` is `3`, `-7 / 2` is `-3`, `-7 % 2` is `-1`. There is no `//` or `**`.
7. Text joins only with text: `"n = " + n.to_str()`. Shorter: an f-string, `f"n = {n}, next {n + 1}"`, takes any expression between `{` and `}`, but no
   format codes: for `{x:.2f}` write `{x.to_fixed(2)}`. No `%` formatting, no `str(n)`. `print("n =", n)` puts one space between its values.
8. Strings use double quotes only. No `'x'`, no `"""`, no raw strings.
9. `print` takes any values and always ends the line. Text inside a list or struct is shown in quotes: `print(["a"])` writes `["a"]`; for bare text
   use `xs.join(", ")`. `x.to_str()` gives the same text as a `str`.
10. Conditions must be `bool`: `if xs.len() > 0:`, `if s != "":`, not `if xs:`. Use `and`, `or`, `not`, never `&&`, `||`, `!`.
11. `elif`, never `else if`. `if let` can have only `else`, no `elif`. No `a if c else b`.
12. Loops: `for i in 0..n:` (n not included, step 1, upward only), `for x in xs:`, `while c:`. No `range`, `enumerate`, `zip`.
13. After `:` either one simple statement on the same line or an indented block. `if`, `while`, `for` and `match` cannot follow
    `:` on one line, and a block cannot be empty (there is no `pass`).
14. Indent with spaces, never tabs. A statement continues on the next line only inside `(`, `[` or `{`.
15. Struct values name every field: `User(name: "Ada", age: 3)`. No default values, no positional fields. Function calls are the
    opposite: positional only, `greet("Ada", 3)`, and no default parameters.
16. Structs have no methods. Write a function that takes the struct: `fn area(r: Rect) -> int:`, called `area(r)`.
17. Enum values name the enum and the fields: `Shape.Circle(r: 2)`; `match` arms do neither, and bind every field by
    position: `Circle(r):`. A variant without fields has no brackets: `Shape.Empty`, arm `Empty:`.
18. `match` must cover everything. On `int` and `str` the last arm must be `_:`. It is a statement, not a value.
19. There is no `null`. A value that may be missing has type `T?`; get it out with `if let`, `match` or `.unwrap()`. You cannot
    use it like a `T`. `x == none` and `x != none` work, but after the test `x` still is a `T?`; there is no `is`.
20. No exceptions. A function that can fail returns `T!` (or `!` for no value) and does `return error("why")`. The caller must use `try`,
    `match` with `ok`/`err`, or `.unwrap()`. A `T!` that is ignored is an error. In `match`, `err` always needs a name or `_` (`err e:`, `err _:`); `ok` needs one for `T!`
    (`ok v:`) and must have none for `!` (`ok:`).
21. `try` works only inside a function that itself returns `T!` or `!`. So not in `main` and not in `fn()` handlers: use `match` there.
22. An empty `[]`, `{}`, `none` or `channel()` needs a type: `let xs: list[int] = []`, `let m: map[str, int] = {}`.
23. `xs.remove(i)` takes an **index**, not a value: `xs.remove(0)` removes the first item; `xs.pop()` the last. Negative indexes panic:
    the last item is `xs[xs.len() - 1]`. No slices `xs[a:b]`: use `xs.slice(a, b)`. Text cannot be indexed: `s.slice(i, i + 1)` or `for c in s:`.
24. `xs.sort()` and `xs.reverse()` change the list and return nothing; there is no `sorted`. Length is `xs.len()`, not `len(xs)`.
25. A closure is `fn(a: int) -> int: return a + 1`: types are required, and so is `return`. If its body is a block inside brackets, what
    follows it (`)`, `]`, `}` or `,`) stands on its own line below the block.
26. Only names can be called: `handlers[0]()`, `p.action()` and `make()(1)` are errors. First `let f = handlers[0]`, then `f()`.
27. Structs, lists and maps are shared, not copied, by `=` and by calls. `copy(x)` makes an independent one.
28. If a child points to its parent, that field must be `weak parent: Node`, or the memory is never freed.
29. `s.len()`, `slice` and `find` count bytes, not characters: `"ż".len()` is 2. `for c in s:` gives whole characters, `slice` can cut
    one in half.
30. Tools must be imported: `use fs`, `use io`, `use time`, `use random`, `use os`, `use math`, `use ui`. There is no `json`, `re`, `http` or package manager.

## 2. First programs

```ruster
use io

struct User:
    name: str
    age: int

fn describe(u: User) -> str:
    if u.age >= 18: return u.name + " is an adult"
    return f"{u.name} is {u.age}"

fn main():
    for u in [User(name: "Ada", age: 36), User(name: "Tom", age: 7)]:
        print(describe(u))
    print("Your name?")
    if let name = io.read_line():        # str?: none at the end of the input
        print("Hello, " + name.trim() + "!")
```
```input
Eve
```
```output
Ada is an adult
Tom is 7
Your name?
Hello, Eve!
```

Functions, structs and enums may be used before they are declared. Comments start with `#`. `print` cannot leave the cursor on
the line, so put a prompt on its own line.

## 3. Build, run, check

```sh
ruster run app.rus                              # build and run
ruster run app.rus -- first "second argument"   # arguments for the program: os.args()
ruster run app.rus --leak-check                 # also report objects that were never freed
ruster check app.rus                            # only look for errors; no output and exit code 0 if there are none
ruster build app.rus                            # writes ./app (Linux) or app.exe (Windows)
ruster build app.rus --target windows -o my.exe # a Windows program, also from Linux; --target linux the other way
```

- Exit codes: 0 fine, 1 compile error, 101 panic, 102 leak (only with `--leak-check`), otherwise what `os.exit` was given.
- On Windows the compiler is `ruster.exe`; the user opens a terminal in the folder of the file and types the same commands. The finished program needs nothing installed (on Linux,
  window programs need GTK 3).
- If you can run commands, always `ruster check` and run what you wrote; fix the first error, check again.
- If you cannot run anything, say so to the user, and ask for the exact text of the first error line.

## 4. Types

| Type | Values | Notes |
|---|---|---|
| `int` | 64-bit, signed | overflow and division by zero panic |
| `float` | 64-bit | `1.0 / 0.0` is `inf`, no panic; prints up to 15 digits, always with `.` or `e`: `2.0`, `0.1`, `1e20` |
| `bool` | `true`, `false` | |
| `str` | UTF-8 text | cannot be changed in place; methods give new text |
| `list[T]` | `[1, 2]` | grows; shared |
| `map[K, V]` | `{"a": 1}` | `K` is `int` or `str`; keeps the order of insertion; shared |
| `T?` | `none` or a `T` | no `T??`; a `T` given where `T?` is expected is wrapped by itself |
| `T!`, `!` | a `T` (or nothing) or an error | no `T!!`; `T?!` is allowed; `!` alone may stand only after `->`: a parameter, field or variable needs a `T!` |
| `error` | `error("text")` | has the field `message: str` |
| `fn(A, B) -> R`, `fn(A)` | function or closure | `fn() -> int?` returns an `int?`; an optional function cannot be written, use a `list[fn()]` |
| your `struct` and `enum` names | | shared, like lists |
| `channel[T]`, `thread` | see Threads | |
| `ui.Window`, ... | see Windows | |

There are no type parameters of your own, no tuples, no sets, no `any`, no unions (use an `enum`), no type names for other types.

Conversions are always written: `n.to_float()`, `x.to_int()` (cuts toward zero, panics `float out of range` for `inf` and `nan`),
`x.to_fixed(2)` (a `float` as text with exactly 2 digits after the point), `x.to_str()` (on every value), `s.to_int()` (gives `int?`), `s.to_float()` (gives `float?`).

<!-- check: values -->
```ruster
7 / 2                                  # -> 3
-7 / 2                                 # -> -3
-7 % 2                                 # -> -1
7.0 / 2.0                              # -> 3.5
1 + 2 * 3                              # -> 7
0.1 + 0.2                              # -> 0.3
3.to_float()                           # -> 3.0
[1, 2] == [1, 2] and 3 not in [1, 2]   # -> true
(-3.7).to_int()                        # -> -3
3.14159.to_fixed(2)                    # -> 3.14
"$" + 1234.5.to_fixed(2)               # -> $1234.50
2.5.to_fixed(0)                        # -> 2
1.5.to_fixed(16)                       # -> panic: digits must be 0 to 15
(-5).to_str() + "!"                    # -> -5!
true.to_str()                          # -> true
"42".to_int()                          # -> 42
"4.5".to_int()                         # -> none
"3".to_float()                         # -> 3.0
"abc" < "b" and "Z" < "a"              # -> true
9223372036854775807 + 1                # -> panic: integer overflow
```

## 5. Functions and closures

```ruster
fn add(a: int, b: int) -> int:
    return a + b

fn twice(x: int) -> int: return 2 * x

fn hello():                              # no result: no arrow; `return` alone leaves early
    print("hello")                       # -> hello

fn apply(xs: list[int], f: fn(int) -> int) -> list[int]:
    let out: list[int] = []
    for x in xs: out.push(f(x))
    return out

fn counter() -> fn() -> int:
    var n = 0
    return fn() -> int:
        n += 1                           # captures the variable itself, not its value
        return n

struct Command:
    name: str
    run: fn(str)

fn main():
    hello()
    print(add(1, twice(3)))              # -> 7
    let ys = apply([1, 2, 3], twice)     # a function as a value: its name without brackets
    let zs = apply(ys, fn(x: int) -> int: return x + 1)
    print(ys[2], zs[2])                  # -> 6 7
    let big = apply(ys, fn(x: int) -> int:
        let y = x * 100
        return y
    )                                    # the bracket on its own line
    print(big[0])                        # -> 200
    let ops = {
        "add": fn(a: int, b: int) -> int:
            let sum = a + b
            return sum
        ,                                # the comma too
        "sub": fn(a: int, b: int) -> int: return a - b,
    }
    if let op = ops.get("sub"): print(op(5, 2))      # -> 3
    let next = counter()
    next()
    print(next())                        # -> 2
    let commands = [Command(name: "say", run: fn(s: str): print("say", s))]
    let run = commands[0].run            # first into a variable, then call it
    run("hi")
    # -> say hi
```

- There are no functions inside functions except closures, and a closure cannot call itself: for recursion write a top-level `fn`.
- Arguments are values for `int`, `float`, `bool`, `str`; a struct, list or map is shared, so the function can change it for the caller.
- Each round of a `for` loop has its own variable, so closures made in it each keep their value. The counter of a `while` loop is one variable: all closures see its last value; use `let k = i` inside the loop.
- A name you declare hides a built-in function of that name (`min`, `max`, `abs`; a variable also `print`). You cannot declare a function named `print`,
  `error`, `copy`, `channel` or `spawn`.
- Very deep recursion (hundreds of thousands of calls) ends in `panic: stack overflow`; use a loop with a list as a stack there.

Constants, visible in every function of the file and as `file.NAME` in others:

```ruster
let MAX_SIZE = 100
let TITLE: str = "Snake"                 # the type may be left out
let GRAVITY = -9.81

fn area(side: int) -> int: return min(side, MAX_SIZE) * MAX_SIZE

fn main():
    print(f"{TITLE}: {area(7)}")         # -> Snake: 700
    print(GRAVITY * 2.0)                 # -> -19.62
    let MAX_SIZE = 5                     # a variable or parameter of the same name hides the constant
    print(MAX_SIZE)                      # -> 5
```

The value is one `int`, `float`, `bool` or `str` literal, with `-` for a negative number. For a list, a struct or a calculated value write a function without parameters. A constant cannot be
assigned, cannot have the name of a function, struct, enum, module or built-in function of the file, and cannot stand as a `match` arm: use `if`.

## 6. Statements

<!-- check: body -->
```ruster
var total = 0
let names: list[str] = []                # a declared type; needed for empty lists, maps and none
for i in 1..4:                           # 1, 2, 3
    if i == 2: continue
    total += i
names.push("Ada")
names[0] += "!"                          # places: a name, x.field, x[i]
while true:
    total -= 1
    if total < 2: break
if total == 1 and names.len() == 1:
    print("one", names[0])               # -> one Ada!
elif total == 0:
    print("none")
else:
    print("other")
let total = "now a str"                  # a second `let` makes a new variable with the same name
print(total)                             # -> now a str
let long = (1 + 2
    + 3)                                 # brackets continue a line
print(long)                              # -> 6
```

- A variable lives until the end of its block. An inner `let` hides an outer variable of the same name; it does not change it.
- Count down or in steps with `while`, or with arithmetic: `for k in 0..n:` and `let i = n - 1 - k`.
- `for x in xs:` sees items that are pushed during the loop. `for k in m:` goes over the keys the map had when the loop started, in
  order of insertion. `for c in s:` gives each character as a `str`.
- A function with a result must reach `return` on every path (`while true:` without `break` counts as an end), or: `missing return`.
- `break` and `continue` concern the innermost loop; there are no labels. To leave two loops, put them into a function and `return`.

`match` works on `int`, `str`, `bool`, enums, `T?` and `T!`:

```ruster
enum Shape:
    Circle(r: float)
    Rect(w: float, h: float)
    Empty

fn area(s: Shape) -> float:
    match s:
        Circle(r): return 3.14 * r * r
        Rect(w, h):
            let a = w * h
            return a
        Empty: return 0.0

fn size(n: int) -> str:
    match n:
        0: return "none"
        1: return "one"
        -1: return "minus one"
        _: return "many"                 # required for int and str, always last

fn main():
    let shapes = [Shape.Circle(r: 1.0), Shape.Rect(w: 2.0, h: 3.0), Shape.Empty]
    print(area(shapes[0]), area(shapes[1]))          # -> 3.14 6.0
    print(size(1), size(7))              # -> one many
    match shapes.len() > 2:
        true: print("yes")               # -> yes
        false: print("no")
    match shapes[1]:
        Rect(_, h): print("height", h)   # -> height 3.0
        _: print("not a rectangle")      # `_` ignores a field above, and all other values here
```

An arm has one pattern: no `1 | 2:`, no ranges, no conditions, no nested patterns. For those use `if`/`elif`, or `match` inside the arm.

## 7. Structs, optionals, errors

```ruster
struct Item:
    name: str
    price: float
    tags: list[str]
    note: str?                           # may be missing; must still be given: `note: none`

fn find(items: list[Item], name: str) -> Item?:
    for it in items:
        if it.name == name: return it
    return none

fn parse_price(s: str) -> float!:
    if let p = s.to_float():
        if p < 0.0: return error("negative price: " + s)
        return p
    return error("not a number: " + s)

fn total(prices: list[str]) -> float!:
    var sum = 0.0
    for p in prices:
        sum += try parse_price(p)        # on an error: return it from here at once
    return sum

fn check(prices: list[str]) -> !:        # no value, but can fail; no `return` needed at the end
    let sum = try total(prices)
    if sum > 100.0: return error("too expensive")

fn main():
    let items = [Item(name: "pen", price: 2.5, tags: [], note: none)]
    items[0].note = "blue"               # a str goes into a `str?` by itself
    if let it = find(items, "pen"):
        print(it.name, it.price)         # -> pen 2.5
        if let n = it.note: print(n)     # -> blue
    match find(items, "cup"):
        some it: print(it.name)
        none: print("no cup")            # -> no cup
    match total(["1.5", "x"]):
        ok sum: print(sum)
        err e: print(e.message)          # -> not a number: x
    match check(["99", "9"]):
        ok: print("fine")                # `ok` without a name for `!`
        err e: print("no:", e.message)   # -> no: too expensive
    print(find(items, "pen").unwrap().price)         # -> 2.5
```

- There is no `?` operator, no `??`, no `or`-default, no `is_some()`. A default takes a function or two lines:
  `var n = 0` then `if let v = s.to_int(): n = v`.
- Test for a value with `if x == none:`; to use the value, `if let v = x:` or `match`. An optional and a plain value cannot be compared: `s.to_int() == 5` is an error.
- `.unwrap()` ends the program when there is no value; use it only where that cannot happen.
- An error holds only a message. To tell kinds of errors apart, return an enum of your own instead of `T!`.
- To add text to an error: `match f():` with `err e: return error("while loading: " + e.message)`.

## 8. Memory

- `int`, `float`, `bool` and `str` behave as values. Structs, lists, maps, closures and enums with fields are objects that variables share:
  `let b = a` makes a second name for the same object. `copy(a)` makes a new one, with everything inside it.
- An object is freed when nothing refers to it any more. Objects that refer to each other in a circle are never freed. Break the circle with a `weak`
  field: it does not keep its target alive, is written like a normal field, and is read as `T?` (`none` when the target is gone).
- Allowed for `weak`: structs, enums, lists, maps and functions; not `str`, numbers, `ui` types, channels or threads.
- A closure that uses the object it is stored in is a circle too, and leaks. Give it the object as a parameter instead: a field `act: fn(Game)`, called `let f = g.act` and `f(g)`. Handlers of a window are
  cleaned up when the window closes.
- `ruster run app.rus --leak-check` reports what was not freed: `leak: 7 objects`, exit code 102. Leaks do not break a program that ends soon.

```ruster
struct Node:
    name: str
    children: list[Node]
    weak parent: Node

fn add(parent: Node, name: str) -> Node:
    let n = Node(name: name, children: [], parent: parent)
    parent.children.push(n)
    return n

fn path(n: Node) -> str:
    if let p = n.parent: return path(p) + "/" + n.name
    return n.name

fn main():
    let root = Node(name: "root", children: [], parent: none)
    let leaf = add(add(root, "docs"), "notes")
    print(path(leaf))                    # -> root/docs/notes
    let same = root
    let other = copy(root)
    same.name = "changed"
    print(root.name, other.name)         # -> changed root
```

## 9. From Python and Rust

| Python | Ruster |
|---|---|
| `str(n)`, `int(s)`, `float(s)`, `float(n)`, `int(x)` | `n.to_str()`, `s.to_int()` (`int?`), `s.to_float()` (`float?`), `n.to_float()`, `x.to_int()` |
| `input()`, `sys.argv[1:]` | `io.read_line()`, `os.args()` |
| `for i in range(0, n, 2)` | `var i = 0`, `while i < n:`, and `i += 2` at the end of the body |
| `for i, x in enumerate(xs)` | `for i in 0..xs.len():` and `let x = xs[i]` |
| `for k, v in d.items()`, `list(d.values())` | `for k in d:` and `let v = d[k]`, `d.values()` |
| `f"{x}: {p.name!r}"`, `"{} {}".format(a, b)` | `f"{x}: {[p.name]}"` (in a list a text has quotes), `f"{a} {b}"` |
| `d.get(k, 0)` | `if let v = d.get(k): n = v` after `var n = 0` |
| `d[k] = d.get(k, 0) + 1` | `if k in d: d[k] += 1` and `else: d[k] = 1` |
| `k in d`, `x not in xs`, `"a" in s`, `p == q`, `print(p)` | the same |
| `xs.append(x)`, `xs + ys`, `del xs[i]`, `xs.remove(v)`, `del d[k]` | `xs.push(x)`, `xs + ys`, `xs.remove(i)`, `xs.remove(xs.find(v).unwrap())`, `d.remove(k)` |
| `xs += ys`, `xs.index(v)`, `sum(xs)`, `[0] * n` | `xs.extend(ys)`, `xs.find(v)` (`int?`), `xs.sum()`, a loop with `push` |
| `sorted(xs)`, `xs.sort(reverse=True)` | `let ys = copy(xs)` and `ys.sort()`; then `ys.reverse()` |
| `xs.sort(key=lambda p: p.age)` | `xs.sort_by(fn(a: P, b: P) -> bool: return a.age < b.age)` |
| `[f(x) for x in xs if c]` | `let out: list[T] = []`, a loop with `out.push(...)` |
| `s.split()`, `s.strip()`, `s.lower()`, `", ".join(xs)` | `s.split(" ")` and skip empty parts, `s.trim()`, `s.lower()`, `xs.join(", ")` |
| `"-" * 20`, `s[::-1]`, `chr`, `ord` | `"-".repeat(20)`, a loop; no `chr` or `ord`, see below |
| `f"{x:.2f}"`, `"%.2f" % x`, `str(round(x, 2))` | `x.to_fixed(2)` |
| `a if c else b` | `var x = b` then `if c: x = a` |
| `try/except`, `raise ValueError("m")` | `match f():` with `ok`/`err`, `return error("m")` |
| `(a, b)` as a result, `a, b = b, a` | a `struct`; `let t = a`, `a = b`, `b = t` |
| `{1, 2}` (set) | `map[int, bool]` |
| `global x` | pass a struct that holds the state |
| `math.sqrt(x)`, `x ** y`, `math.log(x)`, `round(x)`, `math.floor(x)` | with `use math`: the same, `math.pow(x, y)` (floats), `math.ln(x)`, `math.round(x).to_int()`, `math.floor(x).to_int()` |
| `print(x, end="")` | `io.write(x.to_str())` with `use io` |
| `os.makedirs(p, exist_ok=True)`, `os.rename(a, b)` | `fs.make_dir(p)`, `fs.rename(a, b)` |

| Rust | Ruster |
|---|---|
| `let mut x = 5;` | `var x = 5`, no `;` |
| `let x: i32;` and a value later | `var x = 0`: a value is always needed |
| `for i in 0..=n` | `for i in 0..n + 1:` |
| `while let Some(x) = f()` | `while true:` with `match f():`, `some x: ...` and `none: break` |
| `Some(x)`, `Ok(x)`, `Err(m)` as values | just `x`, just `x`, `error(m)`; the wrapping happens by itself |
| `f()?`, `match` with `=>` | `try f()`, `pattern: statement` |
| `Shape::Circle { r: 2 }`, `mod::f()` | `Shape.Circle(r: 2)`, `mod.f()` |
| `&x`, `clone()`, lifetimes, `impl`, traits, macros | nothing, `copy(x)`, nothing, functions |

Things without a counterpart: "One of several kinds" is an `enum`, a set is a `map[T, bool]`, bit operations are arithmetic (`x * 8`, `x / 8`, `x % 8`). For
data files use simple lines such as `name;value` with `split`. There are no regular expressions, JSON, dates, HTTP, other programs, databases, sound, second windows, or
input without Enter in the console.

Small helpers to copy into a program:

```ruster
fn words(s: str) -> list[str]:                   # like Python's s.split()
    let out: list[str] = []
    for w in s.replace("\t", " ").split(" "):
        if w != "": out.push(w)
    return out

fn pad_left(s: str, width: int) -> str: return " ".repeat(width - s.len()) + s    # a negative number of times is none

fn letter_number(c: str) -> int?:                # a: 0, b: 1, ...; instead of ord
    if c == "": return none                      # the empty text is found everywhere
    return "abcdefghijklmnopqrstuvwxyz".find(c)

fn is_digit(c: str) -> bool: return c.len() == 1 and c in "0123456789"

fn money(cents: int) -> str:                     # 1005 -> 10.05
    let rest = cents % 100 + 100
    return (cents / 100).to_str() + "." + rest.to_str().slice(1, 3)

fn mod(a: int, b: int) -> int: return (a % b + b) % b                            # like Python's % for b > 0

fn main():
    print(words(" two  words ").len(), pad_left("42", 5))
    # -> 2    42
    print(letter_number("c").unwrap(), is_digit("7"), mod(-1, 5))
    # -> 2 true 4
    print(letter_number("") == none, money(1005))
    # -> true 10.05
```

Text that grows in a loop is faster as a `list[str]` with one `join` at the end than with `+=`.

## 10. Complete programs

**Word counter**: reads text from the input, prints the most frequent words.

```ruster
use io

struct Count:
    word: str
    n: int

fn clean(word: str) -> str:
    var w = word.lower()
    for mark in [".", ",", "!", "?", ":", ";", "\""]: w = w.replace(mark, "")
    return w

fn main():
    let counts: map[str, int] = {}
    while true:
        match io.read_line():
            none: break
            some line:
                for part in line.split(" "):
                    let w = clean(part)
                    if w == "": continue
                    if w in counts: counts[w] += 1
                    else: counts[w] = 1
    let sorted: list[Count] = []
    for w in counts: sorted.push(Count(word: w, n: counts[w]))
    sorted.sort_by(fn(a: Count, b: Count) -> bool:
        if a.n != b.n: return a.n > b.n
        return a.word < b.word
    )
    for i in 0..min(3, sorted.len()):
        print(sorted[i].n, sorted[i].word)
```
```input
The cat saw the dog.
The dog ran, the cat sat!
```
```output
4 the
2 cat
2 dog
```

**Todo list in a file**: `ruster run todo.rus -- add buy milk`, `-- done 1`, or without arguments to list.

```ruster
use fs
use os

fn load(path: str) -> list[str]!:
    let items: list[str] = []
    if not fs.exists(path): return items
    let text = try fs.read(path)
    for line in text.split("\n"):
        if line != "": items.push(line)
    return items

fn run(args: list[str]) -> !:
    let path = "todo.txt"
    let items = try load(path)
    if args.len() == 0:
        for i in 0..items.len(): print(i + 1, items[i])
        if items.len() == 0: print("nothing to do")
        return
    if args[0] == "add" and args.len() > 1:
        items.push(args.slice(1, args.len()).join(" "))
    elif args[0] == "done" and args.len() == 2:
        if let n = args[1].to_int():
            if n < 1 or n > items.len(): return error(f"no item {n}")
            print("done:", items.remove(n - 1))
        else:
            return error("not a number: " + args[1])
    else:
        return error("use: add <text>, done <number>, or nothing")
    try fs.write(path, items.join("\n"))

fn main():
    match run(os.args()):
        ok: return
        err e:
            print("error:", e.message)
            os.exit(1)
```
```output
nothing to do
```

**Calculator**: recursive data with an enum, a small parser with a state struct.

```ruster
enum Expr:
    Num(value: int)
    Op(op: str, left: Expr, right: Expr)

struct Parser:
    chars: list[str]
    pos: int

fn peek(p: Parser) -> str:
    while p.pos < p.chars.len() and p.chars[p.pos] == " ": p.pos += 1
    if p.pos < p.chars.len(): return p.chars[p.pos]
    return ""

fn is_digit(c: str) -> bool: return c != "" and c in "0123456789"

fn number(p: Parser) -> Expr!:
    if peek(p) == "(":
        p.pos += 1
        let e = try sum(p)
        if peek(p) != ")": return error("missing )")
        p.pos += 1
        return e
    var digits = ""
    while p.pos < p.chars.len() and is_digit(p.chars[p.pos]):
        digits += p.chars[p.pos]
        p.pos += 1
    if let n = digits.to_int(): return Expr.Num(value: n)
    return error(f"expected a number at {p.pos}")

fn product(p: Parser) -> Expr!:
    var left = try number(p)
    while peek(p) == "*" or peek(p) == "/":
        let op = peek(p)
        p.pos += 1
        left = Expr.Op(op: op, left: left, right: try number(p))
    return left

fn sum(p: Parser) -> Expr!:
    var left = try product(p)
    while peek(p) == "+" or peek(p) == "-":
        let op = peek(p)
        p.pos += 1
        left = Expr.Op(op: op, left: left, right: try product(p))
    return left

fn eval(e: Expr) -> int!:
    match e:
        Num(n): return n
        Op(op, l, r):
            let a = try eval(l)
            let b = try eval(r)
            match op:
                "+": return a + b
                "-": return a - b
                "*": return a * b
                _:
                    if b == 0: return error("division by zero")
                    return a / b

fn calculate(text: str) -> int!:
    let chars: list[str] = []
    for c in text: chars.push(c)
    let p = Parser(chars: chars, pos: 0)
    let e = try sum(p)
    if peek(p) != "": return error("unexpected " + peek(p))
    return try eval(e)

fn main():
    for text in ["1 + 2 * 3", "(1 + 2) * -3", "8 / (2 - 2)", "2 * (3 + 4) - 5"]:
        match calculate(text):
            ok n: print(text, "=", n)
            err e: print(text, "->", e.message)
```
```output
1 + 2 * 3 = 7
(1 + 2) * -3 -> expected a number at 10
8 / (2 - 2) -> division by zero
2 * (3 + 4) - 5 = 9
```

**Notes window**: text box, buttons, a file.

<!-- check: window -->
```ruster
use ui
use fs

fn main():
    let path = "notes.txt"
    let win = ui.window("Notes", 600, 400)
    let box = win.textbox()
    let save = win.button("Save")
    let count = win.button("Count words")
    match fs.read(path):
        ok text: box.set_text(text)
        err e: box.set_text("")          # no file yet
    save.on_click(fn():
        match fs.write(path, box.text()):
            ok: win.set_title("Notes (saved)")
            err e: ui.alert("Could not save: " + e.message)
    )
    count.on_click(fn():
        var n = 0
        for line in box.text().split("\n"):
            for w in line.split(" "):
                if w.trim() != "": n += 1
        ui.alert(f"{n} words")
    )
    win.run()
```

**Treasure hunt**: a small game on a canvas with the arrow keys and a clock.

<!-- check: window -->
```ruster
use ui
use random

struct Game:
    x: int
    y: int
    gold_x: int
    gold_y: int
    found: int
    seconds: int

fn hide_gold(g: Game):
    g.gold_x = random.int(0, 7)
    g.gold_y = random.int(0, 4)

fn move(g: Game, key: str):
    match key:
        "Left": g.x = max(0, g.x - 1)
        "Right": g.x = min(7, g.x + 1)
        "Up": g.y = max(0, g.y - 1)
        "Down": g.y = min(4, g.y + 1)
        _: return
    if g.x == g.gold_x and g.y == g.gold_y:
        g.found += 1
        hide_gold(g)

fn draw(cv: ui.Canvas, g: Game):
    let size = min(cv.width() / 8, cv.height() / 5)
    cv.color(200, 200, 200)
    for y in 0..5:
        for x in 0..8: cv.rect(x * size, y * size, size, size)
    cv.color(230, 180, 0)
    cv.fill_circle(g.gold_x * size + size / 2, g.gold_y * size + size / 2, size / 4)
    cv.color(30, 90, 200)
    cv.fill_rect(g.x * size + 3, g.y * size + 3, size - 6, size - 6)

fn main():
    let g = Game(x: 0, y: 0, gold_x: 0, gold_y: 0, found: 0, seconds: 30)
    hide_gold(g)
    let win = ui.window("Treasure hunt", 420, 320)
    let info = win.label("Arrow keys: collect the gold")
    let cv = win.canvas()
    cv.on_draw(fn(): draw(cv, g))
    win.on_key(fn(key: str):
        if g.seconds > 0: move(g, key)
        cv.redraw()
    )
    win.every(1000, fn():
        g.seconds = max(0, g.seconds - 1)
        info.set_text(f"Gold: {g.found}   seconds left: {g.seconds}")
    )
    win.run()
```

**Paint window**: mouse, a drop-down, a menu, side-by-side parts.

<!-- check: window -->
```ruster
use ui

struct Dot:
    x: int
    y: int
    size: int
    red: bool

fn main():
    let win = ui.window("Paint", 640, 480)
    let bar = win.row()
    let sizes = bar.dropdown(["small", "medium", "large"])
    let red = bar.checkbox("Red")
    let undo = bar.button("Undo")
    let info = bar.label("0 dots")
    let cv = win.canvas()
    let dots: list[Dot] = []
    let changed = fn():
        info.set_text(dots.len().to_str() + " dots")
        cv.redraw()
    let paint = fn(x: int, y: int):
        var size = 3
        if let i = sizes.selected(): size = 3 + i * 5
        dots.push(Dot(x: x, y: y, size: size, red: red.checked()))
        changed()
    cv.on_click(paint)
    cv.on_drag(paint)
    cv.on_draw(fn():
        for d in dots:
            if d.red: cv.color(220, 0, 0)
            else: cv.color(0, 0, 0)
            cv.fill_circle(d.x, d.y, d.size)
    )
    undo.on_click(fn():
        if dots.len() > 0:
            dots.pop()
            changed()
    )
    let file = win.menu("File")
    file.item("Clear", fn():
        if ui.ask("Delete all dots?"):
            while dots.len() > 0: dots.pop()
            changed()
    )
    file.separator()
    file.item("Quit", fn(): win.close())
    win.run()
```

## 11. Grammar

Read from the parser. `{ x }` = any number, `[ x ]` = optional, `x , ...` = separated by commas (a comma after the last is allowed),
`NL` = end of line, `BLOCK{ x }` = one or more indented lines.

```text
file      = { "use" NAME NL } { struct | enum | fn }
struct    = "struct" NAME ":" BLOCK{ ["weak"] NAME ":" type NL }            # at least one field
enum      = "enum" NAME ":" BLOCK{ NAME [ "(" NAME ":" type , ... ")" ] NL }
fn        = "fn" NAME "(" [ NAME ":" type , ... ] ")" [ "->" ( "!" | type ) ] block
type      = "fn" "(" [ type , ... ] ")" [ "->" ( "!" | type ) ]
          | ( NAME | MODULE "." NAME | "list" "[" type "]" | "map" "[" type "," type "]" | "channel" "[" type "]" ) { "?" | "!" }
block     = ":" simple NL | ":" NL BLOCK{ statement }
simple    = ( "let" | "var" ) NAME [ ":" type ] "=" expr
          | place ( "=" | "+=" | "-=" | "*=" | "/=" | "%=" ) expr           # place: a name, x.field or x[i]
          | "return" [ expr ] | "break" | "continue" | expr
statement = simple NL
          | "if" expr block { "elif" expr block } [ "else" block ]
          | "if" "let" NAME "=" expr block [ "else" block ]                 # expr has type T?
          | "while" expr block
          | "for" NAME "in" expr [ ".." expr ] block
          | "match" expr ":" BLOCK{ pattern block }
pattern   = VARIANT [ "(" NAME , ... ")" ] | "some" NAME | "none" | "ok" [ NAME ] | "err" NAME | [ "-" ] LITERAL | "_"
expr      = closure | literal | NAME | "(" expr ")" | "[" [ expr , ... ] "]" | "{" [ expr ":" expr , ... ] "}"
          | FUNCTION "(" [ expr , ... ] ")" | STRUCT "(" NAME ":" expr , ... ")" | ENUM "." VARIANT [ "(" NAME ":" expr , ... ")" ]
          | expr "." FIELD | expr "." METHOD "(" [ expr , ... ] ")" | expr "[" expr "]" | operators below
closure   = "fn" "(" [ NAME ":" type , ... ] ")" [ "->" ( "!" | type ) ] block
```

Operators, strongest first. All two-sided ones group to the left, except that level 5 cannot be chained (`a < b < c` and `a in xs == true` are errors).

| Level | Operators | Types |
|---|---|---|
| 1 | `x.f` `x.m()` `x[i]` | |
| 2 | `-x`, `try x` | `int`, `float`; `T!` |
| 3 | `*` `/` `%` | two `int`, or two `float` (not `%`) |
| 4 | `+` `-` | two `int`, two `float`; `+` also two `str` or two lists of the same type |
| 5 | `==` `!=` `<` `<=` `>` `>=` `in` `not in` | `<` and the like: two `int`, `float` or `str`; `==` `!=`: two values of the same type; `x in xs`: see below |
| 6 | `not x` | `bool` |
| 7 | `and` | `bool`; the right side runs only if needed |
| 8 | `or` | `bool`; the right side runs only if needed |

Traps that follow from it: `-5.to_str()` means `-(5.to_str())`, write `(-5).to_str()`. `try f().trim()` means `try (f().trim())`, write
`(try f()).trim()`. `not a == b` means `not (a == b)`.

- `==` compares lists, maps, structs, enums and optionals by content: `P(x: 1) == P(x: 1)` is `true`. Fields that are `weak` are equal if they point to the same object. Values that
  contain functions, threads, channels, `ui` objects or errors cannot be compared. There is no operator for "the same object".
- `x in c` asks whether the list `c` has the value, the map `c` has the key, or the text `c` contains the text `x`; `x not in c` the opposite.

- Names: ASCII letters, digits and `_`, not starting with a digit. `_` is a throwaway: it may be declared again and cannot be read.
- Keywords, never usable as names: `fn` `struct` `enum` `use` `weak` `let` `var` `if` `elif` `else` `while` `for` `in` `return` `break` `continue` `match`
  `and` `or` `not` `true` `false` `none` `some` `try` `ok` `err`. Everything else is free: `type`, `end`, `class` and `list` are normal names.
- `int` literals: digits only (`1000`, no `1_000`, no `0xff`). `float` literals: `1.5`, `2.0`, `1e5`, `2.5e-3`; not `1.` or `.5`.
- `str` literals: `"..."` on one line with the escapes `\n` `\t` `\r` `\\` `\"` and no others. Any Unicode text may stand in them.
- f-strings: `f"..."`, with the `f` right before the quote, has the same escapes; `{expression}` puts in the text that `print` writes for the value, `{{` and `}}` are
  braces. The expression may contain quotes, brackets and other f-strings, stands on one line and is worked out from left to right. The result is a `str`; an f-string cannot
  be a `match` arm. A plain `"{x}"` stays as it is.

<!-- check: values -->
```ruster
let n = 3
let ages = {"Ada": 36}
f"{n} items, {n * 2} parts"            # -> 3 items, 6 parts
f"{ages["Ada"]} {ages.get("Tom")}"     # -> 36 none
f"{{n}} is {n}, half is {n.to_float() / 2.0}"        # -> {n} is 3, half is 1.5
f"{["a", "b"]} {"a"}"                  # -> ["a", "b"] a
f"<{f"{n}".len()}>" + "{n}"            # -> <1>{n}
```

## 12. Built-in functions and methods

| Function | Behaviour |
|---|---|
| `print(a, b, ...)` | writes the values with one space between them and ends the line; `print()` writes an empty line |
| `min(a, b)`, `max(a, b)` | two `int` or two `float`; exactly two |
| `abs(x)` | `int` or `float` |
| `error(message)` | an `error` with that `str`; return it from a `T!` function |
| `copy(x)` | independent deep copy of a struct, list, map, enum or optional; shared and circular parts keep their shape |
| `channel()`, `spawn(f)` | see Threads |

Every value has `to_str()`, the text that `print` writes: `[1, 2]`, `{"a": 1.5}`, `P(x: 1, name: "Ada")`, `Shape.Circle(r: 2.0)`, `Shape.Empty`; a `T?` as its value or `none`; an error and a failed `T!` as
`error("why")`; a `weak` field as `weak Node`; functions, threads, channels and `ui` objects as `fn`, `thread`, `channel`, `ui.Button`. Something inside itself is shown as `...`.

Methods of `str` (positions are **byte** positions, from 0):

| Method | Result | Behaviour |
|---|---|---|
| `len()` | `int` | number of bytes |
| `slice(from, to)` | `str` | the bytes from `from` up to, not including, `to`; can cut a letter like `ż` in half; panics unless `0 <= from <= to <= len` |
| `find(part)` | `int?` | position of the first occurrence |
| `count(part)` | `int` | how often it occurs, without overlaps; an empty `part` panics |
| `repeat(n)` | `str` | the text `n` times; `""` for `n` below 1 |
| `contains(part)`, `starts_with(part)`, `ends_with(part)` | `bool` | the empty text is in every text: `"" in s` is `true` |
| `replace(old, new)` | `str` | every occurrence; an empty `old` panics |
| `split(sep)` | `list[str]` | always at least one part; an empty `sep` panics; there is no `split()` for words |
| `trim()` | `str` | without spaces, tabs and line ends at both ends |
| `upper()`, `lower()` | `str` | ASCII and European Latin letters; other alphabets stay |
| `to_int()` | `int?` | only digits with an optional `-`: not `"+1"`, `" 1"`, `"1.0"` |
| `to_float()` | `float?` | like a literal or a whole number: `"-2.5"`, `"3"`, `"1e-3"` |

<!-- check: values -->
```ruster
let s = "one,two,,three"
s.split(",").len()                     # -> 4
"".split(",").len()                    # -> 1
s.find("two")                          # -> 4
s.find("x")                            # -> none
s.slice(4, 7)                          # -> two
s.slice(4, s.len())                    # -> two,,three
"a-b-c".replace("-", "")               # -> abc
"  hi \n".trim() + "|"                 # -> hi|
"Żółw".upper()                         # -> ŻÓŁW
"Żółw".len()                           # -> 7
" 12".trim().to_int()                  # -> 12
"12a".to_int()                         # -> none
"abc".slice(2, 9)                      # -> panic: index out of bounds
"banana".count("an")                   # -> 2
"=".repeat(5)                          # -> =====
"abc".count("")                        # -> panic: cannot count an empty str
"abc".split("")                        # -> panic: empty separator
"abc".replace("", "x")                 # -> panic: cannot replace an empty str
"x".to_int().unwrap()                  # -> panic: unwrapped a missing value
```

Methods of `list[T]`:

| Method | Result | Behaviour |
|---|---|---|
| `len()` | `int` | |
| `push(v)` | | adds at the end |
| `pop()` | `T` | removes and gives the last item; panics if empty |
| `insert(i, v)` | | before item `i`; `i == len` adds at the end |
| `remove(i)` | `T` | removes and gives the item at **index** `i` |
| `slice(from, to)` | `list[T]` | a new list; panics like the one of `str` |
| `contains(v)` | `bool` | the same as `v in xs` |
| `find(v)` | `int?` | index of the first item equal to `v` |
| `count(v)` | `int` | how many items are equal to `v`; the number of all items is `len()` |
| `sum()` | `T` | only `int` (panics on overflow) and `float`; 0 for an empty list |
| `extend(ys)` | | adds all items of `ys` at the end |
| `clear()` | | removes all items, for everyone who holds the list |
| `join(sep)` | `str` | only for `list[str]` |
| `reverse()` | | in place |
| `sort()` | | in place, smallest first; only `int`, `float`, `str`; text by character code: `"Z" < "a" < "ą"` |
| `sort_by(f)` | | in place; `f: fn(T, T) -> bool` says whether the first belongs before the second; equal items keep their order |

`xs + ys` is a new list with the items of both; there is no `+=` for lists. There is no `map` or `filter`; the loop for them:

<!-- check: body -->
```ruster
let xs = [1, 2, 3, 4]
let even: list[int] = []
for x in xs:                             # filter; map: push(f(x)) without the `if`
    if x % 2 == 0: even.push(x)
print(xs.sum(), even)                    # -> 10 [2, 4]
```

<!-- check: values -->
```ruster
let xs = [5, 3, 9]
xs.push(1)
xs.sort()
xs[0] * 1000 + xs[3]                   # -> 1009
xs.remove(0)                           # -> 1
xs.pop()                               # -> 9
xs.insert(1, 4)
xs.slice(1, xs.len()).len()            # -> 2
xs.contains(4)                         # -> true
xs.extend([4, 3])
xs + [1]                               # -> [3, 4, 5, 4, 3, 1]
xs.find(4)                             # -> 1
xs.find(9)                             # -> none
xs.count(4)                            # -> 2
xs.sum()                               # -> 19
["a", "b"].join(", ")                  # -> a, b
let words = ["pear", "fig", "apple"]
words.sort_by(fn(a: str, b: str) -> bool: return a.len() < b.len())
words.join(" ")                        # -> fig pear apple
xs[-1]                                 # -> panic: index out of bounds
xs.remove(7)                           # -> panic: index out of bounds
let grid = [[0, 0], [0, 0]]            # rows of columns; two rows made from one variable would be the same row
grid[1][0] = 5
grid[1][0] + grid[0][0]                # -> 5
let empty: list[int] = []
empty.pop()                            # -> panic: pop from empty list
```

Methods of `map[K, V]`, besides `m[k]` (panics `key not found` if the key is missing) and `m[k] = v` (adds or replaces):

| Method | Result | Behaviour |
|---|---|---|
| `len()` | `int` | |
| `contains(k)` | `bool` | |
| `get(k)` | `V?` | not on a map whose values are `T?` or `T!` |
| `keys()`, `values()` | `list[K]`, `list[V]` | a new list in order of insertion |
| `clear()` | | removes all entries |
| `remove(k)` | `bool` | whether the key was there |

There is no `items()`: `for k in m:` and `m[k]`. `m[k] += 1` needs the key to exist.

<!-- check: values -->
```ruster
let stock = {"pen": 3, "cup": 1}
stock["pen"] += 2
stock["pen"]                           # -> 5
stock.get("cup")                       # -> 1
stock.get("bag")                       # -> none
stock.keys().join(",")                 # -> pen,cup
stock.values().sum()                   # -> 6
stock.remove("cup")                    # -> true
stock.remove("cup")                    # -> false
stock.len()                            # -> 1
stock["bag"]                           # -> panic: key not found
stock["bag"] += 1                      # -> panic: key not found
```

`int` also has `to_float()`, `float` has `to_int()` and `to_fixed(n)`, optionals and results have `unwrap()`. No other methods.
`x.to_fixed(n)` is a `str` with exactly `n` digits after the point (0 to 15, else it panics; 0: no point), rounded from the exact value: `2.5.to_fixed(0)` is `2`, a tie goes to the even digit;
`nan` and `inf` as `print` shows them; never `-0.00`.
`round`, `sqrt`, `pow`, `sin` and the like are in `math` (section 13); a rounded number: `math.round(x * 100.0) / 100.0`.

## 13. Modules of the standard library

Each needs its `use` line at the top of the file.

| Function | Behaviour |
|---|---|
| `io.read_line() -> str?` | next line of the input without its line end, `none` at the end |
| `io.write(text: str)` | prints a `str` without a line end, at once; for prompts and progress |
| `fs.read(path: str) -> str!` | the whole file without a byte order mark; a file from Windows keeps its `\r`: `text.replace("\r\n", "\n")` before you split it |
| `fs.write(path: str, text: str) -> !` | makes the file or replaces its content; in a folder that does not exist: `file not found` |
| `fs.append(path: str, text: str) -> !` | adds at the end; makes the file if needed |
| `fs.exists(path: str) -> bool` | file or folder |
| `fs.delete(path: str) -> !` | a file or an empty folder |
| `fs.make_dir(path: str) -> !` | a folder and the missing folders before it; no error if it exists |
| `fs.is_dir(path: str) -> bool` | whether it is a folder |
| `fs.rename(from: str, to: str) -> !` | renames or moves; replaces a file at `to`, a folder there is an error |
| `fs.list(path: str) -> list[str]!` | sorted names in a folder, `"."` is the current one |
| `time.now() -> float` | seconds since 1 January 1970, UTC; there are no dates or time zones |
| `time.ticks() -> int` | milliseconds; only the difference of two values means something |
| `time.sleep(ms: int)` | waits |
| `random.int(lo: int, hi: int) -> int` | from `lo` to `hi`, **both included**; panics if `lo > hi` |
| `random.float() -> float` | at least 0, less than 1 |
| `random.seed(n: int)` | from here on the same numbers in every run |
| `os.args() -> list[str]` | arguments of the program, without its name |
| `os.env(name: str) -> str?` | environment variable |
| `math.pi() -> float` | 3.141592653589793 |
| `math.sqrt(x: float) -> float`, `math.exp(x: float) -> float` | square root; e to the power of `x` |
| `math.pow(x: float, y: float) -> float` | `x` to the power of `y`; a negative `x` needs a whole `y`, else `nan` |
| `math.ln(x: float) -> float`, `math.log10(x: float) -> float` | natural and decimal logarithm; `-inf` for 0, `nan` below |
| `math.sin(x: float) -> float`, `math.cos(x: float) -> float`, `math.tan(x: float) -> float` | angles are in radians: `degrees * math.pi() / 180.0` |
| `math.asin(x: float) -> float`, `math.acos(x: float) -> float`, `math.atan(x: float) -> float` | the inverse functions; `asin` and `acos` give `nan` outside of -1 to 1 |
| `math.atan2(y: float, x: float) -> float` | the angle of the point (x, y), from -pi to pi; **y comes first** |
| `math.floor(x: float) -> float`, `math.ceil(x: float) -> float`, `math.round(x: float) -> float` | the whole number below, above, nearest (halves away from 0); still a `float`: `math.round(x).to_int()` |
| `os.exit(code: int)` | ends the program at once with a code from 0 to 255; the compiler still wants a `return` after it |

A folder with something in it cannot be removed at once: `fs.list` it, delete what is in it, then the folder. There is no network, no other programs, no dates. Paths are relative to the current folder; use `/`, which works on
Windows too. File error messages: `<path>: file not found`, `: permission denied`, `: is a directory`, `: not a directory`, `: folder is not empty`.

```ruster
use fs
use random

fn save(path: str, lines: list[str]) -> !:
    try fs.write(path, lines.join("\n") + "\n")
    try fs.append(path, "end\n")

fn main():
    match save("out.txt", ["a", "b"]):
        ok: print("saved")               # -> saved
        err e: print(e.message)
    let lines = fs.read("out.txt").unwrap().split("\n")
    print(lines.len(), lines[2])         # -> 4 end
    match fs.read("missing.txt"):
        ok text: print(text)
        err e: print(e.message)          # -> missing.txt: file not found
    let roll = random.int(1, 6)
    print(roll >= 1 and roll <= 6)       # -> true
```

## 14. Several files

`use shapes` at the top of `app.rus` loads `shapes.rus` from the folder of `app.rus`. Everything in it is then written `shapes.name`: functions, structs and
enums. There is no `from`, no `as`, no private names, no subfolders. Only the program needs a `main`. Modules may use each other. The name of a used
module cannot be a variable name in that file.

<!-- check: file shapes.rus -->
```ruster
struct Point:
    x: int
    y: int

enum Turn:
    Left
    By(degrees: int)

fn origin() -> Point:
    return Point(x: 0, y: 0)
```
```ruster
use shapes

fn move(p: shapes.Point, t: shapes.Turn):
    match t:
        Left: p.x -= 1
        By(d): p.y += d

fn main():
    let p = shapes.origin()
    move(p, shapes.Turn.Left)
    move(p, shapes.Turn.By(degrees: 90))
    let q = shapes.Point(x: 5, y: 6)
    print(p.x, p.y, q.x)                 # -> -1 90 5
```

## 15. Threads and channels

`spawn(f)` runs a `fn()` on another thread and gives a `thread`; `t.join()` waits for it. Threads share nothing but channels: what a spawned closure
captures and what `send` sends is **copied** deeply.

| Method | Behaviour |
|---|---|
| `send(v)` | puts a copy in; never waits; panics `channel is closed` after `close()` |
| `recv()` | `T?`: waits for the next value; `none` when the channel is closed and empty |
| `try_recv()` | `T?`: `none` at once if nothing is there |
| `close()` | no more values will come |
| `join()` | on a `thread`: waits until it is finished |

- A closure for `spawn` takes and returns nothing and cannot capture a `var`; make a `let` copy first (`let id = i`). A loop variable can be captured.
- It cannot capture or send functions, threads or `ui` objects. A `channel[T?]` or `channel[T!]` is not allowed; use an enum or struct.
- `main` waits at its end for all threads. A thread that waits in `recv()` on a channel nobody closes therefore hangs the program: always `close()`.
- There are no locks, no shared variables, no `select`, no `async`. A panic in any thread ends the whole program.

```ruster
fn count_primes(from: int, to: int) -> int:
    var n = 0
    for x in from..to:
        var prime = x > 1
        var d = 2
        while prime and d * d <= x:
            if x % d == 0: prime = false
            d += 1
        if prime: n += 1
    return n

fn main():
    let results: channel[int] = channel()
    let workers: list[thread] = []
    for i in 0..4:
        workers.push(spawn(fn(): results.send(count_primes(i * 2500, (i + 1) * 2500))))
    for t in workers: t.join()
    results.close()
    var total = 0
    while true:
        match results.recv():
            some n: total += n
            none: break                  # leaves the while loop
    print(total)                         # -> 1229
```

## 16. Windows (`use ui`)

The same source works on Windows and Linux (GTK 3). One window per program. Build it, set the handlers, then call `win.run()`, which returns when the
window is closed. A handler is a closure; it runs while `run()` is running and must be quick (no `time.sleep`, no waiting `recv()`).

Complete programs: Notes window, Treasure hunt and Paint window in section 10.

| Type | Made by | Methods |
|---|---|---|
| `ui.Window`, `ui.Box` | `ui.window(title: str, w: int, h: int) -> ui.Window`; `row()`, `column()` | `textbox() -> ui.TextBox`, `button(label: str) -> ui.Button`, `canvas() -> ui.Canvas`, `label(text: str) -> ui.Label`, `input() -> ui.Input`, `checkbox(label: str) -> ui.CheckBox`, `listbox() -> ui.ListBox`, `dropdown(items: list[str]) -> ui.DropDown`, `row() -> ui.Box`, `column() -> ui.Box`; `ui.Box` also `set_width(w: int)` |
| `ui.Window` also | | `run()`, `close()`, `set_title(s: str)`, `menu(title: str) -> ui.Menu`, `every(ms: int, f: fn()) -> ui.Timer`, `on_key(f: fn(str))`, `on_close(f: fn() -> bool)` |
| `ui.TextBox` | `textbox()`: many lines | `text() -> str`, `set_text(s: str)`, `on_change(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.Input` | `input()`: one line | `text() -> str`, `set_text(s: str)`, `on_change(f: fn())`, `on_enter(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.Label` | `label(text)` | `text() -> str`, `set_text(s: str)`, `set_color(r: int, g: int, b: int)`, `set_size(px: int)` |
| `ui.Button` | `button(label)` | `on_click(f: fn())`, `click()`, `set_text(s: str)`, `set_enabled(on: bool)`, `focus()`, `set_width(w: int)` |
| `ui.CheckBox` | `checkbox(label)` | `checked() -> bool`, `set_checked(on: bool)`, `on_change(f: fn())`, `focus()` |
| `ui.ListBox` | `listbox()` | `set_items(items: list[str])`, `selected() -> int?`, `select(i: int)`, `on_select(f: fn())`, `on_open(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.DropDown` | `dropdown(items)` | `set_items(items: list[str])`, `selected() -> int?`, `select(i: int)`, `on_select(f: fn())`, `focus()`, `set_width(w: int)` |
| `ui.Menu` | `win.menu(title)` | `item(label: str, f: fn())`, `separator()` |
| `ui.Timer` | `win.every(ms, f)` | `stop()`, `set_ms(ms: int)` |
| `ui.Image` | `ui.load_image(path)` | `width() -> int`, `height() -> int` |
| `ui.Canvas` | `canvas()` | `on_draw(f: fn())`, `redraw()`, `width() -> int`, `height() -> int`, `color(r: int, g: int, b: int)`, `line(x1: int, y1: int, x2: int, y2: int)`, `rect(x: int, y: int, w: int, h: int)`, `fill_rect(x: int, y: int, w: int, h: int)`, `circle(x: int, y: int, r: int)`, `fill_circle(x: int, y: int, r: int)`, `text(x: int, y: int, s: str)`, `on_click(f: fn(int, int))`, `on_drag(f: fn(int, int))`, `on_release(f: fn(int, int))`, `text_size(px: int)`, `text_width(s: str) -> int`, `line_width(px: int)`, `image(img: ui.Image, x: int, y: int)`, `image_scaled(img: ui.Image, x: int, y: int, w: int, h: int)`, `set_width(w: int)` |

Functions: `ui.alert(msg: str)` shows a message with OK; `ui.ask(msg: str) -> bool` asks Yes/No; `ui.choose(msg: str, options: list[str]) -> int?` has one button for
each option and gives the index of the pressed one (`none` = closed; Enter presses the first; an empty list panics); `ui.open_file() -> str?` and `ui.save_file(name: str) -> str?` let the user
choose a file (`none` = cancelled). They wait for the answer. `ui.load_image(path: str) -> ui.Image!` loads a PNG, JPEG, BMP or GIF (its first picture); the errors are
`cat.png: file not found` and `cat.png: not a picture`. Load a picture once, before `on_draw`, and keep it in a variable.

- Layout: widgets of a window or `column()` stand below each other in the order they are made, at full width; text boxes, canvases and list boxes share the
  free height. In a `row()` they stand side by side: buttons, labels and checkboxes as wide as their text, the others share the rest. Boxes can hold boxes. `set_width(200)`
  makes a part of a row exactly that wide, for example a list beside a text box; `set_width(0)` goes back to the rule. In a column it does nothing. A label may have several
  lines (`\n`), a colour and a size. There is no way to set positions or fonts, or colours of other widgets.
- Handlers may use and change the variables of `main`, close the window or make new widgets. Show errors with `ui.alert`.
- `set_text`, `set_checked`, `select` and `set_items` called by the program do not run handlers. `button.click()` does.
- `selected()` is `none` if nothing is selected. `select(i)` out of range panics `index out of bounds`. A drop-down starts at item 0, also after `set_items`; a list box
  has nothing selected then. `set_items` copies the list: call it again after a change. `on_open` is a double click or Enter.
- `on_key` gets the typed character (`"a"`, `"A"`, `" "`) or a name: `Left` `Right` `Up` `Down` `Home` `End` `PageUp` `PageDown` `Enter` `Escape` `Backspace` `Delete` `F1`..`F12`,
  with Ctrl `Ctrl+S`. While the user types into a text box or input only `Escape`, `F1`..`F12` and Ctrl keys arrive (not Ctrl with C, V, X, A, Z).
- `on_close` runs when the user closes the window or the program calls `close()`; `false` keeps the window open. Ask there about unsaved work: the widgets still work, after `run()` they
  do not. A `close()` inside it does nothing. Example: `win.on_close(fn() -> bool: return saved or ui.ask("Close without saving?"))`.
- `focus()` gives a widget the keyboard. Before `run()` it chooses the widget that has it first; without it that is the first text box or input. A click on a canvas takes the
  keyboard from the widget that had it, so that `on_key` gets the keys. `set_text` puts the cursor at the end of an input and at the start of a text box.
- `every(ms, f)` calls `f` again and again until the window closes: for animation and clocks, with `cv.redraw()`, and to ask a channel for news from a thread with `try_recv()`. `ms` must be at least 1.
  Keep its result to change it: `let t = win.every(500, f)`, then `t.stop()` (for good) or `t.set_ms(100)` (a new interval, starting now), also inside `f`.
- Drawing works only inside `on_draw` (else panic `draw outside on_draw`). `on_draw` paints everything new each time on white, starting with black. To change
  the picture change your variables and call `cv.redraw()`. `width()`, `height()` and coordinates are `int`, from the top left corner; colours 0 to 255. `on_drag` and
  `on_release` (the button goes up after a click on the canvas) may give coordinates outside the canvas.
- `text_size(px)` and `line_width(px)` (for `line`, `rect` and `circle`, with round ends) hold until the end of this `on_draw`. Center a text with
  `cv.text((cv.width() - cv.text_width(s)) / 2, y, s)`. `image` draws one pixel per unit; `image_scaled` stretches the picture to `w` x `h`, so keep its proportions yourself.
- After the window is closed every widget method panics `the window is closed`. A second `ui.window` panics `only one window is supported`. Only the main thread may use `ui`.
- On Windows such a program has no console: `print` shows nothing. Use a label, a text box or `ui.alert`.

## 17. Compile errors

The compiler stops at the first error: `app.rus:3:11: error: unknown name 'cuont' (did you mean 'count'?)`. The numbers are line and column. The position is often the
start of the whole expression, and with `expected X, found Y` the cause can stand just before it. Many messages say what to write: `(write 'x.len()')`, `(did you mean 'push'?)`, `(write 'elif' instead of 'else if')`.

<!-- check: errors -->
```ruster
struct P:
    x: int
    act: fn()
enum Shape:
    Empty
    Circle(r: int)
fn half(n: int) -> int!:
    if n % 2 == 1: return error("odd")
    return n / 2
fn hi(): print("hi")
let xs = [1, 2]
let p = P(x: 1, act: hi)
let word = "abc"
let o = "5".to_int()
let s = Shape.Empty
count = 1  # error: unknown name 'count'  # fix: let count = 1
xs = [3]  # error: cannot assign to let variable 'xs'
print("n: " + 5)  # error: expected str, found int (use '.to_str()' to make it text)  # fix: print("n: " + 5.to_str())
print(f"n: {5.0:.2f}")  # error: expected `}`, found `:` (there are no format codes; for 2 digits after the point write 'x.to_fixed(2)')  # fix: print(f"n: {5.0.to_fixed(2)}")
print(f"a } b")  # error: a single `}` in an f-string (write `}}` for a brace)  # fix: print(f"a }} b")
print(p.x / 2.0)  # error: cannot divide int and float  # fix: print(p.x.to_float() / 2.0)
let a: float = 1  # error: expected float, found int  # fix: let a: float = 1.0
print(o + 1)  # error: cannot add int? and int  # fix: if let n = o: print(n + 1)
if o == 5: hi()  # error: cannot compare int? and int
if o is none: hi()  # error: expected `:`, found `is`  # fix: if o == none: hi()
let b: int = o  # error: expected int, found int?  # fix: let b = o.unwrap()
let d = none  # error: cannot infer the type of none  # fix: let d: int? = none
let e = []  # error: cannot infer type of empty list  # fix: let e: list[int] = []
let m = {}  # error: cannot infer type of empty map  # fix: let m: map[str, int] = {}
let ch = channel()  # error: cannot infer the type of channel  # fix: let ch: channel[int] = channel()
if xs: hi()  # error: expected bool, found list[int]  # fix: if xs.len() > 0: hi()
if 1 < p.x < 5: hi()  # error: comparisons cannot be chained  # fix: if 1 < p.x and p.x < 5: hi()
print(word[0])  # error: cannot index str  # fix: print(word.slice(0, 1))
print(word.len)  # error: str has no fields  # fix: print(word.len())
print(len(xs))  # error: unknown function 'len' (write 'x.len()')  # fix: print(xs.len())
xs.append(3)  # error: no method 'append' on list[int] (did you mean 'push'?)  # fix: xs.push(3)
let ys = xs.sort()  # error: cannot bind a void value  # fix: xs.sort()
half(4)  # error: result is ignored (use try, match or unwrap)  # fix: half(4).unwrap()
let h = try half(4)  # error: try needs a function that returns '!'
let q = P(1, hi)  # error: unknown function 'P'  # fix: let q = P(x: 1, act: hi)
p.act()  # error: no method 'act' on P  # fix: let act = p.act
[hi][0]()  # error: can only call a function by name
print(p == p)  # error: cannot compare P (there is fn() in it)
let c = Shape.Circle(1)  # error: expected a name, found `1`  # fix: let c = Shape.Circle(r: 1)
let t = 'a'  # error: unexpected character '''  # fix: let t = "a"
let t = (1, 2)  # error: expected `)`, found `,`
if true && false: hi()  # error: unexpected character '&'  # fix: if true and false: hi()
print(fs.exists("a"))  # error: 'fs' is not imported (add 'use fs')
let ok = 1  # error: expected a name, found `ok` (`ok` is a keyword)  # fix: let fine = 1
let f = fn(n) -> int: return n  # error: expected `:`, found `)`  # fix: let f = fn(n: int) -> int: return n
for i in xs: if i > 1: hi()  # error: expected a simple statement or end of line, found `if`
fn add(n: int): n += 1  # error: cannot assign to 'n'
fn greet(): return "hi"  # error: expected void, found str  # fix: fn greet() -> str: return "hi"
fn sign(n: int) -> str:  # error: missing return
    if n < 0: return "minus"
match s:  # error: match is missing 'Circle'
    Empty: hi()
match s:
    Shape.Empty: hi()  # error: expected `:`, found `.`  # fix: Empty: hi()
    _: hi()
match s:
    Circle: hi()  # error: variant 'Circle' has 1 fields  # fix: Circle(r): print(r)
    _: hi()
match xs.len():  # error: match is missing '_' (add `_:` for all other values)
    1: hi()
match half(4):
    ok: hi()  # error: variant 'ok' has 1 fields  # fix: ok v: print(v)
    err e: hi()
match half(4):
    ok v: hi()
    err: hi()  # error: expected a name, found `:`  # fix: err _: hi()
let z: int  # error: expected `=`, found end of line  # fix: let z = 0
print(word * 3)  # error: cannot multiply str and int (write 's.repeat(n)')  # fix: print(word.repeat(3))
var n = 0
let th = spawn(fn(): n += 1)  # error: spawn closure cannot capture var 'n'
```

<!-- check: wrong -->
```ruster
fn go(f: fn()): f()

fn main():
    go(fn():
        print(1))  # error: expected end of line, found `)`
```

Others: ``expected `fn`, `struct` or `enum`, found ...`` (a statement at the left edge); `a top-level let needs a plain value`; `var is not allowed outside functions; pass the value or use a struct`;
`cannot assign to the constant 'X'`; `main must take no parameters and return nothing`; `inconsistent indentation`;
`tabs are not allowed for indentation`; `expected an indented block, found ...` (an empty block); `use must be at the top of the file`; `cannot find module 'x' (looked for x.rus)`;
`struct 'A' contains itself` (make the field `A?` or a list); `map key must be int or str`; `cannot sort list[P] (use sort_by)`; `cannot search list[fn()]` (functions cannot be compared);
`sort_by needs a function with a bool result (write ...)`; `'x' is a module name`, `'X' is an enum name` (rename the variable);
`expected an optional, found int` (`if let` needs a `T?`); `break outside loop`.

## 18. Panics (errors while running)

A panic prints `panic at app.rus:12: index out of bounds` to stderr and ends the program with exit code 101. It cannot be caught.

| Message | Cause | Prevent |
|---|---|---|
| `index out of bounds` | `xs[i]`, `insert`, `remove`, `slice` | check `i >= 0 and i < xs.len()` |
| `pop from empty list` | `pop()` | `if xs.len() > 0:` |
| `key not found` | `m[k]`, `m[k] += v` | `k in m` or `m.get(k)` |
| `unwrapped a missing value` | `.unwrap()` on `none` | `if let`, `match` |
| `called unwrap on an error: <message>` | `.unwrap()` on an error | `match`, `try` |
| `integer overflow` | `+ - * / abs`, unary `-`, results outside 64 bits | smaller numbers, `%`, `float` |
| `division by zero` | `/` or `%` on `int` | test the divisor |
| `float out of range` | `to_int()` of `inf`, `nan` or a huge number | test the divisor first |
| `digits must be 0 to 15` | `x.to_fixed(n)` | a fixed number of digits |
| `empty separator`, `cannot replace an empty str` | `split("")`, `replace("", x)` | `for c in s:` for characters |
| `random.int needs lo <= hi` | `random.int(0, xs.len() - 1)` with an empty list | test the length |
| `channel is closed` | `send` after `close()` | close after the last sender has finished |
| `stack overflow` (without a line) | endless or very deep recursion | a loop with a list as a stack |
| `the window is closed`, `draw outside on_draw`, `only one window is supported`, `ui can only be used on the main thread`, `timer needs at least 1 ms`, `choose needs at least one option` | see Windows | |

## 19. The typo fixer

With the line `use autofix` in a file the compiler repairs small typos and words of other languages by itself and prints `app.rus:4:11: fixed 'string' -> 'str'`. It is for people who type: **do not add it to
code you write, and do not rely on it.** If the user's file has it, keep it, and correct the reported words in the source.

## 20. Checklist before you hand over code

1. Go through every line with rules 1 to 26 beside you. Missed most often: `let`/`var` (2, 3), `int` with `float` (5), one statement after `:` (13), field names (15, 17), `_:` (18), `T?` and `T!` (19 to 21), types of empty values (22), the `)` below a closure block (25).
2. Is every function and method you call in the tables of sections 12, 13, 15 and 16? If not, it does not exist.
3. Can an index be -1 or past the end, a divisor 0, a list empty, a map key missing? Section 18 lists every panic.
4. Memory and threads: `weak` for back links (28), no closure that uses the object holding it, every channel closed.
5. Windows: `win.run()` last, no `print` for the user, drawing only in `on_draw`, `redraw()` after a change.
