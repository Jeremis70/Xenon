//! `str` and string literals: escapes, typing by destination, the UTF-8
//! guarantee, members, cuts, comparison and the errors that teach them.
//! Programs that run are in `cli_integration.rs`.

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

/// The text `span` covers in `src`, with `|` where an empty span is.
fn at(src: &str, start: usize, end: usize) -> String {
    if start == end {
        format!(
            "{}|{}",
            &src[start.saturating_sub(3)..start],
            &src[start..(start + 3).min(src.len())]
        )
    } else {
        src[start..end].to_owned()
    }
}

/// Asserts that `src` fails with `message` at the first occurrence of
/// `at`, or, for `before|text`, at `text` right after the first `before`.
#[track_caller]
fn assert_error_at(src: &str, message: &str, at_text: &str) {
    let error = match check(src) {
        Ok(_) => panic!("{src}\nexpected an error"),
        Err(error) => error,
    };
    let span = error.span().expect("the error has a span");
    assert_eq!(error.to_string(), message, "{src}");
    let (before, text) = at_text.split_once('|').unwrap_or(("", at_text));
    let start = src
        .find(&format!("{before}{text}"))
        .unwrap_or_else(|| panic!("`{before}{text}` is not in {src}"))
        + before.len();
    assert_eq!(
        (span.start, span.end),
        (start, start + text.len()),
        "{src}\nthe error is at `{}`",
        at(src, span.start, span.end)
    );
}

/// Asserts that lexing `src` fails with `message`, its span covering
/// `text` (`before|text` as above; an empty `text` is an empty span).
#[track_caller]
fn assert_lex_error(src: &str, message: &str, at_text: &str) {
    let error = lex(src).expect_err("lexing should fail");
    assert_eq!(error.message, message, "{src:?}");
    let (before, text) = at_text.split_once('|').unwrap_or(("", at_text));
    let start = src
        .find(&format!("{before}{text}"))
        .unwrap_or_else(|| panic!("`{before}{text}` is not in {src:?}"))
        + before.len();
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + text.len()),
        "{src:?}"
    );
}

/// The bytes of the one string literal in `src`.
#[track_caller]
fn literal(src: &str) -> Vec<u8> {
    let tokens = lex(src).unwrap_or_else(|error| panic!("{src:?}: {error}"));
    tokens
        .iter()
        .find_map(|token| token.str_value().ok())
        .expect("a string literal")
        .to_vec()
}

const SPAN_LINES: &str = "a string literal cannot span lines; write `\\n` for a line break";
const UNTERMINATED: &str = "unterminated string literal: add the closing `\"`";
const X: &str = r"`\x` takes two hexadecimal digits, as in `\x41`";
const U: &str = r"`\u` takes one to six hexadecimal digits in braces, as in `\u{1F600}`";

// ── Escapes ─────────────────────────────────────────────────────────────────

