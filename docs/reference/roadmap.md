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
