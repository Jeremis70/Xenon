//! Range places: `a[range]` without `@`, the elements of a range one by one,
//! in any direction or step. How they are copied, compared and looped over,
//! and which copies are refused because they would need a buffer. Programs
//! that run are in `cli_integration.rs`; borrows in `borrowck.rs`.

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

#[track_caller]
fn assert_checks(src: &str) {
    if let Err(error) = check(src) {
        panic!("{src}\n{error}");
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

const OVERLAP: &str = "these ranges may share elements, and copying them would need a buffer; \
                       ranges of one array are copied over each other only both up or both \
                       down one by one";

// ── Copies ──────────────────────────────────────────────────────────────────

#[test]
fn ranges_are_copied_in_any_direction_or_step() {
    let dump = thir(
        "fn f() { var [8]i32 a = [0 repeat 8]; let [8]i32 b = a; \
         a[0 to last] = b[last to 0]; a[0 until 4] = b[0 until 8 by 2]; \
         a[last to 4 by -2] = b[0 until 2]; }",
    );
    assert!(
        dump.contains(
            "a@b1[(0_isize as i64 [IntToInt]) to last] = \
             down(b@b2[(0_usize as u64 [IntToInt]) to last]) [copy, overlap None]"
        ),
        "{dump}"
    );
    assert!(
        dump.contains("= up(b@b2[") && dump.contains(" by 2_usize)"),
        "{dump}"
    );
    assert!(
        dump.contains("down(a@b1[(4_usize as u64 [IntToInt]) to last] by 2_usize) = "),
        "{dump}"
    );
}

#[test]
fn whole_arrays_slices_and_literals_are_sequences_too() {
    assert_checks(
        "fn f([]mut i32 s, []i32 t) { var [3]i32 a = [0, 0, 0]; let [3]i32 b = [1, 2, 3]; \
         a[0 to last] = b; a[0 to last] = [4, 5, 6]; s[0 until 3] = a; s[0 to last] = t; \
         a[last to 0] = t[0 until 3]; }",
    );
    // A literal gets the target's element type, and its length is
    // compared with the target's.
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; a[0 until 3] = [7, 8]; }",
        "the range assigned to has 3 elements, but the value has 2",
        "a[0 until 3] = [7, 8];",
    );
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; a[0 until 2] = 5; }",
        "`i64` has no elements to copy, compare or walk one by one",
        "5",
    );
}

#[test]
fn lengths_must_match_when_known() {
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; let [4]i32 b = a; a[0 until 3] = b[0 until 2]; }",
        "the range assigned to has 3 elements, but the value has 2",
        "a[0 until 3] = b[0 until 2];",
    );
    // A step counts what it visits: 0, 3 and 6 are three elements.
    assert_error_at(
        "fn f() { var [8]i32 a = [0 repeat 8]; let [8]i32 b = a; \
         a[0 until 2] = b[0 until 7 by 3]; }",
        "the range assigned to has 2 elements, but the value has 3",
        "a[0 until 2] = b[0 until 7 by 3];",
    );
    assert_checks(
        "fn f() { var [8]i32 a = [0 repeat 8]; let [8]i32 b = a; \
         a[0 until 3] = b[0 until 7 by 3]; a[0 until 3] = b[last to 0 by -3]; }",
    );
    // Unknown lengths are checked when the copy runs.
    assert_checks("fn f([]mut i32 s, []i32 t) { s[0 to last] = t[last to 0]; }");
}

#[test]
fn element_types_must_match() {
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; let [4]u8 b = [1, 2, 3, 4]; a[0 until 2] = b[0 until 2]; }",
        "type mismatch: expected `[_]i32`, found `[_]u8`",
        "b[0 until 2]",
    );
}

#[test]
fn the_target_must_be_writable() {
    assert_error_at(
        "fn f([4]i32 a) { a[0 until 2] = a[2 until 4]; }",
        "`a` is a parameter; copy it into a `var` to change it",
        "a[0 until 2]",
    );
    assert_error_at(
        "fn f([]i32 s, []i32 t) { s[0 to last] = t; }",
        "cannot write through `[]i32`: `s` is read-only; make it `[]mut i32`",
        "s[0 to last]",
    );
}

