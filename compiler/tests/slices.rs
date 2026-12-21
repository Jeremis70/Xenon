//! Slices, `[]T` and `[]mut T`: a pointer to elements and their number.
//! How they are made, converted, indexed, cut, compared and walked.
//! Programs that run are in `cli_integration.rs`; borrows in `borrowck.rs`.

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
fn assert_checks(src: &str) {
    if let Err(error) = check(src) {
        panic!("{src}\n{error}");
    }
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
    let span = error.span().expect("the error has a span");
    assert_eq!(error.to_string(), message, "{src}");
    let (before, at) = at.split_once('|').unwrap_or(("", at));
    let start = src
        .find(&format!("{before}{at}"))
        .unwrap_or_else(|| panic!("`{before}{at}` is not in {src}"))
        + before.len();
    assert_eq!(
        (span.start, span.end),
        (start, start + at.len()),
        "{src}\nthe error is at `{}`",
        &src[span.start..span.end]
    );
}

// ── Making slices ───────────────────────────────────────────────────────────

#[test]
fn at_with_a_slice_destination_makes_a_slice() {
    // Of a whole array, of a range of it, of a slice, of a range of one.
    assert_checks(
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; let []i32 s = @a; let []mut i32 m = @a[1 until 3]; \
         let []i32 t = @s; let []i32 u = @s[1 to last]; }",
    );
    let dump = thir("fn f([4]i32 a) { let []i32 s = @a[1 to last]; }");
    assert!(
        dump.contains("[]i32 = &a@b0[(1_isize as i64 [IntToInt]) to last]"),
        "{dump}"
    );
    // The elements must have the slice's element type.
    assert_error_at(
        "fn f([4]i32 a) { let []u8 s = @a; }",
        "type mismatch: expected `[]u8`, found `&[4]i32`",
        "@a",
    );
    // `@` still needs a destination.
    assert_error_at(
        "fn f([4]i32 a) { let usize n = (@a).length; }",
        "cannot tell what `@` makes here: give its destination a type, such as `&T`, `&mut T`, \
         `*T` or `*mut T`",
        "(@a)",
    );
}

#[test]
fn a_mut_slice_needs_writable_elements() {
    assert_error_at(
        "fn f() { let [2]i32 a = [1, 2]; let []mut i32 m = @a; }",
        "`a` is `let`; declare it with `var` to change it through a reference",
        "@|a",
    );
    assert_error_at(
        "fn f([]i32 s) { let []mut i32 m = @s[0 until 1]; }",
        "cannot take a mutable address through `[]i32`: `s` is read-only; make it `[]mut i32`",
        "s[0 until 1]",
    );
    assert_checks("fn f([]mut i32 s) { let []mut i32 m = @s[0 until 1]; m[0] = 1; }");
}

#[test]
fn array_references_and_mut_slices_convert_to_slices() {
    // `&[N]T` and `&mut [N]T` to `[]T`, `&mut [N]T` to `[]mut T`, and
    // `[]mut T` to `[]T`; not the other way.
    assert_checks(
        "fn take([]i32 s) {} fn take_mut([]mut i32 s) {}\n\
         fn f(&[2]i32 r, &mut [2]i32 m, []mut i32 s) { take(r); take(m); take_mut(m); take(s); }",
    );
    assert_error_at(
        "fn take_mut([]mut i32 s) {} fn f(&[2]i32 r) { take_mut(r); }",
        "type mismatch: expected `[]mut i32`, found `&[2]i32`",
        "(|r",
    );
    assert_error_at(
        "fn take_mut([]mut i32 s) {} fn f([]i32 s) { take_mut(s); }",
        "type mismatch: expected `[]mut i32`, found `[]i32`",
        "(|s",
    );
    // An array is no slice: `@` makes one.
    assert_error_at(
        "fn take([]i32 s) {} fn f([2]i32 a) { take(a); }",
        "type mismatch: expected `[]i32`, found `[2]i32`",
        "(|a",
    );
}

// ── Members ─────────────────────────────────────────────────────────────────

