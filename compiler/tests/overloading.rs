//! Overloading: several functions of one name, told apart by their
//! parameter types.
//!
//! To see which overload a call picked, the overloads of these tests return
//! different types, and the call's result is stored in a variable of one of
//! them: the program type-checks only if the expected one was picked.

use xenonc::error::SemanticError;
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::middle::target::TargetSpec;
use xenonc::middle::thir::ThirProgram;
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

/// Asserts that `src` fails with `message`, at the first occurrence of
/// `at` in `src`. `at` may be `before|text`: the error is at `text`, found
/// right after the first `before`.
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

/// `f(i32)` returns `bool`, `f(u8)` returns `u16`.
const F_I32_U8: &str = "fn f(i32 x) -> bool { return true; }\n\
                        fn f(u8 x) -> u16 { return 2; }\n";

// ── Resolution ──────────────────────────────────────────────────────────────

#[test]
fn the_argument_count_picks_first() {
    assert_checks(
        "fn f(i32 x) -> bool { return true; }\n\
         fn f(i32 x, i32 y) -> u16 { return 2; }\n\
         fn g() { let bool a = f(1); let u16 b = f(1, 2); }",
    );
}

#[test]
fn typed_arguments_pick_by_exact_type() {
    assert_checks(&format!(
        "{F_I32_U8}fn g(i32 a, u8 b) {{ let bool x = f(a); let u16 y = f(b); }}"
    ));
    // No conversion: an `i64` fits neither.
    assert_error_at(
        &format!("{F_I32_U8}fn g(i64 a) {{ f(a); }}"),
        "no function `f` takes (`i64`); the candidates are `f(i32)` and `f(u8)`",
        "f(a)",
    );
}

#[test]
fn references_are_followed_as_for_any_argument() {
    // A `&mut i32` is read as an `i32` for `f(i32)`, and converts to `&i32`.
    assert_checks(&format!(
        "{F_I32_U8}fn g(&mut i32 r) {{ let bool x = f(r); }}"
    ));
    assert_checks(
        "fn h(&i32 r) -> bool { return true; }\n\
         fn h(&bool r) -> u16 { return 2; }\n\
         fn g(&mut i32 r) { let bool x = h(r); }",
    );
}

#[test]
fn an_integer_literal_fits_the_types_it_can_take() {
    // `300` does not fit a `u8`.
    assert_checks(&format!("{F_I32_U8}fn g() {{ let bool x = f(300); }}"));
    // `5` cannot be a `bool`.
    assert_checks(
        "fn f(i128 x) -> bool { return true; }\n\
         fn f(bool x) -> u16 { return 2; }\n\
         fn g() { let bool x = f(5); }",
    );
    // A negative literal is no `u8`.
    assert_checks(&format!("{F_I32_U8}fn g() {{ let bool x = f(-1); }}"));
}

#[test]
fn a_literal_fitting_several_overloads_is_ambiguous() {
    assert_error_at(
        &format!("{F_I32_U8}fn g() {{ f(5); }}"),
        "the call of `f` is ambiguous: `f(i32)` and `f(u8)` both take these arguments; \
         give that argument a type of its own with a typed variable, as `let i32 x = ...;`, \
         and pass `x`",
        "f(5)",
    );
}

#[test]
fn no_matching_overload_lists_every_overload() {
    assert_error_at(
        &format!("{F_I32_U8}fn g() {{ f(true); }}"),
        "no function `f` takes (`bool`); the candidates are `f(i32)` and `f(u8)`",
        "f(true)",
    );
    assert_error_at(
        &format!("{F_I32_U8}fn g() {{ f(1, 2); }}"),
        "no function `f` takes (an integer literal, an integer literal); \
         the candidates are `f(i32)` and `f(u8)`",
        "f(1, 2)",
    );
    // The overloads are labelled where they are declared.
    let error = check(&format!("{F_I32_U8}fn g() {{ f(true); }}")).unwrap_err();
    let labels: Vec<String> = error.labels().into_iter().map(|(_, text)| text).collect();
    assert_eq!(
        labels,
        [
            "called here",
            "`f(i32)` is declared here",
            "`f(u8)` is declared here"
        ]
    );
}