// ── Overlap ─────────────────────────────────────────────────────────────────

#[test]
fn ranges_of_one_array_that_share_no_element_are_copied() {
    for copy in [
        "a[0 until 4] = a[4 until 8];",
        "a[0 until 4] = a[last to 4];",
        "a[0 until 2] = a[4 until 8 by 2];",
        // 1, 3, 5 and 7 against 0, 2, 4 and 6.
        "a[0 until 8 by 2] = a[1 until 8 by 2];",
        // 7, 5, 3 and 1 against 0, 2, 4 and 6.
        "a[last to 0 by -2] = a[0 until 8 by 2];",
        "a[4 to last] = a[3 to 0];",
        // `to last` and `until 8` are the same end.
        "a[0 until 4] = a[4 to last];",
    ] {
        let dump = thir(&format!("fn f() {{ var [8]i32 a = [0 repeat 8]; {copy} }}"));
        assert!(dump.contains("[copy, overlap None]"), "{copy}\n{dump}");
    }
    // Different fields and different arrays never share elements.
    let dump = thir(
        "fn f() { var ([4]i32, [4]i32) t = ([1, 2, 3, 4], [5, 6, 7, 8]); \
         t.0[0 to last] = t.1[last to 0]; }",
    );
    assert!(dump.contains("[copy, overlap None]"), "{dump}");
    let dump = thir("fn f([]mut i32 s, []i32 t) { s[0 to last] = t[last to 0]; }");
    assert!(dump.contains("[copy, overlap None]"), "{dump}");
}

#[test]
fn overlapping_ranges_in_one_direction_by_one_are_moved() {
    for copy in [
        "a[1 until 8] = a[0 until 7];",
        "a[0 until 7] = a[1 until 8];",
        "a[last to 1] = a[last - 1 to 0];",
        "a[0 until n] = a[1 until n + 1];",
    ] {
        let dump = thir(&format!(
            "fn f(usize n) {{ var [8]i32 a = [0 repeat 8]; {copy} }}"
        ));
        assert!(
            dump.contains("[copy, overlap SameDirection]"),
            "{copy}\n{dump}"
        );
    }
    let dump =
        thir("fn f([]mut i32 s, usize k) { s[0 until s.length - k] = s[k until s.length]; }");
    assert!(dump.contains("[copy, overlap SameDirection]"), "{dump}");
}