#[test]
fn length_and_pointer_are_read_only_members() {
    let dump = thir("fn f([]mut i32 s) -> *mut i32 { let usize n = s.length; return s.pointer; }");
    assert!(
        dump.contains("SliceLength") && dump.contains("SlicePointer"),
        "{dump}"
    );
    assert_checks("fn f([]i32 s) -> *i32 { return s.pointer; }");
    assert_error_at(
        "fn f([]i32 s) -> *mut i32 { return s.pointer; }",
        "type mismatch: expected `*mut i32`, found `*i32`",
        "s.pointer",
    );
    // An array's length is a constant.
    let dump = thir("fn f([3]u8 a) -> usize { return a.length; }");
    assert!(dump.contains("return 3_usize"), "{dump}");
    for (src, ty) in [
        ("fn f([]mut i32 s) { s.length = 2; }", "[]mut i32"),
        ("fn f() { var [2]u8 a = [1, 2]; a.length = 1; }", "[2]u8"),
    ] {
        let message = format!(
            "`length` is a computed property of `{ty}`: it cannot be assigned or have its \
             address taken"
        );
        let at = if src.contains("s.length") {
            "s.length"
        } else {
            "a.length"
        };
        assert_error_at(src, &message, at);
    }
    assert_error_at(
        "fn f([]i32 s) -> usize { return s.size; }",
        "`[]i32` has no member `size`",
        "s.size",
    );
}

// ── Elements ────────────────────────────────────────────────────────────────

#[test]
fn elements_are_read_and_written_through_the_slice() {
    assert_checks("fn f([]mut i32 s, usize i) { s[i] = s[0] + s[last]; s[last] += 1; }");
    assert_error_at(
        "fn f([]i32 s) { s[0] = 1; }",
        "cannot write through `[]i32`: `s` is read-only; make it `[]mut i32`",
        "s[0]",
    );
    // A slice is no pointer: `*` does not apply.
    assert_error_at(
        "fn f([]i32 s) -> i32 { return (*s)[0]; }",
        "`s` is a reference and dereferences automatically; remove the `*`",
        "(*s)",
    );
}

#[test]
fn last_of_a_slice_is_known_at_runtime() {
    let dump = thir("fn f([]i32 s) -> i32 { return s[last - 1]; }");
    assert!(dump.contains("[(Sub(last, 1_usize) as u64"), "{dump}");
    // Inside a range of a slice, and in brackets inside it.
    assert_checks("fn f([]i32 s, [4]usize k) -> []i32 { return @s[k[last] until last]; }");
}

#[test]
fn ranges_of_slices_are_ascending() {
    for (src, at) in [
        (
            "fn f([]i32 s) -> []i32 { return @s[last to 0]; }",
            "last to 0",
        ),
        (
            "fn f([]i32 s) -> []i32 { return @s[last - 1 to 0]; }",
            "last - 1 to 0",
        ),
        (
            "fn f([]i32 s) -> []i32 { return @s[0 to 4 by 2]; }",
            "0 to 4 by 2",
        ),
        ("fn f([8]i32 a) -> []i32 { return @a[3 to 1]; }", "3 to 1"),
    ] {
        assert_error_at(
            src,
            "a slice is contiguous and ascending; loop over the range or copy it",
            at,
        );
    }
    // `to last` is the end of the elements, so no `last` is computed: it
    // works on an empty slice.
    let dump = thir("fn f([]i32 s, usize i) -> []i32 { return @s[i to last]; }");
    assert!(dump.contains(" to last]"), "{dump}");
    assert_checks("fn f([]i32 s) -> []i32 { return @s[last until last]; }");
}

// ── Comparison ──────────────────────────────────────────────────────────────