#[test]
fn a_single_function_keeps_its_messages() {
    assert_error_at(
        "fn f(i32 x) {}\nfn g() { f(1, 2); }",
        "function `f` expects 1 argument(s), got 2",
        "f(1, 2)",
    );
    assert_error_at(
        "fn f(i32 x) {}\nfn g() { f(true); }",
        "type mismatch: expected `i32`, found `bool`",
        "true",
    );
}

#[test]
fn every_kind_of_context_argument_is_tried() {
    // Float literals.
    assert_checks(
        "fn f(f32 x) -> bool { return true; }\n\
         fn f(bool x) -> u16 { return 2; }\n\
         fn g() { let bool a = f(1.5); }",
    );
    // Address literals need a pointer.
    assert_checks(
        "fn f(*u8 p) -> bool { return true; }\n\
         fn f(i32 x) -> u16 { return 2; }\n\
         fn g() { let bool a = f(@0x10); }",
    );
    // Tuple literals, element by element.
    assert_checks(
        "fn f((u8, bool) t) -> bool { return true; }\n\
         fn f((bool, bool) t) -> u16 { return 2; }\n\
         fn g() { let bool a = f((1, true)); }",
    );
    // Array literals: length and elements.
    assert_checks(
        "fn f([2]u8 a) -> bool { return true; }\n\
         fn f([3]u8 a) -> u16 { return 2; }\n\
         fn g() { let bool a = f([1, 2]); let u16 b = f([1, 2, 3]); }",
    );
    assert_checks(
        "fn f([2]u8 a) -> bool { return true; }\n\
         fn f([2]bool a) -> u16 { return 2; }\n\
         fn g() { let bool a = f([1, 2 + 3]); }",
    );
    // Conditionals, through both branches.
    assert_checks(&format!(
        "{F_I32_U8}fn g(bool c) {{ let bool a = f(1 if c else 300); }}"
    ));
    // `@place`: the place must have the referent's type.
    assert_checks(
        "fn f(&i32 r) -> bool { return true; }\n\
         fn f(&bool r) -> u16 { return 2; }\n\
         fn g() { let i32 x = 1; let bool a = f(@x); }",
    );
    // Nested: a tuple holding an `@place` and a literal.
    assert_checks(
        "fn f((&i32, u8) t) -> bool { return true; }\n\
         fn f((&bool, u8) t) -> u16 { return 2; }\n\
         fn g() { let bool y = true; let u16 a = f((@y, 3)); }",
    );
    // Nested: an array of conditionals.
    assert_checks(
        "fn f([2]u8 a) -> bool { return true; }\n\
         fn f([2]i8 a) -> u16 { return 2; }\n\
         fn g(bool c) { let bool a = f([1, 200 if c else 2]); }",
    );
}

#[test]
fn an_at_place_takes_mut_only_from_a_writable_place() {
    let set = "fn f([]mut i32 r) -> bool { return true; }\n\
               fn f(&[2]i32 r) -> u16 { return 2; }\n";
    // A `let` cannot be borrowed `&mut`: only `f(&[2]i32)` fits.
    assert_checks(&format!(
        "{set}fn g() {{ let [2]i32 x = [1, 2]; let u16 a = f(@x); }}"
    ));
    // A `var` can be both.
    assert_error_at(
        &format!("{set}fn g() {{ var [2]i32 x = [1, 2]; f(@x); }}"),
        "the call of `f` is ambiguous: `f([]mut i32)` and `f(&[2]i32)` both take these \
         arguments; give that argument a type of its own with a typed variable, as \
         `let []mut i32 x = ...;`, and pass `x`",
        "f(@x)",
    );
}

#[test]
fn an_error_no_overload_avoids_is_reported_as_itself() {
    // Whatever the parameter, `@nothing` names nothing.
    assert_error_at(
        "fn f(&i32 r) -> bool { return true; }\n\
         fn f(&u8 r) -> u16 { return 2; }\n\
         fn g() { f(@nothing); }",
        "undefined variable `nothing`",
        "nothing",
    );
    // A typed argument is checked once, as itself.
    assert_error_at(
        &format!("{F_I32_U8}fn g() {{ f(nothing); }}"),
        "undefined variable `nothing`",
        "nothing",
    );
}

