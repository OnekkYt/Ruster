# Milestone 8: Everyday Library — Implementation Plan

**Goal:** The methods and functions a beginner coming from Python misses first: `print` with several values, more `str` and `list` methods, `min`/`max`/`abs`, exponent floats.

**Architecture:** Checker rules go next to the existing ones in `types.rs` (`methods()` and the method match), lowering next to the existing `str`/`list` arms of `lower.rs`. All new runtime functions live in one new file, `src/everyday.rs`, called from `add_runtime` like `map.rs` and `fs.rs`.

## Global Constraints

- All earlier constraints hold (std only, `--leak-check` clean, zero warnings, no recursion over user data, both targets).
- **Byte identity:** a program that uses nothing new builds to the same bytes as with 2c071e6. Unreachable functions are dropped already; rodata is not, so new tables and texts are added only when a function that uses them is kept (`everyday::add_rodata`, after `retain_reachable`).
- New panic text: `cannot replace an empty str`. New error texts: `cannot sort <type> (use sort_by)`, `<fn> needs int or float, found <type>`.

## Decisions

```
print("n =", 3, 1.5, true)          # n = 3 1.5 true
print()                             # empty line
"Łódź".lower().replace("ó", "o")    # łodź
"1.5e3".to_float()                  # float?
xs.sort_by(fn(a: P, b: P) -> bool: return a.age < b.age)
min(a, b); max(a, b); abs(x)
```

- **print:** all values are evaluated left to right, then joined with one space and written as one line (one lock in threaded programs). One value compiles as before. Lists, maps, structs, enums and optionals are still an error (`cannot print list[int]`): a safe version needs a worklist, cycle detection and a text format of its own, so it is not cheap. (Done after the milestone: `print` and `to_str` take every value, see README "Everyday library" and `src/show.rs`.)
- **str comparison:** `<`, `<=`, `>`, `>=` compare bytes (unsigned); for UTF-8 that is code point order (`"Z" < "a" < "ą"`). A str is smaller than a longer one that starts with it.
- **upper/lower:** ASCII and every letter of U+00C0–U+017F (Latin-1 and Latin Extended-A: Polish, Czech, Slovak, Hungarian, German umlauts, French, Spanish, Nordic, Baltic, ...) whose upper and lower forms map one-to-one inside U+0000–U+017F. Unchanged: `ß` (would be two letters), `ı`, `İ`, `ŉ`, `ſ`, `ĸ`, `µ`, other scripts, and bytes that are not valid UTF-8. The length in bytes never changes. The tables come from Rust's Unicode data.
- **trim:** takes spaces, `\t`, `\n`, `\r`, vertical tab and form feed off both ends; nothing else (no non-breaking space).
- **replace(old, new):** every occurrence, left to right, not overlapping. An empty `old` panics.
- **starts_with/ends_with:** true for `""`.
- **to_float() -> float?:** the grammar of float literals plus whole numbers: optional `-`, digits, optional `.digits`, optional `e`/`E` with optional sign and digits; the whole text must match (no spaces, no `+` in front, no `.5`, `5.`, `inf`, `nan`). Too large is `none`, like `to_int`; too small is `0.0`. The result is always the nearest float, so it equals the literal with the same text.
- **sort():** `int`, `float`, `str`; ascending, stable, in place, returns nothing. `float`: NaNs go last, in their old order; `-0.0` and `0.0` are equal. Bottom-up merge sort: O(n log n) always, no recursion.
- **sort_by(f):** any element type; `f(a, b)` says whether `a` must come before `b`; stable. A function that contradicts itself gives some order but never loses an item. The sort works on its own copy of the item list: while it runs, `f` sees the list as it was, and changes `f` makes to that list are overwritten at the end.
- **insert(i, v)** needs `0 <= i <= len`, **remove(i) -> T** `0 <= i < len`, else `index out of bounds`. `remove` takes an index, not a value as in Python.
- **min/max/abs:** both arguments `int` or both `float`. Equal values give the first; NaN if either is NaN. `abs` of the smallest int panics `integer overflow`. They are not reserved: a local, parameter or function of that name wins (also a function of the entry file seen from a module, as for every function today), and they are not values (`let f = min` is an error).
- **Exponent literals:** `digits[.digits](e|E)[+|-]digits` is a float (`1e5`, `2.5e-3`). Before, this was always a syntax error.
- **Typo fixer** (rule 12: never change silently what a program does):
  - Aliases with the same meaning, fixed: `strip` → `trim`; `startswith`/`startsWith`/`has_prefix` → `starts_with`, `endswith`/`endsWith`/`has_suffix` → `ends_with`; `to_upper`/`toUpperCase`/`uppercase` → `upper`, `to_lower`/`toLowerCase`/`lowercase` → `lower`; `replace_all`/`replaceAll` → `replace`; `parse_float` → `to_float`.
  - Only suggested: `sorted`, `reversed` (they return a new list elsewhere), `lstrip`/`rstrip`/`ltrim`/`rtrim` (one end), `isupper`/`is_upper`/`isUpperCase` and the same for lower (a question), `reserve`; `delete`/`del`/`erase` on a list (index or value?), still fixed on a map.
  - `min`, `max`, `abs` are offered only for a call with the right number of arguments, and fixed only from two swapped letters (`mni`): `mid(a, b)` or `tax(a, b)` may be a function you forgot to write. Typos of a `min`, `max` or `abs` that the program declares are fixed as before.
  - `printf` with more than one value is only suggested: `print` knows no `%d`.
  - Hints for `float(x)`, `sorted(xs)`, `reversed(xs)`.

## Tasks (one commit each, tests first)

- [x] 1. `print` with any number of values.
- [x] 2. `str`: comparison, `upper`, `lower`, `trim`, `replace`, `starts_with`, `ends_with`.
- [x] 3. Exponent literals and `to_float()`.
- [x] 4. `list`: `sort`, `sort_by`, `reverse`, `insert`, `remove`.
- [x] 5. `min`, `max`, `abs`.
- [x] 6. Typo fixer aliases, never-fix words and hints (names of tasks 2–5 join the pools as they appear).
- [x] 7. README, `instructions-ai.md`; byte comparison with 2c071e6; Windows builds.
