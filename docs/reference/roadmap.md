# Roadmap

This page tracks long-term goals currently listed in project notes.

## Long-term goals

- Native standard library
- Self-hosted compiler
- Cargo-like tooling (`xenon new`, `xenon build`, `xenon run`)
- VS Code extension (syntax highlighting, completion, debugging support)
- Documentation website/community resources
- Package registry
- More platforms and architectures (including embedded/mobile)
- JIT compilation and REPL support

## Merged

- **Step 2c: borrow checking.** The place-sensitive borrow check and its
  interprocedural summaries are merged. Remaining known limitations are
  listed in [Borrow check, later](#borrow-check-later).

## Ordered next steps

3. **Name mangling, `extern fn`, and the first `print`.** Internal symbols
   use `xe.<package>.<module path>.<name>`; C entry and external symbols
   remain unmangled. The `std` package provides `print(i128)`.
3b. **Modules (core):** the compiler takes one entry file and follows imports
   (`import parser` loads `parser.xe` next to it); `import` / `from ... import`,
   `*` imports, `pub` on declarations and members, std as a folder of Xenon
   files with an API file (`std.xe`, `export` lines); no globals yet
   (module-level `let`/`var` is a "not supported yet" error). Done on the
   `modules` branch; see [Modules, later](#modules-later).
4. **Slices and string literals:** overloading, `last` and ranges inside
   `[]`, reference loop variables, slices `[]T` / `[]mut T`, `str` and
   string literals, range places. Done on the `slices-strings` branch; see
   [Slices and text, later](#slices-and-text-later).
4b. **Fixes and small features before enums:** short-circuit `and` / `or`,
   results that copy a stored view, `[0 repeat 64]` and `[.. for ..]`,
   lossless `as` with `T.checked` / `T.truncate`, overflow that traps in
   every build with `+%` for wrapping. Done on the `before-enums` branch.
5. **Enums and `is` narrowing.** Six functions list every `Type`, so they
   stop compiling when enums are added: `contains_reference` in `types.rs`,
   `mut_reference_paths`, `reference_leaves`, `leads_to_mut` and
   `may_receive_references` in `borrowck/places.rs`, and `contains` in
   `typecheck/items.rs`. Each is a safety decision, not only a compile error
   to silence: answering "none" for an enum that holds a reference hides
   that reference from the borrow check, and answering `false` in `contains`
   accepts a type of infinite size.
6. **Generics and traits.**
7. **Comptime.**
   - Remove the platform stopgap: `std.io.platform` is read from
     `platform_posix.xe` or `platform_windows.xe` by the module loader
     (`TODO(platform-stopgap)` in `loader.rs` and in the std files). Once
     `#[cfg]` or comptime can choose per target, std should say it itself.

## Float casts

`as` cannot fail between integers, but some casts to and from floats still
can: `f64 as i32` traps on `2.5`, and `i64 as f64` on a value the float
does not hold. They should follow the same rule, `as` for what always fits
and a named function for the rest: one that traps, and one that rounds.

## Modules, later

- **Packages.** A package manifest, dependencies, `--crate-name`, other
  crate types, and API files for user packages (`export` outside std is
  "not supported yet").
- **Exported groups.** `export io from std.io;`, so that `import std;
  std.io.print(1)` can work.
- **Private types in public signatures.** A `pub fn` may name a struct that
  is private to its file; this should be an error once packages exist.
- **Finer visibility**, such as `pub(get)` for a field readable but not
  writable outside its file.
- **Globals**: module-level `let` and `var`.
- **Entry files in subfolders** that import the main code, and a default
  entry file for `xenon run`.
- **`xenon test`**: compile every `.xe` file under the package root, so a
  test in a file nothing imports still runs.

## Slices and text, later

- **Range-place shapes that need care.** Swapping two ranges
  (`a[0 until 4], a[4 until 8] = a[4 until 8], a[0 until 4]`), reversing a
  range in place (`a[0 to last] = a[last to 0]`), and rotating
  (`a[0 until 7], a[7] = a[1 until 8], a[0]`) are refused today: the first
  two as overlapping copies, the last as a range in a multiple
  assignment. Each can be done in place, element pair by element pair,
  without a buffer.
- **Updating a range.** `a[0 until 4] += 1` and `a[0 until 4] += b[0 until
  4]` are "not supported yet"; so are broadcast assignment
  (`a[0 to 3] = 0`) and ranges in an index list (`a[0, 2 to 4] = 1`).
- **Copies whose ranges cannot be located**, through two raw pointers or a
  range of a range, are refused unless they can be a `memmove` (by one,
  same direction, no references); an element loop could pick its
  direction by comparing addresses too. The length of a range of a range
  is not known at compile time, so a mismatch there traps instead of
  being an error.
- **Text:** `char`, `.chars()`, `String`, interpolation (`{` is reserved),
  raw literals, `<` on text, `str` from checked bytes, and `for` over a
  `str` once `Iterable` exists.
- **Strided slice views** and slices built from a pointer and a length.

## Small fixes

- **An interrupted build leaves its temporary folder.** The object file it
  links is in a folder deleted at the end, which Ctrl-C skips.
- **`--out-dir` must already exist.** `xenonc compile main.xe --out-dir
  build` fails with "No such file or directory" when `build` is missing;
  the compiler should create it.
- **Large values passed by value.** Compiling a by-value `[100000]u8`
  parameter takes 6 s, and LLVM runs out of memory on a `[4294967295]u8`
  one: it takes the array apart byte by byte. By reference both take
  30 ms. Large values should be passed by a hidden reference.
- **Known panics in code that never runs.** `for i32 i in 0 until 0 { let
  i32 x = 1 / 0; }` is an error that says the division "will panic at
  runtime", which it won't. The same goes for a function never called, and,
  under `if false`, for what is found while typing: a constant index out of
  bounds (`a[9]`) or a constant count that panics (`[0 repeat 4 / 0]`).
  Such code should be left alone, or the message should not say it runs.

## Borrow check, later

- **Views behind a reference.** A reference to a whole view, `@p`, keeps
  the loans of every field of `p` live while it is used, even if only
  `p.a` is used through it: liveness follows the reference, not the parts
  used through it. Likewise a runtime-indexed element `a[i].r = @y` ends
  no loan, and a whole array element is not split into its elements.
- **Loop references stored into the caller.** In `fn stash(&mut &mut i32
  out, []mut i32 a) { for &mut i32 x in a { out = x; } }`, each iteration
  borrows `a[_]` with a runtime index, and the reference stored through
  `out` stays live, so the next iteration's borrow conflicts with it,
  though it is another element. A local instead of `out` works.
  `[y for &mut i32 y in a]` is refused for the same reason: the array
  being built keeps each `y`.
- **An exported call given a `&mut` inside something.** After `f((@v,
  2))` with an exported `fn f((&mut H, i32) p)`, or `f(@m)` with a `&mut
  &mut H p` where `m` is `@v`, `v` cannot be read if `H` holds a
  reference: by its signature alone, `f` may have stored `@v` in `v`. The
  check of `f` refuses that, which only a plain `&mut H` counts on. Only
  std can `export` for now, and exports no such function.
- **Sub-ranges in summaries.** A function returning `@p[0 until 4]` is
  summarized as returning part of all of `p` (`[_]`), so the caller cannot
  touch `p[4]` while the result is used. Summaries could keep constant
  ranges.
- **`@r` on a reference variable as an argument.** `@b` where `b` is a
  `&mut Bag` is the address of the variable, coerced to `&Bag`: it
  borrows all of what `b` refers to before the call, while `f(b)` is
  narrowed to what `f` uses.
- **Constant elements behind a reference.** `@a[1]` through a
  `&mut [3]i32 a` reborrows all of `*a`, so `a[0]` cannot be read while
  it is live. A summary keeps `[_]` too: a call writing `a[1]` conflicts
  with a loan of `a[0]`.
- **Results through a reference parameter's own reference fields.** A
  result that copies a shared view out of a field of an argument (`return
  h.r;`, `return @self.src[i until j];`) borrows what the view refers to,
  not the argument. It still counts as a borrow of the argument when the
  view leads to a `&mut`, is reached through another reference or in an
  array element, or when the argument is not known to refer to one place
  (a reference loaded from a field: `self.lexer.next()` with a `&mut Lexer
  lexer`).
- **Spans for closing braces.** The AST keeps no span for a block's braces,
  so an error about the end of a block cannot point at its `}`: the borrow
  check labels the block's statements instead. Blocks should record where
  they open and close.

## Status

No milestone dates are documented yet.

No doc yet. TODO: add phased milestones, priorities, and acceptance criteria.