#[test]
fn trying_an_overload_declares_nothing() {
    // The checks of `f((u8, bool))` and `f((i8, bool))` must leave no
    // binding behind: the program would otherwise have stray ones, and its
    // variables would be numbered differently.
    let one = check(
        "fn f((u8, bool) t) -> bool { return true; }\n\
         fn f((bool, bool) t) -> u16 { return 2; }\n\
         fn g() { let i32 x = 1; let bool a = f((1, true)); let i32 y = x; }",
    )
    .expect("checks");
    let alone = check(
        "fn f((u8, bool) t) -> bool { return true; }\n\
         fn g() { let i32 x = 1; let bool a = f((1, true)); let i32 y = x; }",
    )
    .expect("checks");
    let bindings =
        |program: &ThirProgram| program.functions.iter().last().expect("g").bindings.len();
    assert_eq!(bindings(&one), bindings(&alone));
}

// ── Declarations ────────────────────────────────────────────────────────────

#[test]
fn the_same_parameter_types_twice_are_a_duplicate() {
    assert_error_at(
        "fn f(i32 x) {}\nfn f(u8 x) {}\nfn f(i32 y) {}",
        "function `f` is defined more than once with the parameter types (i32); \
         functions of one name need different parameter types",
        "fn f(i32 y) {}",
    );
    // The result type does not count.
    assert_error_at(
        "fn f(i32 x) -> i32 { return x; }\nfn f(i32 x) -> u8 { return 1; }",
        "function `f` is defined more than once with the parameter types (i32); \
         functions of one name need different parameter types",
        "fn f(i32 x) -> u8 { return 1; }",
    );
    assert_error_at(
        "fn f() {}\nfn f(i32 x) {}\nfn f() {}",
        "function `f` is defined more than once with the parameter types (); \
         functions of one name need different parameter types",
        "{}\n|fn f() {}",
    );
}

#[test]
fn a_struct_and_a_function_still_cannot_share_a_name() {
    assert_error_at(
        "fn S(i32 x) {}\nstruct S { i32 a; }\nfn S(u8 x) {}",
        "`S` is defined as both a struct and a function",
        "struct |S",
    );
}

#[test]
fn a_function_may_overload_an_extern_name() {
    assert_checks(
        "extern fn write(i32 fd, *u8 buffer, usize count) -> isize;\n\
         fn write(i32 fd, u8 byte) -> isize { let u8 b = byte; return write(fd, @b, 1); }\n\
         fn g() { let isize n = write(1, 65); }",
    );
    // With the same parameter types it is a duplicate.
    assert_error_at(
        "extern fn close(i32 fd) -> i32;\nfn close(i32 fd) -> i32 { return 0; }",
        "function `close` is defined more than once with the parameter types (i32); \
         functions of one name need different parameter types",
        "fn close(i32 fd) -> i32 { return 0; }",
    );
}

#[test]
fn two_externs_of_one_name_cannot_share_a_module() {
    assert_error_at(
        "extern fn close(i32 fd) -> i32;\nfn close() {}\nextern fn close(u32 fd) -> i32;",
        "function `close` is defined more than once",
        "extern |fn close(u32 fd) -> i32;",
    );
}

// ── Methods ─────────────────────────────────────────────────────────────────

const RECT: &str = "struct Rect { i32 w; }\n";

#[test]
fn methods_overload_by_their_parameters() {
    assert_checks(&format!(
        "{RECT}impl Rect {{\n\
         fn scale(&self, i32 k) -> bool {{ return true; }}\n\
         fn scale(&self, u8 k) -> u16 {{ return 2; }}\n\
         fn scale(self) -> i64 {{ return 3; }}\n\
         }}\n\
         fn g(Rect r, u8 small) {{ let bool a = r.scale(300); let u16 b = r.scale(small); \
         let i64 c = r.scale(); }}"
    ));
}

