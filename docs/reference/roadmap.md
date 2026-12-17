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
4. **Slices and string literals.**
5. **Enums and `is` narrowing.**
6. **Generics and traits.**
7. **Comptime.**
   - Remove the platform stopgap: `std.io.platform` is read from
     `platform_posix.xe` or `platform_windows.xe` by the module loader
     (`TODO(platform-stopgap)` in `loader.rs` and in the std files). Once
     `#[cfg]` or comptime can choose per target, std should say it itself.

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

## Small fixes

- **`--out-dir` must already exist.** `xenonc compile main.xe --out-dir
  build` fails with "No such file or directory" when `build` is missing;
  the compiler should create it.

## Borrow check, later

- **Views behind a reference.** A reference to a whole view, `@p`, keeps
  the loans of every field of `p` live while it is used, even if only
  `p.a` is used through it: liveness follows the reference, not the parts
  used through it. Likewise a runtime-indexed element `a[i].r = @y` ends
  no loan, and a whole array element is not split into its elements.
- **Disjoint constant slices.** Once slices exist, two slices of one array
  whose bounds are constants and do not overlap (`a[0 until 4]` and
  `a[4 until 8]`) should be disjoint places, as `a[0]` and `a[1]` are.
- **`@r` on a reference variable as an argument.** `@b` where `b` is a
  `&mut Bag` is the address of the variable, coerced to `&Bag`: it
  borrows all of what `b` refers to before the call, while `f(b)` is
  narrowed to what `f` uses.
- **Constant elements behind a reference.** `@a[1]` through a
  `&mut [3]i32 a` reborrows all of `*a`, so `a[0]` cannot be read while
  it is live. A summary keeps `[_]` too: a call writing `a[1]` conflicts
  with a loan of `a[0]`.
- **Results through a reference parameter's own reference fields.** A
  result read from a reference field of an argument (`return h.r;`)
  covers that field and everything behind it, so writing the field
  itself (`h.r = @x`) while the result is used is refused, though the
  result points elsewhere. A result whose argument loan is not exactly
  what the argument refers to (a reference reached through another
  reference) is not narrowed.
- **Loops over arrays of `&mut`.** A `for` loop reads its array through a
  `&`, and a `&mut` cannot be copied out through a `&`, so such a loop
  with a variable is refused. The loop could borrow the array `&mut` when
  its elements hold a `&mut`.
- **Spans for closing braces.** The AST keeps no span for a block's braces,
  so an error about the end of a block cannot point at its `}`: the borrow
  check labels the block's statements instead. Blocks should record where
  they open and close.

## Status

No milestone dates are documented yet.

No doc yet. TODO: add phased milestones, priorities, and acceptance criteria.
