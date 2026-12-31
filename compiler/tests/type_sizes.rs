//! Types whose size in bytes does not fit in `isize` are refused by the
//! type checker, whatever would build a value of them.

use xenonc::middle::layout::{Layout, Layouts};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::types::{StructTable, Type};
use xenonc::{frontend::lexer::lex, frontend::parser::Parser};

const TARGET: TargetSpec = TargetSpec::new(64);

/// 2^63 - 1 bytes, the largest size.
const MOST: &str = "[2281422937][4042815511]u8";
/// 2^62 bytes: two of them are too many.
const HALF: &str = "[2147483648][2147483648]u8";
/// 2^64 bytes, which wraps around to 0.
const WRAPS: &str = "[2147483648][2147483648][4]u8";

/// Checks `src`, where `MOST`, `HALF` and `WRAPS` stand for the types.
/// Returns the message of the error and the text it points at.
fn error(src: &str) -> Option<(String, String)> {
    let src = replaced(src);
    let tokens = lex(&src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .unwrap_or_else(|error| panic!("{src}\n{error}"));
    let error = check_program(&ast, &TARGET).err()?;
    let span = error.span().expect("the error has a place");
    Some((error.to_string(), src[span.start..span.end].to_owned()))
}

fn replaced(src: &str) -> String {
    src.replace("MOST", MOST)
        .replace("HALF", HALF)
        .replace("WRAPS", WRAPS)
}

/// `src` is refused for the size of `ty`, pointing at `at`.
#[track_caller]
fn too_large(src: &str, ty: &str, at: &str) {
    let ty = replaced(ty);
    let message = format!("`{ty}` is too large: its size in bytes does not fit in `isize`");
    assert_eq!(error(src), Some((message, replaced(at))), "{src}");
}

#[track_caller]
fn accepted(src: &str) {
    assert_eq!(error(src), None, "{src}");
}

#[test]
fn a_type_too_large_is_refused_wherever_it_is_written() {
    for ty in [
        "WRAPS",
        "[2]HALF",
        "(HALF, HALF)",
        "(MOST, u8)",
        "[1](u8, MOST)",
    ] {
        // The innermost type that is too large.
        let blamed = if ty == "[1](u8, MOST)" {
            "(u8, MOST)"
        } else {
            ty
        };
        for src in [
            "fn f() { let TY a; }",
            "fn f() { var TY a; }",
            "fn f(TY a) {}",
            "fn f(&TY a) {}",
            "fn f([]TY a) {}",
            "fn f(*mut TY a) {}",
            "fn f(TY a, u8 b) -> u8 { return b; } fn g(TY a) { f(a, 1); }",
            "fn f(&TY a) -> TY { return a; }",
            "fn f() -> u8 a, &TY b { }",
            "struct S { u8 a; TY b; }",
            "struct S { &TY b; }",
            "struct S { ([2]&TY, u8) b; }",
            "struct S { u8 a; } impl S { fn m(&self, &TY a) {} }",
            "fn f(usize a) { let usize b = a as *TY as usize; }",
        ] {
            too_large(&src.replace("TY", ty), blamed, blamed);
        }
    }
}

#[test]
fn fields_too_large_together_are_refused() {
    // Each field fits. The struct is blamed, not where it is used.
    too_large("struct S { HALF a; HALF b; }", "S", "S");
    too_large("struct S { MOST a; bool b; }", "S", "S");
    too_large(
        "struct T { [2]S s; } struct S { HALF a; HALF b; } fn f(S s, &T t) {}",
        "S",
        "S",
    );
    too_large("struct T { S a; S b; } struct S { HALF a; }", "T", "T");
    too_large("struct S { HALF a; } fn f([2]S s) {}", "[2]S", "[2]S");
    // The padding alone goes past the limit.
    too_large("struct S { MOST a; [0]i64 b; }", "S", "S");
    accepted("struct S { MOST a; [0]u8 b; () c; u0 d; }");
    // Results are one tuple, though each fits.
    too_large(
        "fn f() -> HALF a, HALF b { }",
        "(HALF, HALF)",
        "HALF a, HALF",
    );
}

#[test]
fn an_expression_of_a_type_written_nowhere_is_refused() {
    let row = "[[0 as u8 repeat 4] repeat 2147483648]";
    let repeat = format!("[{row} repeat 2147483648]");
    let ranged = "[[[k for u8 k in 0 until 4] for u32 j in 0 until 2147483648] \
                  for u32 i in 0 until 2147483648]";
    let mixed = "[[[k repeat 4] for u32 j in 0 until 2147483648] repeat 2147483648]";
    for array in [repeat.as_str(), ranged, mixed] {
        for src in [
            format!("fn f(u8 k) -> u8 {{ return {array}[1][0][1]; }}"),
            format!("fn f(u8 k) -> usize {{ return {array}.length; }}"),
            format!("fn f(u8 k) -> bool {{ return {array} == {array}; }}"),
        ] {
            too_large(&src, "WRAPS", array);
        }
        // Written, the type is what is blamed.
        let src = format!("fn f(u8 k) {{ let WRAPS a = {array}; }}");
        too_large(&src, "WRAPS", "WRAPS");
    }
    too_large("fn f(HALF a) { let _ = (a, a); }", "(HALF, HALF)", "(a, a)");
    too_large("fn f(HALF a) { let _ = [a, a]; }", "[2]HALF", "[a, a]");
}

#[test]
fn a_type_of_the_largest_size_is_accepted() {
    accepted(
        "struct S { MOST a; } fn f(&S s, &MOST a, *mut (MOST, u0) t) -> u8 { return a[1][2] + s.a[3][4]; }",
    );
    accepted("fn f(&HALF a, &HALF b) {}");
}

/// The size of a struct is computed once, not once per use: this one has
/// 2^200 fields in all.
#[test]
fn deep_types_are_measured_quickly() {
    let chain = |last: &str| {
        let mut src = format!("struct S0 {{ {last} a; {last} b; }}\n");
        for i in 1..200 {
            src.push_str(&format!("struct S{i} {{ S{0} a; S{0} b; }}\n", i - 1));
        }
        src
    };
    too_large(&chain("u8"), "S62", "S62");
    accepted(&chain("u0"));
    let lengths = "[4294967295]".repeat(60);
    accepted(&format!("fn f(&{lengths}u0 a) {{}}"));
    let two = "[4294967295][4294967295]u8";
    too_large(&format!("fn f(&{lengths}u8 a) {{}}"), two, two);
}

/// Alignment and padding, and a limit that follows the target.
#[test]
fn sizes_follow_the_target() {
    let structs = StructTable::default();
    let tuple = Type::Tuple(vec![Type::UInt(8), Type::USize, Type::UInt(24)]);
    let bytes = |len| Type::Array(Box::new(Type::UInt(8)), len);
    for (width, size, align) in [(64, 24, 8), (32, 12, 4)] {
        let layouts = Layouts::new(TargetSpec::new(width), &structs);
        assert_eq!(layouts.of(&tuple), Some(Layout { size, align }));
    }
    let layouts = Layouts::new(TargetSpec::new(32), &structs);
    assert!(layouts.of(&bytes(0x7fff_ffff)).is_some());
    assert!(layouts.of(&bytes(0x8000_0000)).is_none());
}
