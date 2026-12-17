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
