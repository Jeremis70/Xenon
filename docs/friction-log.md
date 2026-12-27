# Friction log

Notes on what felt awkward while using Xenon, written when it happens. Each
entry says what was done, what rubbed, and what might change. Nothing here
is a decision.

## 2026-12-16: `from std import print;` everywhere

**What was done.** Step 3b removed the embedded prelude: `print` now needs
`from std import print;` in every file that prints. The migration touched
10 integration tests, 2 documentation examples and every multi-file test
that prints.

**What rubbed.**

- *Small programs pay the most.* A three-line test now has a fourth line
  that says nothing about what it tests. In documentation, an example about
  `for` loops either shows an import unrelated to its point or hides it in
  a `//# from std import print;` setup line, which the reader then cannot
  copy and run as is.
- *The hint makes the cost low.* Forgetting the import gives "`print` is
  not defined; it's in std: `from std import print;`", which can be pasted.
  No migration step needed more than that message.
- *Unused-import warnings surfaced at once.* A test that imported `print`
  "just in case" and stopped printing warned. That is the point of the
  warning, but `--warnings-as-errors` builds will hit it while editing.
- *Shadowing became simpler.* With nothing in scope by default, a file can
  declare its own `print` or `write` without the special cases the prelude
  needed (a user `print` used to silently replace the prelude's). Several
  tests about that shadowing turned into "a local `print` needs no import".
- *`export` was one name per line at first.* Fine for one export, verbose
  once std has dozens; the list form (`export Map, Set from
  std.collections;`) was added before the step closed, still without
  `export *`.

**What might change.** A step-3b non-goal was a std prelude, and it stays
one for now: the explicit import is honest about where `print` comes from,
and the cost is one line. Worth revisiting once std grows and the same five
imports open every file, perhaps with a single `from std import *;`, which
already works today.

## 2026-12-20: tests for slices, text and range places

**What was done.** Step 4 added slices, `str`, string literals and range
places, with run tests that print what they compute.

**What rubbed.**

- *No repeat literal.* Every scratch array is spelled out:
  `var [8]i32 a = [0, 0, 0, 0, 0, 0, 0, 0];`. A `var [8]i32 a;` cannot be
  read or borrowed before every element is assigned, so there is no
  shorter way to get a buffer, and a `[64]u16` buffer in std needed a
  64-zero literal. *Solved in step 4b:* `[0 repeat 64]`.
- *Printing a sequence.* With `print` taking one `i128` or one `str` and no
  `String` or interpolation, a test that wants to show `6 5 4 3 2 1`
  either prints six lines or folds the digits into one number
  (`line = line * 10 + x`), which only works for one-digit values.
- *Booleans do not print.* `print(same)` does not exist and `bool` has no
  cast, so checks read `print(1 if same else 0)` or
  `if same { print("same"); }`.
- *No `char`.* Tests about characters measure them in bytes:
  `"déjà".length` is 6, and a cut at byte 2 is "inside `é`". The UTF-16
  encoder test in std had to build every test string from `\u{...}`
  escapes to be sure of the bytes.
- *`!` is not `not`.* Writing `if !palindrome(s)` gives "invalid token" at
  the `!`, with no hint that the operator is `not`.

**What might change.** A repeat literal (`[0; 8]` or similar) is already
out of scope for step 4 but would help every test and std buffer. A hint
for `!` in the lexer is cheap. Printing several values wants either
interpolation or a `print` for tuples; interpolation is already reserved
(`{` in a literal).
