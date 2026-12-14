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
- **Two-phase borrows for every `@` call argument.** Only the `&mut` a
  method call takes of its receiver is two-phase today, so
  `add(@list, list.length)` is an error while `list.push(list.length)` is
  fine. Making every `@place` passed to a `&mut` parameter two-phase would
  treat both the same, and would narrow `f(@b)` to the fields `f` uses, as
  a receiver is.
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
