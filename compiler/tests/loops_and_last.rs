//! `last` inside `[]`, ranges inside `[]` as far as they go before slices,
//! and reference loop variables over arrays.

use xenonc::error::SemanticError;
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::middle::target::TargetSpec;
use xenonc::middle::thir::ThirProgram;
use xenonc::middle::thir::pretty::thir_program_to_string;
use xenonc::middle::typecheck::check_program;

const TARGET: TargetSpec = TargetSpec::new(64);

fn check(src: &str) -> Result<ThirProgram, SemanticError> {
    let tokens = lex(src).expect("lexing should succeed");
    let program = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    check_program(&program, &TARGET)
}

#[track_caller]
fn thir(src: &str) -> String {
    match check(src) {
        Ok(program) => thir_program_to_string(&program),
        Err(error) => panic!("{src}\n{error}"),
    }
}

/// Asserts that `src` fails with `message` at `at`: the first occurrence
/// of `at`, or, for `before|text`, `text` right after the first `before`.
#[track_caller]
fn assert_error_at(src: &str, message: &str, at: &str) {
    let error = match check(src) {
        Ok(_) => panic!("{src}\nexpected an error"),
        Err(error) => error,
    };
    assert_eq!(error.to_string(), message, "{src}");
    let (before, at) = at.split_once('|').unwrap_or(("", at));
    let start = src
        .find(&format!("{before}{at}"))
        .unwrap_or_else(|| panic!("`{before}{at}` is not in {src}"))
        + before.len();
    let span = error.span().expect("the error has a span");
    assert_eq!(
        (span.start, span.end),
        (start, start + at.len()),
        "{src}\nthe error is at `{}`",
        &src[span.start..span.end]
    );
}

// ── `last` ──────────────────────────────────────────────────────────────────

#[test]
fn last_is_the_last_index_of_an_array() {
    // A `usize`, a constant for an array.
    let dump = thir("fn f([4]u8 a) -> u8 { return a[last]; }");
    assert!(dump.contains("a@b0[(3_usize"), "{dump}");
    let dump = thir("fn f([4]u8 a) -> u8 { return a[last - 1]; }");
    assert!(
        dump.contains("3_usize") && dump.contains("1_usize"),
        "{dump}"
    );
    // It is no literal: other index types do not mix with it.
    assert_error_at(
        "fn f([4]u8 a, u8 k) -> u8 { return a[last - k]; }",
        "invalid operands for `Sub`: mixed integer types `usize` and `u8`",
        "last - k",
    );
}

#[test]
fn last_on_an_empty_array_is_an_error() {
    assert_error_at(
        "fn f([0]u8 a) -> u8 { return a[last]; }",
        "`last` has no value here: `[0]u8` is empty",
        "a[|last",
    );
}

#[test]
fn last_is_only_valid_inside_brackets() {
    assert_error_at(
        "fn f() -> u64 { return last; }",
        "`last` is only valid inside `[]` of something with a length",
        "last",
    );
    // An array literal's brackets have no length to speak of.
    assert_error_at(
        "fn f() -> [1]u64 { return [last]; }",
        "`last` is only valid inside `[]` of something with a length",
        "last",
    );
}

#[test]
fn last_belongs_to_the_innermost_brackets() {
    // `a[b[last]]`: `last` is `b`'s, 1, not `a`'s, 3.
    let dump = thir("fn f([4]u8 a, [2]u8 b) -> u8 { return a[b[last]]; }");
    assert!(dump.contains("b@b1[(1_usize"), "{dump}");
    // Chained brackets: each `last` is its own array's.
    let dump = thir("fn f([2][3]u8 g) -> u8 { return g[last][last]; }");
    assert!(
        dump.contains("g@b0[(1_usize") && dump.contains("[(2_usize"),
        "{dump}"
    );
    // The innermost empty array is the one reported.
    assert_error_at(
        "fn f([4]u8 a, [0]u8 b) -> u8 { return a[b[last]]; }",
        "`last` has no value here: `[0]u8` is empty",
        "b[|last",
    );
}

#[test]
fn last_works_in_an_index_list() {
    // Every position of the list has the same base.
    let dump = thir("fn f() { var [4]u8 a = [1, 2, 3, 4]; a[0, last] = 9; }");
    // `last` is index 3, which the second element is written at.
    assert!(dump.contains("let _@b4: u64 = (3_usize as u64"), "{dump}");
    assert!(dump.contains("(*_@b1)[_@b4] = _@b6;"), "{dump}");
    // Of a slice, `last` reads its length again where it is evaluated.
    assert!(check("fn f([]mut u8 s) { s[0, last] = 9; }").is_ok());
}