#[test]
fn copies_that_would_need_a_buffer_are_refused() {
    for (copy, at) in [
        // Reversing in place.
        (
            "a[0 to last] = a[last to 0];",
            "a[0 to last] = a[last to 0];",
        ),
        ("a[0 until 3] = a[3 to 1];", "a[0 until 3] = a[3 to 1];"),
        // A step that may land on a stored element.
        (
            "a[0 until 4] = a[0 until 8 by 2];",
            "a[0 until 4] = a[0 until 8 by 2];",
        ),
        (
            "a[0 until 4] = a[1 until 8 by 2];",
            "a[0 until 4] = a[1 until 8 by 2];",
        ),
        // A stepped walk down starts at its first bound: `3 to 0 by -2` is
        // 3 and 1, which `1 to 3 by 2` also visits, in the other order.
        (
            "a[3 to 0 by -2] = a[1 to 3 by 2];",
            "a[3 to 0 by -2] = a[1 to 3 by 2];",
        ),
        (
            "a[5 to 0 by -2] = a[1 to 5 by 2];",
            "a[5 to 0 by -2] = a[1 to 5 by 2];",
        ),
        (
            "a[1 to 5 by 2] = a[5 to 0 by -2];",
            "a[1 to 5 by 2] = a[5 to 0 by -2];",
        ),
        (
            "a[4 to 0 by -3] = a[1 to 4 by 3];",
            "a[4 to 0 by -3] = a[1 to 4 by 3];",
        ),
        // Bounds out of sight: they may share elements.
        (
            "a[0 until 2] = a[n + 1 to n by -1];",
            "a[0 until 2] = a[n + 1 to n by -1];",
        ),
    ] {
        assert_error_at(
            &format!("fn f(usize n) {{ var [8]i32 a = [0 repeat 8]; {copy} }}"),
            OVERLAP,
            at,
        );
    }
    assert_error_at(
        "fn f([]mut i32 s) { s[0 to last] = s[last to 0]; }",
        OVERLAP,
        "s[0 to last] = s[last to 0];",
    );
    // Raw pointers may lead to the same array: where the ranges lie is not
    // known, so only a `memmove`, which compares addresses, can copy them.
    assert_error_at(
        "fn f(*mut [4]i32 p, *mut [4]i32 q) { (*p)[0 until 2] = (*q)[3 to 2]; }",
        OVERLAP,
        "(*p)[0 until 2] = (*q)[3 to 2];",
    );
    assert_error_at(
        "fn f(*mut [4]&i32 p, *mut [4]&i32 q) { (*p)[0 until 2] = (*q)[2 until 4]; }",
        OVERLAP,
        "(*p)[0 until 2] = (*q)[2 until 4];",
    );
    for copy in [
        "fn f(*mut [4]i32 p, *mut [4]i32 q) { (*p)[0 until 2] = (*q)[2 until 4]; }",
        "fn f(*mut [4]i32 p) { (*p)[0 until 2] = (*p)[1 until 3]; }",
        // A range of a range is not compared with its array either.
        "fn f() { var [6]i32 a = [0, 1, 2, 3, 4, 5]; a[0 until 2][0 until 2] = a[1 until 3]; }",
        "fn f() { var [6]i32 a = [0, 1, 2, 3, 4, 5]; a[last to 4] = a[0 until 4][last to 2]; }",
    ] {
        let dump = thir(copy);
        assert!(
            dump.contains("[copy, overlap SameDirection]"),
            "{copy}\n{dump}"
        );
    }
    assert_checks("fn f(*mut [4]i32 p) { (*p)[0 until 2] = (*p)[2 until 4]; }");
}

// ── Comparisons ─────────────────────────────────────────────────────────────

#[test]
fn ranges_compare_element_by_element() {
    let dump = thir(
        "fn f([5]i32 p, []i32 s) -> bool { return p == p[last to 0] and s[0 until 2] != [1, 2]; }",
    );
    assert!(
        dump.contains("Eq(p@b0[0_u32 to last], down(p@b0[(0_usize as u64 [IntToInt]) to last]))"),
        "{dump}"
    );
    // A literal is a whole range of a value of the other's element type.
    assert!(dump.contains(", [1_i32, 2_i32][0_u32 to last])"), "{dump}");
    assert_checks("fn f([]i32 s) -> bool { return s == s[last to 0]; }");
    assert_error_at(
        "fn f([4]i32 a) -> bool { return a[0 until 2] < a[2 until 4]; }",
        "invalid operands for `Lt`: ranges only support `==` and `!=`, not `Lt`",
        "a[0 until 2] < a[2 until 4]",
    );
    assert_error_at(
        "fn f([4]i32 a, [4]u8 b) -> bool { return a[0 until 2] == b[0 until 2]; }",
        "invalid operands for `Eq`: incompatible types `[_]i32` and `[_]u8`",
        "a[0 until 2] == b[0 until 2]",
    );
}

// ── Loops ───────────────────────────────────────────────────────────────────

#[test]
fn loops_walk_ranges_in_any_direction_or_step() {
    assert_checks(
        "fn f([]i32 s) -> i32 { var i32 t = 0; for i32 x in s[last to 0] { t += x; } \
         for i32 x in s[0 to last by 2] { t += x; } for &i32 x in s[last to 1 by -3] { t += x; } \
         return t; }",
    );
    assert_checks(
        "fn f() { var [6]i32 a = [1, 2, 3, 4, 5, 6]; for &mut i32 x in a[last to 0 by -2] { x = 0; } }",
    );
    assert_error_at(
        "fn f([6]i32 a) { for &mut i32 x in a[last to 0] { x = 0; } }",
        "`a` is a parameter; copy it into a `var` to change it through a reference",
        "a[last to 0]",
    );
}