#[test]
fn escapes_decode_to_bytes() {
    for (src, bytes) in [
        (r#""a\nb""#, &b"a\nb"[..]),
        (r#""\t\r\0""#, b"\t\r\0"),
        (r#""\\ \" \{}""#, b"\\ \" {}"),
        (r#""\x41\xff\x00""#, b"A\xff\x00"),
        (r#""\u{41}\u{e9}\u{1F600}""#, "Aé😀".as_bytes()),
        (r#""\u{10FFFF}""#, "\u{10FFFF}".as_bytes()),
        // Text is kept as written, `}` included.
        (r#""héllo }""#, "héllo }".as_bytes()),
        (r#""""#, b""),
    ] {
        assert_eq!(literal(src), bytes, "{src}");
    }
}

#[test]
fn bad_escapes_are_errors_at_the_escape() {
    for (src, message, at) in [
        (
            r#"x = "a\qb";"#,
            r#"unknown escape `\q`; the escapes are `\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\xHH`, `\u{...}` and `\{`"#,
            r"\q",
        ),
        (r#"x = "\x4";"#, X, r"\x4"),
        (r#"x = "\xG1";"#, X, r"\x"),
        (r#"x = "\u41";"#, U, r"\u4"),
        (r#"x = "\u{}";"#, U, r"\u{}"),
        (r#"x = "\u{12";"#, U, r"\u{12"),
        (r#"x = "\u{1234567}";"#, U, r"\u{1234567}"),
        (
            r#"x = "\u{D800}";"#,
            r"`\u{D800}` is not a Unicode character: it is a surrogate, which UTF-8 cannot hold",
            r"\u{D800}",
        ),
        (
            r#"x = "\u{110000}";"#,
            r"`\u{110000}` is not a Unicode character: it is above the largest, `10FFFF`",
            r"\u{110000}",
        ),
        (
            r#"x = "a{b";"#,
            r"`{` is reserved in string literals; write `\{` for a brace",
            "{",
        ),
    ] {
        assert_lex_error(src, message, at);
    }
}

#[test]
fn a_literal_stays_on_its_line() {
    // Closed on the next line, as a literal ends: a line break inside.
    assert_lex_error("x = \"one\ntwo\";", SPAN_LINES, "one|\n");
    assert_lex_error("f(\"one\r\ntwo\")", SPAN_LINES, "one|\r");
    // Not closed: the next quote opens another literal. Reported where the
    // line of the literal ends.
    assert_lex_error("x = \"one;\ny = \"two\";", UNTERMINATED, "one;|");
    assert_lex_error("x = \"one", UNTERMINATED, "one|");
}

// ── Typing by destination ───────────────────────────────────────────────────

#[test]
fn a_literal_takes_its_destination_type() {
    let dump = thir(
        "fn f() { let str s = \"hi\"; let []u8 b = \"hi\"; let [2]u8 a = \"hi\"; let usize n = \"hé\".length; }",
    );
    assert!(dump.contains("s@b0: str = (\"hi\" as str)"), "{dump}");
    assert!(dump.contains("b@b1: []u8 = (\"hi\" as []u8)"), "{dump}");
    assert!(dump.contains("a@b2: [2]u8 = [104_u8, 105_u8]"), "{dump}");
    // Without a destination: `str`, the literal's default type.
    assert!(
        dump.contains("((\"hé\" as str) as usize [SliceLength])"),
        "{dump}"
    );
}

#[test]
fn a_literal_must_fit_its_destination() {
    for (src, message, at) in [
        (
            "fn f() { let [3]u8 a = \"four\"; }",
            "this literal has 4 bytes, but `[3]u8` holds 3",
            "\"four\"",
        ),
        (
            "fn f() { let []mut u8 b = \"hi\"; }",
            "a string literal is read-only static data; copy it into a `var [N]u8` to change it",
            "\"hi\"",
        ),
        (
            "fn f() { let str s = \"\\xFF\"; }",
            "a `str` must be valid UTF-8, and this literal is not (byte `\\xFF`); give it the \
             type `[]u8` to hold bytes; as an argument, pass a variable such as \
             `let []u8 b = \"...\";`",
            "\"\\xFF\"",
        ),
        (
            "fn f() { let u8 x = \"a\"; }",
            "type mismatch: expected `u8`, found `str`",
            "\"a\"",
        ),
        (
            "fn f() { let []i32 s = \"a\"; }",
            "type mismatch: expected `[]i32`, found `str`",
            "\"a\"",
        ),
    ] {
        assert_error_at(src, message, at);
    }
    // A `[]u8` holds any bytes.
    assert_checks("fn f() { let []u8 b = \"\\xFF\\x00\"; }");
}

#[test]
fn a_literal_in_an_array_is_copied() {
    // The array owns its bytes: writing them leaves the literal alone.
    assert_checks("fn f() -> u8 { var [4]u8 tag = \"RIFF\"; tag[0] = 0; return tag[0]; }");
}

// ── Members ─────────────────────────────────────────────────────────────────

#[test]
fn str_members_are_read_only() {
    let dump = thir(
        "fn f(str s) -> *u8 { let []u8 b = s.bytes(); let usize n = s.length; return s.pointer; }",
    );
    assert!(dump.contains("(s@b0 as []u8 [PtrToPtr])"), "{dump}");
    assert!(
        dump.contains("SliceLength") && dump.contains("SlicePointer"),
        "{dump}"
    );
    for (src, message, at) in [
        (
            "fn f(str s) { s.length = 1; }",
            "`length` is a computed property of `str`: it cannot be assigned or have its address \
             taken",
            "s.length",
        ),
        (
            "fn f(str s) -> *mut u8 { return s.pointer; }",
            "type mismatch: expected `*mut u8`, found `*u8`",
            "s.pointer",
        ),
        (
            "fn f(str s) -> []u8 { return s.bytes(1); }",
            "function `bytes` expects 0 argument(s), got 1",
            "s.bytes(1)",
        ),
        (
            "fn f(str s) -> usize { return s.size; }",
            "`str` has no member `size`",
            "s.size",
        ),
    ] {
        assert_error_at(src, message, at);
    }
}

// ── Cuts ────────────────────────────────────────────────────────────────────

#[test]
fn a_str_is_cut_by_ranges_not_indexed() {
    let dump = thir("fn f(str s, usize i) -> str { return @s[i to last]; }");
    assert!(
        dump.contains("&(*s@b0)[(i@b1 as u64 [IntToInt]) to last]"),
        "{dump}"
    );
    assert_checks("fn f(str s) -> str { let str t = @s[0 until 2]; return @t[1 to 1]; }");
    for (src, message, at) in [
        (
            "fn f(str s) -> u8 { return s[0]; }",
            "a `str` cannot be indexed: a byte may be part of a character; read its bytes with \
             `.bytes()[i]`",
            "s[0]",
        ),
        (
            "fn f(str s) -> str { return s[0 until 1]; }",
            "a range of a `str` is text to refer to: take it with `@`, as in `@s[0 until 2]`",
            "s[0 until 1]",
        ),
        (
            "fn f(str s) -> str { return @s[last to 0]; }",
            "a slice is contiguous and ascending; loop over the range or copy it",
            "last to 0",
        ),
        (
            "fn f(str s) -> []u8 { return @s[0 until 1]; }",
            "type mismatch: expected `[]u8`, found `str`",
            "@s[0 until 1]",
        ),
    ] {
        assert_error_at(src, message, at);
    }
    // Bytes are read through `.bytes()`.
    assert_checks("fn f(str s) -> u8 { return s.bytes()[0]; }");
}

// ── Comparison and operators ────────────────────────────────────────────────

#[test]
fn str_compares_by_bytes() {
    let dump = thir("fn f(str s) -> bool { return s == \"hi\"; }");
    assert!(
        dump.contains("Eq((s@b0 as []u8 [PtrToPtr]), ((\"hi\" as str) as []u8 [PtrToPtr]))"),
        "{dump}"
    );
    assert_checks("fn f(str s, str t) -> bool { return s != t; }");
    for (src, message, at) in [
        (
            "fn f(str s, []u8 b) -> bool { return s == b; }",
            "invalid operands for `Eq`: `str` and `[]u8` are different types; compare the bytes \
             of the `str` with `.bytes()`",
            "s == b",
        ),
        (
            "fn f(str s, str t) -> bool { return s < t; }",
            "invalid operands for `Lt`: `str` only supports `==` and `!=`, not `Lt`",
            "s < t",
        ),
        (
            "fn f(str s, str t) -> str { return s + t; }",
            "invalid operands for `Add`: a `str` refers to text it does not own, so `str`s \
             cannot be joined or computed on",
            "s + t",
        ),
    ] {
        assert_error_at(src, message, at);
    }
    assert_checks("fn f(str s, []u8 b) -> bool { return s.bytes() == b; }");
}

#[test]
fn a_str_is_looped_over_by_its_bytes() {
    assert_error_at(
        "fn f(str s) { for u8 b in s { } }",
        "a `str` is not a sequence of bytes; loop over its `.bytes()`",
        "in |s",
    );
    assert_checks(
        "fn f(str s) -> u8 { var u8 t = 0; for u8 b in s.bytes() { t ^= b; } return t; }",
    );
}

#[test]
fn str_is_no_c_type() {
    assert_error_at(
        "extern fn puts(str s) -> i32;",
        "type `str` is not supported in an extern function: pass `s.pointer` and `s.length` as \
         separate arguments",
        "str s",
    );
}

#[test]
fn str_is_a_built_in_type_name() {
    assert_error_at(
        "struct str { u8 x; }",
        "`str` is a built-in type and cannot name a struct",
        "struct |str",
    );
}

// ── Overloads ───────────────────────────────────────────────────────────────

#[test]
fn string_literals_prefer_their_default_type() {
    let set = "fn f(str s) -> bool { return true; }\nfn f([]u8 s) -> u16 { return 2; }\n";
    assert_checks(&format!("{set}fn g() {{ let bool b = f(\"a\"); }}"));
    // Nested in an array, a tuple or an `if`.
    let arrays = "fn h([2]str s) -> bool { return true; }\nfn h([2][]u8 s) -> u16 { return 2; }\n";
    assert_checks(&format!(
        "{arrays}fn g() {{ let bool b = h([\"a\", \"b\"]); }}"
    ));
    let tuples =
        "fn t((str, u8) s) -> bool { return true; }\nfn t(([]u8, u8) s) -> u16 { return 2; }\n";
    assert_checks(&format!("{tuples}fn g() {{ let bool b = t((\"a\", 1)); }}"));
    assert_checks(&format!(
        "{set}fn g(bool c) {{ let bool b = f(\"a\" if c else \"b\"); }}"
    ));
    // Two literals, each `str` in a different candidate: ambiguous.
    let mixed = "fn m(str a, []u8 b) {}\nfn m([]u8 a, str b) {}\n";
    assert_error_at(
        &format!("{mixed}fn g() {{ m(\"a\", \"b\"); }}"),
        "the call of `m` is ambiguous: `m(str, []u8)` and `m([]u8, str)` both take these \
         arguments; give that argument a type of its own with a typed variable, as \
         `let str x = ...;`, and pass `x`",
        "m(\"a\", \"b\")",
    );
}

#[test]
fn nothing_casts_to_str() {
    assert_error_at(
        "fn f(str s) -> str { return s.bytes() as str; }",
        "cannot cast `[]u8` to `str`: nothing casts to `str`, which is always valid UTF-8: text \
         comes from a literal",
        "s.bytes() as str",
    );
}

#[test]
fn utf8_validity_never_picks_an_overload() {
    // `"\xFF"` fits `str` like any literal, which is its default type; then
    // it is no `str`.
    assert_error_at(
        "fn f(str s) {}\nfn f([]u8 b) {}\nfn g() { f(\"\\xFF\"); }",
        "a `str` must be valid UTF-8, and this literal is not (byte `\\xFF`); give it the \
         type `[]u8` to hold bytes; as an argument, pass a variable such as \
         `let []u8 b = \"...\";`",
        "\"\\xFF\"",
    );
    // Through a variable, the bytes go to `f([]u8)`.
    assert!(
        check("fn f(str s) {}\nfn f([]u8 b) {}\nfn g() { let []u8 b = \"\\xFF\"; f(b); }").is_ok()
    );
    // A `[N]u8` length still decides.
    assert!(
        check(
            "fn f([3]u8 s) -> u8 { return 1; }\nfn f([2]u8 b) -> u16 { return 2; }\n\
             fn g() { let u16 x = f(\"ab\"); }"
        )
        .is_ok()
    );
}
