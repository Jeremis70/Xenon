# Xenon step 4 — overloading, slices and `str`: implementation plan

(First commit on branch `slices-strings`, after `git fetch` from `origin/main`
(adf054c, PR #67 merged): this file becomes `docs/plans/slices-and-strings.md`.)

## Context

Step 4 adds the first view type with a runtime length (`[]T` / `[]mut T`),
the built-in text type `str` with string literals, function overloading (so
`print(str)` can sit next to `print(i128)`), reference loop variables, `last`
and ranges inside `[]`, and range places. The design in the request is the
source of truth; this plan maps it onto the code and lists where the code or
docs disagree.

## What the code gives us today

- **Names:** `Decl::Fn(DefId)` (`typecheck/resolve.rs:32`): one name, one
  function. `Resolver::declare` raises `DuplicateFunction` on a second one.
  Calls resolve by name before any argument is checked (`expr.rs`
  `check_call` → `call_decl` → `call`).
- **Errors abort:** every diagnostic is a `SemanticResult` error. Checking an
  expression has no lasting effect except marking imports used (`Cell`), so
  the overload test can be built on it.
- **Context typing:** `needs_context` (`expr.rs:523`) already marks literals,
  `@`, tuples of them, arrays of them, and `if`s of them.
- **Loops:** `for` is desugared in typecheck (`for_loop.rs`). A place array is
  reached through a hidden `let tmp = &array` (shared), so the body can't
  write it; each iteration is `let x = (*tmp)[index]` (a copy, `LoopName`,
  read-only). The element-type rule is exact equality (`for_loop.rs:127`).
- **MIR:** `ProjectionElem { Deref, Field, Index(Local), ConstantIndex }`,
  `Rvalue::AddressOf(IndirectionKind, Mutability, Place)`, no length rvalue,
  no static data (`ConstValue` has no bytes), bounds checks written by the
  builder (`build/expr.rs:229`, length from the array type).
- **Borrow check:** `LoanPlace { local, elems: [Deref | Field | AnyIndex |
  Index(n)] }`, `places::disjoint` (constant indices disjoint, runtime index
  overlaps all). A reference with no loans (e.g. from a constant address)
  carries nothing and may be returned: that is already the "static" origin.
  Summaries record `Returned { result, param, target }`, keeping `[_]`.
- **Backend:** no globals; pointers/references are `ptr`; traps via
  `llvm.trap`. Linking is `cc`/`clang` with default libs (MinGW on Windows
  CI links kernel32 by default).
- **Lexer:** strings kept raw, no escapes; `LexError` has a span but no
  message; the parser rejects `Str` tokens. The loader's `read_to_string`
  already rejects non-UTF-8 files (as an I/O error; give it a clear message).

## Where the code or docs disagree with the design

1. `docs/language/functions.md` says overloads differ by "parameter types/count
   **and return type**". The design is parameter types only; the page is
   rewritten.
2. Multi-index assignment `values[0, 2, 4] = 1` already exists
   (`array.rs:142`). It stays as is; it is not extended to ranges
   (`a[0 to 3] = 0` remains out of scope).
3. **Arrays of `&mut` iterated by value do not work today:** a loop like
   `for &mut i32 x in refs` copies the `&mut` out through the hidden `&` and is
   refused ("cannot copy the `&mut` in `refs[_]`…", `borrowck.rs:477`,
   roadmap "Loops over arrays of `&mut`"). See question 2.
4. `docs/language/ranges-and-slices.md` has `planned` blocks with `stride` and
   `Slice`; superseded and rewritten (the doc test would otherwise flag them).
5. Two tests hard-code the Windows `write` extern (`std_write_declaration`,
   `cli_integration.rs:582`) and `nm … U write`
   (`dotted_symbols_survive…`). Both change with the Windows rewrite.

## Decisions taken while planning (2026-12-20)

1. **Range direction inside `[]`.** Without `by`: both bounds constant → compare
   them; `x to last` / `x until …` ascending; a start that is a `last`
   expression and an end that isn't → descending (`s[last to 0]` reverses any
   slice, no `by` needed). A range starting at a **bare** `last`
   (`s[last to 0]`, `s[last to i]`) on an empty sequence is empty, not a trap,
   mirroring `0 to last` (no `last` value is computed). `a[last]` alone and
   arithmetic on it (`last - 1 to 0`) still trap on empty. The descending
   bounds check is the mirror of the ascending one, with its own tests.
2. **Hidden loop borrow.** It is `&mut` whenever the loop variable gives
   mutable access to something in the array: a `&mut T` loop variable over
   `[N]T`, or a value loop whose element type holds a `&mut` anywhere
   (including inside struct fields or tuples). Otherwise `&`.
   `for &mut &mut i32 x in refs` works too (a reference to each slot;
   `x = @other` reseats the element). This fixes the roadmap item "Loops over
   arrays of `&mut`" (already decided 2026-12-14); update the roadmap and the
   monotonicity list.
3. **Mangling.** Spaces become `_`: `xe.app.f(&mut_i32,*mut_u8,[]mut_u32,xe.app.geo.Rect)`;
   tuples `(i32,u8)`. The receiver is not part of the overload key: methods
   differing only by receiver (`self` / `&self` / `&mut self`) are a
   duplicate-item error (test).
4. **String literal default type.** Documented as the literal's default type,
   not an overload ranking: when several candidates remain, the one giving
   **every** string-literal argument (including literals nested in array,
   tuple and `if` arguments) the type `str` wins; a mix stays ambiguous
   (`f("a", "b")` with `f(str, []u8)` and `f([]u8, str)`). `f(["a", "b"])` with
   `f([2]str)` and `f([2][]u8)` picks `[2]str`. Tests for each.
5. **Keywords.** `last` becomes a reserved keyword. In general, **every keyword
   may be a field or method name**: in struct and `impl` declarations and after
   `.` (`x.last()`, `x.to`). Everywhere else keywords are reserved. The error
   for `let i32 last` says `last` means the last index inside `[]`. `last`
   refers to the innermost enclosing `[]` (`a[b[last]]` uses `b`). Tests for
   both sides, nested and chained brackets; changelog entry. No `length`
   keyword (use `.length`).
6. **Newlines in literals.** A raw line break inside a literal is an error
   suggesting `\n`. A missing closing quote is reported as an unterminated
   string at the end of the line where the literal starts. Tests for both,
   including a missing quote followed by more code.
7. **Could-take test.** One function following `needs_context` case by case
   (or the real checker in a mode that changes nothing), so the two can't
   drift: integer, float, address, negated, string, tuple, array literals,
   `@place`, `if`s. A test per kind, including nested ones.
8. Windows: invalid UTF-8 to a console follows Rust (write the valid prefix,
   then fail with "…does not support writing non-UTF-8 byte sequences"; for us
   `write_buffer` returns -1 and `print` stops).

## New types and MIR constructs

- `Type::Slice(Box<Type>, Mutability)` and `Type::Str`. Display `[]T`,
  `[]mut T`, `str`. `contains_reference` is true for both (they are views).
  `"str".parse::<Type>()` succeeds, so `struct str` becomes an error.
  Layout `{ ptr, usize }` in LLVM; `Str` lowers like `Slice(u8, Not)`.
- **Members as fields:** `.pointer` is `Field(0)`, `.length` is `Field(1)` of
  a slice or `str` place, read-only (typecheck refuses writes). Array
  `.length` is a `usize` constant.
- **Element places:** `Deref` of a slice/`str` gives an internal place type
  `Elements(T)` (MIR typing only, never a local's type; verify rejects it
  elsewhere). `Index` works on `Elements(T)` as on arrays. So `s[i]` lowers as
  `(*s)[i]`, exactly like an element behind a reference: the borrow checker's
  `Through` machinery applies unchanged.
- **Sub-ranges:** `ProjectionElem::Subrange { start: Local, end: Local }`
  (runtime, end exclusive) and `ConstantSubrange { start: u32, end: u32 }`
  (produced by the same `constant_indices` rewrite that makes
  `ConstantIndex`). Their place type is `Elements(T)`.
- **Making a slice:** `Rvalue::AddressOf(IndirectionKind::Slice, m, place)`
  where `place` is an `Array`, an `Elements` (deref of a slice) or a
  sub-range. Length comes from the type or the sub-range.
- **Bounds:** the builder emits `Assert BoundsCheck` for `s[i]` against
  `s.length`, and a new `AssertKind::RangeCheck` for `start <= end <= len`.
  `i to j` is checked as `j < len && i <= j + 1` after widening, so `j + 1`
  never overflows. `to last` lowers to `until len`. `last` alone is
  `len - 1` guarded by `len > 0`.
- **UTF-8 cuts:** `AssertKind::CharBoundary` for `@s[i until j]` into a `str`:
  the byte at each cut, if any, is not `0b10xxxxxx`.
- **Static data:** `ConstValue::Bytes(Arc<[u8]>)` with types `str`, `[]u8` or
  `[N]u8`. The backend emits one `private unnamed_addr constant` per distinct
  byte string. A `str`/`[]u8` constant carries no loan, so returning it is
  accepted with no new origin (add a test pinning that, and a
  `RefOrigin::Static` name only if diagnostics need it).
- **`.bytes()`:** `Rvalue::Cast(CastKind::StrBytes, op, Slice(u8, Not))`, a
  copy of the view (its loans flow as for any view copy).
- **Range-place copies:** `StatementKind::CopyElements { dst, src, count,
  may_overlap }` lowered to `llvm.memcpy` / `llvm.memmove`; reversed or
  strided copies and `==` lower as element loops. Borrowck sees a write of
  `dst`'s part and a read of `src`'s.
- `known_panics` + `interpret` learn `Bytes`, `RangeCheck` and
  `CharBoundary`, so constant bounds and constant cuts through a known
  literal are compile errors.

## Borrow checker representation of slices

- New `Elem::Range(lo, hi)` (from `ConstantSubrange`) and runtime
  `Subrange` → `Elem::AnyIndex`. `disjoint`: `Range` vs `Range` when they don't
  overlap, `Range` vs `Index(n)` when `n` is outside, empty ranges disjoint
  from everything. `path_ty`, `mut_reference_paths`, `may_receive_references`
  and `Namer` learn `Slice` / `Str` / `Elements`.
- A slice loan is an ordinary `AddressOf` loan on its place: `@a[0 until 4]`
  borrows `a[0..4]`. Two constant, non-overlapping `[]mut` slices are live
  together; in Whole mode they conflict → `NEWLY_ACCEPTED` entries.
- A slice from a slice is a reborrow through `Deref` (`Through` chain).
- Summaries: `Returned.target` keeps `Range` as `[_]` (like indices), so a
  returned slice points into the whole parameter target (or field path).
- `for` loops: the hidden borrow is `&` for copy and `&T` loop variables, `&mut`
  for `&mut T` loop variables. Each iteration's `&mut` variable is
  `@mut (*tmp)[index]`: a reborrow through the hidden loan, so returning it
  from a function whose parameter is the array goes through summaries, and
  writing the array in the body conflicts with the live hidden loan.

## Phases (each ends green, one commit or a few)

### Phase 1: overloading
- `Decl::Fns(SetId)` with `sets: IndexVec<SetId, Vec<DefId>>` per module;
  `declare` appends to the module's set when both are functions; same parameter
  types → `DuplicateFunction` (now "with the same parameter types"). Externs:
  a Xenon fn may join a set with an extern; two externs with one name in one
  module stay an error; repeated externs across modules keep sharing a DefId.
- Imports bring the whole set; a local set and an imported set with one name
  stay `ImportShadowsDeclaration`; `std.xe`'s `export print` exports the set.
- Members: `Members` maps a name to a method set; properties can't share a
  name. The receiver is not part of the overload key, so two methods differing
  only in receiver are duplicates; associated functions and methods share the
  set.
- Resolution (`expr.rs`): filter by count, then for each argument: if
  `needs_context(arg)`, test `could_take(arg, param_ty)` (pure: an AST walk
  plus `check_place` for `@place`, no diagnostics kept); else type it once
  with no expected type and compare exactly (after `convert`). One survivor →
  check the call for real (reusing the typed THIR of non-context args); none →
  `NoMatchingOverload` listing every candidate and the argument types seen;
  several → `AmbiguousCall` naming them, suggesting a typed variable. A single
  candidate keeps today's path and messages.
- Mangling (`items.rs:283`): a set of two or more gets suffixes
  `name(T1,T2)` with structs by full path; externs keep C names; symbol clash
  check unchanged. Test `nm` on all three CI platforms.

### Phase 2: `last`, ranges in `[]`, reference loop variables (arrays)
- Parser: `last` keyword (decision 5, incl. keywords as field/method names);
  `parse_bracket_elements` accepts `a until b`,
  `a to b`, `a to last`, `by` step. AST `IndexArg::{Expr, Range(RangeExpr)}`.
  `last` is an expression only inside `[]` of something with a length.
- Typecheck: `last` on arrays is a constant (compile error on `[0]T`); range
  places on arrays are parsed and typed but only usable in phase 5 (until
  then "not supported yet").
- `for &T x` / `for &mut T x` over arrays: the spelled type picks the kind
  when it is `&E`/`&mut E` and `E` is the element type; otherwise today's exact
  match. Hidden borrow per decision 2 (writability via
  `check_writable(…, Borrow)`); `for &mut &mut i32 x in refs` reseats slots. Teaching error when writing a copy loop
  variable. Replace `loops_do_not_iterate_by_mutable_reference` with positive
  and negative tests.

### Phase 3: slices
- Types, parser (`[]T`, `[]mut T`), `@` with slice destinations (whole array,
  sub-range, slice of slice), conversions in `convert`: `[]mut T`→`[]T`,
  `&[N]T`→`[]T`, `&mut [N]T`→`[]mut T`/`[]T`. `@arr` without expected type
  stays an error. `@a[last to 0]` / `by` → "a slice is contiguous and
  ascending; loop over it or copy it".
- Indexing, `last`, bounds checks, `.length` / `.pointer`, `for` (value, `&`,
  `&mut` on `[]mut`), `==`/`!=` (length then elements; not for views of views).
- Borrow checker as above, both modes; MIR verify/typing; LLVM `{ptr, usize}`.

### Phase 4: `str` and string literals
- Lexer: decode escapes (`\n \t \r \0 \\ \" \xHH \u{…} \{`), reject others,
  surrogates and > `10FFFF`, bare `{`, raw newlines; `LexError` gains a
  message and a precise span. Literal stored as bytes (`Vec<u8>`).
- Parser: `ExprKind::Str(bytes)`. Typecheck: destination-typed (`str`
  validates UTF-8 with a span; `[]u8`; `[N]u8` exact length; `[]mut u8` /
  `&mut` error); no expected type → `str`. `needs_context` includes it.
- `str` members, `.bytes()`, slicing with boundary checks, `==`, errors for
  `s[i]`, `+`, range places on `str`, `str` in `extern fn` signatures.
- std: `pub fn print(str text)` in `io.xe` through `write_buffer`, retrying
  partial writes by re-slicing.
- Windows (`platform_windows.xe`): `GetStdHandle`, `GetConsoleMode`,
  `WriteFile`, `WriteConsoleW` from kernel32 (`HANDLE` = `*u8`, `DWORD` = `u32`,
  `BOOL` = `i32`, null `lpOverlapped` = `@0x0`). Console path converts UTF-8 to
  UTF-16 in chunks through a fixed stack buffer, never splitting a character.
  The converter lives in its own self-contained std file
  (`library/std/io/utf16.xe`) so a Linux test can compile it into a test
  program and check chunking (straddling character, surrogate pairs).
  Invalid UTF-8 to a console: like Rust (`InvalidData`, "Windows stdio in
  console mode does not support writing non-UTF-8 byte sequences"), write the
  valid prefix, then report failure (-1), so `print` stops. Then drop
  `normalize_stdout` if Windows output is byte-identical. If the console part
  grows large, it becomes phase 4b.

### Phase 5: range places
- Assignments between range places: lengths checked (compile error or
  `RangeCheck`-style trap); overlap decided from bounds (normalized so
  `to last` == `until a.length`); no overlap → `memcpy` / element loop; same
  direction step 1 → `memmove`; other possible overlap → compile error;
  undecidable → assume overlap. Element-wise `==` / `!=`. `for` over a range
  place. Compound assignment and multiple assignment with range places →
  "not supported yet".

### Phase 6: red team, docs, changelog
- Fresh subagent given only section 1 of the design; fix each finding with a
  regression test.
- Docs: rewrite `ranges-and-slices.md`, new `docs/language/text.md`,
  overloading in `functions.md`, `types.md` (`last`, slices), mangling page,
  reference, roadmap (resolve "Disjoint constant slices", "Loops over arrays
  of `&mut`"), changelog, friction log.

## Verification

- `cargo test --workspace --all-targets --all-features` (both borrow-check
  modes run inside the borrowck and doc tests), `cargo clippy --all-targets
  --all-features -- -D warnings`, `cargo fmt --check`.
- Every rule: one passing and one failing test; error tests check message and
  span; run tests use `// stdout:`. The test list in the request is the
  checklist (overloading, loops, slices, borrow check in both modes, `str`,
  UTF-8 guarantee, range places, Windows bytes).
- `nm` symbol tests for suffixed and plain names; CI on Linux, macOS, Windows.
- Monotonicity lists updated with reasons for every mode difference.

## Additions at approval (2026-12-20)

1. **The could-take test marks no import as used.** Checking expressions sets
   the import-used `Cell`; a speculative check of a losing candidate could
   hide an unused-import warning. Imports are marked only when the winner is
   checked for real. Test.
2. **Index lists meet ranges:** `a[0, 2 to 4]` (a range in an index list) is
   "not supported yet". `last` in an index list (`a[0, last] = 1, 2`) works:
   every position has the same base. Tests for both.
3. **A literal in a `[N]u8` is a copy:** `var [4]u8 tag = "RIFF"; tag[0] = 0;`
   compiles and leaves the static data alone; a second use of the same
   literal still reads `RIFF`. Test.
4. **Teaching errors:** `str == []u8` is a type error suggesting `.bytes()`;
   `for u8 b in s` on a `str` is an error suggesting `s.bytes()`.
5. **Known false positive:** summaries keep sub-ranges as `[_]`, so a function
   returning `@p[0 until 4]` keeps all of `p` borrowed in the caller. Test
   pinning it, plus an entry in roadmap "Borrow check, later".
6. **Rotate shape:** range places in a multiple assignment are "not supported
   yet"; record the rotate shape (`a[0 until 7], a[7] = a[1 until 8], a[0]`) in
   the roadmap next to the swap and reverse shapes.
7. **Windows, no stdout:** `GetStdHandle` returning null or
   `INVALID_HANDLE_VALUE` (e.g. a GUI-subsystem program) makes `write_buffer`
   return -1. Unit test where possible.