// ── Directions and steps ────────────────────────────────────────────────────

#[test]
fn a_step_must_go_the_way_the_bounds_run() {
    assert_error_at(
        "fn f([8]i32 a) { for i32 x in a[last to 0 by 2] { } }",
        "this range runs down, but its step is positive: write `by -2`",
        "by |2",
    );
    assert_error_at(
        "fn f([8]i32 a) { for i32 x in a[0 until 6 by -2] { } }",
        "this range runs up, but its step is negative: write `by 2`",
        "-2",
    );
    assert_error_at(
        "fn f([8]i32 a) { for i32 x in a[1 to last by -1] { } }",
        "this range runs up, but its step is negative: write `by 1`",
        "-1",
    );
    // Out of sight, the step gives the direction.
    assert_checks("fn f([8]i32 a, usize i, usize j) { for i32 x in a[i to j by -1] { } }");
}

#[test]
fn only_ranges_that_run_up_by_one_have_indices() {
    assert_error_at(
        "fn f([4]i32 a) { let []i32 s = @a[last to 0]; }",
        "a slice is contiguous and ascending; loop over the range or copy it",
        "last to 0",
    );
    assert_error_at(
        "fn f([4]i32 a) -> i32 { return a[0 until 4 by 2][1]; }",
        "a range that runs down or by a step has no indices of its own; index what it is a \
         range of",
        "0 until 4 by 2",
    );
    // A range that runs up by one is numbered from its start.
    let dump = thir("fn f([4]i32 a) -> i32 { return a[1 until 3][last]; }");
    assert!(
        dump.contains("a@b0[(1_isize as i64 [IntToInt]) until"),
        "{dump}"
    );
}

// ── Not yet, and not on text ────────────────────────────────────────────────

#[test]
fn updating_and_multiple_assignment_are_not_supported_yet() {
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; a[0 until 2] += a[2 until 4]; }",
        "updating every element of a range is not supported yet",
        "a[0 until 2]",
    );
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; a[0 until 2]++; }",
        "updating every element of a range is not supported yet",
        "a[0 until 2]",
    );
    // The rotate shape, among others.
    assert_error_at(
        "fn f() { var [8]i32 a = [0 repeat 8]; a[0 until 7], a[7] = a[1 until 8], a[0]; }",
        "a range of elements in a multiple assignment is not supported yet",
        "a[0 until 7]",
    );
    assert_error_at(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; var i32 x = 0; x, a[0] = 1, a[1 until 2]; }",
        "a range of elements in a multiple assignment is not supported yet",
        "a[1 until 2]",
    );
}

#[test]
fn text_is_not_taken_byte_by_byte() {
    let message = "the bytes of a `str` are not taken one by one, which could cut its \
                   characters; use `.bytes()`";
    assert_error_at(
        "fn f(str s) -> bool { return s[0 until 1] == s[1 until 2]; }",
        message,
        "s[0 until 1]",
    );
    assert_error_at(
        "fn f(str s) { for u8 b in s[last to 0] { } }",
        message,
        "s[last to 0]",
    );
    assert_checks("fn f(str s) -> bool { let []u8 b = s.bytes(); return b == b[last to 0]; }");
}

#[test]
fn a_range_has_no_members() {
    assert_error_at(
        "fn f([]i32 s) -> usize { return s[0 to last].length; }",
        "a range of elements has no member `length`; refer to it with `@` as a slice first, as \
         `let []i32 s = @a[0 to last];`, and use `s.length`",
        "s[0 to last]",
    );
    assert_error_at(
        "fn f(str s) -> usize { return s[0 to last].length; }",
        "a range of a `str` is text to refer to: take it with `@`, as in `@s[0 until 2]`",
        "s[0 to last]",
    );
}

