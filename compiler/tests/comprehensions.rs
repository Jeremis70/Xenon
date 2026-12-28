//! Arrays whose elements one expression gives: `[0 repeat 64]` and
//! `[n * n for u64 n in 0 until 10]`. What the type checker accepts, the
//! types it gives, and how they are built. Programs that run are in
//! `cli_integration.rs`; borrows in `borrowck.rs`; IR in `codegen.rs`.

use xenonc::error::SemanticError;
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::middle::mir::build_mir;
use xenonc::middle::mir::pretty::mir_program_to_string;
use xenonc::middle::target::TargetSpec;
use xenonc::middle::thir::ThirProgram;
use xenonc::middle::typecheck::check_program;

const TARGET: TargetSpec = TargetSpec::new(64);

fn check(src: &str) -> Result<ThirProgram, SemanticError> {
    let tokens = lex(src).expect("lexing should succeed");
    let program = Parser::new(&tokens)
        .parse_program()
        .unwrap_or_else(|error| panic!("{src}\n{error}"));
    check_program(&program, &TARGET)
}

#[track_caller]
fn assert_checks(src: &str) {
    if let Err(error) = check(src) {
        panic!("{src}\n{error}");
    }
}

/// Asserts that `src` fails with `message` at the first `at`.
#[track_caller]
fn assert_error_at(src: &str, message: &str, at: &str) {
    let error = match check(src) {
        Ok(_) => panic!("{src}\nexpected an error"),
        Err(error) => error,
    };
    assert_eq!(error.to_string(), message, "{src}");
    let span = error.span().expect("the error has a span");
    assert_eq!(&src[span.start..span.end], at, "{src}");
}

fn mir(src: &str) -> String {
    let thir = check(src).unwrap_or_else(|error| panic!("{src}\n{error}"));
    mir_program_to_string(&build_mir(&thir).expect("MIR construction should succeed"))
}

const NOT_CONSTANT: &str = "the number of elements must be a constant";
const SLICE: &str = "the length of a slice is not known at compile time: build the array from a \
                     `[N]T` array, or from a range with constant bounds";

// ── The number of elements ──────────────────────────────────────────────────

#[test]
fn the_count_must_be_the_arrays_length() {
    for (array, found) in [
        ("[0 repeat 3]", 3),
        ("[0 repeat 2 * 4]", 8),
        ("[n for i32 n in 0 until 3]", 3),
        ("[n for i32 n in 0 to 4]", 5),
        ("[n for i32 n in 9 to 0 by -2]", 5),
        ("[n for i32 n in 0 until 9 by 2]", 5),
        ("[x for x in b]", 2),
        ("[0 repeat 0]", 0),
    ] {
        assert_error_at(
            &format!("fn f([2]i32 b) {{ let [4]i32 a = {array}; }}"),
            &format!("array literal expects 4 element(s), found {found}"),
            array,
        );
    }
}

/// The count is wrong whatever the value is: it is reported first.
#[test]
fn the_count_is_checked_before_the_value() {
    assert_error_at(
        "fn f() { let [4]i32 a = [missing repeat 3]; }",
        "array literal expects 4 element(s), found 3",
        "[missing repeat 3]",
    );
}

#[test]
fn the_count_must_be_a_constant() {
    assert_checks(
        "fn f([4]u8 b) { let [4]u8 a = [0 repeat b.length]; \
         let [8]u8 c = [0 repeat (b.length + 4)]; \
         let [3]u8 d = [n for u8 n in 1 until 2 * 2]; }",
    );
    assert_error_at(
        "fn f(usize k) { let [4]u8 a = [0 repeat k]; }",
        NOT_CONSTANT,
        "k",
    );
    assert_error_at(
        "fn f(usize k) { let [4]usize a = [n for n in 0 until k]; }",
        NOT_CONSTANT,
        "k",
    );
    assert_error_at(
        "fn f() { let [4]u8 a = [0 repeat -1]; }",
        "`repeat` count cannot be negative",
        "-1",
    );
    assert_error_at(
        "fn f() { let [4]u8 a = [0 repeat true]; }",
        "`repeat` count must be an integer, found `bool`",
        "true",
    );
}

#[test]
fn an_array_has_a_largest_length() {
    assert_error_at(
        "fn f() -> usize { return [1 repeat 5000000000].length; }",
        "an array has at most 4294967295 elements, this one 5000000000",
        "[1 repeat 5000000000]",
    );
}

#[test]
fn a_slice_has_no_known_length() {
    for slice in ["s", "a[0 until 2]"] {
        assert_error_at(
            &format!("fn f([]u8 s, [4]u8 a) {{ let [2]u8 b = [x for u8 x in {slice}]; }}"),
            SLICE,
            slice,
        );
    }
    // A reference to an array is that array.
    assert_checks("fn f(&[4]u8 a) { let [4]u8 b = [x for u8 x in a]; }");
}

