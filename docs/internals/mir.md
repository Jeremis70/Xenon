# MIR

MIR (mid-level IR) is the control-flow-graph representation of Xenon
functions. Its design follows rustc's MIR. It lives in
`compiler/src/middle/mir/`.

## Why MIR

- **Backend independence.** Backends translate a small, closed set of
  primitives and never see the AST. A Cranelift or custom backend only has
  to implement those primitives.
- **One place for control flow.** `for` loops, generators, short-circuiting,
  and early returns all lower to blocks and jumps. Flow-sensitive checks and
  optimizations are written once, over MIR.
- **Explicit semantics.** Evaluation order, temporaries, implicit casts, and
  runtime checks are explicit statements, so they can be inspected with
  `pretty` and verified.

## Vocabulary

A `Body` is one function:

- **Locals** (`_0`, `_1`, ...). `_0` is the return place. `_1` to `_n` are
  the arguments. The others are user variables (with a `debug_name`) or
  temporaries. Every local has a type.
- **Basic blocks** (`bb0`, `bb1`, ...). Execution starts at `bb0`. Each block
  is a list of statements ended by exactly one terminator.
- **Statements**: `Assign(place, rvalue)`, `CopyElements { dst, src,
  may_overlap }`, `StorageLive`, `StorageDead`, `Nop`. `CopyElements`
  copies a range of contiguous elements over another of the same length
  (`llvm.memcpy`, or `llvm.memmove` when they may overlap). Its elements
  hold no reference, so analyses see it as `dst = copy src`
  (`StatementKind::assignment`).
- **Terminators**: `Goto`, `SwitchInt`, `Call`, `Assert`, `Return`,
  `Unreachable`, and `EndOfBody` (allowed only in the `Built` phase).
- **Places**: a local plus projections: `Deref`, as in `(*_1)`, and
  `Field(i)`, a tuple element or the struct field with that index in
  declaration order, as in `_1.0` or `(*_1).1`. Arrays use `Index(Local)`
  with a snapshotted integer local, or `ConstantIndex(u32)` for statically
  in-bounds elements. Visitors report index locals as reads.
- **Operands**: `copy place` or `const value`. Constants include tuples,
  such as `const (0_i32, false)` and the unit value `const ()`.
- **Rvalues**: `Use`, `UnaryOp`, `BinaryOp`, `Overflows`, `Cast`,
  `CastLoses`, `AddressOf`, and `Aggregate`, which builds a whole tuple or
  struct or array at once: `_2 = (copy _1, const true)`,
  `_2 = Rect(copy _1, copy _3)`, or `_2 = [copy _1, copy _3]`.
  A tuple's type is derived from its operands; a struct aggregate names its
  struct, and its operands are the fields in declaration order.
  An array aggregate records its element type and length; every operand
  must have that element type.
  All-zero arrays use the compact `ConstValue::ArrayZero` constant rather
  than storing one zero value per element, and `[7 repeat 64]` is one
  `ConstValue::Repeat`: `_1 = const [7_i32; 64]`. The backend writes it with
  `memset` when all its bytes are equal, by copying static data up to
  64 KiB, and with a loop above that.
- **`Unfilled`** (`_1 = unfilled [4]u8`) marks an array, or a tuple or
  struct holding one, whose parts the next statements write in place, all of
  them, before it is read. It generates no code. It makes the whole value
  initialized, as the element stores need, and ends the loans what it
  replaces held. Only `build/array.rs` emits it.
- **Struct definitions** live in the program's `StructTable`
  (`MirProgram::structs`), not in the type: `Type::Struct` only carries the
  `StructId` and the name. Whatever depends on the fields takes the table:
  `place_ty`, `rvalue_ty`, `Type::is_zero_sized`, `Constant::zero`. Methods
  and property getters are ordinary functions named `Rect.scale` and
  `Rect.area.get`, with the receiver as their first parameter.
