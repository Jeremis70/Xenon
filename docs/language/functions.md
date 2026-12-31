# Functions

This page describes functions: declarations, overloading, and results.

## Function declarations

```xe
fn foo(u32 x) -> u32 { return x + 1; }
```

Function nesting is allowed since they should be regular objects that implement a callable trait. 

## Overloading

Several functions in one namespace (a module, or the `impl` of a struct)
may share a name when their parameter types differ. The result type does
not count: two functions of one name with the same parameter types are an
error, whatever they return.

```xe
fn area(i32 side) -> i32 { return side * side; }
fn area(i32 width, i32 height) -> i32 { return width * height; }
fn area(u8 side) -> u8 { return side * side; }
```

A call picks its function in two steps, with no ranking:

1. **Argument count.** Only the functions with as many parameters as the
   call has arguments remain.
2. **Exact types.** An argument with a type of its own must have exactly
   the parameter's type, or convert to it as any argument does: references
   are followed, a `&mut T` passes where a `&T` is expected, a `*mut T`
   where a `*T` is, and a `&[N]T`, `&mut [N]T` or `[]mut T` where a `[]T`
   is. An exact match does not beat a conversion: with `f([]mut i32)` and
   `f(&[3]i32)`, a `&mut [3]i32` argument fits both, and the call is
   ambiguous. An argument that takes
   its type from context (an integer, float or address literal, `@place`,
   or a tuple, array or `if` made of them) fits a parameter whose type it
   could take: `5` fits `i32` and `u8` but not `bool`, and `300` does not
   fit `u8`.

Exactly one function must remain:

```xe
//# fn area(i32 side) -> i32 { return side * side; }
//# fn area(i32 width, i32 height) -> i32 { return width * height; }
//# fn area(u8 side) -> u8 { return side * side; }
fn main() {
    let u8 small = 4;
    let u8 a = area(small);     // `area(u8)`: `small` is a `u8`
    let i32 b = area(300);      // `area(i32)`: 300 does not fit a `u8`
    let i32 c = area(2, 3);     // the only one with two parameters
}
```

```xe fails
//# fn area(i32 side) -> i32 { return side * side; }
//# fn area(u8 side) -> u8 { return side * side; }
fn main() {
    area(5);   // error: the call of `area` is ambiguous: `area(i32)` and `area(u8)` both take these arguments; give that argument a type of its own with a typed variable, as `let i32 x = ...;`, and pass `x`
}
```

When no function remains, the error lists every overload and the
arguments it saw.

A string literal could take several types (`str`, `[]u8`, `[N]u8`), but
`str` is its default type: when more than one function remains, the one
that gives every string-literal argument the type `str`, including
literals inside array, tuple and `if` arguments, is called. This is the
literal's default, not a ranking of functions: a call that gives one
literal `str` and another `[]u8` stays ambiguous. What a literal holds
never picks a function, except that a `[N]u8` needs exactly `N` bytes:
`show("\xFF")` calls `show(str)` as any literal does, and is then an
error, since `"\xFF"` is no UTF-8; a `[]u8` variable holding it calls
`show([]u8)`.

```xe
fn show(str text) { }
fn show([]u8 bytes) { }
fn main() {
    show("hi");                 // `show(str)`
    let []u8 raw = "hi";
    show(raw);                  // `show([]u8)`
}
```

```xe fails
fn pair(str a, []u8 b) { }
fn pair([]u8 a, str b) { }
fn main() {
    pair("a", "b");   // error: the call of `pair` is ambiguous: `pair(str, []u8)` and `pair([]u8, str)` both take these arguments; give that argument a type of its own with a typed variable, as `let str x = ...;`, and pass `x`
}
```

Overload sets never merge across modules: a file that declares `print`
cannot also import another `print`, and importing a name brings the whole
set the module exports under it (only its `pub` members from another
file). A Xenon function may overload the name of an `extern fn`, so a safe
wrapper can keep the C name; two `extern fn`s of one name still cannot
share a module. Methods overload the same way, by their parameters after
the receiver: two methods of one name whose parameters differ only by
`self`, `&self` or `&mut self` are a duplicate, since `x.f()` could not
tell them apart. Properties cannot be overloaded.

