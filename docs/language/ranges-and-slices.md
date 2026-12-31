# Ranges and Slices

A range counts through integers in a `for` loop. Inside `[]` it picks
elements: `@a[1 until 3]` makes a slice of them, and `a[last to 0]`
without `@` is a range place, the elements one by one in any direction or
step. For text, see [Text](text.md).

## Range

A range counts through integers. It is written in the header of a `for`
loop (see [Control Flow](control-flow.md)); it is not a value yet, so it
cannot be stored or passed around.

```xe
let i32 n = 12;
let i32 a = 5;
let i32 b = 1;
for i32 i in 0 to 10 { }      // 0, 1, .. 10: `to` includes the end
for i32 i in 0 until 10 { }   // 0, 1, .. 9: `until` stops before it
for i in 0 until n by 4 { }   // 0, 4, 8, ..
for i in a to b by -1 { }     // counts down
```

Both bounds have the same integer type and are evaluated once, the start
first. `by` takes a non-zero integer literal that fits that type.

### Direction

The direction of a range is always known at compile time, so a loop never
pays to find it out. One rule gives it, for loops and for ranges inside
`[]` (where [`last`](#last) may appear):

| Bounds | Direction |
|---|---|
| two literals | from the first to the second: `10 to 0` runs down |
| `last` and a constant on each side | compared the same way: `last - 1 to last - 3` runs down |
| a bare `last` as the start | down, whatever the end is: `last to k` |
| a bare `last` as the end | up, whatever the start is: `k to last` |
| `last` in the start, a literal end | down: `last - k to 0` |
| any other start with `last` in it | none shown: a `by` is required (`last - k to n`) |
| a start that is not a literal, and the end `0` | none shown: a `by` is required (`n to 0`) |
| anything else | up, unless a `by` says otherwise: `0 until n`, `i until j` |

A `by` gives the direction by its sign. It must agree with the bounds when
they show one: `10 to 0 by 2` would be empty, so it is an error, and so is
`0 to 10 by -2`.

```xe fails
for u8 i in 10 to 0 by 2 { }   // error: this range runs down, but its step is positive: write `by -2`
```

A range from a runtime bound to 0 was nearly always meant to count down,
and counting up it would be silently empty, so it says which it is:

```xe fails
fn down(u32 n) {
    for u32 i in n to 0 { }   // error: these bounds don't show which way the range runs: write `by -1` after them to run down, or `by 1` to run up
}
```

A range that counts up from a start past its end is empty: `for i in 0
until n` does nothing when `n` is zero or negative. Write `by -1` to count
down between two runtime bounds.

A slice, `@a[i until j]`, always runs up: it never needs a `by`, and a
range that shows it runs down is an error. That is the range `@` takes: in
`@a[i to j][0]`, `@` takes the address of an element, so `i to j` follows
the rule above.

A range never leaves its type: `for u8 i in 0 to 255` visits every `u8`
without overflowing, and a step stops at the last value it can reach
(`250 to 255 by 3` is 250, 253).

## `last`

Inside `[]`, `last` is the last index of what is being indexed, a `usize`:

```xe
let [4]i32 a = [1, 2, 3, 4];
let i32 x = a[last];          // 4
let i32 y = a[last - 1];      // 3
```

It refers to the innermost brackets around it: in `a[b[last]]` it is the
last index of `b`. Of an array it is a constant, and `last` of an empty
array is a compile error. Of a slice it is computed when the program runs,
and `a[last]` or `last - 1` of nothing is a runtime error. Elsewhere,
`last` is a keyword: it cannot name a variable, but it can name a field or
a method, as every keyword can.

There is no `length` keyword: the number of elements is `a.length`.

## Ranges inside `[]`

Inside `[]`, a range picks elements:

- `a[i until j]`: from `i` up to, not including, `j`.
- `a[i to j]`: from `i` up to and including `j`.
- `a[i to last]`: from `i` to the end. `a[0 to last]` is every element,
  and it is empty, not an error, when there are none.

The [direction](#direction) follows the same rule as in a loop, so `a[last
to 0]` is the elements from the last to the first.

A bare `last` as a bound computes no index: when there are no elements,
`a[last to last]`, `a[last to 0]` and `a[0 to last]` are empty, of a slice
and of an empty array alike. The other bound is still checked: `a[last
to 5]` of nothing is an error, as `a[5 to last]` is. `a[last]` alone and
arithmetic on `last` still need elements: `last - 1 to 0` of nothing is an
error, as `a[last]` is.

An empty range is valid whenever its bounds are within the elements or at
their end, whichever way it runs: `a[j until j]` and `a[j until j by -1]`
are empty for every `j` from 0 to `a.length`. As in a loop, a `by` must
agree with the bounds when they show a direction:

```xe fails
let [8]i32 a = [1, 2, 3, 4, 5, 6, 7, 8];
for i32 x in a[last to 0 by 2] { }   // error: this range runs down, but its step is positive: write `by -2`
```

Bounds are checked before any element is reached: `i until j` needs
`0 <= i <= j <= length`, and `i to j` needs `j < length` and
`i <= j + 1`, computed without overflow. A range that runs down is
checked as the mirror: `j to i` down needs `j < length` and
`i <= j + 1`, and `last to i` needs `i <= length`. Every bound is from 0
to the length whichever way the range runs, so `last until -1` is an error,
unlike in a loop over numbers: write `last to 0`. Constant bounds out of
range are compile errors.

## Slices

A slice is a view of contiguous elements: a pointer to the first and
their number. `[]T` reads them; `[]mut T` may also change them.

```xe
var [6]i32 a = [1, 2, 3, 4, 5, 6];
let []mut i32 middle = @a[1 to 4];
middle[0] = 20;                   // a[1]
let []i32 all = @a;               // every element
let []i32 tail = @all[3 to last]; // a slice of a slice
let usize n = tail.length;        // 3
let *i32 p = tail.pointer;        // the address of a[3]
```

`@` makes a slice when the destination is a slice type, of a whole array,
a range of one, or a slice. Like every `@`, it needs a destination type:
`let &[6]i32 r = @a;` is a reference to the whole array, and `@a` with
none is an error. A `&[N]T` converts to `[]T`, a `&mut [N]T`
to `[]mut T` or `[]T`, and a `[]mut T` to `[]T`; nothing converts the other
way.

A slice is indexed like an array, with a runtime bounds check, and takes
`last` and ranges inside `[]`. `.length` is a `usize`, and `.pointer` a
`*T` (`*mut T` for `[]mut T`); neither can be assigned. A slice is always
contiguous and ascending, step 1:

```xe fails
let [4]i32 a = [1, 2, 3, 4];
let []i32 s = @a[last to 0];   // error: a slice is contiguous and ascending; loop over the range or copy it
```

`for` walks a slice like an array (`for &mut i32 x in s` changes the
elements of a `[]mut i32`). `==` and `!=` compare two slices of the same
element type: same length, then each pair of elements. A slice cannot
cross into C: an `extern fn` takes `s.pointer` and `s.length` as separate
arguments.

### Borrowing

A slice borrows what it refers to, like a reference: a `[]mut` is
exclusive. Two slices of one array whose bounds are constants and do not
overlap are separate places, as `a[0]` and `a[1]` are:

```xe
var [8]i32 a = [0 repeat 8];
let []mut i32 low = @a[0 until 4];
let []mut i32 high = @a[4 to last];
low[0] = high[0];
```

Runtime bounds may overlap anything. A function returning a slice of a
parameter, `@p[0 until 4]`, is summarized as returning part of all of `p`:
the caller cannot change any of `p` while the result is used. A slice or
`str` only stored in a parameter is different: a method returning
`@self.src[i until j]`, where `src` is a `str` field, returns a view of the
text, so `self` may change while the result is used, and the text may not.

## Range places

Without `@`, `a[range]` is a sequence of element places, in any direction
or step. They are copied, compared and walked element by element; nothing
is copied anywhere else first.

```xe
//# from std import print;
var [6]i32 a = [1, 2, 3, 4, 5, 6];
var [6]i32 b = [0 repeat 6];
b[0 to last] = a[last to 0];         // 6 5 4 3 2 1
b[0 until 3] = a[0 until 6 by 2];    // 1 3 5 3 2 1
a[0 until 5] = a[1 until 6];         // overlap, same direction: 2 3 4 5 6 6
for i32 x in a[last to 0 by -2] { print(x as i128); }   // 6 5 3
let [5]i32 p = [1, 2, 3, 2, 1];
let bool same = p == p[last to 0];   // a palindrome
```

### Copies

`a[range] = value` copies the elements of `value` (another range place,
an array, a slice, or an array literal) into those of the range, first to
first. Both have the same element type and the same number of elements:
a compile error when both are known, a runtime error otherwise, before
anything is stored.

A copy reads every element before storing over it, as a parallel
assignment does, and only shapes the compiler can copy in place are
allowed, so a copy never needs a hidden buffer (a large one could overflow
the stack, especially in a kernel):

- Ranges that share no element are copied directly.
- Overlapping ranges that both run up by one, or both down by one, are
  copied in the direction that reads each element before it is stored
  over.
- Any other copy that may share elements is a compile error.

Two ranges by one in the same direction are copied as one block of
memory, with `memcpy`, or `memmove` when they may overlap, even in a
debug build. Reversed and strided copies go element by element, and so
do copies of elements holding references.

```xe fails
var [8]i32 a = [1, 2, 3, 4, 5, 6, 7, 8];
a[0 to last] = a[last to 0];   // error: these ranges may share elements, and copying them would need a buffer; ranges of one array are copied over each other only both up or both down one by one
```

Two places in different arrays never share elements, nor do two
different variables, two fields, or two slices one of which is a
`[]mut` (the borrow check keeps them apart). Within one array, constant
bounds decide (`to last` and `until 8` are the same end of an `[8]T`);
runtime bounds may overlap. Where the ranges lie may also be unknown:
two raw pointers may lead to one array, and a range of a range is not
compared with its array. Such copies are allowed only when they are by one
in the same direction and their elements hold no reference, so that they
are a `memmove`, which compares the addresses themselves.

### Comparisons and loops

`==` and `!=` between range places (or a range place and an array, slice
or literal) compare element by element without building anything:
different numbers of elements are unequal, never an error, as for
slices. `for` walks a range place in
its order: `for &mut i32 x in a[0 to last by 3]` changes every third
element.

A range that runs up by one is also a place of its own:
`a[1 until 3][0]` is `a[1]`. One that runs down or by a step has no
indices of its own.

### Not yet

Updating every element (`a[0 until 4] += 1`) and range places in a
multiple assignment (`a[0 until 7], a[7] = a[1 until 8], a[0]`, a
rotation) are "not supported yet". Range places of a `str` are an error:
reversing bytes would break its characters; use `.bytes()`.
