# Control Flow

This page documents loop and branch forms currently present in the language notes.

## Loops

```xe
while (condition) { ... }
do { ... } while (condition);
loop { ... }
for x in items { ... }
repeat 10 { ... }
```

There is no C-style `for (init; condition; update)`: a `while` loop covers it.

## `for`

A `for` loop runs its body once per element of an array or of an integer
range (see [Ranges and Slices](ranges-and-slices.md)).

```xe
for x in bytes { ... }            // x has the element type
for i in 0 until n { ... }        // i has the type of n
for u8 i in 0 to 255 { ... }      // both bounds are literals: write the type
for u8 _ in 0 until 3 { ... }     // no loop variable
```

The type of the loop variable may be left out. It is the element type of
the array, or the type of whichever range bound has one. When both bounds
are bare literals nothing gives the range a type, so it must be written. A
written type is checked against the elements.

An array is walked in place, exactly like the index loop one would write by
hand: each element is copied into the loop variable when its iteration
starts, so a write to the array is seen by the iterations after it. Which
array is walked, and the bounds of a range, are evaluated once, before the
loop.

`break` and `continue` work as in `while`; `continue` moves on to the next
element. The loop variable cannot be assigned.

### `with`, `where` and `while`

Any number of `with`, `where` and `while` clauses may follow, in any order.

```xe
for number in numbers with index where number.is_prime() with nth {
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
repeat 3 { beep(); }
```

`for` and `repeat` cost nothing over the `while` loop they stand for.

## Break and continue

```xe
break;
break label;
break value;
break label value;

continue;
continue label;
```

## Loop labels

```xe
label: while (condition) {
    // ...
    break label; // breaks out of the labeled loop
    continue label; // continues the next iteration of the labeled loop
}
```

## Loop values

Loops may produce values through `break`. 

```xe
u8 x = while (condition) {
    if (condition) { break 5; }
} break 0; // If the loop exits without hitting a `break` with a value, this is the result.
```

## Loop `else`

```xe
while (condition) {
    // body
} else {
    // runs only if the loop never executed
}
```

## Loop with everything at once:

```xe
outer: u8 outer_value = while (condition) {
    // body
    inner: u8 inner_value = while (condition) {
        // body
        if (condition) { continue inner; }
        if (condition) { break inner 5; }
    } else {
        // runs only if the inner loop never executed
    }
} else {
    // runs only if the loop never executed
} break 0;
```     

## Conditional expressions

See [Syntax Basics](syntax-basics.md) for `if` statement and expression forms.
