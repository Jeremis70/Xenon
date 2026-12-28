# Operators

This page lists the operators, and what happens when integer arithmetic
overflows.

## Arithmetic

| Operator | Description    |
| -------- | -------------- |
| `+`      | Addition       |
| `-`      | Subtraction    |
| `*`      | Multiplication |
| `/`      | Division       |
| `%`      | Modulo         |
| `**`     | Power          |

`base ** exponent` raises an integer base to an unsigned integer exponent
of any width; the result has the base's type. A signed exponent is a type
error, and an untyped literal exponent is a `u32`, so `x ** 2` works for any
integer `x`. `0 ** 0` is `1`. Floats are not supported yet.

A result that does not fit the base's type is an [overflow](#overflow), as
for `*`: a constant expression such as `2 ** 64` in `u64` is a compile
error, and at runtime it panics. There is no wrapping `**`. The computation
takes one step per bit of the exponent.

`**` binds tighter than every other binary operator and than `-`, `~` and
`not`, but looser than `*` and `@`, and groups to the right:

| Expression | Parses as |
| --- | --- |
| `-2 ** 2` | `-(2 ** 2)`, which is `-4` |
| `2 ** 3 ** 2` | `2 ** (3 ** 2)` |
| `2 ** 3 * 4` | `(2 ** 3) * 4` |
| `*p ** 2` | `(*p) ** 2` |
| `x ** 2 as u8` | `(x ** 2) as u8` |

`**` is a single token, so a run of stars after an operand starts with a
power: `a***p` is `a ** *p` and `a****p` is `a ** **p`. Before an operand,
every star is a dereference: `**p` dereferences twice, and `**T` is a
pointer to a pointer.

## Pointers and references

| Operator | Description |
| --- | --- |
| `@x` | Address-of / reference-of the place `x` |
| `@0x...` | Address literal |
| `*p` | Dereference a pointer `p` |

The prefix `*` has different meanings based on context: it is multiplication
between expressions, a pointer-type constructor before a type, and
dereference before a pointer expression. As a prefix operator it binds tighter
than every infix operator, including `**`, so `*p + 1` is `(*p) + 1` and `*p * b` is
`(*p) * b`.

`@` accepts only an addressable location (a variable or a dereference), never
a temporary such as a call result.

Dereference expressions are assignable places, so assignment can write through
a pointer:

```xe
var u32 x = 0;
let *mut u32 p = @x;
*p = 42;
*p += 1;   // reads, updates, and writes back through the same address
```

Compound assignment (`+=`, `-=`, …) and `++` / `--` behave as `place = place op
value` would, but the place is evaluated only once.

`@name` always takes the address of the variable named `name`. If a `usize`
variable contains a numeric address, it must be converted explicitly:

```xe
let usize address = 0xFFFFFFFF;
let *u32 p = address as *u32;
```

References use `&T` or `&mut T` in a declaration and are created with `@`:

```xe
var u32 x = 42;
let &mut u32 r = @x;
r = 10; // writes through to x; no `*` needed
```

The `@` operator is used for both pointers (`let *u32 p = @x`) and references
(`let &u32 r = @x`). The expected type determines which is produced, and an
`@` with no expected type is an error. The `&` in
`&T` is a type marker, not an address-of operator. Between expressions, `&`
remains bitwise AND, so `@x & mask` is `(@x) & mask`.

`==` and `!=` compare two pointers of the same type for identity. No other
operator is defined on pointers; pointer arithmetic is not specified yet.

References are non-owning and are intended to follow Rust-like borrowing
rules, but Xenon's lifetime and aliasing rules are not finalized.


## Casts