#[test]
fn no_clause_may_skip_an_element() {
    for clause in ["where", "while"] {
        assert_error_at(
            &format!("fn f() {{ let [4]u8 a = [n for u8 n in 0 until 4 {clause} n > 2]; }}"),
            &format!(
                "`{clause}` is not allowed in an array: the number of elements must be known at \
                 compile time"
            ),
            "n > 2",
        );
    }
}

// ── Types ───────────────────────────────────────────────────────────────────

/// Elements take the array's element type, and their own without one.
#[test]
fn elements_are_typed_as_in_a_literal() {
    assert_checks(
        "struct P { u8 x; f32 y; }\n\
         fn f(&u8 r) {\n\
             let [3]u8 a = [200 repeat 3];\n\
             let [2][2]f32 b = [[0.5 repeat 2] repeat 2];\n\
             let [2](u8, i16) c = [(1, -1) repeat 2];\n\
             let [2]&u8 d = [r repeat 2];\n\
             let [2]P e = [P(x = 1, y = 2.0) repeat 2];\n\
             let [2]str g = [\"a\" repeat 2];\n\
             let [2][3]u8 h = [\"abc\" repeat 2];\n\
             let [2]i64 i = [1 repeat 2] if true else [2 repeat 2];\n\
             let [0]&u8 j = [r repeat 0];\n\
             for i64 x in [1 repeat 2] { }\n\
             for u8 x in [1 repeat 2] { }\n\
             for u8 x in [n + 1 for u8 n in 0 until 3] { }\n\
         }",
    );
    assert_error_at(
        "fn f() { let [3]u8 a = [300 repeat 3]; }",
        "literal 300 is out of range for type `u8`",
        "300",
    );
    assert_error_at(
        "fn f(i32 x) { let [3]u8 a = [x repeat 3]; }",
        "type mismatch: expected `u8`, found `i32`",
        "x",
    );
    // Without an expected type: compared with a `[2]u8`, never `[2]i64`.
    assert_checks("fn f(u8 x, [2]u8 b) -> bool { return [x repeat 2] == b; }");
}

/// An array literal copied to or compared with a range has as many elements
/// as it says, however it is written.
#[test]
fn ranges_take_them_as_literals() {
    assert_checks(
        "fn f([]mut u8 s, usize i) -> bool { s[i until i + 3] = [7 repeat 3]; \
         s[0 until 2] = [n for u8 n in 0 until 2]; return s[i to last] == [1 repeat 4]; }",
    );
}

/// The names of the header exist in the value only.
#[test]
fn names_are_seen_by_the_value_only() {
    assert_checks("fn f() { let [2]usize a = [n + i for usize n in 1 to 2 with i]; }");
    for (src, at) in [
        (
            "fn f() { let [2]u8 a = [0 for u8 k in 0 until 2]; let u8 b = k; }",
            "k",
        ),
        (
            "fn f() { let [2]u8 a = [0 for u8 n in 0 until 2 with k]; let usize b = k; }",
            "k",
        ),
    ] {
        let error = check(src).expect_err("the name is out of scope");
        assert_eq!(error.to_string(), format!("undefined variable `{at}`"));
        let span = error.span().expect("the error has a span");
        assert_eq!(span.start, src.rfind(at).expect("the name"), "{src}");
    }
    // The header does not see them either.
    let error = check("fn f() { let [2]u8 a = [0 for u8 n in n until 2]; }");
    assert_eq!(
        error.expect_err("not in scope yet").to_string(),
        "undefined variable `n`"
    );
}

// ── Overloads ───────────────────────────────────────────────────────────────

