# Xenon step 4b — fixes and small features before enums: implementation plan

**Goal:** close the holes found after step 4 (items 1–4, 8) and add array
comprehensions, lossless `as`, and overflow traps in every build (5–7).

**Spec:** the step 4b request. Branch `before-enums`, from `main` at 88f9305
(PR #68 merged; same work as 5301ff1 plus its review fixes).

**Execution:** one commit per item, tests first, in one session. The object
file fix of item 8 comes first (parallel builds would corrupt the red team's
results), then items 1 to 4, the rest of 8, then 5 to 7. The red team on item
2 finishes before item 5 starts. Each item ends with the full suite in both
borrow-check modes. A fresh subagent reviews the whole diff before the PR is
opened.

## Global constraints

- A cause that differs from the request, or a fix that grows much larger,
  stops the work and is reported.
- No attribution lines in commits. Every newly rejected program is in the
  changelog.
- Exhaustive matches (`shaped`, `classify`, `mentions_last`, THIR and MIR
  visitors) stay without catch-alls.
- Before each commit: `cargo fmt --all -- --check`, `cargo clippy
  --workspace --all-targets --all-features -- -D warnings`, `cargo test
  --workspace --all-features`.

## Reproduced on 88f9305

| Item | Result |
| --- | --- |
| 1 | `f(0)` traps and `g(@0x0, false)` segfaults at `-O 0`. Both print `ok` at `-O 3`, where the subtraction wraps and LLVM drops the unused load |
| 2 | `str` field and `&i32` field both refused, as described |
| 3 | both loops silently empty |
| 4 | the calls with a reference variable are ambiguous, as described |
| 7 | `255 + 1` traps at `-O 0`, is 0 at `-O 3` |
| 8, builds | 8 parallel builds, 30 rounds: 98 of 240 "succeeded" with another program, 103 failed |
| 8, widths | bound of `u65536`: 0.46 s; `u262144`: 5.6 s; `u8388608`: over 30 s |
| 8, message | "cannot write `l`", plus a second error about the same mistake |

## Where the code differs from the request

1. **`false and a[9] == 1` is refused by the type checker, not by known
   panics.** A constant index is checked against the array's length while
   typing, so `if false { let i32 x = a[9]; }` is refused too. Decision 2.
2. **Overloads "that can never be chosen" sometimes can, with `@`.** With
   `f(i32)` and `f(&i32)`, `f(@v)` picks `&i32` today. The rule still
   refuses the pair, as asked, so such programs are newly rejected.
3. **`last - 1 to last - 3` has no direction rule.** Neither condition for a
   required `by` covers it, so it would run up: today it traps, and
   `last - 1 to last - 2` is silently empty. Decision 3.
4. **`-C` options are parsed and never read.** `-C nonsense=1` is accepted.
   There is no existing option to follow. `overflow-checks` will be the first
   one read. An unknown name or value becomes an error, so a typo cannot
   leave the checks on or off by accident.
5. **Float casts exist.** None loses a value silently, but `f64 as f32`,
   `f64 as i32` and `i64 as f64` can trap: the crash item 6 removes from
   integers. They stay as they are, as asked, and the docs will say so.

## Item 1: `and` / `or` short-circuit

Files: `mir/build/expr.rs`, `mir/build/control_flow.rs`, `ops.rs` (comment),
`docs/language/operators.md`; tests in `mir_build.rs`, `known_panics.rs`,
`mir_analysis.rs`, `cli_integration.rs`.

- `ExprKind::Logical` with `And` or `Or` lowers through `switch_bool` into a
  `bool` temporary: the right side has its own block, and the other edge
  assigns the constant. `Xor` stays `BitXor`.
- In a condition, both operands branch straight to the target blocks, with
  no temporary. Nested `and` / `or` / `not` recurse.
- Scopes: temporaries of the right side must be dead on both paths, as
  the branches of a conditional expression already are.
- Definite assignment, the borrow check and known panics need no change:
  they follow executable edges already (`if false { 1 / z }` is not
  reported today).
- `logical_operators_lower_to_eager_bitwise_operators` becomes
  `and_or_lower_to_branches_and_xor_to_bit_xor`.
- Run tests: a right side with a side effect, skipped and run; index,
  subtraction and pointer guards; the insertion sort; nesting; `if`,
  `while`, `until`, trailing `if` / `unless`, `where`, conditional
  expression, plain value. Known panics: `false and 1 / z == 1` accepted,
  `true and 1 / z == 1` refused. A variable assigned only on the right side
  is not definitely assigned after.

## Item 2: results that copy a stored shared view

Files: `borrowck/summary.rs`, `loans.rs`, `holds.rs`; tests in
`borrowck.rs`, `borrowck_redteam.rs`, `borrowck_probes/`.

**Cause.** Loading `self.src` gives the parameter loan narrowed to `src`, the
same loan `@self.src` would give. The summary cannot tell them apart.

**Callee side.**

- Each narrowed parameter loan whose part is a shared view gets a *held*
  twin: "a copy of the view stored at this path". `Cx::load` returns it when
  it reads that part from the caller's memory.
- `Returned` gains `source: Source`, either `Into` (today's meaning) or
  `Held`. Narrowing a held view (`@self.src[i until j]`) or following it
  further stays `Held`.
- A returned struct, tuple or constant element gets one entry per shared
  view in it.

**Caller side** (`Cx::call`). For `Held`, the result gets the deep twins of
the loans the argument's memory holds at that path, read after the callee's
stores are applied. That covers "holds at the call, plus anything the callee
may have stored there". When the memory is the caller's own parameter, it
gets that parameter's held loan, so the fact passes through `p: &mut P` and
through recursion to the fixed point.

**Falls back to `Into`**, today's behavior, when:

- the view, or anything it refers to, holds a `&mut` or `[]mut`;
- the path to it crosses another reference in the parameter;
- the element is at a runtime index;
- the argument's loan is deep, or is not exactly what the argument refers to;
- the function has no body or is public;
- the mode is `BorrowMode::Whole`.

**Tests, accepted:** the lexer with `str`, `&i32`, `@self.src[i until j]`,
`Token(text = ...)`, and `p` a `&mut P` parameter. Each goes in
`NEWLY_ACCEPTED` with its reason.

**Tests, still rejected:** `src` replaced before or after it is read; text
that is a local ending first, or changed while the result is used; recursive
and mutually recursive methods; two levels of references; views in arrays,
tuples and structs; a stored `&mut` and `[]mut`; `@self.pos`.

**Red team:** a fresh subagent gets the rule and the code, not my reasoning,
and tries to get a dangling or aliased view accepted and run. Every hole it
finds becomes a test. The roadmap entry is updated.

## Item 3: one direction rule

Files: `typecheck/for_loop.rs`, `typecheck/array.rs`, `error.rs`, docs.

- The rule is the request's with decisions 3 and 4.
- `range_direction(range, bounds) -> SemanticResult<Direction>` is used by
  both `check_for_range` and `check_range`, where `Bounds` classifies each
  bound as constant, bare `last`, `last` with a constant offset, containing
  `last`, or other. The separate `by_last` / `runs_up` logic in
  `check_range` goes.
- New error `RangeNeedsStep`: "this range has no known direction: write
  `by -1` to run down, or `by 1` to run up".
- Tests: a table of every pair of bound kinds, with `to` and `until`, with
  no step and with a step of each sign, checked in a loop and in `[]`.
- std, tests and docs that relied on the old rule get a `by`.

## Item 4: overload pairs

Files: `typecheck/mod.rs` (`name_overloads`), `overload.rs`, `place.rs`,
`error.rs`.

- `passes_as(from: &Type, to: &Type) -> bool` in `place.rs` is the type-level
  form of `takes`; `takes`, `deref_to` and `convert` use it, so there is one
  definition.
- A pair is refused when `passes_as` holds for every parameter in one
  direction. `OverloadsDifferInMut` becomes `OverloadNeverChosen`, which
  names the function that always fits too. Receivers stay ignored.
- Tests: the three pairs of the request, chains (`&&T` with `T`), several
  parameters in the same and in opposite directions, `[N]T` with `[]T`
  allowed. The two existing tests move to pairs that convert in opposite
  directions.

## Item 5: array comprehensions

Files: `ast.rs`, `parser.rs`, `typecheck/array.rs`, `for_loop.rs`,
`expr.rs`, `overload.rs`, THIR, `mir/build/`, backend, docs, friction log.

- AST `Comprehension { value, header }`, where the header is the `repeat`
  count or the `for` header the loop parser already reads.
- The header is checked before the value, in the value's scope. Errors:
  count mismatch with both numbers, count not constant, slice source,
  `where` or `while`.
- THIR `ExprKind::Comprehension` lowers to a counted loop that writes
  `dest[k]` in the destination given to the expression. When the value reads
  the variable being assigned (`a = [a[0] repeat 3]`), it builds in a
  temporary first.
- `[@x repeat 2]` into `[2]&mut T`: the write at a runtime index keeps the
  first loan live, so the second iteration conflicts. No special case.
- A constant value becomes one MIR statement, `Fill`, which the backend
  emits as `memset` for a byte pattern and as static data otherwise, at
  `-O 0` too.
- `needs_context`: as its value. `shaped`: true. Tested with one and with
  several overloads.
- Then the zero lists in `library/` and tests are replaced.

## Item 6: lossless `as`, `T.checked`, `T.truncate`

Files: `parser.rs`, `ast.rs`, `middle/cast.rs`, `typecheck/cast.rs`,
`ops.rs`, `runtime.rs`, `interpret.rs`, `backend/llvm.rs`, std, tests, docs.

- `cast::is_lossless` is already shared. `check_cast` refuses an integer
  cast that is not, naming both alternatives. `bool as` integer is new.
- `CastKind::IntToInt` keeps today's trapping meaning, for `checked`.
  `CastKind::Truncate` never traps.
- Parser: a built-in type name followed by `.name(` is
  `TypeCall { ty, name, args }`. An unknown name lists what exists.
- A literal argument must fit the target for both functions, so
  `u8.truncate(300)` is an error.
- Migration: 10 casts in std become `checked` (2 in `io.xe`, 1 in the POSIX
  file, 4 in the Windows file, 3 in `utf16.xe`). Tests and docs follow.

## Item 7: overflow traps in every build; wrapping operators

Files: `tokens.rs`, `parser.rs`, `ops.rs`, `operator.rs`, `overload.rs`,
`interpret.rs`, `runtime.rs`, `pipeline.rs`, `config.rs`, backend, docs.

- `OverflowMode::Checked` unless `-C overflow-checks=off`; `-O` is not read.
- MIR gets `AddWrapping`, `SubWrapping`, `MulWrapping`, never guarded.
- `+|`, `+?` and the others, with their compound forms, are tokens that give
  "not supported yet".
- **Audit.** 15 places outside the operators themselves build index, range,
  length or step arithmetic: `array.rs:354`, `expr.rs:157`,
  `for_loop.rs:358–384`, `536` and `801`, `mir/build/expr.rs:206`, `243`,
  `444`, `501`, `533`, `554`, `708` and `1034`, `walk.rs:101–182` and
  `369–391`. For each I record why it cannot overflow. Those already guarded
  switch to the wrapping operators, so the new default adds no useless check
  to a loop at `-O 3`.
- First finding: with a constant `m` at `usize`'s maximum, `@s[0 to m]` is
  refused as "attempt to add with overflow" instead of out of range. At
  runtime the bounds check comes first in both modes.
- Tests: those of the request, and a check in the IR that a plain `for` sum
  over a slice has no overflow branch on its index.

## Item 8: small fixes

- **Object files.** For a link, the object goes to a unique temporary
  directory, removed by a guard's `Drop`, so also when linking fails.
  `out.o` and `out.ll` are written only when `--emit` asks for them: today a
  plain build writes both. Two builds with `--emit obj` and the same output
  path still overwrite each other, as with any compiler.
- **Widths.** `MAX_INT_WIDTH` becomes 8388608, the widest LLVM supports,
  for written types.
  `IndexTooWide` and `RangeStepUnsupported` can then no longer happen and
  are removed. The comparison limit in `operator.rs:325` is checked for the
  same reason.
- **Borrow message.** One error instead of two: "`l` ends here while a
  reference to it is still used", pointing at that use.

## Review focus

Inputs the request implies but does not list, each with a test in its item:

1. `while i < n and a[i] != x`: the index check must stay after the guard at
   `-O 3` (item 1).
2. A lexer that stores its token and returns it later: `self.tok = ...;
   return self.tok;` (item 2).
3. `for usize i in n - 1 to 0 by -1` with `n` 0: traps on `n - 1`, and says
   so (item 3).
4. `a = [a[last - i] for usize i in 0 until 3]`: reads `a` while building
   it (item 5).
5. `-C overflow-checks=of`: an error, not a build with checks (item 7).

## Decisions (2026-12-27)

1. **`usize` / `isize` in `as`** have the compile target's width.
2. **`false and a[9] == 1`** stays a type error, as in `if false { a[9] }`.
   Known panics are tested with `false and 1 / z == 1`.
3. **Direction with `last`.** A bare `last` settles it alone: `x to last`
   runs up and `last to x` runs down, whatever `x` is, `last - k` with a
   runtime `k` included. Else two `last` with constant offsets compare
   them. `by` is required when neither bound is a bare `last` and the
   offsets cannot be compared, and in the cases of the request.
4. **Slices never require `by`.** `@s[range]` always runs up, so
   `@s[last - 3 to k]` is accepted, with the runtime bounds check. A range
   known to run down stays an error.
5. The `i32` / `&i32` pair is refused and in the changelog. Unknown `-C`
   names and values are errors. Float casts stay; the docs say that `as`
   cannot fail between integers but some float casts can, and the roadmap
   gets an entry to fix that.