// ── Ranges inside `[]` ──────────────────────────────────────────────────────

#[test]
fn a_range_is_not_a_value() {
    // A range of elements is a place: `@` makes a slice of it, and it is
    // copied, compared or walked element by element, never read whole.
    for (src, at) in [
        ("fn f([4]u8 a) -> u8 { return a[0 to 2]; }", "a[0 to 2]"),
        (
            "fn f([4]u8 a) -> u8 { return a[1 until last]; }",
            "a[1 until last]",
        ),
    ] {
        assert_error_at(
            src,
            "a range of elements is not a value: copy it into another range \
             (`b[0 to last] = a[1 to 3]`), compare it, loop over it, or refer to it with `@`",
            at,
        );
    }
}

#[test]
fn a_range_in_an_index_list_is_not_supported_yet() {
    assert_error_at(
        "fn f() { var [8]u8 a = [0, 0, 0, 0, 0, 0, 0, 0]; a[0, 2 to 4] = 1; }",
        "a range in an index list is not supported yet",
        "2 to 4",
    );
}

// ── Reference loop variables ────────────────────────────────────────────────

#[test]
fn the_written_type_picks_copy_or_reference() {
    // A copy of each element, as before.
    let dump = thir("fn f([2]u8 a) { for u8 x in a { } }");
    assert!(dump.contains("&[2]u8"), "{dump}");
    // A shared reference to each element.
    let dump = thir("fn f([2]u8 a) { for &u8 x in a { } }");
    assert!(dump.contains("let x@b3: &u8 = &"), "{dump}");
    // A mutable one: the loop borrows the array `&mut`.
    let dump = thir("fn f() { var [2]u8 a = [1, 2]; for &mut u8 x in a { x = 0; } }");
    assert!(dump.contains("&mut [2]u8 = &mut a@b0"), "{dump}");
    assert!(dump.contains("let x@b3: &mut u8 = &mut"), "{dump}");
}

#[test]
fn any_other_written_type_is_an_error() {
    assert_error_at(
        "fn f([2]u8 a) { for &u16 x in a { } }",
        "loop variable is `&u16` but the elements are `u8`",
        "&u16",
    );
    assert_error_at(
        "fn f([2]u8 a) { for *u8 x in a { } }",
        "loop variable is `*u8` but the elements are `u8`",
        "*u8",
    );
}

#[test]
fn a_mut_loop_needs_a_writable_array() {
    assert_error_at(
        "fn f() { let [2]u8 a = [1, 2]; for &mut u8 x in a { x = 0; } }",
        "`a` is `let`; declare it with `var` to change it through a reference",
        "in |a",
    );
    assert_error_at(
        "fn f([2]u8 a) { for &mut u8 x in a { } }",
        "`a` is a parameter; copy it into a `var` to change it through a reference",
        "in |a",
    );
    assert_error_at(
        "fn f(&[2]u8 a) { for &mut u8 x in a { } }",
        "cannot take a mutable address through `&[2]u8`: `a` is read-only; make it `&mut [2]u8`",
        "in |a",
    );
    // Through a `&mut`: fine. An array literal is a temporary: the change
    // would be lost.
    assert!(check("fn f(&mut [2]u8 a) { for &mut u8 x in a { x = 0; } }").is_ok());
    assert_error_at(
        "fn f() { for &mut u8 x in [1, 2] { x = 0; } }",
        "a `&mut` loop over a temporary array would lose the change; store it in a `var` first",
        "[1, 2]",
    );
}

#[test]
fn writing_a_copy_teaches_the_reference_loop() {
    assert_error_at(
        "fn f() { var [2]i32 a = [1, 2]; for i32 x in a { x = 10; } }",
        "`x` is a copy of the element; to change the elements, loop with `&mut i32 x`",
        "{ |x",
    );
    // A `&mut` loop variable writes through, but cannot be reseated.
    assert!(check("fn f() { var [2]i32 a = [1, 2]; for &mut i32 x in a { x = 10; } }").is_ok());
    assert_error_at(
        "fn f(&mut i32 o) { var [2]i32 a = [1, 2]; for &mut i32 x in a { x = o; } }",
        "cannot assign to loop variable `x`",
        "{ |x",
    );
}

