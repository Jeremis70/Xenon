# Memory Model

This page describes the current documented state of Xenon memory semantics.

## Current guarantees

- Every write is checked against the mutability of what it writes: see
  [Mutability](#mutability).
- A `&mut` is exclusive and a `&T` is read-only while it is used, and a
  reference may not outlive what it refers to: see
  [Borrow check](#borrow-check).
- No ownership model is specified yet.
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
*view*) cannot be compared with `==`.

References are non-owning and are intended to provide borrowed access rather
than allocation or destruction. They do not replace the ownership of the
referred-to value.

## Borrow check

Xenon has no lifetime syntax. The borrow check works out how long each
reference is used from the program itself.

### The rule

At any point, a place has either any number of live `&T` loans, or exactly
one live `&mut T` loan, never both. A `&mut` is **exclusive**: while it is
live, the place is reached through it only, neither read nor written any
other way. While a `&T` is live, the place is not written.

```xe
var i32 x = 1;
let &mut i32 m = @x;
let i32 y = x;   // error: cannot read `x` while it is borrowed exclusively (`&mut`)
m = 2;
```

Errors show where the loan was taken, the conflicting access, and the later
use that keeps the loan alive.

### Borrows end at their last use

A loan lasts from where it is taken to the last use of a reference that
carries it, not to the end of the block:

```xe
var i32 x = 1;
let &mut i32 m = @x;
m = 2;   // the last use of `m`
x = 3;   // fine: the loan has ended
```

This holds path by path: a loan is live at a point only if some path from
that point reaches a use of it. Here the loan taken by `find` is returned
on one path, and `m` is changed on the other:

```xe
struct Map { [4]i32 values; u32 count; }

fn find(&Map m, u32 k) -> &i32 { return @m.values[k]; }

fn insert(&mut Map m, u32 k)
{
    m.values[k] = 1;
    m.count += 1;
}

fn get_or_insert(&mut Map m, u32 k) -> &i32
{
    let &i32 v = find(m, k);
    if v > 0 { return v; }   // the loan escapes on this path only
    insert(m, k);            // fine: on this path, `v` is not used again
    return @m.values[k];
}
```

### Reborrows

Copying a `&mut` is a reborrow, never a move: the copy takes a new loan
through the original. Loans form a stack: while the copy is live, the
original cannot be used; after the copy's last use, it can again.

```xe
struct Node { i32 value; }

fn update(&mut Node a)
{
    var &mut Node b = a;
    b.value = 5;   // the last use of `b`
    a.value = 6;   // fine: `a` can be used again
}
```

```xe fails
struct Node { i32 value; }

fn update(&mut Node a)
{
    var &mut Node b = a;
    a.value = 6;   // error: cannot write `a.value` while `a` is borrowed exclusively (`&mut`)
    b.value = 5;
}
```

Passing `a` to a `&mut` parameter is a reborrow too, for as long as the
call's result uses it. Copying a `&T` copies its loan: shared loans may
overlap.

Assigning a new reference to a variable ends the reborrows taken through
its old one: they can no longer be reached through it. A copy taken before
keeps the loan of what the old reference referred to:

```xe
var i32 x = 1;
var i32 y = 2;
var &mut i32 p = @x;
let &mut i32 q = p;
p = @y;
p = 3;   // fine: `p` refers to `y` now
q = 4;
```

A `&mut` cannot be copied out of memory reached through a `&`. The `&`
only lets that memory be read, and two `&` to it would give two ways to
write what the `&mut` refers to:

```xe fails
struct Cell { &mut i32 r; }

fn read(&Cell c) -> i32
{
    let &mut i32 m = c.r;   // error: cannot copy the `&mut` in `c.r`: it is reached through `c`, which is read-only (`&`)
    return m;
}
```

### Two-phase borrows

The `&mut` a call takes of an argument is only reserved while the other
arguments are evaluated, and takes effect when the call starts. This holds
for a method's receiver, for `@place` passed to a `&mut` parameter, and for
a `&mut` variable passed on. Until the call the place may be read, and
borrowed `&T`, but not written:

```xe
struct List { [4]u32 items; u32 length; }

impl List
{
    fn push(&mut self, u32 v)
    {
        self.items[0] = v;
        self.length += 1;
    }
}

fn reset(&mut List list) -> u32
{
    list.length = 0;
    return 0;
}

var List list = List(items = [0 repeat 4], length = 0);
list.push(list.length);    // fine: `list` is only read before the call
list.push(reset(@list));   // error: cannot borrow `list` exclusively (`&mut`) while it is borrowed
```

A call among the arguments may read the reserved place through a `&T`,
not take it `&mut`, even to read it:

```xe fails
struct List { [4]u32 items; u32 length; }

fn add(&mut List l, u32 v) { l.length += v; }
fn peek(&mut List l) -> u32 { return l.length; }

fn twice(&mut List a)
{
    add(a, peek(a));   // error: cannot borrow `a` exclusively (`&mut`) while it is borrowed
}
```

```xe
struct List { [4]u32 items; u32 length; }

fn add(&mut List l, u32 v) { l.length += v; }
fn size(&List l) -> u32 { return l.length; }

fn twice(&mut List a)
{
    var List list = List(items = [0 repeat 4], length = 0);
    add(@list, list.length);   // fine
    add(a, a.length);          // fine: `a` is passed on, reserved too
    add(a, size(a));           // fine: a call among the arguments may read it
}
```

When the call starts, all its `&mut` arguments take effect together, so
two of them may not overlap, and neither may a `&T` argument and a `&mut`
one, even if the callee only reads them:

```xe fails
struct Node { i32 value; }

fn copy(&mut Node dst, &Node src) { dst.value = src.value; }

fn same(&mut Node n)
{
    copy(n, n);   // error: cannot borrow `n` exclusively (`&mut`) while it is borrowed
}
```

An assignment is alike: its target is located first, and only reserved
while the value is evaluated, so the value may read it:

```xe
fn rotate(&mut [3]i32 a)
{
    a[0] = a[2];       // fine: `a` is only read before the write
    a[1, 2] = a[0];
}
```

### Places

Distinct fields of a struct or tuple are separate places, at any depth, so
`&mut` loans of `r.width` and `r.height` may be live together. Elements of
an array are separate places when both indices are known at compile time
and differ: `a[0]` and `a[1]`, `m[0][1]` and `m[0][2]`. An index is known
when it is a literal, an expression of known values, or a `let` given one.
Otherwise the elements of an array count as one place: a loan of `a[i]`
conflicts with any use of `a[j]`, or of `a[0]`. A parallel assignment
reads values and takes no loans.

```xe
struct Rect { i32 width; i32 height; }

var Rect r = Rect(width = 1, height = 2);
let &mut i32 w = @r.width;
let &mut i32 h = @r.height;   // fine: another field
w = 3;
h = 4;

var [2]i32 a = [1, 2];
let &mut i32 first = @a[0];
let &mut i32 second = @a[1];  // fine: another element
first = 3;
second = 4;
a[0], a[1] = a[1], a[0];      // fine: no loans
```

```xe fails
fn pick(u32 i) -> i32
{
    var [2]i32 a = [1, 2];
    let &mut i32 some = @a[i];
    let &mut i32 first = @a[0];   // error: cannot borrow `a[0]` exclusively (`&mut`) while `a[_]` is already borrowed exclusively
    first = 3;
    return some;
}
```

What a function does to an element is not told apart this way: a call
that writes `a[1]` through a `&mut` to `a` conflicts with a loan of
`a[0]`.

A `for` loop over an array that is a place borrows it (`&T`), and reads an
element through that borrow at the start of every iteration, so the body
cannot write the array while another iteration may follow. A loop over a
range of indexes does not borrow it:

```xe
var [3]u8 a = [1, 2, 3];
var u8 sum = 0;
for x in a
{
    sum += x;
    a[0] = 0;   // error: cannot write `a[0]` while `a` is borrowed
}
for u32 i in 0 until 3
{
    a[i] = 0;   // fine
}
```

The borrow ends at its last use like any other: after an unconditional
`break`, no element is read again, and a loop without a variable
(`for _ in a`) reads none, so their bodies may write the array.

### Views

A struct, tuple or array holding references is a *view*. Each part of a
view carries its own loans: using `p.a` keeps only the loans of `p.a`
live, while copying, passing or returning all of `p` keeps all of them.

```xe
struct Pair { &mut i32 a; &mut i32 b; }

var i32 x = 1;
var i32 y = 2;
var Pair p = Pair(a = @x, b = @y);
p.a = 3;
y = 5;   // fine: `p.b`, which borrows `y`, is not used again
x = 6;   // error: cannot write `x` while it is borrowed exclusively (`&mut`)
p.a = 4;
```

Assigning a reference field ends the loan of the reference it replaces:
no part of the view holds it any more. A copy of the view, or of the
field, taken before keeps it:

```xe
struct View { &i32 r; }

fn show(View v) {}

var i32 x = 1;
var i32 y = 2;
var View v = View(r = @x);
v.r = @y;   // `v` no longer borrows `x`
x = 3;      // fine
show(v);
```

```xe fails
struct View { &i32 r; }

fn show(View v) {}

var i32 x = 1;
var i32 y = 2;
var View v = View(r = @x);
let View before = v;
v.r = @y;
x = 3;   // error: cannot write `x` while it is borrowed
show(before);
```

This holds for nested fields, tuple elements and array elements at
constant indices. An element at a runtime index may be any of them, so
assigning it ends nothing. A loan ends only if every path to a point ends
it: a field assigned in one branch of an `if`, or in a loop that may not
run, still holds its old loan after it. A part of a view stops at a
reference: what a reference field points to is covered by that field's
loans, whatever part of it is used.

### Calls

The check looks at one function at a time. At a call, it knows what the
callee does with its arguments from the callee's *summary*:

- which arguments a returned reference or view may point into, and, for a
  reference argument, which part of what it refers to: the result keeps
  the loans of those parts live while it is used;
- which arguments' references the callee may store in what each `&mut`
  argument refers to: they stay borrowed while that is used;
- which parts of what a reference argument refers to the callee reads or
  writes: the call conflicts only with loans of those parts. Through a
  `&mut` argument, those parts are taken exclusively when the call starts,
  even the ones the callee only reads; through a `&T`, they are only read.

The summary of a function is worked out from its body, through the calls
it makes, recursive ones too, across the files of the program and through
import cycles. A function without a body gets the summary that assumes the
worst of its signature: the result may point into every reference argument,
all of what it refers to, every `&mut` argument may receive every other
argument's references, and the callee may write all of what its `&mut`
arguments refer to.

A function another package sees (one that std's API file exports, or a
`pub` member of a struct it exports) gets that summary too, so that its
body is not part of its interface: changing the body of `std`'s functions
never breaks a caller. A `pub` function used only by other files of its own
package keeps the summary of its body, since the package is always compiled
as a whole.

```xe
fn first(&[2]i32 a, &[2]i32 b) -> &i32 { return @a[0]; }

var [2]i32 arr = [1, 2];
var [2]i32 other = [3, 4];
let &i32 r = first(@arr, @other);
other[1] = 5;   // fine: the result does not point into `other`
arr[1] = 5;     // error: cannot write `arr[1]` while `arr[_]` is borrowed
let i32 v = r;
```

A result borrows only the part of an argument it may point into. Taking
`@b.count` counts, even if nothing is read; so do copies of the
parameter, local variables holding such a reference, nested calls, struct
fields of the result and every path that returns. An element at any
index is `[_]`, all the elements:

```xe
struct Bag { [4]u32 items; u32 count; }

impl Bag
{
    fn count_ref(&self) -> &u32 { return @self.count; }
}

fn use_count(&u32 c) {}

fn reset(&mut Bag b, [4]u32 other)
{
    let &u32 c = b.count_ref();
    b.items = other;   // fine: `c` only points into `b.count`
    b.count = 5;       // error: cannot write `b.count` while it is borrowed
    use_count(c);
}
```

A reference read from a reference field of an argument, like `return
h.r;`, covers that field and everything behind it.

A method that only touches some fields of `self`, through `&mut self` or
`&self`, conflicts with loans of those fields only. Through `&mut self`,
a field it only reads is still taken exclusively: a `&mut` is the only
way to reach what it refers to while it is used, even if it only reads,
and code may rely on that.

```xe
struct Bag { [2]i32 items; u32 count; }

impl Bag
{
    fn bump(&mut self) { self.count += 1; }
    fn clear(&mut self) { self.items[0] = 0; }
    fn first(&mut self) -> i32 { return self.items[0]; }
}

fn walk(&mut Bag b)
{
    for i32 item in b.items
    {
        b.bump();                // fine: `bump` only touches `b.count`
        b.clear();               // error: cannot borrow `b` exclusively (`&mut`) while `b.items` is borrowed
        let i32 f = b.first();   // error: cannot borrow `b` exclusively (`&mut`) while `b.items` is borrowed
    }
}
```

A function's reference parameters are narrowed the same way:

```xe
struct List { [4]u32 items; u32 length; }
struct Bag { List items; u32 count; }

fn count_of(&Bag b) -> u32 { return b.count; }
fn size_of(&Bag b) -> u32 { return b.items.length; }

fn fill(&mut Bag b)
{
    var &mut List items = @b.items;
    var u32 n = count_of(b);   // fine: `count_of` only reads `b.count`
    n += size_of(b);           // error: cannot borrow `b` while `b.items` is borrowed exclusively (`&mut`)
    items.length = n;
}
```

Only the reference the call itself takes is narrowed this way: a method's
receiver, an `@place` argument, or a reference variable passed on. The
result is narrowed the same way: a loan of what the argument refers to
becomes a loan of the part the result points into, and the loans of other
references, followed to reach the argument, are kept whole.

A view passed by value carries its loans the same way. A function may not
store into what a parameter refers to a reference into that same place:

```xe fails
struct S { &i32 r; i32 v; }

fn link(&mut S s)
{
    s.r = @s.v;   // error: cannot store a reference into what parameter `s` refers to in that same place
}
```

### Storage

A reference must not outlive what it refers to. Locals and temporaries end
with their block or with the function, and so do parameters passed by
value:

```xe fails
fn f() -> &i32
{
    let i32 x = 1;
    return @x;   // error: cannot return a reference to `x`: it is a local variable and ends with the function; return its value instead
}
```

```xe
var i32 x = 1;
var &i32 r = @x;
if x > 0
{
    let i32 inner = 3;
    r = @inner;   // error: a reference to `inner` is used after its block ends; declare `inner` outside the block to keep it
}
let i32 y = r;
```

The same goes for storing such a reference where the caller can see it,
through a parameter's reference. A reference into memory reached through a
reference parameter may be returned or stored (`return @p.items[i];` with
`p` a `&T`), and so may one carried in by a view parameter. For a by-value
parameter the fix is to take the parameter by reference.

A call's result borrows the part of an argument it may point into. A copy
of a `&T`, `[]T` or `str` the argument only stores borrows what that view
refers to instead, so the argument is free again after the call:

```xe
struct Lexer { str src; usize pos; }
impl Lexer { fn word(&mut self) -> str { self.pos += 1; return self.src; } }
fn two_words() {
    var Lexer l = Lexer(src = "ab", pos = 0);
    let str a = l.word();
    let str b = l.word();   // fine: `a` points into the text, not into `l`
    let str c = a;
}
```

### Raw pointers

Raw pointers are not tracked. Taking one (`@x` into a `*T` or `*mut T`, or
`r as *mut T`) is a use of the place at that moment, a write for a `*mut`,
and nothing is checked after that:

```xe
var i32 x = 1;
let *mut i32 p = @x;
let *mut i32 q = @x;   // fine: raw pointers may alias
*p = 2;
*q = 3;
```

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
- writability checks, exactly-once `let`, and the borrow check above,
- `==` / `!=` between two pointers of the same type,
- `as` casts between pointers (`*T as *U`, including changes of `mut`),
  from references to pointers to their target (`&T as *T`,
  `&mut T as *mut T`), and between pointers and `usize` (`*T as usize`,
  `usize as *T`), which copy the bits.

What is **not** implemented and must not be relied upon:

- validity checking of raw pointers,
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
- aliasing guarantees and undefined behavior boundaries,
- value vs object identity semantics.