- **Casts are exact or trap.** In `Built` and `Checked` MIR, a `Cast` whose
  target type cannot represent the value exactly traps (`LossyCast`). Runtime
  normalization makes that check an explicit `CastLoses` guard, a `bool`
  that never traps, after which the `Cast` is the raw conversion: truncate
  or extend, round to nearest, or copy the bits. The exception is
  `Truncate`, which keeps the low bits and never traps.
- **Tuples, structs, and arrays have no operators.** `BinaryOp` is only defined on
  scalars; MIR construction expands their `==` and `!=` (see below).

Example dump:

```text
// MIR for `add_one` (phase: built)
fn add_one(i32 _1) -> i32 {
    let i32 _0;
    let bool _2;
    debug x => _1;

    bb0: {
        StorageLive(_2);
        _2 = OverflowsAdd(copy _1, const 1_i32);
        assert(!copy _2, "attempt to add with overflow") -> bb1;
    }

    bb1: {
        _0 = Add(copy _1, const 1_i32);
        StorageDead(_2);
        return;
    }
}
```

## Phases

`Body::phase()` only moves forward (`advance_phase`):

| Phase | Guarantees |
| --- | --- |
| `Built` | Freshly lowered. `EndOfBody` marks paths that fall off the end. |
| `Checked` | Flow checks have passed. No `EndOfBody`. |
| `Runtime` | Runtime checks are explicit, and no rvalue or switch computes on a zero-sized integer. Ready for optimizations and backends. |

## Invariants

The builder guarantees that every block is terminated. `verify_body` and
`verify_program` check the rest and collect every violation:

- Every local, block, and scope index exists. A scope's parent precedes it.
- The signature matches the declaration: argument count, argument types, and
  return type.
- Every rvalue is well-typed by the rules in `typing.rs`, and its type equals
  the type of the place it is assigned to.
- Binary operands have identical types; shift amounts may be any integer.
- Constants match their type, and their values fit it on the target. This
  includes `usize`, `isize`, and addresses, through `TargetSpec`.
- A `SwitchInt` discriminant is a `bool` or an integer, and its values are
  distinct and in range. An `Assert` condition is a `bool`.
- A call matches its callee's declared arity, argument types, and return
  type.
- There are no storage markers on `_0` or on arguments.
- A construct appears only in a phase that allows it.

A verification error is a compiler bug, never a user error.

## Module map

| File | Role |
| --- | --- |
| `body.rs` | `Body`, `Local`, `BasicBlock`, scopes, `MirPhase`, cached predecessors. |
| `analysis/` | The dataflow engine, reachability, flow checks, the borrow check, local liveness, known-panic detection, and runtime-check normalization. |
| `build/` | Construction of built MIR from THIR (`build_mir`); see below. |
| `syntax.rs` | Statements, terminators, places, operands, rvalues, and their `Display`. |
| `program.rs` | `MirProgram`: function declarations (`FnDecl`) and bodies, in `DefId` order. |
| `typing.rs` | `place_ty`, `operand_ty`, `rvalue_ty`: the only typing rules. |
| `interpret.rs` | `eval_rvalue`: the only evaluation rules for operations on constants. |
| `../cast.rs` | `cast_kind` and `cannot_trap`: which casts exist and which need a runtime check. |
| `builder.rs` | `BodyBuilder`, the only way to create a `Body`. |
| `visit.rs` | `Visitor` and `MutVisitor`, generated from a single macro, with `PlaceContext`. |
| `traversal.rs` | `preorder`, `postorder`, `reverse_postorder`, `reachable_set`. |
| `verify.rs` | The invariant checker. |
| `pretty.rs` | Deterministic textual dumps. |

## Construction

`build::build_mir` lowers a `ThirProgram` to a `MirProgram` in the
`Built` phase. Functions keep their THIR `DefId`s. THIR has already been
checked, so a `LowerError` always means a compiler bug.

As in rustc, each expression is lowered in the *category* its consumer
needs:

