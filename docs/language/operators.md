# Operators

This page lists currently documented operator families and overflow suffix modes.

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

A result that does not fit the base's type is an overflow, like `*`: a
constant expression such as `2 ** 64` in `u64` is a compile error. At
runtime it panics at `-O 0` and wraps at higher optimization levels. The
computation takes one step per bit
of the exponent.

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

`value as Type` converts a value to another type. A cast is exact or it
panics; see [Conversions](types.md#conversions) for the rules.

`as` binds tighter than every binary operator except `**`, and looser than
`**` and the prefix operators. Casts chain left to right:

| Expression | Parses as |
| --- | --- |
| `a + b as u8` | `a + (b as u8)` |
| `-x as i64` | `(-x) as i64` |
| `*p as usize` | `(*p) as usize` |
| `x as u16 as u8` | `(x as u16) as u8` |
| `t.0 as u8` | `(t.0) as u8` |

Note that `-x as i64` negates before casting: for an unsigned `x`, write
`-(x as i64)`.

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
| `and` | Logical AND |
| `or` | Logical OR |
| `xor` | Logical XOR |
| `not` | Logical NOT |
| `==`, `!=` | Equality and inequality (also element-wise on tuples) |
| `<`, `>`, `<=`, `>=` | Comparison |

## Assignment variants

- Compound assignment includes arithmetic and bitwise forms (for example `+=`, `**=`, `&=`, `>>=`).
- Parallel assignment `a, b = b, a` evaluates every value before storing
  any; see [Syntax Basics](syntax-basics.md#tuples-and-parallel-assignment).
- Increment/decrement (`++`, `--`) are statement-only in the draft notes.

## Overflow modes

Draft suffixes for overflow-sensitive operations:

| Suffix | Behavior |
| --- | --- |
| none | default behavior (may overflow) |
| `%` | wrapping |
| `|` | saturating |
| `?` | checked (returns result + overflow flag) |

Example:

```xe planned
let u8 a = 20;
let u8 b = 10;
let u8 sum = a + b;
let u8 wrapped = a +% b;               // planned: wrapping
let u8 saturated = a +| b;             // planned: saturating
let u8 checked, bool overflow = a +? b; // planned: checked
```

Combined suffixes are documented as possible (`+%?`, `+|?`).
