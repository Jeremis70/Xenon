# Syntax Basics

This page covers basic declarations and expression forms that are currently documented.

## Variables

A variable is declared with `let`, which cannot change once assigned, or
`var`, which can:

```xe
let u64 x = 42;
var u64 total = 0;
total += x;
```

The value may come later. A `let` declared without one is assigned exactly
once on every path before it is read; a `var` may be assigned any number of
times. Lists work the same way:

```xe
let i32 n = -4;
let i32 sign;
if n < 0 { sign = -1; } else { sign = 1; }
let i32 a, b;            // both `i32`
var i32 lo, bool found;  // each typed
```

There is no `let mut`: write `var`. See
[Mutability](../semantics/memory-model.md#mutability) for which places can
change.

## Address and pointer expressions

Pointer declarations and address operations follow these forms:

```xe
// Pointer to a u32:
var u32 x = 0;
let *u32 p = @x;          // read-only
let *mut u32 w = @x;      // writable, needs `x` to be `var`

// Pointer to a fixed memory address:
let *mut u32 p_2 = @0xFFFFFFFF;

// Pointer to pointer:
let **mut u32 p_3 = @p_2;

// Read and write through a pointer:
let u32 value = *p_2;
*p_2 = value;

// Bind a reference to x:
let &mut u32 r = @x;
r = 10; // modifies x directly, no `*` needed
```

`mut` goes right after the `&` or `*` it modifies; `mut &T` is an error.
`@x` means the address of `x` and is used for both pointers
(`let *u32 p = @x`) and references (`let &u32 r = @x`); the type it is
given decides which is produced, and an `@` with no type to take is an
error. `@0xFFFFFFFF` means the address represented by the literal, and is
only valid where a pointer or reference type is expected.

A plain integer remains an integer. Converting a `usize` variable to a
pointer requires an explicit cast such as `address as *u32` (see
[Conversions](types.md#conversions)).

## Conditionals

```xe sketch
if (condition) { ... }
else if (condition) { ... }
else { ... }
```

`unless` runs its block when the condition is false. It takes no `else`:

```xe sketch
unless (condition) { ... }
```

`if` can also be used as an expression:

```xe
let bool condition = true;
let u8 y = 5 if (condition) else 10;
```

A simple statement (`return`, `break`, `continue`, an assignment, or an
expression statement) can end with a trailing `if` or `unless` condition:

```xe
fn f(u8 x, bool done, bool skip) -> u8 {
    var u8 count = 0;
    return x if (done);
    count++ unless (skip);
    return count;
}
```

## Tuples and parallel assignment

A `let` or `var` can declare several variables at once from a tuple, and
nest:

```xe
fn divmod(i32 n, i32 d) -> i32 q, i32 r { q = n / d; r = n % d; return; }

let (i32, i32) point = (3, 4);
let i32 q, i32 r = divmod(17, 5);
let i32 a, (bool b, _) = 1, (true, 2);
let (i32 x, i32 y) = point;            // same as `let i32 x, i32 y = point;`
```

When the names of a list all have the same type, it can be written once,
on the first name:

```xe
fn divmod(i32 n, i32 d) -> i32 q, i32 r { q = n / d; r = n % d; return; }

let (i32, i32, i32) triple = (1, 2, 3);
let i32 a, b = 0, 1;                   // both `i32`
let i32 q, r = divmod(17, 5);
let i32 a, _, c = triple;              // `_` takes no type either way
let i32 a, (bool b, c), d = 1, (true, false), 2;   // `c` is `bool`, `d` is `i32`
```

A list goes one way or the other: either every name has its own type, or
only the first one does and the others share it. Mixing the two is an
error, since a reader could not tell which type a lone name takes:

```xe
let i32 a, bool b = 0, true;           // ok: each name is typed
let i32 a, bool b, c = 0, true, 1;     // error: either every name has its own type, or only the first one does and the others share it
```

A list in parentheses is a list of its own and follows the rule by itself.
Sharing is only for `let` and `var`: parameters, named results, and struct
fields each spell their type.

All values are evaluated first, left to right, and only then are the names
declared, so the initializers still see the variables the new names shadow.

Assigning to a list of places assigns **in parallel**: every value on the
right is evaluated first, left to right, and then stored into each target,
left to right. Every target must be writable. This makes swaps work:

```xe
//# fn divmod(i32 n, i32 d) -> i32 q, i32 r { q = n / d; r = n % d; return; }
//# var i32 a = 1;
//# var i32 b = 2;
//# var (i32, i32) t = (3, 4);
//# var i32 r = 0;
a, b = b, a;
t.0, t.1 = t.1, t.0;
_, r = divmod(9, 4);        // `_` discards a value
```

Assigning the same place twice (`a, a = 1, 2`), or a tuple and one of its
elements (`t, t.0 = ..`), is an error. A list cannot be used with compound
assignment (`a, b += 1` is an error).

A bare comma list is allowed only after `return`, after the `=` of a `let`
or an assignment, and as an assignment target. Everywhere else a tuple
needs parentheses: `f((a, b))`. A one-element tuple always needs them:
`return (x,);` (`return x,;` is an error).

A trailing `if` or `unless` on a list guards the **whole statement**:
`return a, b if done;` returns the pair when `done`. A conditional
expression inside a list must therefore be parenthesized:
`return a, (b if c else d);`. Writing it without the parentheses is an
error, since it would read as a guard.

## Members

A `.` followed by a name reads a member of a struct, and a `.` followed by
a number reads an element of a tuple. They chain freely:

```xe
//# struct Rect { f64 width; f64 height; }
//# impl Rect {
//#     f64 area { return self.width * self.height; }
//#     fn scale(&mut self, f64 k) { self.width *= k; self.height *= k; }
//#     fn unit() -> Rect { return Rect(width = 1.0, height = 1.0); }
//# }
//# struct Point { i32 x; i32 y; }
//# struct Line { Point from; (Point, Point) ends; }
//# var Rect rect = Rect(width = 3.0, height = 4.0);
//# var Line line = Line(from = Point(x = 0, y = 0), ends = (Point(x = 1, y = 1), Point(x = 2, y = 2)));
let f64 w = rect.width;         // a field
let f64 a = rect.area;          // a computed property
rect.scale(2.0);                // a method call
let Rect u = Rect.unit();       // an associated function
line.ends.0.y += 4;             // a field of a tuple element of a field
```

A field or element of a `var` can be assigned; the result of a call or a
property cannot. See [Structs and Enums](structs-and-enums.md).

## Statement punctuation

- Examples consistently use semicolons for statements.
- Block forms use braces.

## Uncertain

- No finalized grammar document exists yet.
- Modifier syntax and declaration rules need a dedicated spec.
