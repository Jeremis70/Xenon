# Types

This page documents currently listed primitive and numeric type ideas.

## Integer types

- Signed forms: `iN` (examples: `i8`, `i16`, `i32`, `i64`, `i128`)
- Unsigned forms: `uN` (examples: `u8`, `u16`, `u32`, `u64`, `u128`)

Any width from 0 to 8388608 bits may be written, the widest LLVM supports;
a wider type is an error where it is named.

Very wide types are allowed, but slow to compile. Multiplying is the worst:
compiling one `*` takes about a second at 4096 bits, half a minute at 8192,
and minutes beyond, so `*`, `*%` and `**` on integers wider than 4096 bits
get a warning.

Some checks need an integer one bit wider than the types they are given:
comparing or indexing with an unsigned and a signed integer, a `by` step on
a signed counter, and `T.checked(x)`. At the maximum width there is none,
and the expression is an error.

## Size of a type

A type whose size in bytes does not fit in `isize` is an error wherever it
is written, even behind a reference: `[4294967295][4294967295]u8` is too
large. So is a struct whose fields are too large together, or an
expression of such a type.

### Special integer notes (draft)

- `u1` and `i1` are described as equivalent one-bit integer forms.
- `u0` and `i0` are zero-sized integers: they have no bits and only hold `0`.
  Non-trapping arithmetic on them yields `0`. Division or remainder by a
  zero-sized value always traps, and so does shifting one. They are distinct
  from the planned unit type `()`.
- Integer polymorphism/object model is discussed but explicitly not finalized.

## Floating-point types

- Listed: `f16`, `bf16`, `f32`, `f64`, `f128`
- Uncertain draft idea: `float<mantissa, exponent>` generic form.

## Boolean

- `bool` with values `true` and `false`
- Draft distinction: `bool` is logical, while `u1` participates in integer arithmetic.

## Pointers

Pointers use a prefix `*` followed by the pointee type:

```xe
let u32 x = 0;
let *u32 p = @x;
let **u32 p_to_p = @p;
```

`*u32` is a pointer to a `u32`; `**u32` is a pointer to a pointer to a
`u32`. Pointer types are distinct from integer types, including `usize`, and
there is no implicit conversion in either direction.

A `*T` is read-only; a `*mut T` can also be written through. `mut` modifies
the `*` right before it: `**mut u32` is a read-only pointer to a
`*mut u32`. A `*mut T` converts implicitly to a `*T`, never the reverse.

The address-of operator `@` creates a pointer:

```xe
var u32 x = 0;
let *u32 p = @x;
let *mut u32 w = @x;  // needs `x` to be `var`
let **u32 p_2 = @p;
```

Pointers are opaque: reading or writing the pointee requires an explicit
dereference with `*`.

```xe
//# var u32 x = 0;
//# let *u32 p = @x;
//# let *mut u32 w = @x;
let u32 value = *p; // read through the pointer
*w = 7;             // write through the pointer; `*p = 7` is an error
```

An integer literal prefixed with `@` is an address literal rather than an
integer literal:

```xe
let *u32 device_register = @0xFFFFFFFF;
```

An address literal only type-checks where a pointer or reference type is
expected. The literal is checked against the target pointer width at compile
time. It may still be invalid, unmapped, or unsuitable for the requested
pointee type; using or dereferencing such an address is the programmer's
responsibility.

The only operators defined on pointers are `==` and `!=` between two values of
the same pointer type. Pointer arithmetic is not specified yet.

### Converting between integers and pointers

Converting an integer *value* into a pointer requires an explicit cast, which
is different from taking the address of the variable holding it. Pointers
convert only to and from `usize`, which has the same width:

```xe
let usize address = 0xFFFFFFFF;
let *u32 p = address as *u32; // the address stored in `address`
let *usize q = @address;      // the address of the variable `address`
let usize back = p as usize;
let *u8 bytes = p as *u8;     // pointer to pointer
let *mut u8 raw = bytes as *mut u8;   // casts may add `mut`
```

A reference casts to a pointer to what it refers to: `&T as *T` and
`&mut T as *mut T`. The conversion is never implicit, and nothing casts to a
reference.