/// Each array is accepted, or refused with the same error, as the literal
/// that lists its elements, with one candidate and with several.
#[test]
fn overloads_are_resolved_as_for_literals() {
    let pairs = [
        ("[1 repeat 2]", "[1, 1]"),
        ("[x repeat 2]", "[x, x]"),
        ("[r repeat 2]", "[r, r]"),
        ("[x + 1 repeat 2]", "[x + 1, x + 1]"),
        ("[\"a\" repeat 2]", "[\"a\", \"a\"]"),
        ("[1.5 repeat 2]", "[1.5, 1.5]"),
        ("[(1, x) repeat 2]", "[(1, x), (1, x)]"),
        ("[[1 repeat 1] repeat 2]", "[[1], [1]]"),
        ("[missing repeat 2]", "[missing, missing]"),
        ("[g(1) repeat 2]", "[g(1), g(1)]"),
        ("[x for usize n in 0 until 2]", "[x, x]"),
        ("[r for usize n in 0 until 2]", "[r, r]"),
        ("[1 for usize n in 0 until 2]", "[1, 1]"),
        ("[g(1) for usize n in 0 until 2]", "[g(1), g(1)]"),
    ];
    let candidates = [
        "[2]u8",
        "[2]i64",
        "[3]u8",
        "[2]&u8",
        "[2]str",
        "[2]f32",
        "[2](i16, u8)",
        "[2][1]u8",
        "[2]bool",
        "u8",
    ];
    let outcome = |params: &[&str], arg: &str| {
        let fns: String = params
            .iter()
            .map(|ty| format!("fn f({ty} a) {{ }}\n"))
            .collect();
        check(&format!(
            "{fns}fn g(u8 a) -> u8 {{ return a; }}\nfn h(u8 x, &u8 r) {{ f({arg}); }}"
        ))
        .map(drop)
        .map_err(|error| error.to_string())
    };
    let mut accepted = 0;
    for (array, literal) in pairs {
        for (index, first) in candidates.iter().enumerate() {
            let one = outcome(&[first], array);
            assert_eq!(one, outcome(&[first], literal), "f({first}) with {array}");
            accepted += usize::from(one.is_ok());
            for second in &candidates[index + 1..] {
                let two = outcome(&[first, second], array);
                let same = outcome(&[first, second], literal);
                assert_eq!(two, same, "f({first}), f({second}) with {array}");
                accepted += usize::from(two.is_ok());
            }
        }
    }
    assert!(accepted > 80, "only {accepted} calls were accepted");
}

/// The value of a `for` sees names no other argument does: they are in
/// scope for every candidate.
#[test]
fn a_for_value_is_typed_per_candidate() {
    assert_checks(
        "fn f([2]u8 a) -> bool { return true; }\n\
         fn f([3]u8 a) -> u16 { return 1; }\n\
         fn f([2]i64 a) -> u32 { return 1; }\n\
         fn g() { let bool a = f([n * n for u8 n in 0 until 2]); \
                  let u16 b = f([n * n for u8 n in 0 until 3]); \
                  let u32 c = f([n * n + 1 for i64 n in 0 until 2]); }",
    );
}

// ── Where they are built ────────────────────────────────────────────────────

/// How many locals of `src`'s functions hold `ty`.
fn locals_of(src: &str, ty: &str) -> usize {
    let dump = mir(src);
    let lines = dump.lines().map(str::trim);
    lines
        .filter(|line| line.starts_with(&format!("let {ty} ")))
        .count()
}

/// The array is written element by element where it belongs: there is one
/// `[4]u8` in the function, the destination.
#[test]
fn built_in_their_destination() {
    for body in [
        "let [4]u8 a = [g() repeat 4];",
        "let [4]u8 a = [0 repeat 4];",
        "let [4]u8 a = [n * 2 for u8 n in 0 until 4];",
        "var [4]u8 a = [0 repeat 4]; a = [n * 2 for u8 n in 0 until 4];",
        "var [4]u8 a = [0 repeat 4]; a = [g() repeat 4];",
        "let [4]u8 a = [g() repeat 4] if true else [0 repeat 4];",
    ] {
        let src = format!("fn g() -> u8 {{ return 1; }}\nfn f() {{ {body} }}");
        assert_eq!(locals_of(&src, "[4]u8"), 1, "{body}\n{}", mir(&src));
    }
    // In the caller's memory, or as part of a larger value: none.
    for f in [
        "fn f(&mut [4]u8 p) { p = [n * 2 for u8 n in 0 until 4]; }",
        "fn f(&mut S p) { p.a = [0 repeat 4]; }",
        "fn f() { let S s = S(n = 1, a = [g() repeat 4]); }",
        "fn f() { let (u8, [4]u8) s = (g(), [g() repeat 4]); }",
        "fn f() { let [2][4]u8 s = [[g() repeat 4] repeat 2]; }",
        "fn f() { let [2][4]u8 s = [[0 repeat 4], [g() repeat 4]]; }",
    ] {
        let src = format!("struct S {{ [4]u8 a; u8 n; }}\nfn g() -> u8 {{ return 1; }}\n{f}");
        assert_eq!(locals_of(&src, "[4]u8"), 0, "{f}\n{}", mir(&src));
    }
}

/// A value that may read what is assigned is built aside first.
#[test]
fn built_aside_when_the_value_reads_the_destination() {
    for body in [
        "a = [a[0] repeat 4];",
        "a = [x for u8 x in a];",
        "let &[4]u8 r = @a; a = [r[0] repeat 4];",
        "let *[4]u8 r = @a; a = [g(r) repeat 4];",
    ] {
        let src = format!(
            "fn g(*[4]u8 p) -> u8 {{ return 1; }}\n\
             fn f() {{ var [4]u8 a = [1, 2, 3, 4]; {body} }}"
        );
        assert_eq!(locals_of(&src, "[4]u8"), 2, "{body}\n{}", mir(&src));
    }
}
