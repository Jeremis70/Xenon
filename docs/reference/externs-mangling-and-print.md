# Extern functions, symbols, and `print`

## Foreign function declarations

An `extern fn` declares a function supplied by the linker. It has the same
signature syntax as a Xenon function, requires names for its parameters, and
ends with `;` instead of a body:

```xe
extern fn exit(i32 status);
```

The supported parameter and result types are `i8` through `i64`, `u8` through
`u64`, `usize`, `isize`, `bool`, raw pointers (`*T` and `*mut T`), and no
result (the unit type `()`). Unsupported types are compile errors:

- Arbitrary-width integers such as `i10` have no C equivalent; use a standard
  width such as `i16` and cast with `as`.
- References such as `&T` and `&mut T` are not part of the C interface; use
  `*T` and pass `@x`.
- Arrays cannot be passed by value; pass a raw pointer and an explicit count.
  Tuples must be split into separate C-compatible arguments or represented by
  an explicit pointer.
- C variadic declarations using `...` are not supported yet.

A module declares an `extern fn` once: a second declaration of the same
name in one module is a duplicate, like two functions of one name, whatever
the signatures or `pub`. Declarations with the same name and signature in
several modules refer to one linker symbol: a C name is global to the
program. Signatures are compared once their types are resolved, each in
its own file: `*S` and `*T` agree when `T` is `S` imported under another
name, and two structs both written `S` in different files do not. No result
and `-> ()` are the same. Declarations with different signatures are errors that
identify both signatures and point at both declarations, in whichever files
they are. An `extern fn` follows the visibility rules of any function: `pub`
lets other files of the package call it. Raw-pointer arguments do not create borrow-check
loans. Extern calls are internally marked unchecked and have unknown effects;
those effect annotations are reserved for later safety checking.

Narrow integer parameters and results, and `bool`, use `signext` or `zeroext`
on declarations and calls when required by the host C ABI. For example, the
attributes are used on x86-64 SysV, Apple AArch64, and RISC-V, but not Linux
AArch64 or Windows x64. On RV64, both signed and unsigned 32-bit arguments and
results use `signext`.

An extern symbol named `main` is rejected when the program has an entry point,
because the generated C wrapper owns that linker symbol.

## Internal symbols

Internal functions use package- and module-qualified dotted symbols,
`xe.<package>.<module path>.<name>`:

- A free function `helper` in the entry file is `xe.app.helper`; `app` is
  the placeholder package name, and the entry file is the package root, so
  it adds no module path.
- `helper` in `parser.xe` is `xe.app.parser.helper`; in `net/http.xe`,
  `xe.app.net.http.helper`. The same name in several modules gives several
  symbols.
- A method or associated function `Rect.area` is `xe.app.Rect.area`, with
  the module path of the file declaring `Rect`: `xe.app.geo.Rect.area`.
- A property getter `Rect.area` is `xe.app.Rect.area.get`.
- The user's `main` function is `xe.app.main`.
- Two functions that would get one symbol are an error naming both, such
  as a property `g` of a struct `main` in the entry file `main.xe`, also the
  module `main`, and a function `get` of `main/g.xe`: both
  `xe.app.main.g.get`.
- Standard library functions use package `std`, for example
  `xe.std.io.print`.

The generated C entry point is the unmangled `main`; external declarations
keep their declared linker symbol, such as `write`. A source function named
`main` is an ordinary internal function (`xe.app.main`) called by the
generated entry wrapper.

A function whose name has several overloads in its namespace gets its
parameter types as a suffix, written as in source, comma-separated, with
no spaces: a space inside a type becomes `_`, and a struct is written by
its full module path. A method's receiver is not part of it.

- `xe.std.io.print(i128)` and `xe.std.io.print(str)`
- `xe.app.f(u8,&mut_i32,xe.app.geo.Rect)`, `xe.app.g((i32,u8),*mut_u8)`
- `xe.app.Rect.scale(f64)` for a method `scale(&mut self, f64 by)`

A name with a single function keeps the plain symbol, and an `extern fn`
in a set keeps its C name.

## `print`

The standard library exports `print(i128 value)`, written in Xenon in
`library/std/io.xe`. It writes the decimal value and a newline to standard
output. Like everything in std, it must be imported: `from std import
print;`. Nothing is in scope without an import, so a file may declare its
own `print` (or `write`) freely; it then must not also import std's.

Convert values of other integer types explicitly, for example:

```xe
from std import print;

#[entry] fn main() {
    let u64 count = 18446744073709551615;
    print(count as i128);
}
```

`print` retries partial writes and currently ignores write errors. It uses a
stack buffer and handles the minimum `i128` value without negating it. Its
output binding, in `std.io.platform`, uses the host C library's signature:
POSIX `write` uses `usize`/`isize`, while Windows uses a 32-bit count and
result. Since `extern fn` names are global, a program declaring `write`
itself must use the same signature as std on that host.

## Expected stdout in integration tests

Compiler integration-test source can declare expected output with comment
lines of the form `// stdout: text`. Each directive declares one output line;
multiple directives are compared in order. The runner normalizes CRLF to LF,
then compares all remaining stdout exactly, including the final newline. One
optional space after the colon is a separator; any following spaces or tabs
are expected output. Tests must also assert the exit code returned by their
run helper.

```xe
// stdout: 0
// stdout: -1
from std import print;

#[entry] fn main() {
    print(0);
    print(-1);
}
```