| Category | Produces | Used for |
| --- | --- | --- |
| `as_place` | a `Place` | assignment targets, `@x`, reads of variables |
| `as_operand` | a constant or `copy place` | operator and call operands |
| `as_rvalue` | one `Rvalue` | the right-hand side of an assignment |
| `into(dest)` | writes into a *fresh* `dest` | calls, `a if c else b`, loops |

Each lowering function takes the current block and returns a `Flow`: either
`Continue(block, value)`, or `Diverge` when control never gets past the
construct. Statements after a diverging one are not lowered.

| File | Role |
| --- | --- |
| `build/mod.rs` | `build_mir`, `Builder`, `Flow`, `LowerError`. |
| `build/scope.rs` | Lexical scopes, storage markers, loop frames. |
| `build/expr.rs` | The expression categories and evaluation order. |
| `build/stmt.rs` | Blocks and statements. |
| `build/control_flow.rs` | `if`, loops, `break`, `continue`, `return`. |

## Flow analysis and runtime contracts

`analysis::analyze_program` verifies Built MIR, computes CFG reachability and
definite initialization, and advances the program to `Checked` only when all
reachable paths are valid. It diagnoses reachable fallthrough and reads of
locals that are not initialized on every incoming path. Arguments begin
initialized; `StorageLive` and `StorageDead` clear a local's initialized
state. Call destinations become initialized only on the normal-return edge.
Indirect places track initialization of their base pointer, not the memory
they point to. Tuples, structs, and arrays are initialized as a whole (by an
`Aggregate`, a call, or a constant); a store to one element requires the
whole value to be initialized already, so partial initialization is never
tracked. Taking a reference (`@ref _1`) reads the local, which must be
initialized; taking a pointer (`@raw _1`) neither reads nor writes it. Both
carry their mutability (`@ref mut _1`, `@raw mut _1`). The visitor reports
a shared borrow as a read (`NonMutatingUseContext::SharedBorrow`), a `&mut`
as `MutatingUseContext::MutBorrow`, and a pointer as
`AddressOf(Mutability)`. Known-panic detection still treats any borrow as a
possible write: a reference can be cast to a raw pointer.

A second, may-initialized analysis (the union at joins) checks
single-assignment locals (`LocalDecl::single_assignment`, a `let` declared
without a value): a store to one that may already hold a value is
`AssignedTwice`.