`value as Type` converts a value to another type. Between integers it is
allowed only when the type holds every value, so it cannot fail;
`u8.checked(x)` and `u8.truncate(x)` are for the other conversions. Some
casts to and from floats can still panic. See
[Conversions](types.md#conversions) for the rules.

`as` binds tighter than every binary operator except `**`, and looser than
`**` and the prefix operators. Casts chain left to right:

| Expression | Parses as |
| --- | --- |
| `a + b as u64` | `a + (b as u64)` |
| `-x as i64` | `(-x) as i64` |
| `*p as usize` | `(*p) as usize` |
| `x as u16 as i32` | `(x as u16) as i32` |
| `t.0 as i64` | `(t.0) as i64` |

Note that `-x as i64` negates before casting: for an unsigned `x`, write
`-(x as i64)`. `u8.checked(..)` is a call, so what it converts is in its
parentheses.

## Bitwise

| Operator | Description |
| --- | --- |
| `&` | AND |
| `|` | OR |
| `^` | XOR |
| `~` | NOT |
| `<<` | Left shift |
| `>>` | Right shift |

## Logical and comparison

| Operator | Description |
| --- | --- |
| `and` | Logical AND; the right side runs only if the left is `true` |
| `or` | Logical OR; the right side runs only if the left is `false` |
| `xor` | Logical XOR; both sides always run |
| `not` | Logical NOT |
| `==`, `!=` | Equality and inequality (also element-wise on tuples) |
| `<`, `>`, `<=`, `>=` | Comparison |

`and` and `or` evaluate their left side first, and their right side only
when the left one does not decide the result. The left side can therefore
guard the right one:

```xe
fn sort([]mut i32 a) {
    for usize i in 0 until a.length {
        var usize j = i;
        while j > 0 and a[j - 1] > a[j] {   // no `a[j - 1]` when `j` is 0
            a[j - 1], a[j] = a[j], a[j - 1];
            j -= 1;
        }
    }
}
```

This holds wherever they are used, in a condition or as a value. A mistake
the type checker can see is still an error in a side that never runs:
`false and a[9] == 1` is refused for an array of two elements.

Every other operator evaluates both of its sides, left to right. That
includes `==` and `!=` on tuples and arrays: both sides are evaluated fully
before any element is compared.

## Assignment variants

- Compound assignment includes arithmetic and bitwise forms (for example `+=`, `+%=`, `**=`, `&=`, `>>=`).
- Parallel assignment `a, b = b, a` evaluates every value before storing
  any; see [Syntax Basics](syntax-basics.md#tuples-and-parallel-assignment).
- Increment/decrement (`++`, `--`) are statement-only in the draft notes.

## Overflow

`+`, `-`, `*`, `**`, unary `-`, their assignments (`+=`, ...), `++` and
`--` **panic** when the result does not fit the integer type, at every
optimization level. A result known at compile time not to fit is a compile
error.

When wrapping around is what you want, as in a hash, say so with `%`:

| Operator | Assignment | Result |
| --- | --- | --- |
| `+%` | `+%=` | the sum, keeping the low bits |
| `-%` | `-%=` | the difference, keeping the low bits |
| `*%` | `*%=` | the product, keeping the low bits |

They work on integers of any width, signed or not, and never panic. They
bind and group as `+`, `-` and `*`, and take operands of one type as those
do. Floats have none: their arithmetic does not wrap.

```xe
fn fnv_1a([]u8 bytes) -> u64 {
    var u64 hash = 0xcbf29ce484222325;
    for u8 byte in bytes {
        hash ^= byte as u64;
        hash *%= 0x100000001b3;   // modulo 2 ** 64
    }
    return hash;
}
```

`-C overflow-checks=off` makes the plain operators wrap instead of
panicking, in the whole program. It is a choice of its own: `-O` never makes
it. A constant that overflows is a compile error with this option too, so
that a program does not become invalid when it is removed. Every other check
stays: bounds, division by zero, shifts, casts. An
index, a range or a loop counter never wraps into a valid one, whatever the
option.

Two more suffixes are reserved, and are "not supported yet" errors today:

| Suffix | Planned result |
| --- | --- |
| `\|` | saturating: the closest value of the type |
| `?` | the wrapped result, and a `bool` that says whether it overflowed |

```xe planned
let u8 a = 200;
let u8 b = 100;
let u8 saturated = a +| b;              // planned: 255
let u8 sum, bool overflowed = a +? b;   // planned: 44, true
```