To convert a pointer to another integer type, go through `usize`:
`u32.checked(p as usize)`. The second conversion is one between integers (see
[Conversions](#conversions)).

## References

References use a prefix `&` in the type: `&T` is read-only and `&mut T`
can be written through. The `@` operator creates a reference just as it
creates a pointer: the expected type at the use site decides which one is
produced. A `&mut T` converts implicitly to a `&T`, never the reverse.

References are *transparent*: access uses ordinary variable syntax with no
explicit dereference. Writing `*r` is an error, since `r` already denotes
the referent.

```xe
var u32 x = 42;
let &mut u32 r = @x;
r = 10;             // modifies x directly
let u32 copy = r;   // reads through to x
```

An assignment writes at the level whose type matches the value: a `u32`
writes through `r`, while a `&mut u32` rebinds `r` itself, which then has
to be `var`. See [References](../semantics/memory-model.md#references).

When a function expects a reference parameter, pass the variable with `@`:

```xe
fn increment(&mut u32 value) -> u32 {
    value = value + 1;
    return value;
}

var u32 n = 5;
increment(@n); // n is now 6
```

References are non-owning. A `&mut` is exclusive and a `&T` read-only for
as long as it is used, and a reference may not outlive what it refers to:
see the [borrow check](../semantics/memory-model.md#borrow-check).

## Tuples

Tuples are anonymous positional product types written as `(T1, T2, ...)`:

```xe
var (u32, u32) pair = (10, 20);
let u32 x = pair.0;
pair.1 = 30;              // elements of a `var` are assignable
let (i32, (bool, u8)) nested = (1, (true, 2));
let u8 inner = nested.1.1;
```

- `()` is the **unit** type, the empty tuple. A function without a return
  type returns `()`.
- `(T,)` is a one-element tuple; `(T)` is just `T`. The same holds for
  values: `(x,)` is a tuple, `(x)` is `x`.
- Elements are read by 0-based index, `t.0`, which binds tighter than any
  operator (`-t.0` is `-(t.0)`). The index must be plain decimal digits
  without a leading zero: `t.0x1`, `t.01`, and `t.1e3` are errors.
- An element of type `&T` denotes its `T`, like a variable of type `&T`.
  A pointer to a tuple must be dereferenced explicitly: `(*p).0`.
- Tuples compare with `==` and `!=`, element by element, and only with a
  tuple of exactly the same type. Both sides are evaluated completely, left
  to right, before any element is compared. Ordering (`<`, ...) is not
  defined on tuples.
- A tuple literal checked against a tuple type gives each element its
  expected type: in `let (u8, i64) p = (1, 2);` the literals are `u8` and
  `i64`. Elements are never widened implicitly.

Most code never names a tuple type. Multiple function results
(`fn foo() -> u32 x, u32 y`) are tuples, and they are usually taken apart
right away with a destructuring declaration:

```xe
fn foo() -> u32 x, u32 y { return 1, 2; }

let u32 x, u32 y = foo();
let u32 first, _ = foo();           // `_` ignores a value
let i32 a, (bool b, u8 c) = 1, (true, 2);
```

There is no type inference: the type of every new name is written out. The
names of one `let` list may share the type written on the first
(`let u32 x, y = foo();`). See
[Syntax Basics](syntax-basics.md#tuples-and-parallel-assignment) for
destructuring and parallel assignment, and [Functions](functions.md) for
multiple results.

## Structs

A struct is a named type with named fields, declared with `struct` and used
by its name like any other type:

```xe
struct Rect {
    f64 width;
    f64 height;
}

let Rect r = Rect(width = 3.0, height = 4.0);
let *Rect p = @r;
let (Rect, bool) tagged = (r, true);
```

Any name that is not a built-in type names a struct; a name no struct has
is an "unknown type" error. Built-in integer names are exactly `i` or `u`
followed by digits, so `item`, `user`, and `u` are ordinary names.

See [Structs and Enums](structs-and-enums.md) for fields, methods, and
computed properties.

## Arrays

An array type is `[N]T`: `N` is a non-negative integer literal (at most
4294967295), and `T` is the element type. The length is part of the type.
Declarations spell the type before the name:

```xe
let [5]u8 values = [10, 20, 30, 40, 50];
let [2][3]i32 grid = [[1, 2, 3], [4, 5, 6]];
let [0]bool empty = [];
```

Array literals must have exactly the declared number of elements, all of
the element type. Numeric literals take that type from context. Arrays
can be parameters, results, tuple elements, and struct fields.
Without an expected array type, a typed element supplies the type of the
other elements; for example, `[x, 0] == [0, 0]` compares `u8` arrays when
`x` is a `u8`.

### One expression for every element

`repeat` gives every element the same expression, and `for` computes each
from a range or an array:

```xe
let [64]u8 buffer = [0 repeat 64];
let [10]u64 squares = [n * n for u64 n in 0 until 10];
let [3][3]i32 grid = [[0 repeat 3] repeat 3];
let [10]u64 sums = [s + i as u64 for u64 s in squares with usize i];
```

The expression is evaluated once per element, in order: `[next() repeat 4]`
calls `next` four times. It takes the array's element type from context,
as the elements of a literal do. The variables of `for` and `with` exist in
it only.

The number of elements must be known at compile time, and be the array's
length. `repeat` takes a constant, and `for` a range between constants or an
`[N]T` array. A constant is made of integer literals and lengths of arrays,
with any of the integer operators (`+ - * / % **`, `+% -% *%`, `<< >>`,
`& | ^ ~` and unary `-`), conversions between integers, and `x if c else y`
where `c` is a constant too. It is computed as the same expression is
anywhere else, so one that overflows or divides by zero is the same error.
No variable is a constant, not even `let usize n = 3;`.

```xe
let [4]u8 mask = [0 repeat 1 << 2];
let [6]u8 padded = [0 repeat mask.length + (2 if mask.length < 8 else 0)];
```

```xe fails
let [4]u8 a = [0 repeat 4 / 0];   // error: this operation will panic at runtime: attempt to divide by zero
```

```xe fails
let usize n = 4;
let [4]u8 a = [0 repeat n];   // error: the number of elements must be a constant
```

A slice's length is not known, and `where` and `while` would skip
elements, so those are errors:

```xe fails
let [4]u8 a = [0 repeat 3];   // error: array literal expects 4 element(s), found 3
```

```xe fails
fn copy([]u8 s) {
    let [4]u8 a = [x for u8 x in s];   // error: the length of a slice is not known at compile time: build the array from a `[N]T` array, or from a range with constant bounds
}
```

```xe fails
let [4]u8 a = [n for u8 n in 0 until 8 where n % 2 == 0];   // error: `where` is not allowed in an array: the number of elements must be known at compile time
```

Elements that borrow borrow together: `[@x repeat 2]` cannot be a
`[2]&mut i32`, since both would be `&mut` to `x`. `for` is taken to run
more than once, whatever its range.

The array is built where it is stored, without a copy, and a constant
element is written all at once at every optimization level.
An assignment such as `a = [a[0] repeat 4]`, whose value may read what it
replaces, builds the new array aside first.

Indexing is zero-based and accepts any integer type. An element of a place
is readable, assignable, and addressable:

```xe
var [5]u8 values = [10, 20, 30, 40, 50];
var [2][3]i32 grid = [[1, 2, 3], [4, 5, 6]];
let u8 first = values[0];
values[1] += 1;
let &u8 element = @values[2];
grid[1][0] = 7;
```

Pointers require an explicit dereference (`(*p)[i]`); references to arrays
are transparent (`r[i]`), including reference-valued calls (`id(@a)[i]`).
An element of reference type also automatically
denotes its referent. Array assignment, argument passing, and returns copy
the value, like structs; copying pointer or reference elements copies their
addresses, not their referents.

`==` and `!=` compare arrays of exactly the same type element by element,
including nested aggregates. Both operands are evaluated completely, left
to right, before comparison. Arrays containing references cannot be compared.
There is no array ordering.

A constant index outside `0 <= i < N` is a compile error. The known-panics
pass also rejects out-of-bounds indices it can prove through constant
expressions or single-assignment locals. Other indices receive a runtime
bounds check before any memory access, independent of optimization and
overflow mode. Empty arrays have no valid index.

Multiple indices are supported only in a plain assignment:

```xe
var [5]u8 values = [10, 20, 30, 40, 50];
values[0, 2, 4] = 1;
```

The array's location is evaluated once, then every index is evaluated and
bounds-checked left to right. The right-hand side is evaluated once, after
all checks succeed, and copied into each selected element left to right.
Repeated indices are allowed. Multi-index reads, compound assignments,
ranges in an index list, and growable arrays are not supported.

`last` inside `[]` is the last index (`values[last]`), and a range inside
`[]` picks elements: `@values[1 to last]` is a slice of them, and
`values[last to 0]` without `@` the elements one by one, from the last.
See [Ranges and Slices](ranges-and-slices.md).

## Slices and text

A slice, `[]T` or `[]mut T`, is a view of contiguous elements: a pointer
and a number of elements, made with `@` (`let []i32 s = @values;`). `str`
is a view of text, bytes that are always valid UTF-8, and the default type
of a string literal. See [Ranges and Slices](ranges-and-slices.md#slices)
and [Text](text.md).

## Related pages

- [Structs and Enums](structs-and-enums.md)
- [Ranges and Slices](ranges-and-slices.md)
- [Text](text.md)
- [Operators](operators.md)
- [Syntax Basics](syntax-basics.md)
- [Memory Model](../semantics/memory-model.md)

## Conversions

Values change type only through an explicit cast, `value as Type`, or a
conversion function of the target type. **A cast never changes a value
silently.**

### Between integers

`as` converts an integer to a type that holds every value of its own: a
wider one of the same signedness, or a strictly wider signed one from an
unsigned one. It costs nothing and cannot fail. For any other conversion,
say what happens to a value that does not fit:

- `T.checked(x)` panics if `T` cannot represent `x`. If `x` is known at
  compile time, that is a compile error instead.
- `T.truncate(x)` keeps the low bits of `x` and never panics. `T` must not
  be wider than the type of `x`; it may differ from it by the sign only.

```xe
fn convert(i32 total, u8 byte) {
    let i64 wide = total as i64;           // always fits
    let i16 signed = byte as i16;          // always fits
    let u8 code = u8.checked(total);       // panics unless 0 <= total <= 255
    let u8 low = u8.truncate(total);       // the low 8 bits: 300 gives 44
    let u32 bits = u32.truncate(total);    // the same bits: -1 gives 4294967295
}
```

```xe fails
fn narrow(i32 total) -> u8 {
    return total as u8;   // error: `i32 as u8` may not fit: use `u8.checked(x)` to trap if it doesn't, or `u8.truncate(x)` to keep the low 8 bits
}
```

Both functions exist on every integer type, `u10`, `usize` and `isize`
included. They belong to the type, so a function of your own can be named
`truncate`. Whether `as` can convert between `usize` or `isize` and another
type depends on the pointer width of the target compiled for: `u32 as usize`
is fine on a 64-bit target and an error on a 16-bit one, where
`usize.checked(x)` works on both.

An untyped literal takes the target type when it can, so `5 as u8` is the
`u8` literal `5`, and must fit it in all three:

```xe fails
let u8 bad = u8.truncate(300);   // error: literal 300 is out of range for type `u8`
```

A `bool` casts to any integer type that holds 0 and 1: `true as i32` is 1.
Nothing casts to `bool`; compare instead, as in `x != 0`.

### Floats and pointers

`as` also converts to and from floats, and there it **can still panic**:
the value is checked when the program runs, unless every value of the
source type survives. If the value is known at compile time, a cast that
would panic is a compile error. Making these say so too is
[planned](../reference/roadmap.md#float-casts).

| Cast | Never panics when | Otherwise panics unless |
| --- | --- | --- |
| integer to float | the integer fits the float's significand: `iN` needs N - 1 bits, `uN` N bits; `f16` has 11, `bf16` 8, `f32` 24, `f64` 53, `f128` 113 | the float holds the value exactly |
| float to integer | never | the value is finite, a whole number, and in range |
| float to float | widening: `f16`/`bf16` to `f32`, `f64`, `f128`; `f32` to `f64`, `f128`; `f64` to `f128` | the narrower float holds the value exactly; NaN stays NaN |
| pointer to pointer, reference to pointer, `usize` to/from pointer | always | — |

```xe
fn round_trip(f64 x) -> f64 {
    let i32 n = x as i32;   // panics for 2.5, not a whole number
    return n as f64;        // always exact
}
```

Tuples, structs, arrays and references have no casts, except a reference to
a pointer.