`analysis::borrowck` is the borrow check (the rules are in
[the memory model](../semantics/memory-model.md#borrow-check)). It runs on
Built MIR, one body at a time:

- `loans` collects every loan: each `@ref` and `@ref mut`, each copy of a
  value holding a `&mut` (a reborrow of `*p`, one per `&mut` the value
  holds), each `&mut T` cast to a `&T` (a shared reborrow), and one
  *parameter loan* per parameter carrying references, which stands for
  whatever the caller lent and never conflicts. A loan's place folds array
  indices into one element (`places::LoanPlace`), except constant ones
  (`Elem::Index`): before the check, `places::constant_indices` rewrites
  each index whose local `known_panics::constant_locals` gives a value
  (defined once, from constants, address never taken) into a
  `ConstantIndex`, in a copy of the body. Summaries are inferred from the
  bodies as built, so they keep `[_]`. The copy of a `&mut`
  into a compiler temporary assigned once and only used through, like the
  copy of a base reference indexing makes, borrows only the path its uses
  share: shared if it is only read through, two-phase if it is written
  through (`temp_use`). A compiler temporary is not copied again to index
  through it (`as_stable_place`): nothing can change it.

  A loan may be *narrowed* to a path below its place (`Loan::narrows`,
  `Loans::narrowed`, `Loans::root`): the same borrow, made by the same
  expression, of a smaller place. They are all made before the analysis.
  Each parameter loan is narrowed to every path below a reference in the
  body (`narrow_params`), for loads from the caller's memory and for the
  chain of a reference made through the parameter. At each call whose
  summary says the result points into part of an argument's target, the
  loans whose place is exactly what the argument refers to
  (`Loans::pointees`: `*arg`, and the place of the `@place` or reference
  copied into a local assigned once) are narrowed to that part, to a fixed
  point (`narrow_results`). Storage errors are reported once per root
  loan.

  Every loan also has a *deep twin* (`Loan::deep`, `Loans::deep`): the
  same borrow, for a reference that points somewhere at or below its
  place, or behind the references there. A reference made through others
  carries the deep twins of their loans (`Cx::chain`), except the loan of
  the parameter its place goes through, behind no other reference,
  narrowed to exactly that place. A call's result and what it stores, and
  where, are deep too. `Cx::memories` follows deep loans to everything
  they reach (only through `&mut` when writing); `store` adds at the root
  of each such part, and `load` reads all of it.
- `holds` is a forward analysis of which loans each part of each local's
  value may carry (`holds::Tree`: loans by `places::Path`, a list of
  fields and indices that stops at a reference), and which are stored in
  the caller's memory through each parameter. Its state is sparse: a
  local carrying nothing has no entry. Only the states at block entries
  are kept; the check and `infer` walk a block again from its entry, one
  state at a time, so memory grows with the number of blocks, not of
  statements (`tests/borrowck_stress.rs` measures a long function).
  Aggregates put each operand's tree under its field or constant index,
  and a copy keeps the paths of what it copies (a reborrow sits at the
  path of the `&mut` it reborrows). Assigning a whole local replaces its
  tree; assigning a part known exactly (fields, constant indices) splits
  an entry around it into the fields of its struct or tuple, then
  replaces what is at and below it; a part at a runtime index only adds.
  Writing through a reference adds at the path it points to. A
  reference made through other references carries their loans too.
  Assigning a local or a part also drops the loans taken through the
  references it held (`kill_through`): they can no longer be reached
  through it, and what they depend on is carried with them. Reading
  through a reference reads only the part of the memory it points into:
  a loan of `x.p` reaches the entries of `x` overlapping `p`. A reference
  made through a reference parameter, or an alias of one, carries that
  parameter's loan narrowed to the part it is made in (`@b.count` carries
  it for `b.count`), and a reference loaded from the caller's memory
  carries it narrowed to the part loaded from, or to the longest prefix
  narrowed (`Memory::Caller` keeps the path). At a call, the result's tree
  is built from `returns_from`: under each result path, the loans of the
  argument, those borrowing exactly what it refers to narrowed to the
  target path.
- `live::PlaceLiveness` is liveness per part: the paths of each local a
  later statement may read. Reading `v.q`, or through the reference at
  `v.q`, reads `v.q`; reading, copying or taking the address of `v`
  reads all of it. Assigning `v.q` kills it (splitting a live part around
  it into fields). The loans live at a point are those the live parts
  carry, those stored in the caller's memory, and, to a fixed point,
  those stored in the parts of locals a live loan borrows. A loan is
  therefore live only along paths that reach a use of it.
- `BorrowMode::Whole` (`-Z borrowck=whole`, `analyze_program_with_mode`)
  makes every path empty: the check before per-field loans, kept to
  compare with. `tests/borrowck.rs` runs every case in both modes, and the
  probes of `tests/borrowck_probes` and the doc examples too: the precise
  mode reports no error the old one does not, and accepts more only for
  the programs listed, each with why it is sound.
- The check walks every statement and terminator, classifies each access
  (read, write, shallow or deep, borrow, reservation and activation of a
  two-phase loan), and compares it with the live loans. A shallow write
  (an assignment, a call destination) ignores loans of places behind a
  reference it does not touch. At `StorageDead` and at `return`, where every
  local ends, a live loan of the ending storage is an error; which one
  depends on how the loan is used next: through `_0`
  (`EscapingReference`), through the caller's memory (`StoredReference`),
  or after the end of a block (`BorrowedStorageEnds`). A `&mut` loan whose
  place goes through a `&` is an error (`MutBehindShared`): two copies of
  the `&` would give two ways to write. A call whose summary stores into
  a parameter's target a reference into that same target is checked like
  the assignment would be (`SelfReference`).
- `summary::FnSummary` says what a call does with its arguments: the
  references the result may hold (`returns_from`, a set of
  `summary::Returned`: the result path that holds it, the parameter, and
  for a reference parameter the path in its target it points into,
  everything below that path included, behind references too), the parameters
  whose references may be stored in each parameter's target
  (`stores_into`), and the parts of each reference parameter's target
  the callee reads or writes (`uses`, paths below the reference; only
  reads for a `&T`). A function
  without a body, or a public one (`is_public`, false until `pub`
  exists), gets the conservative summary of its signature: the result
  carries every reference argument's loans, each `&mut` argument leading
  to a view receives the loans of every other argument, and every target
  is written whole. A callee with a body is checked not to store a
  reference into a parameter's target inside that same target
  (`SelfReference`), so its own argument is left out of what it receives.

  `summaries` infers every other summary. Each starts empty; each round
  runs `infer` on every body with the summaries found so far and adds the
  result, until a round changes nothing: the least fixed point, recursion
  included. `infer` reads `returns_from` and `stores_into` off the holds
  state at each `return` (the parameter loans in `_0` and in each
  parameter's caller memory; for `returns_from`, also the loans made
  through a reference parameter or an alias of one, with the path of
  each entry of `_0` and the path below the parameter's reference, cut at
  the next deref), and `uses` off the accesses of every
  statement (`access::accesses`, the same the check uses) to places
  behind a reference parameter, cut at the next deref. Reading such a
  parameter, or an alias of one, whole (a deep read of the local) uses
  its target whole. A local only ever
  assigned a copy of such a parameter, or a reference made through one
  (the base copy indexing makes, a receiver's temporary, `var &mut T o =
  self;`), is an alias: making it is not a use, and what is done through
  it is done at its path. The return place and a local whose address is
  taken are never aliases. Any other copy of the reference reborrows its
  whole target, so a function returning or storing a `&mut` parameter
  uses its target whole.

  At a call, the access that hands a reference argument to the callee is
  narrowed to its `uses` (`access::Narrow`): the reservation (reads only)
  and activation of a two-phase argument, the read through a `&T`
  passed on, and any access that makes a compiler temporary only passed
  to the call (`Loans::arg_temps`): the borrow of `@place`, or the
  conversion of a `&mut` to a `&T`. The loan itself still covers the
  whole target. A `&mut` handed over (borrowed, or activated) takes every
  part in its `uses` exclusively, read or written (`Access::parts`): only
  a `&T` is narrowed to reads, so a `&mut` never sits beside a live `&T`.
- A two-phase `&mut` (`loans::TwoPhase`) is reserved (a read) until it is
  activated (a write). The `&mut` of a method receiver, of an `@place`
  passed to a `&mut` parameter, or of the array a multi-index assignment
  writes is marked on its temporary (`LocalDecl::two_phase_borrow`, set
  by type checking on `AddressOf`). It is reserved while, of the live
  locals, only that temporary carries it, and activated by the call that
  uses it, or after the value of the first assignment through it is read.
  The reborrow a call makes of a `&mut` local passed on as an argument has
  no temporary: it is reserved while no live local carries it, and
  activated by that call. When a later argument has side effects, that
  `&mut` is first copied to a temporary only passed to the call
  (`Loans::arg_temps`); the copy's reborrow is two-phase on that
  temporary. A call activates all its arguments together, after
  evaluating them, so two of them conflict: an activation conflicts with
  any overlapping loan passed to the same call, whatever the callee's
  `uses`.
- Local liveness, like the holds analysis, ignores branches a constant
  condition rules out.

Errors carry labels (`ErrorLabel`): where the loan was taken, the access,
and the later use that keeps the loan live, found by a forward search for
a use of a value carrying it.

`analysis::dataflow` is the generic engine these analyses use: an
`Analysis` gives a domain, a direction, a join, and transfer functions for
statements, terminators and edges; `iterate_to_fixpoint` solves it, and
`Results::states_in_block` replays a block to give the state before every
statement.

Array indexing is lowered with explicit `Assert(BoundsCheck)` terminators
already in Built MIR. The base location and index are evaluated once;
the index must be non-negative and smaller than the length before the
projection is used, including for address-of and assignment. These checks
are unconditional, not controlled by arithmetic overflow mode. LLVM uses
native array types and guarded element-address GEPs.
Checked indices are converted to the target pointer width before GEP
construction; explicit zero extension prevents LLVM from interpreting a
valid unsigned index as a negative offset.

`analysis::analyze_liveness` is a reusable backward local analysis, built on
the dataflow engine (`LocalLiveness` gives it per statement). Results are
owned by the caller rather than cached on `Body`, so a MIR mutation cannot
leave stale analysis state.

The language-level contracts are explicit: arithmetic uses the resolved
operand type's width and conversions appear as MIR casts; `and` and `or`
become branches, their right operand in a block of its own, and `xor` a
`BitXor`; references auto-dereference while raw pointers
require explicit dereference. A loop is a statement with no value; it
diverges when it has no exit. `usize`, `isize`, and address checks use the selected target's
pointer width.

## Compile-time traps

`analysis::check_known_panics` reads Checked MIR and reports every reachable
operation that traps whenever it executes: division or remainder by zero,
signed `MIN / -1`, integer overflow, out-of-range shifts, array bounds checks, and casts that
cannot represent their value exactly (`u8.checked(300_i32)`, `2.5_f64 as i32`). These are
errors, whatever the overflow mode, so a program is valid or not whatever
the options it is built with. Constants propagate through locals defined exactly once
and never address-taken, and zero-sized integers are always `0`. Branches on
known values only follow the edge they select, so `if false { 1 / 0 }` is
accepted.

Operations are evaluated by `interpret::eval_rvalue`, the single definition of
what an operation computes on constants. Integer results follow the operand's
target bit width, and traps are reported as the `AssertKind` the runtime guard
would fail with. Zero-sized erasure uses the same evaluator.

## Runtime checks

Before a backend consumes MIR, `analysis::normalize_runtime_checks` advances
Checked MIR to `Runtime`, splitting blocks and inserting explicit `Assert`
terminators:

- Integer division and remainder by zero trap. Signed minimum divided or
  remaindered by `-1` also traps, avoiding backend-specific undefined or
  poison behavior.
- Shift counts trap when negative or at least the left operand's target bit
  width. The comparison widens the count so the width itself is representable.
- `OverflowMode::Checked` adds overflow guards for integer add, subtract,
  multiply, and negation, and is the default. `OverflowMode::Wrapping`
  (`-C overflow-checks=off`) leaves those operations wrapping. This policy
  is passed explicitly and is independent of optimization level.
- `AddWrapping`, `SubWrapping` and `MulWrapping` never get a guard. They are
  the operators `+%`, `-%` and `*%`, and the arithmetic of the compiler's
  own indices, ranges, lengths and loop counters. That arithmetic must not
  depend on the mode, so each use follows a check, or is done in a type wide
  enough, that makes the result fit; new code must do the same, and never
  use `Add` for a sum the program did not write.
- Floating-point division follows IEEE behavior and is not guarded as integer
  division.
- A `Cast` that `cast::cannot_trap` cannot prove lossless on the target gets
  a `CastLoses` guard and traps with `LossyCast`, whatever the overflow mode.
  Losslessness uses the target's real `usize`/`isize` width, so `u32 as
  usize` is unguarded on 64-bit targets. Backends must compute `CastLoses`
  without poison for any input; the LLVM backend range-checks before any
  conversion that is undefined out of range and picks the result with
  `select`.

Zero-sized integers (`i0`, `u0`) only hold `0`. Once the checks are inserted,
`analysis::zero_sized` replaces every operation reading or producing one by
its known result, the inserted guards included: a zero-sized divisor always
traps, and so does any shift of a zero-sized value. Backends therefore only
store, copy, pass, and return such values (LLVM uses the empty struct `{}`).

A struct without data is zero-sized whatever its fields, and one definition
used for many fields can span an enormous tree of them (`S0 {}`, and each
`Sn` holding two `S(n-1)`). Nothing walks such a tree leaf by leaf:
`Type::is_zero_sized` decides each struct once, the zero value of a
zero-sized struct is the single constant `ConstValue::ZeroSized`, equality
of zero-sized values is `true` without comparing fields, and LLVM lowers
every zero-sized struct to `{}`.

Operands are snapshotted before inserted checks, ensuring the check and the
operation use the same values. No backend should invent or omit these semantic
checks.

Lowering rules:

- **Evaluation order is left to right.** A place operand is normally read
  at the point where the operation runs. If an operand to its right has
  side effects (a call or a loop), the place is copied into a temporary
  first. For the same reason, the pointer in an assignment target `*p = e`
  is copied before `e` runs when `e` has side effects.
- **Compound assignment.** `x op= e` evaluates `e` first and then reads the
  old value of `x`: `x = Op(copy x, e)`.
- **Storage.** A user variable gets `StorageLive` where it is declared, and
  `StorageDead` on every edge that leaves its scope: the end of the block,
  `break`, `continue`, and `return`. Temporaries get no storage markers.
  Each THIR block becomes one `SourceScope`.
- **Loops** zero-initialize their destination. A `while` loop tests its
  condition in a header block; a `do` loop tests it in a latch block after
  the body. Exit and latch blocks are created only when something jumps to
  them, so a loop that is never left has no exit and diverges.
- **Named return values** are ordinary locals that start uninitialized
  (`LocalDecl::is_named_result`). Definite-initialization analysis reports
  any read of one that is not assigned on every path as
  `UnassignedNamedResult`; a bare `return;` reads all of them.
- **Tuples and structs** are built with one `Aggregate`, so such a local is
  initialized in a single step. The values of a struct expression are
  evaluated in source order, then stored in field order. An element store such as `_1.0 = ..` is visited with
  `MutatingUseContext::Projection`: it is not a definition of `_1`, so flow
  analysis requires `_1` to be initialized already and liveness counts it
  as a use.
- **Tuple and struct `==` / `!=`** evaluate both operands completely, left to right,
  into places (a left place is snapshotted if the right side has side
  effects), then compare the elements pairwise with scalar `Eq` and fold
  the results with `BitAnd` (`Not` for `!=`). Every call in the operands
  runs exactly once and before any comparison.
- **Array `==` / `!=`** use the same operand evaluation rules, then a counted
  loop over the shared element type. Comparison MIR does not grow with the
  array length. Nested aggregates compare recursively; the loop guard
  establishes that its generated index is in bounds.
- **Falling off the end** of a body ends with `EndOfBody`, which flow
  checking reports as a missing `return`, except in a function returning
  `()`, where it becomes `_0 = const ()` and `return`.
- **No runtime checks.** Built MIR has no overflow, division, shift, or
  cast checks. A later pass inserts them.

## Extending MIR

To add a language feature, first try to lower it to the existing
primitives. For example, a `for` loop becomes blocks, a `SwitchInt`, and
assignments, and needs no MIR change.

To add a new primitive, such as an `Index` projection for arrays:

1. Add the variant in `syntax.rs`, with its `Display`.
2. Give it a type rule in `typing.rs`.
3. Walk it in `visit.rs`, in the shared macro, choosing the right
   `PlaceContext`.
4. Add its invariants to `verify.rs`, with a negative test in
   `tests/mir_verify.rs`.
5. Implement it in each backend.

The compiler's exhaustive matches point to every other place that must
handle the new variant.