#[test]
fn reference_slots_at_runtime_indices_may_be_one() {
    // `refs[i]` and `refs[j]` are one slot when `i` equals `j`: a reversed
    // copy between them would need a buffer.
    assert_error_at(
        "fn f([2]&mut [4]i32 refs, usize i, usize j) { refs[i][0 until 3] = refs[j][3 to 1]; }",
        "these ranges may share elements, and copying them would need a buffer; ranges of \
         one array are copied over each other only both up or both down one by one",
        "refs[i][0 until 3] = refs[j][3 to 1];",
    );
    // Both up by one: a `memmove`. Two different constant slots: apart.
    assert_checks(
        "fn f([2]&mut [4]i32 refs, usize i, usize j) { refs[i][0 until 3] = refs[j][1 until 4]; }",
    );
    assert_checks("fn g([2]&mut [4]i32 refs) { refs[0][0 until 3] = refs[1][3 to 1]; }");
    // An index in a range counts from its start: `refs[1 until 2][0]` is
    // `refs[1]`, and `refs[0 until 2][1]` too.
    for slot in [
        "refs[1 until 2][0]",
        "refs[0 until 2][1]",
        "refs[1 to 1][0]",
    ] {
        let assignment = format!("{slot}[0 until 3] = refs[1][3 to 1];");
        assert_error_at(
            &format!("fn f([2]&mut [4]i32 refs) {{ {assignment} }}"),
            "these ranges may share elements, and copying them would need a buffer; ranges of \
             one array are copied over each other only both up or both down one by one",
            &assignment,
        );
    }
    assert_checks("fn g([2]&mut [4]i32 refs) { refs[1 until 2][0][0 until 3] = refs[0][3 to 1]; }");
}

#[test]
fn empty_walks_down_count_no_elements() {
    // `last until 3` of three elements, and `last until 0` of none, are
    // empty: their hulls start one past their end.
    assert_checks(
        "fn f() { var [3]i32 a = [1, 2, 3]; let [3]i32 b = a; a[0 until 0] = b[last until 3]; }",
    );
    assert_checks("fn f() { var [0]i32 a = []; let [0]i32 b = []; a[last until 0] = b; }");
}

#[test]
fn literals_beside_a_range_take_its_element_type_and_their_own_length() {
    assert_checks("fn f(&[3]i32 a) -> bool { return a[0 until 2] == [1]; }");
    assert_checks("fn f([]mut i32 s) { s[0 to last] = [1, 2]; }");
    assert_error_at(
        "fn f() { var [3]i32 a = [1, 2, 3]; a[0 to last] = [1, 2]; }",
        "the range assigned to has 3 elements, but the value has 2",
        "a[0 to last] = [1, 2];",
    );
}

#[test]
fn the_length_of_an_array_behind_a_reference_is_a_constant() {
    assert_error_at(
        "fn f(&[4]i32 p) -> i32 { return p[p.length]; }",
        "array index 4 is out of bounds for length 4",
        "p.length",
    );
    assert!(check("fn f(&mut [4]i32 p) { p[0 until p.length] = [1, 2, 3]; }").is_err());
}

/// Checking a bound may take a bit more than its type has: to hold it
/// beside a signed one, or the `e + 1` a walk down `until e` starts at.
#[test]
fn bounds_whose_check_needs_too_wide_an_integer_are_refused() {
    let message = "cannot check a `u8388608` index here: it takes an integer wider than \
                   8388608 bits";
    for (range, at) in [
        ("last until e", "last until |e"),
        ("n until e by -1", "n until |e"),
        ("b until e", "b until |e"),
        ("e until b", "s[|e"),
    ] {
        assert_error_at(
            &format!(
                "fn f([]i32 s, i8 b, usize n, u8388608 e) {{ for i32 x in s[{range}] {{ }} }}"
            ),
            message,
            at,
        );
    }
    // The widest that fit.
    assert_checks("fn f([]i32 s, u8388608 e) { for i32 x in s[0 until e] { } }");
    assert_checks("fn f([]i32 s, u8388608 e) -> []i32 { return @s[0 until e]; }");
    assert_checks("fn f([]i32 s, u8388607 e) { for i32 x in s[last until e] { } }");
    assert_checks("fn f([]i32 s, i8 b, u8388607 e) { for i32 x in s[b until e] { } }");
}

