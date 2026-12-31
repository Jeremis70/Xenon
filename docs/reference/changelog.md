# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Wrapping operators `+%`, `-%`, `*%` and `+%=`, `-%=`, `*%=` on integers:
  they keep the low bits and never panic. `+|` and `+?` with their `-`, `*`
  and assignment forms are reserved for saturating and overflow-reporting
  operators. See [Overflow](../language/operators.md#overflow).
- `-C overflow-checks=off` makes the plain operators wrap. Unknown `-C`
  options and values are now errors; they were ignored.
- `T.checked(x)` and `T.truncate(x)` on every integer type: any integer to
  `T`, trapping if it does not fit, or keeping the low bits. See
  [Conversions](../language/types.md#between-integers).
- `bool as` an integer type: 0 or 1.
- Arrays from one expression: `[0 repeat 64]`, `[n * n for u64 n in 0 until
  10]`, and nested. The number of elements must be a constant, with any
  integer operator in it, and the array's length; the expression is evaluated once per element, in order.
  They are built where they are stored, and constant ones are written at
  once, in debug builds too. See
  [Types](../language/types.md#one-expression-for-every-element).
- Overloading: functions and methods of one name whose parameter types
  differ. A call keeps the functions with as many parameters as it has
  arguments, then those whose parameter types its arguments have exactly
  (or, for literals and `@`, could take). One must remain; otherwise the
  error lists the candidates, or says the call is ambiguous. A string
  literal's default type is `str`, and what it holds never picks a
  function (but a `[N]u8` needs `N` bytes). Two overloads
  may not be declared together when arguments of one's parameter types all
  fit the other, even if `@x` could tell them apart: `&T` beside `T`, `&mut T` beside `&T`, `&[N]T` or
  `[]mut T` beside `[]T`, `&str` beside `str`, `*mut T` beside `*T`. Sets never merge across modules, a
  Xenon function may overload an `extern fn`'s name, and the symbols of a
  set carry the parameter types: `xe.std.io.print(i128)`. See
  [Functions](../language/functions.md#overloading).
- `last` inside `[]`, the last index of what is indexed (innermost
  brackets), and ranges inside `[]`: `a[i until j]`, `a[i to j]`,
  `a[i to last]`, with `by` and directions as in `for` ranges. A bare `last` bound
  computes no index, so `a[last to last]` of nothing is empty (the other
  bound is still checked: `a[last to 5]` of nothing traps), and an
  empty range is valid whenever its bounds are at most the length, in
  either direction.
- Reference loop variables: `for &T x in a` and `for &mut T x in a`. The
  loop borrows the array `&mut` whenever its variable gives mutable access
  into it, so loops over arrays of `&mut` work. A `&mut` loop over a
  temporary array, such as a function's result, is an error: the change
  would be lost.
- Slices, `[]T` and `[]mut T`: made with `@` and a slice destination, from
  arrays, ranges of them and other slices; `.length`, `.pointer`,
  indexing, `last`, sub-ranges, `for`, `==`. `&[N]T` and `[]mut T`
  convert to `[]T`. Slices of one array with constant, non-overlapping
  bounds borrow separately. See
  [Ranges and Slices](../language/ranges-and-slices.md#slices).
- `str` and string literals, with escapes `\n \t \r \0 \\ \" \xHH
  \u{...} \{`. A `str` is always valid UTF-8: literals are checked, and
  ranges of a `str` cut only between characters. A literal can also be a
  `[]u8` or a copy into a `[N]u8`. `.length`, `.pointer`, `.bytes()`,
  `==`. std's `print(str)` prints text, through `WriteConsoleW` on a
  Windows console. See [Text](../language/text.md).
- Range places: without `@`, `a[range]` is the elements one by one, in any
  direction or step. They are copied (`b[0 to last] = a[last to 0]`),
  compared (`s == s[last to 0]`) and looped over. A copy never needs a
  buffer: overlapping ranges are copied only both up or both down by one,
  as `memmove` does, and other overlaps are compile errors. Lengths are
  checked at compile time when known, else before anything is stored.

- Modules: one file is one module, and the compiler follows imports from
  one entry file. `import net.http;`, `import net.http as h;`,
  `from geo import Rect, area as a;` and `from geo import *;`, with paths
  such as `net.http.get()`, and `geo.Rect(width = 1)` after `import geo;`,
  in code and types.
  Import cycles are allowed. `import net.tcp;` binds `net` but reaches only
  `net.tcp` and below; `import net;` reaches all of `net/`. Nothing can be
  named `std`, the standard library's root. `pub` makes a declaration, a field or an
  `impl` member usable from the other files of the package; without it, it
  stays in its file. Unused imports are warnings. Symbols carry the module
  path (`xe.app.net.http.get`). See
  [Modules and Imports](../language/modules-and-imports.md).
- The standard library is Xenon source in `library/`, found with
  `--std-dir`, `XENON_STD_DIR`, or next to the compiler. Its API file
  `std.xe` lists what other packages see, with `export` lines
  (`export Map, Set from std.collections;`).
- Diagnostics name the file of each error and label; JSON diagnostics
  gain `file` and `line`, and warnings have `"type": "warning"`.
- C-compatible `extern fn` declarations with `signext`/`zeroext`, dotted
  `xe.*` symbols for internal functions, and `print(i128)` in std. CLI integration tests can declare expected output with
  `// stdout: text` comments.
- The power operator `**` and its compound form `**=`, on integers: the
  exponent is unsigned (a literal exponent is a `u32`), the result has the
  base's type, and overflow is checked like `*`. `-2 ** 2` is `-4`, and
  `2 ** 3 ** 2` is `2 ** 9`.
- `for` loops over arrays and integer ranges: `for x in items`,
  `for i in 0 until n`, `for u8 i in 0 to 255`. `to` includes the end,
  `until` stops before it, and `by` sets the step. A range's direction is
  decided at compile time: from `by`, or from two literal bounds; otherwise
  it counts up and a start past the end is empty.
- `with` and `where` clauses on `for`: `with name` counts the elements that
  reach it, `where condition` skips those it rejects.
- `while` clauses on `for`: `while condition` ends the loop at the first
  element it rejects. Clauses are evaluated left to right.
- `repeat count { }` runs a body a number of times.
- Loop labels: `outer: while c { .. }`, then `break outer;` or
  `continue outer;` from anywhere inside it. Any loop can be labeled. A label
  cannot reuse the label of a loop around it.
- `in`, `to`, `by`, `with`, `where` and `repeat` are now keywords.
- Tuples: tuple types `(T1, T2)`, the unit type `()`, one-element tuples
  `(T,)`, tuple expressions, element access `t.0` (assignable on places),
  and element-wise `==` / `!=`.
- Multiple function results, named (`-> i32 q, i32 r`) or unnamed
  (`-> i32, bool`), returned as tuples. A bare `return;` returns the named
  results, or `()`.
- Destructuring declarations `let i32 a, (bool b, _) = ...;` and parallel
  assignment `a, b = b, a;`, which evaluates every value before storing.
- `_` as a discard pattern and assignment target.
- The return type may be omitted: `fn f() {}` returns `()`.
- Explicit casts `value as Type` between integers, floats, and pointers.
  A cast is exact or it panics: lossless casts such as `u8 as i32` cost
  nothing, a cast to or from a float that may not be exact is checked at
  runtime, and a constant that would fail is a compile error.
  Pointers convert to other pointers and to and from `usize`.

- Structs: `struct Rect { f64 width; f64 height; }`, built by naming every
  field in any order (`Rect(width = 3.0, height = 4.0)`), with assignable
  fields (`r.width`), field-wise `==` / `!=`, and copy semantics. A struct
  may point to itself through `*T`.
- `impl` blocks: methods taking `self` (a copy), `&self` (a read-only
  reference) or `&mut self` (a reference that can change the value), called
  as `r.scale(2.0)`, and associated functions called as `Rect.unit()`.
- Computed properties: `f64 area { return self.width * self.height; }` in
  an `impl` block is read as `r.area`, takes no room in the struct, and is
  read-only.

- `var` declares a variable that can change; a `let` can no longer change
  once assigned. Parameters, loop variables and `with` counters behave like
  `let`, named results like `var`. Fields and elements are writable when
  their holder is.
- Declarations without a value: `let i32 x;`, `let i32 a, b;`,
  `var i32 a, bool b;`. A `let` declared this way is assigned exactly once
  on every path before it is read.
- `&mut T`, `*mut T` and `&mut self`. Writing through `&T` or `*T` is an
  error, `&mut T` converts to `&T` and `*mut T` to `*T`, and a `&mut self`
  method needs a `var` (or a `&mut`) receiver. Pointer casts may change
  `mut`. `&T as *T` and `&mut T as *mut T` give a pointer to a reference's
  target.
- Named results may have a reference type; they are bound by their first
  assignment, like a `var` reference.
- References can be rebound: an assignment of a value of the reference's
  own type rebinds a `var` reference, while a value of the referent's type
  writes through. Reads follow references to the type expected.
- Struct fields may be references.
- The borrow check: a place has any number of live `&T` loans or one live
  `&mut T` loan, never both. A `&mut` is exclusive: while it is live, the
  place is not read or written any other way; while a `&T` is live, the
  place is not written. Borrows end at their last use, path by path.
  Copying a `&mut` reborrows it, and the `&mut` a call takes of its
  receiver or of an argument only takes effect at the call
  (`list.push(list.length)`, `add(@list, list.length)`, `add(a, size(a))`); so does the
  target of an assignment, which its value may read (`a[0] = a[2]`). Assigning a new reference to a variable ends the
  reborrows taken through its old one. A `&mut` cannot be copied out
  through a `&`, so an array of `&mut` cannot be walked by a `for` loop
  with a variable. Distinct fields are separate places, and so are the
  elements of an array at distinct indices known at compile time
  (`@a[0]` and `@a[1]`); other elements of an array count as one. The
  parts of a view (a struct, tuple or array holding references) carry
  their own loans: using `p.a` keeps only the loans of `p.a` live, and
  assigning a reference field ends the loan of the reference it replaces
  (`v.r = @y` stops borrowing `x`).
  A call is understood from what the callee's body does, recursion
  included: a returned reference or view keeps borrowed only the parts of
  the arguments it may point into (after `let &u32 c = b.count_ref();`,
  `b.items` may be written while `c` is used), and a method conflicts only with loans of the fields of
  `self` it reads or writes; so does a function with those of the
  reference arguments it is given. Through a `&mut`, the parts the callee
  touches are taken exclusively, even those it only reads. Functions without a body are understood from
  their signature. A reference may not outlive what it refers
  to: returning or storing a reference to a local, a by-value parameter or
  a temporary is an error, and so is using a reference to a local after
  its block ends. Raw pointers are not tracked. Errors show where the loan
  was taken, the conflicting access, and the use that keeps the loan alive.
- `var` and `mut` are now keywords.
- The names of a `let` list can share one type, written on the first:
  `let i32 a, b = 0, 1;`. Either every name has its own type or only the
  first one does; mixing the two is an error.

### Fixed

- A reference to a loop's local kept into the next iteration is one error,
  that the local ends while the reference is still used. It also gave a
  misleading one, "cannot write `l` while it is borrowed", where `l` is
  declared.
- A method returning a view it only stores, such as a lexer returning
  `self.src` or `@self.src[i until j]`, no longer keeps `self` borrowed:
  the result borrows what the stored `&T`, `[]T` or `str` refers to. The
  same holds for a view a method moves to another field of `self`, and for
  a reference made behind a `&`. A stored `&mut` or `[]mut` still keeps
  `self` borrowed.
- `and` and `or` evaluate their right side only when the left one does not
  decide the result, so `j > 0 and a[j - 1] > a[j]` no longer traps when
  `j` is 0. Both sides used to be evaluated always. `xor` still needs both.
- Builds running at once in one folder no longer link each other's object
  file: it is temporary and private to each build. A linked build therefore
  no longer writes `out.o` and `out.ll`; `--emit link,obj,ir` keeps them.
- The borrow check ends on every program. One storing a value in a loop
  through a `&mut` found in the result of a call could keep it running
  forever.
- A function std exports that takes a struct or tuple by value may store a
  view held by that argument through a `&mut` the argument also holds. The
  borrow check now assumes it does. No function std exports today takes
  such an argument.
- The borrow check accepted a use of `v` beside a `&mut` to it that a call
  had returned, when that `&mut` was only used through a reference: with
  `var &mut Q w = same(@v);`, `both(@w, @v)` got `v` as `&mut` and as `&`
  at once. Programs doing this are now rejected.
- The borrow check followed a reference stored by a call one level short:
  after `link(@pc, @x)` where `link(&mut &mut C cc, &i32 r)` stores `r`
  in `cc.cur`, `x` was not kept borrowed by the `C` that `pc` points to.
  What a call stores, and where, now covers everything its arguments
  reach through `&mut` references.
- The borrow check lost a store made behind a `&mut` held by a parameter
  passed by value: in `fn f(H h, &i32 r) { var &mut C pc = h.c; link(@pc,
  r); }`, with `H` holding a `&mut C`, neither `f`'s caller nor the check
  of `f` saw `r` stored into the caller's `C`, so the caller could write
  what `r` borrows while the `C` still referred to it, or `f` could leave
  it pointing to a local. A parameter whose type holds a `&mut` anywhere,
  in a field, tuple or array element, now counts as written through.

### Changed

- **Breaking:** integer overflow panics at every optimization level. At
  `-O 1` and above it used to wrap silently, so a program could give
  another result when optimized. Use `+%`, `-%` and `*%` where wrapping is
  meant.
- **Breaking:** `as` between integers is only allowed when the target type
  holds every value of the source type, so it cannot fail. `i32 as u8` is
  an error that names `u8.checked(x)`, what the cast did until now, and
  `u8.truncate(x)`. Casts to and from floats are unchanged: some can still
  panic.
- An integer type wider than 8388608 bits is an error where it is written,
  that names the limit: `u8388609` "is too wide: an integer type has at most
  8388608 bits".
- A type whose size in bytes does not fit in `isize` is an error where it
  is written, even behind a reference. The size used to wrap around, and
  the program wrote past the value.
- `*`, `*%` and `**` on integers wider than 4096 bits give a warning:
  compiling them can take minutes.
- A constant overflow says that the result does not fit in its type, and
  names the operator that wraps, instead of saying that it will panic.
- One rule gives the direction of a range, in `for` loops and inside `[]`,
  and a range whose bounds don't show it no longer runs up silently.
  Newly rejected without a `by`: a start that is not a literal with the
  end `0` (`n to 0`, `a[k to 0]`), and a start computed from `last` with
  an end that is neither a literal, a bare `last` nor `last` and a
  constant (`a[last - 1 to k]`). `a[last - 1 to last - 3]` and `a[last to
  last - 2]` now run down; they used to trap. `a[last - 3 to last - 1]`
  still runs up. Slices always run up and never need a `by`; a range that
  `@` only goes through, as in `@a[k to 0][0]`, is no slice and does.
- In a `for` range with two literal bounds, a `by` against their
  direction is an error naming the fix: `for u8 i in 10 to 0 by 2` gives
  "this range runs down, but its step is positive: write `by -2`". Such a
  range used to be empty. With a runtime bound, `by` still gives the
  direction.
- `last` is a keyword. Any keyword may now name a field or a method
  (`x.last()`, `p.to`); everywhere else keywords are reserved.
- A `for` loop over an array whose elements hold a `&mut` borrows the
  array `&mut` instead of being refused.
- A source file that is not valid UTF-8 is refused with a message saying
  so, rather than as an I/O error. A byte order mark at the very start of
  a file is skipped.
- The Windows `write_buffer` writes through `WriteFile` and
  `WriteConsoleW` instead of the C runtime's `write`; output is
  byte-identical to the other platforms, and `print` stops when standard
  output is missing.
- `print` must be imported: `from std import print;`. The embedded prelude
  is gone.
- `xenonc compile` and `check` take a single entry file; the other files are
  found through its imports.
- An `extern fn` declared in several modules must have one signature
  program-wide; the error names both declarations.
- A function std exports gets the borrow summary of its signature, so its
  body is not part of its interface; `pub` functions inside the user's
  package keep the summary of their bodies.
- The borrow check keeps far less state: one state per block instead of
  one per statement, without entries for locals that carry no reference.
  A 4.8k-line function is checked in a third of the time and in 130 MB
  instead of 2.9 GB.
- A `for` loop over an array that is a variable borrows it, like any
  other place: the body cannot write it while another element may be read.
  Loop over a range of indexes to write it.
- `@x` takes its kind (`*T`, `*mut T`, `&T`, `&mut T`) from the type it is
  given; with none, it is an error instead of making a `*T`. `@r` on a
  reference variable is the address of the variable, a `&&T`.
- `*r` on a reference is an error: references dereference automatically.
- Tuples, arrays and structs with a reference anywhere in them cannot be
  compared.
- Loops are statements and produce no value. `break value;` and a loop
  used as a value are errors: "loops don't produce values; assign a
  variable or return from a helper function". The zero result of a loop
  that ended without a `break` value is gone with them.
- `struct`, `impl`, and `self` are keywords.
- Any name that is not a built-in type is a type name: an unknown type is
  now reported by the type checker as "unknown type `foo`". `let x = 5;`
  reports "expected a type before `x`".
- Only `i` or `u` followed by digits is an integer type. Names such as
  `item`, `user`, and `u` no longer report a missing or invalid bit width.
- A float exponent needs digits after the point: `1.5e3` is a float, `1.e3`
  is not, so that `t.0.e3` reads the member `e3` of a tuple element.
- Assigning the same element twice in one parallel assignment is also
  rejected through a reference variable (`t.0, t.0 = 1, 2` with `&(i32,
  i32) t`); it was only detected on plain variables.
- Taking a reference `&T` to a variable requires the variable to be
  assigned already. Taking a pointer `*T` does not.

- The entry point returns `u8` (the exit code) or `()` (exit code 0) instead
  of `i32`, whose high bits POSIX systems silently drop. A C `int main`
  wrapper is now always emitted.
- Named results start unassigned and must be assigned on every path before
  they are read; they were previously zero-initialized.
- A bare `return;` with a shadowed named result is an error.
- Floats need digits before the point: `.5` is no longer a float, so that
  `t.5` is a tuple index.
- `_` is a reserved token rather than an identifier.
- A conditional expression inside a bare list must be parenthesized:
  `return a, (b if c else d);`.