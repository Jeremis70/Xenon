# Functions

This page captures the documented function model, overloading rules, and return conventions.

## Function declarations

```xe
fn foo(u32 x) -> u32 { return x + 1; }
```

Function nesting is allowed since they should be regular objects that implement a callable trait. 

## Overloading

Overloading is documented by parameter types/count and return type:

```xe planned
fn foo(u32 x) -> u32 { return x; }
fn foo(u64 x) -> u64 { return x; }          // planned: overloading
fn foo(u32 x, u32 y) -> u32 { return x + y; }
fn foo(u32 x) -> u64 { return x as u64; }
```

If overload resolution is ambiguous, the compiler should emit an error and require explicit typing.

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