#[test]
fn methods_and_associated_functions_share_the_set() {
    let set = format!(
        "{RECT}impl Rect {{\n\
         fn make(i32 w) -> Rect {{ return Rect(w = w); }}\n\
         fn make(&self, bool twice) -> bool {{ return twice; }}\n\
         }}\n"
    );
    // `Rect.make` only sees the associated function, `r.make` the method.
    assert_checks(&format!(
        "{set}fn g() {{ let Rect r = Rect.make(1); let bool b = r.make(true); }}"
    ));
    assert_error_at(
        &format!("{set}fn g() {{ let Rect r = Rect.make(1); r.make(1); }}"),
        "type mismatch: expected `bool`, found `i64`",
        "r.make(|1",
    );
    // An associated function and a method with the same parameters are
    // one signature twice.
    assert_error_at(
        &format!(
            "{RECT}impl Rect {{\n\
             fn same(i32 w) {{}}\n\
             fn same(&self, i32 w) {{}}\n\
             }}"
        ),
        "function `Rect.same` is defined more than once with the parameter types (i32); \
         functions of one name need different parameter types",
        "fn same(&self, i32 w) {}",
    );
}

#[test]
fn methods_differing_only_by_receiver_are_a_duplicate() {
    for (first, second) in [
        ("self", "&self"),
        ("&self", "&mut self"),
        ("self", "&mut self"),
    ] {
        let second_decl = format!("fn area({second}, i32 k) {{}}");
        assert_error_at(
            &format!(
                "{RECT}impl Rect {{\n\
                 fn area({first}, i32 k) {{}}\n\
                 {second_decl}\n\
                 }}"
            ),
            "function `Rect.area` is defined more than once with the parameter types (i32); \
             functions of one name need different parameter types",
            &second_decl,
        );
    }
}

#[test]
fn a_mutable_receiver_is_checked_for_the_winner() {
    let set = format!(
        "{RECT}impl Rect {{\n\
         fn set(&mut self, i32 w) {{ self.w = w; }}\n\
         fn set(&self, bool b) {{}}\n\
         }}\n"
    );
    // `r.set(true)` reads `r` through `&self`: fine on a `let`.
    assert_checks(&format!(
        "{set}fn g() {{ let Rect r = Rect(w = 1); r.set(true); }}"
    ));
    assert_error_at(
        &format!("{set}fn g() {{ let Rect r = Rect(w = 1); r.set(2); }}"),
        "`set` takes `&mut self`, but `r` is `let`; declare it with `var`",
        "Rect(w = 1); |r",
    );
}

#[test]
fn properties_cannot_be_overloaded() {
    assert_error_at(
        &format!(
            "{RECT}impl Rect {{\n\
             fn area(&self, i32 k) -> i32 {{ return k; }}\n\
             i32 area {{ return self.w; }}\n\
             }}"
        ),
        "struct `Rect` has more than one member named `area`",
        "i32 area { return self.w; }",
    );
}

#[test]
fn the_ambiguity_hint_names_a_type_that_picks_one() {
    // Three candidates; then a typed argument that converts to both types:
    // no typed variable helps.
    assert_error_at(
        "fn f(i32 a) {}\nfn f(u8 a) {}\nfn f(i8 a) {}\nfn g() { f(5); }",
        "the call of `f` is ambiguous: `f(i32)`, `f(u8)` and `f(i8)` all take these \
         arguments; give that argument a type of its own with a typed variable, as \
         `let i32 x = ...;`, and pass `x`",
        "f(5)",
    );
    assert_error_at(
        "fn f([]mut i32 a) {}\nfn f(&[3]i32 a) {}\nfn g(&mut [3]i32 r) { f(r); }",
        "the call of `f` is ambiguous: `f([]mut i32)` and `f(&[3]i32)` both take these \
         arguments; no argument tells them apart, since each passes where all of them expect \
         it",
        "f(r)",
    );
}

