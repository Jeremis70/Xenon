# Control Flow

This page documents loop and branch forms currently present in the language notes.

## Loops

```xe sketch
while (condition) { ... }
do { ... } while (condition)
loop { ... }
for x in items { ... }
repeat 10 { ... }
```

There is no C-style `for (init; condition; update)`: a `while` loop covers it.

## `for`

A `for` loop runs its body once per element of an array, a slice, a range
place such as `a[last to 0]`, or an integer range (see
[Ranges and Slices](ranges-and-slices.md)).

```xe
let [3]u8 bytes = [1, 2, 3];
let i32 n = 10;
for x in bytes { let u8 b = x; }        // x has the element type
for i in 0 until n { let i32 j = i; }   // i has the type of n
for u8 i in 0 to 255 { }                // both bounds are literals: write the type
for u8 _ in 0 until 3 { }               // no loop variable
```

The type of the loop variable may be left out. It is the element type of
the array, or the type of whichever range bound has one. When both bounds
are bare literals nothing gives the range a type, so it must be written. A
written type is checked against the elements.

An array is walked in place, without copying it: each element is copied
into the loop variable when its iteration starts. The loop borrows the
array while it may still read an element, so the body cannot write it
(see the [borrow check](../semantics/memory-model.md#borrow-check)); a
loop over a range of indexes can. Like any borrow, it ends at its last
use: after an unconditional `break`, or in a loop without a variable,
which reads no element, the array can be written. Which array is walked,
and the bounds of a range, are evaluated once, before the loop.

### Reference loop variables

The written type of the loop variable says what it is: the element type
for a copy of each element, `&T` for a reference to it, and `&mut T` for
a reference that changes it.

```xe
var [3]i32 values = [1, 2, 3];
for &mut i32 v in values { v *= 2; }   // 2, 4, 6
var i32 total = 0;
for &i32 v in values { total += v; }
```

The loop borrows the array `&mut` when its variable gives mutable access
into it: a `&mut T` variable, or a copy of an element that holds a
`&mut`, such as `for &mut i32 r in refs` over an array of `&mut i32`
(which writes through each reference, not into the array). Otherwise it
borrows it `&`. A `&mut` variable needs an array that can change, and a
copy variable cannot be assigned:

```xe fails
let [3]i32 values = [1, 2, 3];
for &mut i32 v in values { }   // error: `values` is `let`; declare it with `var` to change it through a reference
```

An array that is no variable, such as one a function returns, is gone
after the loop, and so would be the changes: a `&mut` loop over it is an
error. A `[]mut T` or `&mut [N]T` result refers to elements that outlive
it, and a `&mut` loop over it changes them.

```xe fails
fn three() -> [3]i32 { return [1, 2, 3]; }
fn main() {
    for &mut i32 v in three() { v = 0; }   // error: a `&mut` loop over a temporary array would lose the change; store it in a `var` first
}
```

`break` and `continue` work as in `while`; `continue` moves on to the next
element. The loop variable cannot be assigned.

### `with`, `where` and `while`

Any number of `with`, `where` and `while` clauses may follow, in any order.

```xe
//# fn is_prime(u32 n) -> bool {
//#     var u32 d = 2;
//#     while d * d <= n { if n % d == 0 { return false; } d++; }
//#     return n > 1;
//# }
let [6]u32 numbers = [4, 2, 9, 3, 5, 8];
for number in numbers with index where is_prime(number) with nth {
    // runs for every prime; `index` is its position in `numbers`,
    // `nth` counts the primes found so far
}
```

- `with name` counts the elements that reach the clause, from 0. Before any
  `where` that is the index of the element; after one it numbers the
  elements that passed. The counter is a `usize` unless a type is written
  (`with u8 i`). Counting more elements than its type holds panics.
- `where condition` skips the element when the condition is false.
- `while condition` ends the loop at the first element for which the
  condition is false. That element's body does not run.

```xe
let [6]i32 readings = [3, -1, 4, 0, 5, 6];
for x in readings with i while x != 0 where x > 0 with k {
    // stops at the first 0 and skips the negative readings before it;
    // `i` is the position of `x`, `k` counts the positive readings so far
}
```

A clause sees the loop variable and the `with` names before it, not those
after. Counters cannot be assigned.

There is no `until` clause, because `for x in a until b` is a range. Write
`while not condition` instead.

### Order of evaluation

For each element:

1. Look at the element without taking it from what is being walked.
2. Evaluate the clauses from left to right.
3. Take the element right after the last `while`, or before the first
   clause when there is no `while`. Later clauses and the body see the
   element taken.
4. A `where` that fails moves on to the next element, taking this one
   first if it has not been taken yet.
5. A `while` that fails ends the loop and leaves the element where it is.

An element that a `where` skips or a `while` stops reaches no clause after
it. Ranges and arrays start over in every loop, so for them taking an
element only matters to the order above. The rule exists for iterators
that outlive a loop, which are planned: an element a `while` stops will
still be there for the next loop over the same iterator.

## `repeat`

`repeat count { ... }` runs its body `count` times, with no loop variable.
The count is any integer, evaluated once. A negative literal is an error; a
negative value at runtime runs the body zero times.

```xe
var u32 beeps = 0;
repeat 3 { beeps += 1; }
```

`for` and `repeat` cost nothing over the `while` loop they stand for.

## Break and continue

```text
break;
break label;

continue;
continue label;
```

`break` leaves a loop. `continue` starts its next iteration: a `for` loop
moves on to the next element, and a `do` loop tests its condition first.
Without a label, both act on the innermost loop.

## Loop labels

A label names a loop. It is written before the loop, followed by `:`, and
any loop can have one: `loop`, `while`, `until`, `do`, `for` and `repeat`.
From anywhere inside that loop, even inside loops nested in it,
`break label;` and `continue label;` act on the labeled loop.

```xe
var u32 count = 0;
rows: for u32 row in 0 until 10 {
    for u32 col in 0 until 10 {
        if col > row { continue rows; }    // go on with the next row
        if row * col == 42 { break rows; } // leave both loops
        count++;
    }
}
```

Only loops can be labeled. A label is visible only inside its loop. It
cannot reuse the label of a loop around it, but loops side by side may
share one.

## Loops produce no value

Loops are statements. A loop cannot be used as a value, and `break` takes
no value:

```xe
let bool done = true;
loop {
    if done { break 5; }    // error: loops don't produce values; assign a variable or return from a helper function
}
```

To get a result out of a loop, assign a variable declared before it:

```xe
let [5]i32 readings = [3, -1, 4, 0, 5];
var bool has_negative = false;
for x in readings {
    if x < 0 {
        has_negative = true;
        break;
    }
}
```

or put the loop in a helper function and `return` the result from inside
it:

```xe
fn first_multiple(u32 factor, u32 above) -> u32 {
    var u32 n = above + 1;
    loop {
        if n % factor == 0 { return n; }
        n++;
    }
}
```

## Everything at once

```xe
let bool condition = true;
var u8 outer_value = 0;
outer: while condition {
    // body
    inner: while condition {
        // body
        if condition { continue inner; }
        if condition {
            outer_value = 5;
            break outer;
        }
    }
}
```

## Conditional expressions

See [Syntax Basics](syntax-basics.md) for `if` statement and expression forms.
