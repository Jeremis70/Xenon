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

## Before modules and FFI

- **Mangle struct and function names.** Compiled symbols are the source
  names today: a function is `name`, a member of a struct is
  `Struct.member`, and a property getter is `Struct.property.get`. That
  leaks backend names into the language, which is why a struct cannot be
  named `_xe` or `llvm`, and it cannot tell apart two `Point` structs
  declared in different modules. A mangling scheme has to land before
  modules; the two reserved struct names are dropped with it. FFI then
  needs a way to opt a function out of mangling.

## Borrow check, later

- **Per-field loans for views.** The loans a local's value carries are
  tracked for the local as a whole: a view with `a = @x` and `b = @y` keeps
  both `x` and `y` borrowed while any part of it is used. Tracking them per
  field (and per field of the memory a reference points into) would accept
  more correct programs.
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
- **Results that point into part of an argument.** A call's result keeps
  the whole of each argument it may point into borrowed, even when the
  callee returns a reference to one field (`@self.count`). Summaries could
  record the path a result points into, as they do for what a callee
  reads and writes.
- **Loops over arrays of `&mut`.** A `for` loop reads its array through a
  `&`, and a `&mut` cannot be copied out through a `&`, so such a loop
  with a variable is refused. The loop could borrow the array `&mut` when
  its elements hold a `&mut`.
- **Replacing what a field refers to.** Writing a reference into a field
  of a view adds its loan to those of the view, and keeps the loan of the
  reference it replaces: after `v.r = @y`, `x` stays borrowed while `v` is
  used. This goes with per-field loans.
- **Smaller borrow-check states.** The check keeps the loans of every
  local before every statement, even for functions without references.
  Sharing unchanged sets between points would make it cheaper on long
  functions.
- **Spans for closing braces.** The AST keeps no span for a block's braces,
  so an error about the end of a block cannot point at its `}`: the borrow
  check labels the block's statements instead. Blocks should record where
  they open and close.

## Status

No milestone dates are documented yet.

No doc yet. TODO: add phased milestones, priorities, and acceptance criteria.