Two overloads may not be declared together when, for every parameter, the
types are equal or an argument of the first one's type also passes where the
other's is expected. The declaration is an error even though an argument
typed by its context, such as `@x`, could tell the two apart. That is `&T`
beside `T`, `&mut T` beside `&T`, `&[N]T` or `[]mut T` beside `[]T`, `&str`
beside `str` and `*mut T` beside `*T`. Give them two names:

```xe fails
fn get(&i32 r) -> i32 { return r; }
fn get(&mut i32 r) -> i32 { return r; }   // error: `get(&mut i32)` cannot be declared beside `get(&i32)`: arguments of its parameter types also fit the other; give the two functions different names
```

`[N]T` beside `[]T` is fine, since an array is no slice without `@`. So are
two overloads that differ in opposite ways, `f(i32, &i32)` and
`f(&i32, i32)`; a call that fits both is ambiguous.

The symbol of a function in a set of two or more carries its parameter
types; see [Extern functions, symbols, and `print`](../reference/externs-mangling-and-print.md#internal-symbols).

## Default and named arguments

Not implemented for functions. The named form is implemented only for
building a struct, where every field is named:
`Rect(width = 3.0, height = 4.0)`. Naming the arguments of a function is an
error for now. The drafts below show the intended shape.

```xe planned
fn foo(u32 x, u32 y = 10) -> u32 {   // planned: default arguments
    return x + y;
}

let u32 a = foo(5);
let u32 b = foo(5, 20);
```

```xe planned
fn foo(u32 x, u32 y) -> u32 { return x + y; }

let u32 out = foo(y = 12, x = 5);   // planned: named arguments
```

## Return types and `()`

A function without `->` returns `()`, the unit type. `fn f() { .. }` and
`fn f() -> () { .. }` are the same signature. In such a function `return;`
and `return ();` are equivalent, and falling off the end of the body returns
`()`. Every other function needs an explicit `return` on every path.

## Multiple results

A function can return several values. Its return type is the tuple of
their types:

```xe
fn min_max(i32 a, i32 b) -> i32, i32 {   // returns (i32, i32)
    return a, b if a < b;
    return b, a;
}
```

A single result stays scalar: `-> i32` and `-> i32 r` return `i32`, not
`(i32,)`.

### Named results

Results can be named. Named results are local variables of the function, and
a bare `return;` returns their current values:

```xe
fn divmod(i32 n, i32 d) -> i32 q, i32 r {
    q = n / d;
    r = n % d;
    return;            // returns (q, r)
}
```

- Either every result is named or none is.
- Named results start **unassigned**. Each must be assigned on every path
  that reaches a bare `return;` (or reads it); otherwise compilation fails
  with "named result `r` is not assigned on every path".
- A bare `return;` is an error while a named result is shadowed by a
  variable of the same name in an inner scope, since it would silently
  return the outer variable.
- `return e;` still returns `e`, ignoring the named results.
- A named result may have a reference type. Like a `var` reference, it is
  bound by its first assignment and may be rebound; it must not refer to
  the function's own storage (see the
  [borrow check](../semantics/memory-model.md#borrow-check)).

### Taking results apart

The caller usually destructures the results immediately, spelling each
type, or assigns them to existing variables:

```xe
//# fn divmod(i32 n, i32 d) -> i32 q, i32 r { q = n / d; r = n % d; return; }
var i32 q, i32 r = divmod(17, 5);   // new variables
q, r = divmod(9, 4);                // existing variables
let _, i32 rest = divmod(9, 4);     // ignore the quotient
let (i32, i32) both = divmod(9, 4); // or keep the tuple
let i32 three = divmod(17, 5).0;
```

## Methods

Functions declared in an `impl` block belong to a struct. One whose first
parameter is `self` or `&self` is a method, called on a value
(`rect.scale(2.0)`); one without is an associated function, called on the
struct (`Rect.unit()`). See [Structs and Enums](structs-and-enums.md#methods).

## Callable model

See [Traits](traits.md). The design notes describe functions as regular objects that implement a callable trait.