#[test]
fn an_overload_whose_arguments_fit_another_is_refused() {
    // Each argument for `never` fits `other` too.
    for (never, other) in [
        ("&mut i32", "&i32"),
        ("[]mut i32", "[]i32"),
        ("*mut u8", "*u8"),
        ("&i32", "i32"),
        ("&mut i32", "i32"),
        ("&&i32", "&i32"),
        ("&&i32", "i32"),
        ("&[3]i32", "[]i32"),
        ("&mut [3]i32", "[]i32"),
        ("&mut [3]i32", "[]mut i32"),
        ("&str", "str"),
        ("&[]i32", "[]i32"),
        ("&[3]i32", "[3]i32"),
        // Alone, and beside equal parameters.
        ("&i32 x, u8", "i32 x, u8"),
        ("u8 x, &str", "u8 x, str"),
        // In both parameters, the same way.
        ("&i32 x, &[2]u8", "i32 x, []u8"),
    ] {
        let shown = |params: &str| format!("`get({})`", params.replace(" x,", ","));
        for (first, second) in [(never, other), (other, never)] {
            assert_error_at(
                &format!("fn get({first} a) {{}}\nfn get({second} a) {{}}\n"),
                &format!(
                    "{} cannot be declared beside {}: arguments of its parameter types also fit \
                     the other; give the two functions different names",
                    shown(never),
                    shown(other)
                ),
                &format!("fn get({second} a) {{}}"),
            );
        }
    }
    // Among three, and among methods, whatever they take `self` by.
    assert!(matches!(
        check("fn get(u8 a) {}\nfn get(&bool a) {}\nfn get(bool a) {}\n"),
        Err(SemanticError::OverloadNeverChosen { .. })
    ));
    assert!(matches!(
        check(
            "struct S { i32 x; }\n\
             impl S { fn get(&self, &i32 a) {} fn get(&mut self, i32 a) {} }\n"
        ),
        Err(SemanticError::OverloadNeverChosen { .. })
    ));
}

#[test]
fn overloads_some_call_can_choose_are_allowed() {
    for (first, second) in [
        // A `[N]T` is copied, a `[]T` is not made from it without `@`.
        ("[3]i32", "[]i32"),
        ("str", "[]u8"),
        ("&i32", "&u8"),
        ("&[2]i32", "&[3]i32"),
        ("[]mut i32", "&[3]i32"),
        // Only the outer level converts.
        ("&&i32", "&&mut i32"),
        ("(&i32, u8)", "(i32, u8)"),
        // A pointer is never followed, nor made from a reference.
        ("*i32", "i32"),
        ("*i32", "&i32"),
        // Another number of parameters, or another type beside.
        ("&i32", "i32 x, u8"),
        ("&i32 x, u8", "&mut i32 x, i8"),
        // Opposite ways: `(i32, &i32)` and `(&i32, i32)`.
        ("i32 x, &i32", "&i32 x, i32"),
    ] {
        let src = format!("fn get({first} a) {{}}\nfn get({second} a) {{}}\n");
        if let Err(error) = check(&src) {
            panic!("{src}{error}");
        }
    }
    // A call that fits both of an opposite pair is ambiguous.
    let set = "fn f(i32 a, &i32 b) -> bool { return true; }\n\
               fn f(&i32 a, i32 b) -> u16 { return 2; }\n";
    assert_checks(&format!(
        "{set}fn g(i32 v, &i32 r) {{ let bool a = f(v, r); let u16 b = f(r, v); }}"
    ));
    assert_error_at(
        &format!("{set}fn g(&i32 r) {{ f(r, r); }}"),
        "the call of `f` is ambiguous: `f(i32, &i32)` and `f(&i32, i32)` both take these \
         arguments; no argument tells them apart, since each passes where all of them expect \
         it",
        "f(r, r)",
    );
}

/// How many expressions checking `src` types.
fn checks(src: &str) -> u64 {
    check(src).unwrap_or_else(|error| panic!("{src}\n{error}"));
    xenonc::middle::typecheck::expression_checks()
}

/// `wrap` applied `depth` times to `0`, in a function of a program with
/// `set`: the number of expressions typed at depths 6, 12 and 24 must grow
/// by the same amount per level, however many candidates each call tries.
#[track_caller]
fn assert_linear(set: &str, wrap: impl Fn(&str) -> String) {
    let count = |depth: usize| {
        let mut expr = "0".to_owned();
        for _ in 0..depth {
            expr = wrap(&expr);
        }
        checks(&format!("{set}fn g(bool c) -> i32 {{ return {expr}; }}"))
    };
    let (six, twelve, twenty_four) = (count(6), count(12), count(24));
    assert_eq!(
        twenty_four - twelve,
        2 * (twelve - six),
        "checks at depths 6, 12, 24: {six}, {twelve}, {twenty_four}"
    );
}

