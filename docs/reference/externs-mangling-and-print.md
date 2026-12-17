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

Repeated `extern fn` declarations with the same name and signature refer to
one linker symbol. Declarations with different signatures are errors that
identify both signatures. Raw-pointer arguments do not create borrow-check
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

Internal functions use package- and module-qualified dotted symbols:

- A free function `helper` in the user's program is `xe.app.helper`; `app`
  is the placeholder package name.
- A method or associated function `Rect.area` is `xe.app.Rect.area`.
- A property getter `Rect.area` is `xe.app.Rect.area.get`.
- The user's `main` function is `xe.app.main`.
- Prelude functions use package `std`, for example `xe.std.print`.
- Future modules add their path between the package and function name, as in
  `xe.app.parser.helper`.

The generated C entry point is the unmangled `main`; external declarations
keep their declared linker symbol, such as `write`. A source function named
`main` is an ordinary internal function (`xe.app.main`) called by the
generated entry wrapper. Parameter-type suffixes are intentionally not
present until overloading is implemented.

## Prelude `print`

The compiler includes a small Xenon prelude with the public function
`print(i128 value)`. It writes the decimal value and a newline to standard
output. Other prelude declarations, including its `write` declaration, are
private to the prelude implementation. A user-defined `print` takes
precedence over the prelude function.

Convert values of other integer types explicitly, for example:

```xe
from std import print;

#[entry] fn main() {
    let u64 count = 18446744073709551615;
    print(count as i128);
}
```

The prelude retries partial writes and currently ignores write errors. It
uses a stack buffer and handles the minimum `i128` value without negating it.
Its private output binding uses the host C library's signature: POSIX
`write` uses `usize`/`isize`, while Windows uses a 32-bit count and result.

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