#[test]
fn arrays_of_references_iterated_by_value_keep_their_type() {
    // The written type is the element type: a copy, as before.
    let dump = thir(
        "fn f(&mut i32 p, &mut i32 q) { var [2]&mut i32 refs = [p, q]; \
         for &mut i32 v in refs { v = 1; } }",
    );
    assert!(dump.contains("let v@b5: &mut i32 = (*_@b3)["), "{dump}");
    // The copy of a `&mut` needs the array borrowed `&mut`.
    assert!(dump.contains("&mut [2]&mut i32 = &mut refs"), "{dump}");
    // A reference to each slot.
    let dump = thir(
        "fn f(&mut [1]&mut i32 refs, &mut i32 o) { \
         for &mut &mut i32 s in refs { s = o; break; } }",
    );
    assert!(dump.contains("let s@b"), "{dump}");
}

#[test]
fn clauses_work_with_reference_loop_variables() {
    assert!(
        check(
            "fn f() { var [4]i32 a = [1, 2, 3, 4]; \
             for &mut i32 x in a with i where x > 1 while i < 3 { x = i as i32; } }"
        )
        .is_ok()
    );
}

#[test]
fn a_mut_loop_over_a_temporary_array_would_lose_the_change() {
    assert_error_at(
        "fn mk() -> [3]i32 { return [1, 2, 3]; }\nfn f() { for &mut i32 x in mk() { x = 0; } }",
        "a `&mut` loop over a temporary array would lose the change; store it in a `var` first",
        "in |mk()",
    );
    // A shared loop over it reads it, and a result that refers to
    // elements, a `[]mut` or a `&mut [N]T`, changes them where they are.
    assert_checks("fn mk() -> [3]i32 { return [1, 2, 3]; }\nfn f() { for &i32 x in mk() { } }");
    assert_checks(
        "fn view([]mut i32 s) -> []mut i32 { return s; }\n\
         fn whole(&mut [3]i32 a) -> &mut [3]i32 { return a; }\n\
         fn f() { var [3]i32 a = [1, 2, 3]; for &mut i32 x in view(@a) { x = 0; } \
         for &mut i32 x in whole(@a) { x = 1; } }",
    );
}

#[test]
fn a_mut_loop_over_a_range_of_a_temporary_would_lose_the_change() {
    assert_error_at(
        "fn make() -> [3]i32 { return [1, 2, 3]; }\n\
         fn f() { for &mut i32 x in make()[0 to last] { x = 0; } }",
        "a `&mut` loop over a temporary array would lose the change; store it in a `var` first",
        "in |make()[0 to last]",
    );
    // Ranges of results that refer to elements, and of variables, change
    // them where they are; a shared loop only reads.
    assert_checks(
        "fn view([]mut i32 s) -> []mut i32 { return s; }\n\
         fn whole(&mut [3]i32 a) -> &mut [3]i32 { return a; }\n\
         fn make() -> [3]i32 { return [1, 2, 3]; }\n\
         fn f() { var [3]i32 a = [1, 2, 3]; \
         for &mut i32 x in view(@a)[0 to last] { x = 0; } \
         for &mut i32 x in whole(@a)[1 to last] { x = 1; } \
         for &mut i32 x in a[last to 0] { x = 2; } \
         for &i32 x in make()[0 to last] { } }",
    );
}

#[track_caller]
fn assert_checks(src: &str) {
    if let Err(error) = check(src) {
        panic!("{src}\n{error}");
    }
}

// ── The direction of a range ────────────────────────────────────────────────

const NEEDS_STEP: &str = "these bounds don't show which way the range runs: write `by -1` \
     after them to run down, or `by 1` to run up";

/// What the bounds of a range show about its direction, found by trying it
/// without a step and with one each way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Down,
    Up,
    /// Any step is accepted, and none runs up.
    Nothing,
    /// A step is required.
    Unclear,
}

#[track_caller]
fn shown(program: impl Fn(&str) -> String, range: &str) -> Shown {
    let accepts = |step: &str| {
        let src = program(&format!("{range}{step}"));
        match check(&src) {
            Ok(_) => true,
            Err(SemanticError::RangeStepDirection { .. }) if !step.is_empty() => false,
            Err(SemanticError::RangeNeedsStep { .. }) if step.is_empty() => false,
            Err(error) => panic!("{src}\n{error}"),
        }
    };
    match (accepts(""), accepts(" by 1"), accepts(" by -1")) {
        (true, false, true) => Shown::Down,
        (true, true, false) => Shown::Up,
        (true, true, true) => Shown::Nothing,
        (false, true, true) => Shown::Unclear,
        other => panic!("`{range}`: {other:?}"),
    }
}

