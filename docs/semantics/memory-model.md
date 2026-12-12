# Memory Model

This page describes the current documented state of Xenon memory semantics.

## Current guarantees

- Every write is checked against the mutability of what it writes: see
  [Mutability](#mutability).
- A reference may not outlive the function that made it, under a
  conservative check: see [Escape check](#escape-check).
- No ownership model, lifetime system or aliasing rules are specified yet.
- No stable object/value representation guarantees are documented yet.

## Mutability

A variable declared with `let` cannot change after it is assigned; one
declared with `var` can. Parameters, loop variables and `with` counters
behave like `let`, and named results like `var`. Parallel assignment needs
every target to be writable.

```xe
let i32 a = 1;
var i32 b = 2;
b += a;       // fine
a = 3;        // error: `a` is `let`; declare it with `var` to change it
```

A declaration may leave the value for later: `let i32 x;`, also as a list
(`let i32 a, b;` or `let i32 a, bool b;`). A `let` declared this way is
assigned exactly once on every path before it is used: a second possible
assignment is an error that suggests `var`.

A field or an array element is writable when its holder is: writing
`r.width` or `a[0]` needs `r` or `a` to be `var`. This holds through nested
paths and tuple elements.

## Pointer syntax

Xenon distinguishes pointer values from integer values. A pointer type is
written `*T` (read-only) or `*mut T` (writable), and additional `*` prefixes
represent multiple indirection levels. `mut` modifies the `*` right before
it: `**mut T` is a read-only pointer to a `*mut T`. `@x` takes the address
of an addressable location, while `@integer_literal` creates a pointer from
a literal machine address.

For example:

```xe
var u32 x = 0;
let *mut u32 p = @x;
*p = 5;
let *u32 device_register = @0xFFFFFFFF;
```

Writing through a `*T` is an error; a `*mut T` needs a writable place, so
`@x` into a `*mut u32` requires `x` to be `var`. A `*mut T` converts
implicitly to a `*T`, never the reverse. Casts are the escape hatch: `*T as
*mut T` and `usize as *mut T` are allowed.

The `@` operator does not make an address valid. The address may be unmapped,
misaligned, outside the target's address space, or otherwise unsuitable for
access. Pointer dereference and the resulting memory access therefore remain
subject to the language's eventual validity, alignment, lifetime, and aliasing
rules.

`@name` means the address of the variable `name`, even when `name` has an
integer type. Converting an integer value into a pointer is a separate,
explicit operation:

```xe
let usize address = 0xFFFFFFFF;
let *u32 p = address as *u32;
```

## References

References use `&T` (read-only) or `&mut T` (writable) as their type. The
`@` operator creates a reference the same way it creates a pointer: the
type it is given decides between `*T`, `*mut T`, `&T` and `&mut T`. An `@`
with no type to take, as in `@x as usize`, is an error.

```xe
var u32 x = 42;
let &mut u32 r = @x;
r = 10; // modifies x
```

References are transparent: reads load through to the referent, so no
explicit `*` is used; `*r` on a reference is an error. A read goes through
as many references as it takes to reach the type expected, and `==`
compares the values referred to.

An assignment `lhs = rhs` writes at the level of `lhs` whose type is the
type of `rhs`, following one reference at a time:

- at the reference's own type, it **rebinds** the reference, which must
  then be `var`;
- at the referent's type, it **writes through** the reference, and every
  reference followed must be `&mut`.

```xe
var i32 a = 1;
var i32 b = 2;
var &mut i32 r = @a;
r = 5;        // writes through: a is 5
r = @b;       // rebinds r to b
let &mut i32 s = @a;
s = @b;       // error: `s` is `let`; declare it with `var` to change it
```

Compound assignment (`+=`, `++`, ...) works on the value. The mutability of
a reference variable and the mutability of what it refers to are separate:
`let &mut T` writes through but does not rebind, and `var &T` rebinds but
does not write through. `@r` on a reference variable is the address of the
variable itself, a `&&T`.

A `&mut T` converts implicitly to a `&T`, never the reverse. A reference
casts explicitly to a raw pointer to what it refers to, `&T as *T` and
`&mut T as *mut T`, never implicitly; nothing casts to a reference.

A reference always refers to a value: taking a reference to a variable that
has not been assigned yet is a compile error. A pointer may be taken to
such a variable, which is how a function fills in a variable of its caller.

When passing a variable to a function that expects a reference, use `@`:

```xe
fn increment(&mut u32 value) -> u32 {
    value = value + 1;
    return value;
}

var u32 n = 5;
increment(@n); // n is now 6
```

Struct fields may be references. Rebinding a reference field depends on its
holder, writing through it on the field's type, and every reference field is
set when the struct is built. A type with a reference anywhere in it (a
*view*) cannot be the value of a loop, nor be compared with `==`.

References are non-owning and are intended to provide borrowed access rather
than allocation or destruction. They do not replace the ownership of the
referred-to value.

## Escape check

Xenon has no lifetime syntax. Until the planned borrow check exists, a
conservative check rejects any reference that could outlive the function:

- returning a value that may refer to a local variable, a parameter passed
  by value, or a temporary;
- storing such a reference into memory reached through a parameter's
  reference, where the caller would see it.

A reference into memory reached through a reference parameter may be
returned or stored (`return @p.items[i];` with `p` a `&T`), and so may a
reference carried in by a view parameter. A `&self` method may return
references into `self`; a by-value `self` method may not. Views may always
be passed down to callees. Raw pointers are not checked.

The intended model is similar to Rust: references should not outlive the
values they refer to, and mutable access should be exclusive. The escape
check is a first step; exclusivity of `&mut` is not checked yet.

## Current compiler behavior

The compiler lowers pointers and references to opaque LLVM pointers in the
default address space. What is implemented today:

- `*T`, `*mut T`, `&T` and `&mut T` types in bindings, parameters, return
  types and struct fields,
- `@place` (address-of) and `@literal` (address literal, range-checked against
  the target pointer width),
- `*p` dereference of pointers, both as a value and as an assignment target,
- reference auto-deref on read, and type-directed assignment through or to
  a reference,
- writability checks, exactly-once `let`, and the escape check above,
- `==` / `!=` between two pointers of the same type,
- `as` casts between pointers (`*T as *U`, including changes of `mut`),
  from references to pointers to their target (`&T as *T`,
  `&mut T as *mut T`), and between pointers and `usize` (`*T as usize`,
  `usize as *T`), which copy the bits.

What is **not** implemented and must not be relied upon:

- lifetime, aliasing, exclusivity, or validity checking beyond the escape
  check,
- pointer arithmetic, indexing, or `null`.

Nothing in the list above makes a raw pointer safe: `@` produces an address,
and the compiler does not verify that the address is still valid when it is
used.

## Guidance for users (pre-alpha)

- Do not rely on any implicit ownership or borrowing behavior.
- Do not assume pointer/reference safety guarantees.
- Treat examples in other pages as syntax exploration unless this page marks semantics as stable.

## Planned scope for this page

Future revisions should define:

- ownership model and move/copy behavior,
- the borrow check that replaces the escape check,
- lifetime semantics,
- aliasing guarantees and undefined behavior boundaries,
- value vs object identity semantics.