#[test]
fn slices_compare_by_length_and_elements() {
    assert_checks("fn f([]i32 s, []mut i32 t) -> bool { return s == t and s != @t[0 until 1]; }");
    for (src, message) in [
        (
            "fn f([]i32 s, []i32 t) -> bool { return s < t; }",
            "invalid operands for `Lt`: slices only support `==` and `!=`, not `Lt`",
        ),
        (
            "fn f([]i32 s, []u8 t) -> bool { return s == t; }",
            "invalid operands for `Eq`: incompatible types `[]i32` and `[]u8`",
        ),
        (
            "fn f([]&i32 s, []&i32 t) -> bool { return s == t; }",
            "invalid operands for `Eq`: slices of references cannot be compared: `[]&i32`",
        ),
    ] {
        let at = if src.contains('<') { "s < t" } else { "s == t" };
        assert_error_at(src, message, at);
    }
}

// ── Loops ───────────────────────────────────────────────────────────────────

#[test]
fn loops_walk_slices() {
    assert_checks(
        "fn f([]mut i32 s) -> i32 { var i32 t = 0; for i32 x in s { t += x; } \
         for &i32 x in s with i { t += x + s[i]; } for &mut i32 x in s { x = 0; } return t; }",
    );
    assert_error_at(
        "fn f([]i32 s) { for &mut i32 x in s { x = 0; } }",
        "cannot take a mutable address through `[]i32`: `s` is read-only; make it `[]mut i32`",
        "in |s",
    );
    assert_error_at(
        "fn f([]i32 s) { for u8 x in s { } }",
        "loop variable is `u8` but the elements are `i32`",
        "u8",
    );
}

// ── Externs and symbols ─────────────────────────────────────────────────────

#[test]
fn slices_are_not_c_types() {
    assert_error_at(
        "extern fn write(i32 fd, []u8 bytes) -> isize;",
        "type `[]u8` is not supported in an extern function: pass `s.pointer` and `s.length` as \
         separate arguments",
        "[]u8 bytes",
    );
}

#[test]
fn a_comparison_borrows_its_operands_shared() {
    let dump = thir("fn f([]mut i32 s, [2]i32 a) -> bool { return s == @a; }");
    assert!(
        dump.contains("return Eq((s@b0 as []i32 [PtrToPtr]), &a@b1[0_u32 to last]);"),
        "{dump}"
    );
}

#[test]
fn diagnostics_write_ranges_as_the_source_does() {
    assert_error_at(
        "struct S { [4]i32 a; }\n\
         impl S { fn f(&self) { let []mut i32 m = @self.a[1 until 3]; } }",
        "cannot take a mutable address of `self.a[1 until 3]`: `f` takes `&self`; \
         take `&mut self` to change it",
        "self.a[1 until 3]",
    );
}

#[test]
fn at_stores_a_view_through_a_reference_to_a_view() {
    // `@a` cannot be a `&mut []i32`, but a slice of it fits `*r`.
    for src in [
        "fn f() { let [4]i32 a = [1, 2, 3, 4]; let [1]i32 z = [0]; var []i32 s = @z; \
         let &mut []i32 r = @s; r = @a; }",
        "fn f() { var [4]i32 a = [1, 2, 3, 4]; let [1]i32 z = [0]; var []i32 s = @z; \
         let &mut []i32 r = @s; r = @a[1 to last]; }",
        "fn f(str t) { var str s = t; let &mut str r = @s; r = @t[0 until 0]; }",
    ] {
        let dump = thir(src);
        assert!(dump.contains("*r@"), "{src}\n{dump}");
    }
}

#[test]
fn a_conditional_at_stores_a_view_through_a_reference_to_a_view() {
    // As `r = @a`, each branch is a slice of an array.
    assert_checks(
        "fn f(&mut []i32 r, bool c) { var [2]i32 a = [1, 2]; var [2]i32 b = [3, 4]; \
         r = @a if c else @b; }",
    );
}

/// An address alone has no length, and is not checked text: an address
/// literal is never a view.
#[test]
fn an_address_literal_is_never_a_view() {
    assert_error_at(
        "fn f() -> str { return @0x0; }",
        "an address literal cannot be a `str`: an address alone has no length and is not \
         checked text; write a string literal",
        "@0x0",
    );
    assert_error_at(
        "fn f() { let []mut u8 s = @0x10; }",
        "an address literal cannot be a `[]mut u8`: an address alone has no length; make the \
         view with `@` from an array",
        "@0x10",
    );
}