#[test]
fn every_pair_of_bounds_shows_its_direction() {
    use Shown::{Down, Nothing, Unclear, Up};
    let bounds = [
        "0", "3", "last", "last - 1", "last - 2", "last - k", "k", "k - 1",
    ];
    // A row per start, a column per end.
    let table = [
        [Nothing, Up, Up, Nothing, Nothing, Nothing, Nothing, Nothing],
        [
            Down, Nothing, Up, Nothing, Nothing, Nothing, Nothing, Nothing,
        ],
        [Down, Down, Nothing, Down, Down, Down, Down, Down],
        [Down, Down, Up, Nothing, Down, Unclear, Unclear, Unclear],
        [Down, Down, Up, Up, Nothing, Unclear, Unclear, Unclear],
        [Down, Down, Up, Unclear, Unclear, Unclear, Unclear, Unclear],
        [
            Unclear, Nothing, Up, Nothing, Nothing, Nothing, Nothing, Nothing,
        ],
        [
            Unclear, Nothing, Up, Nothing, Nothing, Nothing, Nothing, Nothing,
        ],
    ];
    for (start, row) in bounds.iter().zip(table) {
        for (end, expected) in bounds.iter().zip(row) {
            for word in ["to", "until"] {
                let range = format!("{start} {word} {end}");
                for ty in ["[]i32", "&[9]i32"] {
                    let program = |range: &str| {
                        format!("fn f({ty} s, usize k) {{ for i32 x in s[{range}] {{ }} }}")
                    };
                    assert_eq!(shown(program, &range), expected, "{ty} s[{range}]");
                }
                // The same rule for a loop over numbers.
                if !range.contains("last") {
                    let program =
                        |range: &str| format!("fn f(usize k) {{ for usize i in {range} {{ }} }}");
                    assert_eq!(shown(program, &range), expected, "for i in {range}");
                }
            }
        }
    }
}

#[test]
fn a_range_that_shows_no_direction_needs_a_step() {
    assert_error_at(
        "fn f([]i32 s) { for usize i in s.length - 1 to 0 { } }",
        NEEDS_STEP,
        "s.length - 1 to 0",
    );
    assert_error_at(
        "fn f([]i32 s, usize k) { for i32 x in s[last - 1 to k] { } }",
        NEEDS_STEP,
        "last - 1 to k",
    );
    // Grouping changes nothing, and neither does the order of a sum.
    for (range, clear) in [
        ("(last - 1) to (last - 3)", true),
        ("1 + last - 2 to last - 3", true),
        ("(last) - 1 to k", false),
        ("k to (0)", false),
    ] {
        let src = format!("fn f([]i32 s, usize k) {{ for i32 x in s[{range}] {{ }} }}");
        assert_eq!(check(&src).is_ok(), clear, "{src}");
    }
    // An array's length is a constant the source does not show: the
    // direction must not depend on it.
    assert_checks("fn f([2]i32 a) { for usize i in 5 until a.length { } }");
    assert_error_at(
        "fn f([4]i32 a, [9]i32 b) { for i32 x in b[a.length to 2] { } }",
        NEEDS_STEP,
        "a.length to 2",
    );
}

/// A slice only runs up: it never needs a step, and a range known to run
/// down is an error.
#[test]
fn a_slice_never_needs_a_step() {
    for range in [
        "last - 3 to k",
        "last - k until last - 1",
        "k until 0",
        "last - k to last",
    ] {
        assert_checks(&format!(
            "fn f([]i32 s, usize k) {{ let []i32 t = @s[{range}]; }}"
        ));
        assert_checks(&format!(
            "fn g([]i32 s) {{ }} fn g(i32 s) {{ }} fn f([]i32 s, usize k) {{ g(@s[{range}]); }}"
        ));
    }
    for range in [
        "last to 0",
        "last to k",
        "last - 1 to last - 3",
        "last - 1 to 0",
        "3 to 0",
    ] {
        assert_error_at(
            &format!("fn f([]i32 s, usize k) {{ let []i32 t = @s[{range}]; }}"),
            "a slice is contiguous and ascending; loop over the range or copy it",
            range,
        );
    }
    // A range in the brackets of a slice's bound is no slice.
    assert_error_at(
        "fn n([]i32 s) -> usize { return 1; } \
         fn f([]i32 s, usize k) { let bool b = s[last - k to 0] == s[k to 0]; }",
        NEEDS_STEP,
        "== s[|k to 0",
    );
}