#[test]
fn overloaded_calls_nested_in_context_arguments_are_checked_once() {
    let tuples =
        "fn f((i32, u8) x) -> i32 { return 0; }\nfn f((i32, bool) x) -> i32 { return 0; }\n";
    // The reported pattern: the literal makes the tuple take its type from
    // context, and the nested call is part of it.
    assert_linear(tuples, |inner| format!("f(({inner}, 1))"));
    // In an array of such tuples, a conditional's branch, its condition,
    // and a literal expression's shift.
    let arrays = "fn h([2](i32, u8) x) -> i32 { return 0; }\n\
                  fn h([2](i32, bool) x) -> i32 { return 0; }\n";
    assert_linear(arrays, |inner| format!("h([({inner}, 1), (0, 2)])"));
    assert_linear(tuples, |inner| {
        format!("f((({inner}, 1) if c else (0, 2)))")
    });
    assert_linear(tuples, |inner| {
        format!("f(((0, 1) if {inner} == 0 else (0, 2)))")
    });
    let shifts =
        "fn s((u32, u8) x) -> u32 { return 0; }\nfn s((u32, bool) x) -> u32 { return 0; }\n";
    assert_linear(
        &format!("{shifts}fn k(u32 x) -> i32 {{ return 0; }}\n"),
        |inner| format!("k(s((1 << u32.checked({inner}), 1)))"),
    );
}

/// The body of `h` in `src`, as checked.
fn body_of_h(src: &str) -> String {
    let program = check(src).unwrap_or_else(|error| panic!("{src}\n{error}"));
    let h = program
        .functions
        .iter()
        .find(|function| function.name == "h")
        .expect("a function `h`");
    format!("{:?}", h.body)
}

#[test]
fn a_second_candidate_never_changes_how_an_argument_is_typed() {
    // `g(P)` alone, then with `g(bool)` after `h`, which no argument fits:
    // the call picks `g(P)` both times, and its argument must come out the
    // same, down to every dereference and conversion inside it.
    for (param, params, arg) in [
        ("(i32, i32)", "&i32 x, &i32 y", "(x, y)"),
        ("&i32", "&mut i32 a, &i32 b, bool c", "a if c else b"),
        ("[2]i32", "&i32 x", "[x, 5]"),
        ("i32", "&i32 x", "-x"),
        ("i32", "&i32 x, &i32 y", "x + y"),
        ("&i32", "&mut i32 a", "(a)"),
        (
            "((i32, &i32), u8)",
            "&i32 x, &mut i32 a, &i32 b, bool c",
            "((x, a if c else b), 1)",
        ),
        ("u32", "u32 x, u8 n", "x << n"),
    ] {
        let one = format!("fn g({param} t) {{}}\nfn h({params}) {{ g({arg}); }}\n");
        let two = format!("{one}fn g(bool b) {{}}\n");
        assert_eq!(body_of_h(&one), body_of_h(&two), "g({arg}) with `{param}`");
    }
}

#[test]
fn an_inner_resolution_keeps_the_outer_ones_parts() {
    // The outer call types its first element, then its second, which
    // resolves an inner call. The first must still be kept when the outer
    // tries its candidates: a deeper first element costs its own checks
    // once, not once per candidate and once more for the winner.
    let set = "fn f((i32, i32, u8) x) -> i32 { return 0; }\n\
               fn f((i32, i32, bool) x) -> i32 { return 0; }\n\
               fn k(i32 x) -> i32 { return x; }\n";
    let count = |first: &str| {
        checks(&format!(
            "{set}fn g() -> i32 {{ return f(({first}, f((0, 0, 1)), 1)); }}"
        ))
    };
    // Three more calls of `k`, each checked once.
    assert_eq!(count("k(k(k(k(0))))") - count("k(0)"), 3);
}