/// What `@` takes is a slice, which only runs up, in an assignment as in a
/// declaration.
#[test]
fn an_assigned_slice_runs_up_as_a_declared_one() {
    for value in ["@s[k until 0]", "@s[k until 0] if c else @s[0 until k]"] {
        assert_checks(&format!(
            "fn f([]i32 s, usize k, bool c) {{ let []i32 u = {value}; var []i32 t = s; t = {value}; }}"
        ));
    }
}

/// Only the range `@` takes is a slice, not one in the expression that
/// gives the pointer it goes through.
#[test]
fn a_range_compared_inside_an_address_needs_its_direction() {
    for (ty, operand) in [
        ("*S", "*ptr(p, s[k to 0] == s[0 to last])"),
        ("*i32", "(*ptr(p, s[k to 0] == s[0 to last])).x"),
    ] {
        assert_error_at(
            &format!(
                "struct S {{ i32 x; }} fn ptr(*S p, bool b) -> *S {{ return p; }} \
                 fn f([]i32 s, *S p, usize k) {{ let {ty} q = @{operand}; }}"
            ),
            "these bounds don't show which way the range runs: write `by -1` after them to run \
             down, or `by 1` to run up",
            "k to 0",
        );
    }
}

/// `@` of something reached through a range takes no slice of that range,
/// which needs its direction as it does without the `@`.
#[test]
fn a_range_an_address_goes_through_needs_its_direction() {
    let program = |range: &str, address: &str, rest: &str, ty: &str| {
        format!(
            "struct S {{ i32 x; (i32, [3]i32) t; [3]i32 a; }} \
             fn f([]S s, usize k) {{ let {ty} q = {address}s[{range}]{rest}; }}"
        )
    };
    for (rest, ty) in [
        ("[0]", "S"),
        ("[0].x", "i32"),
        ("[0].t.0", "i32"),
        ("[0].t.1[k]", "i32"),
        ("[0].a[1]", "i32"),
        ("[0 to k][0]", "S"),
        ("[0 to k][0].a[1]", "i32"),
    ] {
        let reference = format!("&{ty}");
        for range in ["k to 0", "last - 1 to k"] {
            for (address, ty) in [("@", reference.as_str()), ("", ty)] {
                assert_error_at(
                    &program(range, address, rest, ty),
                    "these bounds don't show which way the range runs: write `by -1` after them \
                     to run down, or `by 1` to run up",
                    range,
                );
            }
        }
        for range in ["k to 0 by 1", "0 to k"] {
            assert_checks(&program(range, "@", rest, &reference));
        }
    }
    // A slice of what a range leads to: the last range is the slice.
    for (rest, ty) in [("[0].a[k to 0]", "[]i32"), ("[0 to k]", "[]S")] {
        assert_error_at(
            &program("k to 0", "@", rest, ty),
            "these bounds don't show which way the range runs: write `by -1` after them to run \
             down, or `by 1` to run up",
            "k to 0",
        );
        assert_checks(&program("k to 0 by 1", "@", rest, ty));
    }
    assert_checks(&program("k to 0", "@", "", "[]S"));
}

#[test]
fn a_constant_negative_bound_down_suggests_to_0() {
    for base in ["[]i32", "[3]i32"] {
        for (range, bound) in [
            ("last until -1", "-1"),
            ("2 until -1", "-1"),
            ("i until -1 by -1", "-1"),
            ("last until -2", "-2"),
        ] {
            assert_error_at(
                &format!("fn f({base} s, i64 i) {{ for i32 x in s[{range}] {{ }} }}"),
                &format!(
                    "a bound inside `[]` is from 0 to the length, not {bound}: to run down to \
                     the first element, write `to 0`, as in `last to 0`"
                ),
                bound,
            );
        }
    }
    assert_checks("fn f() { for i32 i in 2 until -1 { } }");
}
