//! Tests for type checking: AST to THIR.

use xenonc::error::{SemanticError, WriteRoot};
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::index::Idx;
use xenonc::middle::ids::DefId;
use xenonc::middle::target::TargetSpec;
use xenonc::middle::thir::pretty::thir_program_to_string;
use xenonc::middle::thir::{BindingKind, ExprKind, StmtKind, ThirProgram};
use xenonc::middle::typecheck::check_program;
use xenonc::types::{MAX_INT_WIDTH, Mutability, Type};

const TARGET: TargetSpec = TargetSpec::new(64);

#[test]
fn arrays_infer_literal_types_from_typed_elements() {
    for comparison in [
        "[x, 0] == [0, 0]",
        "[0, 0] == [x, 0]",
        "[x, x] == [0, 0]",
        "([x, 0] if c else [0, 0]) == [0, 0]",
        "([x, 0], true) == ([0, 0], true)",
    ] {
        check(&format!(
            "fn f(u8 x, bool c)->bool {{ return {comparison}; }}"
        ))
        .expect("typed array elements should provide context for untyped literals");
    }
}

#[test]
fn arrays_index_reference_valued_calls_transparently() {
    check(
        "fn id(&[2]u8 a)->&[2]u8 { return @a; }
         fn f()->u8 { let [2]u8 a = [1, 2]; return id(@a)[0]; }",
    )
    .expect("reference-valued array calls should be indexable");
    assert!(matches!(
        error(
            "fn id(*[2]u8 a)->*[2]u8 { return a; }
               fn f()->u8 { let [2]u8 a = [1, 2]; return id(@a)[0]; }"
        ),
        SemanticError::IndexOfNonArray { .. }
    ));
}

#[test]
fn arrays_reject_overlapping_parallel_assignment_targets() {
    for (source, target) in [
        ("fn f([2]u8 a) { a, a[0] = [3, 4], 5; }", "a[0]"),
        ("fn f([2]u8 a) { a[0], a = 5, [3, 4]; }", "a"),
        (
            "fn f() { var [2]u8 a = [1, 2]; a[1], a[1] = 3, 4; }",
            "a[1]",
        ),
        ("fn f(&[2]u8 a) { a, a[0] = [3, 4], 5; }", "a[0]"),
        ("fn f([2][2]u8 a) { a[0], a[0][1] = [3, 4], 5; }", "a[0][1]"),
        ("fn f([2]u8 a, u8 i) { a, a[i] = [3, 4], 5; }", "a[?]"),
        ("fn f([2]u8 a, u8 i) { a[i], a = 5, [3, 4]; }", "a"),
        (
            "fn f([2][2]u8 a, u8 i) { a[0], a[0][i] = [3, 4], 5; }",
            "a[0][?]",
        ),
    ] {
        assert!(
            matches!(
                error(source),
                SemanticError::DuplicateAssignTarget { target: found, .. } if found == target
            ),
            "{source}"
        );
    }
    check("fn f([2]u8 b) { var [2]u8 a = b; a[0], a[1] = 3, 4; a[0, 0] = 5; }")
        .expect("distinct parallel indices and repeated broadcast indices remain valid");
    check("fn f([2]u8 b, u8 i, u8 j) { var [2]u8 a = b; a[i], a[j] = 3, 4; }")
        .expect("potentially overlapping dynamic indices are not proven duplicates");
}

#[test]
fn arrays_typecheck_nested_literals_places_and_references() {
    let dump = thir(
        "struct Cell { [2]u8 values; }
         fn make()->[2]u8 { return [1, 2]; }
         fn f()->u8 {
             var [2][2]u8 grid = [make(), [3, 4]];
             grid[0][1] += 1;
             let &mut [2]u8 row = @grid[0];
             row[0] = 5;
             let [0]bool empty = [];
             let [2]&mut u8 refs = [@row[0], @row[1]];
             refs[1] = 6;
             let Cell cell = Cell(values = row);
             return cell.values[1];
         }",
    );
    assert!(dump.contains("[2][2]u8"), "{dump}");
    assert!(dump.contains("[0]bool"), "{dump}");
}

#[test]
fn arrays_reject_invalid_shapes_and_indices() {
    assert!(matches!(
        error("fn f() { let [2]u8 a = [1]; }"),
        SemanticError::ArrayLengthMismatch {
            expected: 2,
            found: 1,
            ..
        }
    ));
    assert!(matches!(
        error("fn f() { let [2]u8 a = [1, true]; }"),
        SemanticError::TypeMismatch { .. }
    ));
    for index in ["2", "-1"] {
        assert!(matches!(
            error(&format!(
                "fn f() {{ let [2]u8 a = [1, 2]; a[{index}] = 0; }}"
            )),
            SemanticError::ArrayIndexOutOfBounds { .. }
        ));
    }
    assert!(matches!(
        error("fn f() { var [2]u8 a = [1, 2]; a[true] = 0; }"),
        SemanticError::InvalidArrayIndex { .. }
    ));
    assert!(matches!(
        error("fn f() { var u8 a = 1; a[0] = 0; }"),
        SemanticError::IndexOfNonArray { .. }
    ));
    assert!(matches!(
        error("fn f() { let [2]u8 a = [1, 2]; let u8 b = a[0, 1]; }"),
        SemanticError::MultiIndexAsValue { .. }
    ));
    assert!(matches!(
        error("struct Recursive { [1]Recursive values; }"),
        SemanticError::RecursiveStruct { .. }
    ));
    // Reference fields are allowed, in arrays too.
    check("struct View { [1]&u8 values; }").expect("reference fields are allowed");
}

/// Parses, folds, and type-checks `src`, as the pipeline does.
fn check(src: &str) -> Result<ThirProgram, SemanticError> {
    let tokens = lex(src).expect("lexing should succeed");
    let program = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    check_program(&program, &TARGET)
}

/// The THIR dump of `src`, which must type-check.
fn thir(src: &str) -> String {
    match check(src) {
        Ok(program) => thir_program_to_string(&program),
        Err(error) => panic!("type checking failed: {error}"),
    }
}

/// The error `src` fails to type-check with.
fn error(src: &str) -> SemanticError {
    match check(src) {
        Ok(program) => panic!(
            "expected a type error, got:\n{}",
            thir_program_to_string(&program)
        ),
        Err(error) => error,
    }
}

// ── Program structure ─────────────────────────────────────────────────────────

#[test]
fn functions_get_def_ids_in_source_order() {
    let program = check("fn a()->i32 { return 1; } #[entry] fn b()->i32 { return a(); }")
        .expect("program should type-check");
    assert_eq!(program.functions.len(), 2);
    assert_eq!(program.functions[DefId::new(0)].name, "a");
    assert_eq!(program.functions[DefId::new(1)].name, "b");
    assert_eq!(program.entry, Some(DefId::new(1)));
}

#[test]
fn program_without_entry_has_none() {
    let program = check("fn a()->i32 { return 1; }").expect("program should type-check");
    assert_eq!(program.entry, None);
}

#[test]
fn duplicate_function_is_error() {
    let err = error("fn a()->i32 { return 1; } fn a()->i32 { return 2; }");
    assert!(
        matches!(err, SemanticError::DuplicateOverload { ref name, .. } if name == "a"),
        "unexpected error: {err}"
    );
}

#[test]
fn extern_functions_accept_only_c_compatible_types() {
    check(
        "extern fn write(i8 a, i64 b, u64 c, usize d, isize e, bool flag, *u8 p, *mut i32 q) -> i32;",
    )
    .expect("C-compatible extern signature should type-check");

    for (source, hint) in [
        (
            "extern fn f(u10 value);",
            "no C equivalent; use u16 and `as`",
        ),
        ("extern fn f(&i32 value);", "use `*T` and pass `@x`"),
        (
            "extern fn f([2]u8 value);",
            "pass a raw pointer and an explicit count",
        ),
        (
            "extern fn f((i32, i32) value);",
            "pass each value as a separate C-compatible argument",
        ),
        (
            "extern fn f() -> (i32, i32);",
            "use a C-compatible result type or an out-pointer",
        ),
    ] {
        let err = error(source);
        assert!(
            matches!(err, SemanticError::InvalidExternType { hint: ref found, .. } if found == hint),
            "{source}: {err}"
        );
    }
}

#[test]
fn both_std_platform_files_check_on_any_host() {
    // TODO(platform-stopgap): the loader reads only the host's file, so
    // this checks the other one too.
    // The Windows file imports the UTF-16 encoder: one file holds both.
    let windows = format!(
        "{}\n{}",
        include_str!("../../library/std/io/utf16.xe"),
        include_str!("../../library/std/io/platform_windows.xe")
            .replace("from std.io.utf16 import encode_utf16;", "")
    );
    for platform in [
        include_str!("../../library/std/io/platform_posix.xe").to_owned(),
        windows,
    ] {
        let source =
            format!("{platform}\nfn use_it() {{ let [1]u8 b = [0]; write_buffer(1, @b); }}\n");
        let thir = match check(&source) {
            Ok(thir) => thir,
            Err(error) => panic!("std's platform files should type-check: {error}\n{source}"),
        };
        // And pass the borrow checker and the other flow checks.
        let mut mir = xenonc::middle::mir::build_mir(&thir).expect("MIR construction");
        if let Err(error) = xenonc::middle::mir::analysis::analyze_program(&mut mir, &TARGET) {
            panic!("std's platform files should pass flow analysis: {error:?}");
        }
    }
}

/// One file declares an extern once: a repeat is a duplicate, whatever its
/// signature or visibility. Repeats across modules are in the module
/// fixtures (`extern_same`, `extern_unit_result`, `extern_conflict`).
#[test]
fn an_extern_declared_twice_in_one_file_is_a_duplicate() {
    for source in [
        "extern fn write(i32 fd, *u8 buffer, usize count) -> isize;
         extern fn write(i32 output, *u8 bytes, usize length) -> isize;",
        "extern fn f(); extern fn f() -> ();",
        "extern fn write(i32 fd); extern fn write(i64 fd);",
        "extern fn f(); pub extern fn f();",
        "pub extern fn f(); extern fn f();",
    ] {
        let err = error(source);
        assert!(
            matches!(err, SemanticError::DuplicateFunction { ref name, .. } if name == "f" || name == "write"),
            "{source}: unexpected error: {err}"
        );
    }
}

#[test]
fn extern_main_cannot_claim_the_generated_entry_symbol() {
    let err = error("extern fn main(); #[entry] fn start() {}");
    assert!(
        matches!(err, SemanticError::ExternEntrySymbolConflict { .. }),
        "unexpected error: {err}"
    );
}

#[test]
fn calls_resolve_functions_declared_later() {
    let dump = thir("fn a()->i32 { return b(); } fn b()->i32 { return 1; }");
    assert!(dump.contains("return b();"), "{dump}");
}

#[test]
fn undefined_function_is_error() {
    let err = error("fn a()->i32 { return b(); }");
    assert!(
        matches!(err, SemanticError::UndefinedFunction { ref name, .. } if name == "b"),
        "unexpected error: {err}"
    );
}

#[test]
fn argument_count_mismatch_is_error() {
    let err = error("fn a(i32 x)->i32 { return a(); }");
    assert!(
        matches!(err, SemanticError::ArgumentCountMismatch { .. }),
        "unexpected error: {err}"
    );
}

// ── Bindings and scopes ───────────────────────────────────────────────────────

#[test]
fn bindings_record_their_kind() {
    let program = check("fn f(i32 a)->i32 r { let i32 x = a; return x; }")
        .expect("program should type-check");
    let function = &program.functions[DefId::new(0)];
    let kinds: Vec<BindingKind> = function.bindings.iter().map(|b| b.kind).collect();
    assert_eq!(
        kinds,
        [
            BindingKind::Param,
            BindingKind::NamedReturn,
            BindingKind::Local
        ]
    );
    assert_eq!(function.named_returns.len(), 1);
}

#[test]
fn shadowing_creates_a_new_binding() {
    let dump = thir("fn f()->i32 { let i32 x = 1; let i32 x = x + 1; return x; }");
    assert!(dump.contains("let x@b1: i32 = Add(x@b0, 1_i32);"), "{dump}");
    assert!(dump.contains("return x@b1;"), "{dump}");
}

#[test]
fn declarations_do_not_leak_out_of_blocks() {
    let err = error("fn f()->i32 { if true { let i32 x = 1; } return x; }");
    assert!(
        matches!(err, SemanticError::UndefinedVariable { ref name, .. } if name == "x"),
        "unexpected error: {err}"
    );
}

#[test]
fn shadowing_in_a_block_ends_with_the_block() {
    let dump = thir("fn f()->i32 { let i32 x = 1; if true { let i32 x = 2; } return x; }");
    assert!(dump.contains("return x@b0;"), "{dump}");
}

// ── Literals ──────────────────────────────────────────────────────────────────

#[test]
fn literals_take_the_contextual_type() {
    let dump = thir("fn f()->u8 { let u8 x = 3; return x + 4; }");
    assert!(dump.contains("let x@b0: u8 = 3_u8;"), "{dump}");
    assert!(dump.contains("return Add(x@b0, 4_u8);"), "{dump}");
}

#[test]
fn literal_without_context_defaults_to_i64() {
    let dump = thir("fn f()->bool { return 5 == 6; }");
    assert!(dump.contains("Eq(5_i64, 6_i64)"), "{dump}");
}

#[test]
fn literal_operand_adopts_the_other_operand_type() {
    let dump = thir("fn f(u16 a)->bool { return 3 < a; }");
    assert!(dump.contains("return Lt(3_u16, a@b0);"), "{dump}");
}

#[test]
fn out_of_range_initializer_names_the_variable() {
    let err = error("fn f()->u2 { let u2 x = 10; return x; }");
    assert!(
        matches!(err, SemanticError::ConstantOutOfRange { ref name, .. } if name == "x"),
        "unexpected error: {err}"
    );
}

#[test]
fn out_of_range_literal_operand_is_error() {
    let err = error("fn f(u8 b)->bool { return b < 300; }");
    assert!(
        matches!(err, SemanticError::LiteralOutOfRange { .. }),
        "unexpected error: {err}"
    );
}

#[test]
fn negative_literal_fits_signed_minimum() {
    let dump = thir("fn f()->i8 { return -128; }");
    assert!(dump.contains("return -128_i8;"), "{dump}");
}

#[test]
fn float_literal_takes_float_type() {
    let dump = thir("fn f()->f32 { let f32 x = 1.5; return x * 2.0; }");
    assert!(dump.contains("Mul(x@b0, 2_f32)") || dump.contains("Mul(x@b0, 2.0_f32)"));
}

// ── Operators and conversions ─────────────────────────────────────────────────

#[test]
fn mixed_integer_arithmetic_is_error() {
    let err = error("fn f(i32 a, i64 b)->i64 { return a + b; }");
    assert!(
        matches!(
            err,
            SemanticError::InvalidOperands { .. } | SemanticError::TypeMismatch { .. }
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn mixed_integer_comparison_widens_explicitly() {
    let dump = thir("fn f(i32 a, i64 b)->bool { return a < b; }");
    assert!(
        dump.contains("return Lt((a@b0 as i64 [IntToInt]), b@b1);"),
        "{dump}"
    );
}

#[test]
fn mixed_sign_comparison_widens_to_a_wider_signed_type() {
    let dump = thir("fn f(i32 a, u32 b)->bool { return a == b; }");
    assert!(
        dump.contains("return Eq((a@b0 as i33 [IntToInt]), (b@b1 as i33 [IntToInt]));"),
        "{dump}"
    );
    let dump = thir("fn f(i32 a, u64 b)->bool { return a < b; }");
    assert!(
        dump.contains("return Lt((a@b0 as i65 [IntToInt]), (b@b1 as i65 [IntToInt]));"),
        "{dump}"
    );
}

#[test]
fn mixed_sign_comparison_with_wider_signed_operand_uses_it() {
    let dump = thir("fn f(i64 a, u32 b)->bool { return a < b; }");
    assert!(
        dump.contains("return Lt(a@b0, (b@b1 as i64 [IntToInt]));"),
        "{dump}"
    );
}

/// The widest integers work wherever the compiler needs none wider, and
/// one bit less leaves room for all it does.
#[test]
fn the_widest_integers_compare_index_and_step() {
    let below = MAX_INT_WIDTH - 1;
    for sign in ["i", "u"] {
        let widest = format!("{sign}{MAX_INT_WIDTH}");
        assert_checks(&format!(
            "fn f({widest} a, {widest} b) -> {widest} {{ \
             var {widest} c = a + b - b; c += a; c -= b; c = c +% a -% b; \
             if a < b or a == b or a >= b {{ c = a & b; }} return c; }}"
        ));
        let wide = format!("{sign}{below}");
        assert_checks(&format!(
            "fn f([]i32 s, i8 b, usize n, {wide} e) {{ \
             let i32 x = s[e]; let u8 c = u8.checked(e); let bool l = b < e; \
             for i32 x in s[last until e] {{ }} for i32 x in s[n until e by -1] {{ }} \
             for i32 x in s[b to e] {{ }} for i32 x in s[e until b by 3] {{ }} \
             for {wide} i in 0 to e by 3 {{ }} for {wide} i in e to 0 by -3 {{ }} }}"
        ));
    }
    let dump = thir(&format!("fn f(u{below} a, i8 b)->bool {{ return a < b; }}"));
    let widened = format!("as i{MAX_INT_WIDTH} [IntToInt]");
    assert!(dump.contains(&widened), "{dump}");
}

/// Where the compiler would need an integer wider than any, the expression
/// is refused.
#[test]
fn checks_that_need_too_wide_an_integer_are_refused() {
    let needs = "an integer wider than 8388608 bits";
    for (f, message) in [
        (
            "fn f(u8388608 a, i8 b) -> bool { return a < b; }",
            format!("comparison of `u8388608` and `i8` requires {needs}"),
        ),
        (
            "fn f(i8388608 a, u8388608 b) -> bool { return a == b; }",
            format!("comparison of `i8388608` and `u8388608` requires {needs}"),
        ),
        (
            "fn f(i8388608 e) { for i8388608 i in 0 to e by 3 { } }",
            format!("cannot check a `i8388608` step here: it takes {needs}"),
        ),
        (
            "fn f(u8388608 a) -> u8 { return u8.checked(a); }",
            format!("cannot check a `u8388608` conversion here: it takes {needs}"),
        ),
        (
            "fn f(i8 a) -> u8388608 { return u8388608.checked(a); }",
            format!("cannot check a `u8388608` conversion here: it takes {needs}"),
        ),
    ] {
        let found = error(f).to_string();
        assert!(found.ends_with(&message), "{f}: {found}");
    }
    // These need none.
    assert_checks(
        "fn f([]u8 s, u8388608 a) -> u8 { \
         for u8 x in s with i8388608 n { } for u8388608 i in 0 to a by 3 { } \
         return u8.truncate(a); }",
    );
}

#[test]
fn a_type_wider_than_the_limit_is_refused_where_it_is_written() {
    for (src, ty) in [
        ("fn f(u8388609 e) { }", "u8388609"),
        ("fn f() { let i8388609 x = 0; }", "i8388609"),
        ("struct S { [2]u16777216 a; }", "u16777216"),
        (
            "fn f(i32 x) { let usize y = x as u99999999999; }",
            "u99999999999",
        ),
    ] {
        let tokens = lex(src).expect("lexing should succeed");
        let error = Parser::new(&tokens)
            .parse_program()
            .expect_err("the type is too wide");
        assert_eq!(
            error.message,
            format!("`{ty}` is too wide: an integer type has at most 8388608 bits")
        );
        assert_eq!(&src[error.span.start..error.span.end], ty);
    }
}

#[test]
fn named_results_may_be_references() {
    // Like a `var`: assigned later, reseated, written through.
    assert_checks("fn f(&i32 a) -> &i32 r { r = a; return; }");
    assert_checks("fn f(&i32 a, &i32 b) -> &i32 r, i32 n { r = a; r = b; n = r; return; }");
    assert_checks("fn f(&mut i32 a) -> &mut i32 r { r = a; r = 5; r += 1; return; }");
    assert_checks("fn f(&i32 a) -> &i32 r { r = a; return r; }");
    // A read-only reference does not write through.
    assert_error(
        "fn f(&i32 a) -> &i32 r { r = a; r = 5; return; }",
        "cannot write through `&i32`: `r` is read-only; make it `&mut i32`",
    );
}

#[test]
fn logical_operators_stay_logical() {
    let dump = thir("fn f(bool a, bool b)->bool { return a and b; }");
    assert!(dump.contains("LogicalAnd(a@b0, b@b1)"), "{dump}");
}

#[test]
fn condition_must_be_bool() {
    let err = error("fn f(i32 a)->i32 { if a { return 1; } return 0; }");
    assert!(
        matches!(err, SemanticError::ConditionNotBool { .. }),
        "unexpected error: {err}"
    );
}

#[test]
fn increment_becomes_compound_assignment() {
    let dump = thir("fn f()->i32 { var i32 a = 0; a++; return a; }");
    assert!(dump.contains("a@b0 Add= 1_i32;"), "{dump}");
}

// ── Indirection ───────────────────────────────────────────────────────────────

#[test]
fn references_are_dereferenced_explicitly() {
    let dump = thir("fn f(&mut i32 r)->i32 { r = r + 1; return r; }");
    assert!(dump.contains("(*r@b0) = Add((*r@b0), 1_i32);"), "{dump}");
    assert!(dump.contains("return (*r@b0);"), "{dump}");
}

#[test]
fn address_of_records_the_pointer_flavor() {
    let dump = thir("fn f()->i32 { let i32 x = 1; let *i32 p = @x; let &i32 r = @x; return x; }");
    assert!(dump.contains("let p@b1: *i32 = &raw x@b0;"), "{dump}");
    assert!(dump.contains("let r@b2: &i32 = &x@b0;"), "{dump}");
}

#[test]
fn pointers_require_explicit_dereference() {
    let dump = thir("fn f(*mut i32 p)->i32 { *p += 2; return *p; }");
    assert!(dump.contains("(*p@b0) Add= 2_i32;"), "{dump}");
}

#[test]
fn address_literal_comparisons_take_the_pointer_type_in_either_order() {
    for comparison in ["p == @0x0", "@0x0 == p", "p != @0x0", "@0x0 != p"] {
        let source = format!("fn f(*i32 p)->bool {{ return {comparison}; }}");
        let program = check(&source).expect("address literal should adopt pointer type");
        let StmtKind::Return(expr) = &program.functions[DefId::new(0)].body.stmts[0].kind else {
            panic!("expected return");
        };
        let ExprKind::Binary { lhs, rhs, .. } = &expr.kind else {
            panic!("expected comparison");
        };
        let pointer_ty = Type::Pointer(Box::new(Type::Int(32)), Mutability::Not);
        assert_eq!(lhs.ty, pointer_ty, "{source}");
        assert_eq!(rhs.ty, pointer_ty, "{source}");
    }
}

#[test]
fn reference_comparisons_compare_values() {
    // `==` reads both sides fully: two references compare what they refer to.
    for comparison in [
        "reference(@x) == x",
        "x == reference(@x)",
        "reference(@x) == reference(@x)",
    ] {
        let source = format!(
            "fn reference(&i32 value)->&i32 {{ return value; }} \
             fn f(i32 x)->bool {{ return {comparison}; }}"
        );
        let program = check(&source).expect("references compare by value");
        let StmtKind::Return(expr) = &program.functions[DefId::new(1)].body.stmts[0].kind else {
            panic!("expected return");
        };
        let ExprKind::Binary { lhs, rhs, .. } = &expr.kind else {
            panic!("expected comparison");
        };
        assert_eq!(lhs.ty, Type::Int(32), "{source}");
        assert_eq!(rhs.ty, Type::Int(32), "{source}");
    }
    // So the value side gives `@x` no reference type to take.
    for comparison in ["reference(@x) == @x", "@x == reference(@x)"] {
        let err = error(&format!(
            "fn reference(&i32 value)->&i32 {{ return value; }} \
             fn f(i32 x)->bool {{ return {comparison}; }}"
        ));
        assert_eq!(
            err.to_string(),
            "cannot tell what `@` makes here: give its destination a type, such as `&T`, \
             `&mut T`, `*T` or `*mut T`",
            "{comparison}"
        );
    }
}

#[test]
fn conditional_address_branches_take_the_other_branch_type() {
    for branches in [
        "p if c else @0x0",
        "@0x0 if c else p",
        "p if c else @x",
        "@x if c else p",
    ] {
        check(&format!(
            "fn f(bool c, *i32 p, i32 x)->bool {{ \
             return ({branches}) == p; }}"
        ))
        .expect("conditional branch should adopt pointer type without an enclosing expectation");
    }
    for branches in ["reference(@x) if c else @x", "@x if c else reference(@x)"] {
        check(&format!(
            "fn reference(&i32 value)->&i32 {{ return value; }} \
             fn f(bool c, i32 x) {{ \
             let &i32 r = {branches}; }}"
        ))
        .expect("conditional branch should adopt the declared reference type");
    }
}

#[test]
fn contextual_address_pairs_still_reject_mismatched_pointees() {
    for comparison in ["p == @x", "@x == p"] {
        let err = error(&format!(
            "fn f(*i32 p, u32 x)->bool {{ return {comparison}; }}"
        ));
        assert!(
            matches!(err, SemanticError::InvalidOperands { .. }),
            "{err}"
        );
    }
    for branches in ["p if c else @x", "@x if c else p"] {
        let err = error(&format!(
            "fn f(bool c, *i32 p, u32 x)->bool {{ return ({branches}) == p; }}"
        ));
        assert!(matches!(err, SemanticError::TypeMismatch { .. }), "{err}");
    }
}

#[test]
fn contextual_address_pairs_still_reject_pointer_ordering() {
    for comparison in ["p < @0x0", "@0x0 > p", "p <= @x", "@x >= p"] {
        let err = error(&format!(
            "fn f(*i32 p, i32 x)->bool {{ return {comparison}; }}"
        ));
        assert!(
            matches!(err, SemanticError::InvalidOperands { .. }),
            "{err}"
        );
    }
}

// ── Loops ─────────────────────────────────────────────────────────────────────

#[test]
fn loops_are_statements() {
    let dump = thir("fn f(bool c)->i32 { var i32 n = 0; while c { n++; break; } return n; }");
    assert!(dump.contains("while c@b0 {"), "{dump}");
    assert!(dump.contains("break;"), "{dump}");
    // A loop whose type would have had no zero value is an ordinary loop.
    assert_checks(
        "fn f(&i32 p)->&i32 { var &i32 r = p; loop { r = p; break; } return r; } \
         struct C { &i32 cur; } \
         fn g(&i32 p)->C { var C c = C(cur = p); while true { c = C(cur = p); break; } return c; }",
    );
}

#[test]
fn breaking_with_a_variable_is_a_loop_value() {
    // `break x;` parses as a label; with no loop of that name and a
    // variable `x` in scope, it is reported as the value it looks like.
    assert_error(
        "fn f(i32 x)->i32 { loop { break x; } return 0; }",
        "loops don't produce values; assign a variable or return from a helper function",
    );
    assert_error(
        "fn f()->i32 { loop { break done; } return 0; }",
        "no enclosing loop is labeled `done`",
    );
    assert_error(
        "fn f()->i32 { loop { continue done; } return 0; }",
        "no enclosing loop is labeled `done`",
    );
}

#[test]
fn labels_name_an_enclosing_loop() {
    let dump = thir(
        "fn f(bool c) { outer: while c { inner: loop { if c { continue outer; } break outer; } } }",
    );
    assert!(dump.contains("outer: while c@b0 {"), "{dump}");
    assert!(dump.contains("inner: loop {"), "{dump}");
    assert!(dump.contains("continue outer;"), "{dump}");
    assert!(dump.contains("break outer;"), "{dump}");
    // Every loop form takes a label.
    assert_checks(
        "fn f(bool c, [2]u8 a) { \
           a1: loop { break a1; } a2: while c { break a2; } a3: until c { break a3; } \
           a4: do { break a4; } while c a5: do { continue a5; } until c \
           a6: for x in a { break a6; } a7: for u8 i in 0 to 3 { continue a7; } \
           a8: repeat 3 { break a8; } }",
    );
    // A label used by sibling loops is fine, and so is an unused one.
    assert_checks("fn f() { l: loop { break l; } l: loop { break; } }");
}

#[test]
fn labels_are_scoped_to_their_loop() {
    // Only the loops around a `break` are visible to it.
    assert_error(
        "fn f() { done: loop { break; } loop { break done; } }",
        "no enclosing loop is labeled `done`",
    );
    // A label names one loop among those around it.
    assert_error(
        "fn f() { l: loop { l: loop { break l; } } }",
        "an enclosing loop is already labeled `l`; give this loop another label",
    );
    assert_error(
        "fn f([2]u8 a) { l: for x in a { l: repeat 2 { } } }",
        "an enclosing loop is already labeled `l`; give this loop another label",
    );
    assert_error(
        "fn f() { l: loop { } break l; }",
        "`break` outside of a loop",
    );
}

#[test]
fn break_outside_loop_is_error() {
    let err = error("fn f()->i32 { break; return 0; }");
    assert!(
        matches!(err, SemanticError::BreakOutsideLoop { .. }),
        "unexpected error: {err}"
    );
}

#[test]
fn continue_outside_loop_is_error() {
    let err = error("fn f()->i32 { continue; return 0; }");
    assert!(
        matches!(err, SemanticError::ContinueOutsideLoop { .. }),
        "unexpected error: {err}"
    );
}

#[test]
fn conditional_loops_record_placement_and_polarity() {
    let dump = thir(
        "fn f(i32 n)->i32 { var i32 a = n; while a > 0 { a--; } until a == 5 { a++; } \
         do { a--; } until a < 0 return a; }",
    );
    assert!(dump.contains("while Gt(a@b1, 0_i32) {"), "{dump}");
    assert!(dump.contains("until Eq(a@b1, 5_i32) {"), "{dump}");
    assert!(dump.contains("} until Lt(a@b1, 0_i32)\n"), "{dump}");
}

// ── Dump format ───────────────────────────────────────────────────────────────

#[test]
fn thir_dump_snapshot() {
    let dump = thir("#[entry] fn main()->i32 { var i32 x = 0; while x < 10 { x++; } return x; }");
    let expected = "\
// THIR for `main` (fn0)
#[entry] fn main() -> i32 {
    let x@b0: i32 = 0_i32;
    while Lt(x@b0, 10_i32) {
        x@b0 Add= 1_i32;
    }
    return x@b0;
}
";
    assert_eq!(dump, expected);
}

#[test]
fn unless_runs_its_body_on_the_false_edge() {
    let dump = thir("fn f(bool c)->i32 { unless c { return 1; } return 0; }");
    assert!(
        dump.contains("    if c@b0 {\n    } else {\n        return 1_i32;\n    }"),
        "{dump}"
    );
}

#[test]
fn unless_requires_bool_condition() {
    let err = error("fn f()->i32 { unless 1 { return 1; } return 0; }");
    assert!(
        matches!(err, SemanticError::ConditionNotBool { .. }),
        "{err:?}"
    );
}

#[test]
fn zero_sized_integers_only_hold_zero() {
    thir("fn f()->i0 { let u0 a = 0; let i0 b = -0; return b; }");
    for src in ["fn f()->u0 { return 1; }", "fn f()->i0 { return -1; }"] {
        let err = error(src);
        assert!(
            matches!(err, SemanticError::LiteralOutOfRange { .. }),
            "{src}: {err:?}"
        );
    }
}

// ── Tuples ────────────────────────────────────────────────────────────────────

#[test]
fn tuple_literal_elements_take_their_expected_types() {
    let dump = thir("fn f()->i32 { let (u8, i64) p = (1, 2); return 0; }");
    assert!(
        dump.contains("let p@b0: (u8, i64) = (1_u8, 2_i64);"),
        "{dump}"
    );
    let dump = thir("fn f()->i32 { let u8 a, i16 b = 1, 2; return 0; }");
    assert!(dump.contains("let a@b0: u8 = 1_u8;"), "{dump}");
    assert!(dump.contains("let b@b1: i16 = 2_i16;"), "{dump}");
}

#[test]
fn tuple_literal_out_of_range_names_the_variable() {
    assert!(matches!(
        error("fn f()->i32 { let u8 a, u8 b = 1, 300; return 0; }"),
        SemanticError::ConstantOutOfRange { ref name, .. } if name == "b"
    ));
}

#[test]
fn destructuring_evaluates_every_value_before_declaring() {
    // The new `x` and `y` are initialized from the old `y` and `x`.
    let dump =
        thir("fn f()->i32 { let i32 x = 1; let i32 y = 2; let i32 x, i32 y = y, x; return x; }");
    assert!(dump.contains("let x@b2: i32 = y@b1;"), "{dump}");
    assert!(dump.contains("let y@b3: i32 = x@b0;"), "{dump}");
}

#[test]
fn destructuring_a_call_goes_through_a_temporary() {
    let dump = thir(
        "fn g()->(i32, (bool, u8)) { return 1, (true, 2); }\n\
         fn f()->i32 { let i32 a, (bool b, _) = g(); return a; }",
    );
    assert!(
        dump.contains("let _@b0: (i32, (bool, u8)) = g();"),
        "{dump}"
    );
    assert!(dump.contains("let a@b1: i32 = _@b0.0;"), "{dump}");
    assert!(dump.contains("let b@b2: bool = _@b0.1.0;"), "{dump}");
}

#[test]
fn parallel_assignment_evaluates_values_before_storing() {
    let dump = thir("fn f()->i32 { var i32 a = 1; var i32 b = 2; a, b = b, a; return a; }");
    let swap = [
        "let _@b2: i32 = b@b1;",
        "let _@b3: i32 = a@b0;",
        "a@b0 = _@b2;",
        "b@b1 = _@b3;",
    ];
    let mut rest = dump.as_str();
    for needle in swap {
        let at = rest
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} in {dump}"));
        rest = &rest[at + needle.len()..];
    }
}

#[test]
fn element_places_are_assignable() {
    let dump = thir("fn f()->i32 { var (i32, i32) t = (1, 2); t.0 += 5; t.1 = t.0; return t.1; }");
    assert!(dump.contains("t@b0.0 Add= 5_i32;"), "{dump}");
    assert!(dump.contains("t@b0.1 = t@b0.0;"), "{dump}");
}

#[test]
fn reference_elements_are_dereferenced_on_access() {
    let dump = thir("fn f(&i32 r)->i32 { let (&i32, i32) t = (@r, 1); return t.0; }");
    assert!(dump.contains("return (*t@b1.0);"), "{dump}");
}

#[test]
fn tuple_equality_type_checks() {
    let dump = thir("fn f((i32, bool) t)->bool { return t == (1, true); }");
    assert!(dump.contains("return Eq(t@b0, (1_i32, true));"), "{dump}");
    assert!(matches!(
        error("fn f((i32, bool) t)->bool { return t < t; }"),
        SemanticError::InvalidOperands { .. }
    ));
    assert!(matches!(
        error("fn f((i32, bool) t, (i64, bool) u)->bool { return t == u; }"),
        SemanticError::InvalidOperands { .. }
    ));
}

#[test]
fn bare_return_returns_the_named_results() {
    let dump = thir("fn f()->i32 q, i32 r { q = 1; r = 2; return; }");
    assert!(dump.contains("return (q@b0, r@b1);"), "{dump}");
    let dump = thir("fn f()->i32 r { r = 1; return; }");
    assert!(dump.contains("return r@b0;"), "{dump}");
    let dump = thir("fn f() { return; }");
    assert!(dump.contains("return ();"), "{dump}");
}

#[test]
fn unit_spellings_are_identical() {
    // No `->` and `-> ()` produce the same signature, and `return;`,
    // `return ();`, and falling off the end mean the same.
    let implicit = thir("fn f() { return; }");
    let explicit = thir("fn f() -> () { return (); }");
    assert_eq!(implicit, explicit);
    let program = check("fn f() {}\nfn g() -> () {}").expect("should type-check");
    assert_eq!(program.functions[DefId::new(0)].return_ty, Type::unit());
    assert_eq!(program.functions[DefId::new(1)].return_ty, Type::unit());
}

#[test]
fn bare_return_with_a_shadowed_result_is_error() {
    assert!(matches!(
        error("fn f()->i32 r { r = 1; if true { var i32 r = 2; return; } return; }"),
        SemanticError::ShadowedNamedResult { ref name, .. } if name == "r"
    ));
    // Once the shadowing variable is out of scope, `return;` is fine.
    thir("fn f()->i32 r { r = 1; if true { var i32 r = 2; } return; }");
}

#[test]
fn tuple_errors() {
    type Check = fn(&SemanticError) -> bool;
    let cases: &[(&str, Check)] = &[
        ("fn f()->i32 { return 1, 2; }", |e| {
            matches!(
                e,
                SemanticError::TupleArityMismatch {
                    expected: 1,
                    found: 2,
                    ..
                }
            )
        }),
        (
            "fn f()->i32 { let i32 a, i32 b = 1, 2, 3; return a; }",
            |e| {
                matches!(
                    e,
                    SemanticError::TupleArityMismatch {
                        expected: 2,
                        found: 3,
                        ..
                    }
                )
            },
        ),
        (
            "fn g()->(i32, i32) { return 1, 2; } fn f()->i32 { let i32 a, i32 b, i32 c = g(); return a; }",
            |e| {
                matches!(
                    e,
                    SemanticError::TupleArityMismatch {
                        expected: 3,
                        found: 2,
                        ..
                    }
                )
            },
        ),
        (
            "fn f()->i32 { let (i32, i32) t = (1, 2); return t.2; }",
            |e| matches!(e, SemanticError::TupleIndexOutOfRange { index: 2, .. }),
        ),
        ("fn f()->i32 { let i32 x = 1; return x.0; }", |e| {
            matches!(e, SemanticError::NotATuple { .. })
        }),
        ("fn f(*(i32, i32) p)->i32 { return p.0; }", |e| {
            matches!(e, SemanticError::NotATuple { .. })
        }),
        ("fn f()->i32 { return; }", |e| {
            matches!(e, SemanticError::BareReturnWithoutNamedResults { .. })
        }),
        (
            "fn f()->i32 { var i32 a = 1; a, a = 1, 2; return a; }",
            |e| matches!(e, SemanticError::DuplicateAssignTarget { .. }),
        ),
        (
            "fn f()->i32 { var (i32, i32) t = (1, 2); t, t.0 = (3, 4), 5; return 0; }",
            |e| matches!(e, SemanticError::DuplicateAssignTarget { .. }),
        ),
        (
            "fn f()->i32 { let i32 a, (bool a, _) = 1, (true, 2); return a; }",
            |e| matches!(e, SemanticError::DuplicatePatternBinding { .. }),
        ),
        ("fn f()->i32 { return _; }", |e| {
            matches!(e, SemanticError::WildcardAsValue { .. })
        }),
        ("fn f()->i32 { let i32 a, bool b = 1, 2; return a; }", |e| {
            matches!(e, SemanticError::TypeMismatch { .. })
        }),
    ];
    for (src, check) in cases {
        let found = error(src);
        assert!(check(&found), "{src}: unexpected error {found:?}");
    }
}

#[test]
fn pointer_to_tuple_needs_an_explicit_dereference() {
    thir("fn f(*mut (i32, i32) p)->i32 { (*p).1 = 3; return (*p).0; }");
}

/// A conditional of tuple literals takes its type from the other operand,
/// like a conditional of scalar literals does.
#[test]
fn conditional_tuple_literals_take_the_other_operands_type() {
    let dump = thir("fn f(bool c, (u8, u8) t)->bool { return t == ((1, 2) if c else (3, 4)); }");
    assert!(dump.contains("(1_u8, 2_u8)"), "{dump}");
    assert!(dump.contains("(3_u8, 4_u8)"), "{dump}");
}

/// `_` leaves its element unconstrained without losing the expected types
/// of the other elements, through conditionals.
#[test]
fn discarded_elements_keep_the_other_expectations() {
    for src in [
        "fn f(bool c) { let u8 a, _ = (1, true) if c else (2, false); }",
        "fn f(bool c) { var u8 a = 0; a, _ = (1, true) if c else (2, false); }",
        "fn f(bool c) { let (u8 a, _), _ = ((1, 2), 3) if c else ((4, 5), 6); }",
        "fn f(bool c, (u8, i64) t) { let u8 a, _ = t if c else (1, 2); }",
    ] {
        let dump = thir(src);
        assert!(dump.contains("1_u8"), "{src}:\n{dump}");
    }
}

// ── Casts ─────────────────────────────────────────────────────────────────────

#[test]
fn casts_classify_their_conversion() {
    for (from, to, kind) in [
        ("i32", "i64", "IntToInt"),
        ("bool", "u8", "BoolToInt"),
        ("u8", "usize", "IntToInt"),
        ("i64", "f32", "IntToFloat"),
        ("f64", "u16", "FloatToInt"),
        ("f64", "f16", "FloatToFloat"),
        ("f16", "bf16", "FloatToFloat"),
        ("*u8", "*u32", "PtrToPtr"),
        ("*u8", "usize", "PtrToInt"),
        ("usize", "*u8", "IntToPtr"),
    ] {
        let dump = thir(&format!("fn f({from} a)->{to} {{ return a as {to}; }}"));
        assert!(
            dump.contains(&format!("return (a@b0 as {to} [{kind}]);")),
            "{from} as {to}:\n{dump}"
        );
    }
}

#[test]
fn cast_to_the_same_type_is_the_operand() {
    let dump = thir("fn f(i32 a)->i32 { return a as i32; }");
    assert!(dump.contains("return a@b0;"), "{dump}");
}

#[test]
fn casts_without_a_conversion_are_errors() {
    for (from, to, note) in [
        ("bool", "f32", Some("`bool` only casts to integers")),
        ("bool", "i1", Some("does not hold both 0 and 1")),
        ("bool", "u0", Some("does not hold both 0 and 1")),
        ("u8", "bool", Some("compare, as in `x != 0`")),
        ("*u8", "u64", Some("cast through `usize`")),
        ("u64", "*u8", Some("cast through `usize`")),
        ("*u8", "isize", Some("cast through `usize`")),
        ("*u8", "f64", None),
        ("(i32, i32)", "i64", None),
        ("i32", "(i32,)", None),
    ] {
        let err = error(&format!("fn f({from} a) {{ var {to} b = a as {to}; }}"));
        match err {
            SemanticError::InvalidCast {
                note: found_note, ..
            } => match note {
                Some(note) => {
                    assert!(
                        found_note.is_some_and(|n| n.contains(note)),
                        "{from} as {to}"
                    )
                }
                None => assert_eq!(found_note, None, "{from} as {to}"),
            },
            other => panic!("{from} as {to}: expected InvalidCast, got {other:?}"),
        }
    }
}

/// The integer casts `as` allows are those that cannot fail: the others
/// name both functions that say what happens.
#[test]
fn integer_casts_must_always_fit() {
    for (from, to) in [
        ("u8", "u16"),
        ("u8", "i16"),
        ("u8", "i9"),
        ("i8", "i16"),
        ("i32", "isize"),
        ("u32", "usize"),
        ("u64", "usize"),
        ("usize", "u64"),
        ("usize", "i65"),
        ("u0", "u8"),
        ("bool", "u1"),
        ("bool", "i2"),
        ("bool", "usize"),
        ("bool", "i128"),
    ] {
        thir(&format!("fn f({from} a) -> {to} {{ return a as {to}; }}"));
    }
    for (from, to, truncate, width) in [
        ("i32", "u8", "u8.truncate(x)", 8),
        ("i64", "i32", "i32.truncate(x)", 32),
        ("u8", "i8", "i8.truncate(x)", 8),
        ("i32", "u32", "u32.truncate(x)", 32),
        ("usize", "i64", "i64.truncate(x)", 64),
        ("usize", "u10", "u10.truncate(x)", 10),
        // `truncate` never widens: the sign is extended first.
        ("i8", "u32", "u32.truncate(x as i32)", 32),
        ("i32", "usize", "usize.truncate(x as isize)", 64),
    ] {
        assert_error(
            &format!("fn f({from} a) -> {to} {{ return a as {to}; }}"),
            &format!(
                "`{from} as {to}` may not fit: use `{to}.checked(x)` to trap if it doesn't, or \
                 `{truncate}` to keep the low {width} bits"
            ),
        );
        // What the message says to write is accepted.
        let truncate = truncate.replace('x', "a");
        thir(&format!(
            "fn f({from} a) -> {to} {{ let {to} b = {to}.checked(a); return {truncate}; }}"
        ));
    }
}

#[test]
fn conversion_functions_are_calls_on_an_integer_type() {
    let dump = thir("fn f(i32 a) -> u10 { return u10.truncate(a); }");
    assert!(dump.contains("(a@b0 as u10 [Truncate])"), "{dump}");
    // Of its own type, the value itself.
    let dump = thir("fn f(u8 a) -> u8 { return u8.checked(u8.truncate(a)); }");
    assert!(dump.contains("return a@b0;"), "{dump}");
    // The argument is typed on its own: `i32` here, never `u8`.
    thir("fn f(i32 a) -> u8 { return u8.checked(a + 200); }");
    // An unsuffixed literal is the type's, at its edges.
    thir("fn f() -> i8 { return i8.truncate(-128); }");
    for (call, message) in [
        (
            "u8.truncate(300)",
            "literal 300 is out of range for type `u8`",
        ),
        (
            "u8.checked(300)",
            "literal 300 is out of range for type `u8`",
        ),
        (
            "u8.wrap(a)",
            "`u8` has no function `wrap`: it has `checked` and `truncate`",
        ),
        (
            "bool.checked(a)",
            "`bool` has no function `checked`: only integer types have functions, `checked` and \
             `truncate`",
        ),
        (
            "str.from_bytes(a)",
            "`str` has no function `from_bytes`: only integer types have functions, `checked` \
             and `truncate`",
        ),
        (
            "u8.checked()",
            "function `u8.checked` expects 1 argument(s), got 0",
        ),
        (
            "u8.truncate(a, a)",
            "function `u8.truncate` expects 1 argument(s), got 2",
        ),
        (
            "u8.checked(true)",
            "`u8.checked` converts integers, found `bool`",
        ),
        (
            "u8.checked(1.5)",
            "`u8.checked` converts integers, found `f64`",
        ),
        (
            "u64.truncate(a)",
            "`u64.truncate` would widen `i32`: use `u64.checked(x)` to trap if it doesn't fit",
        ),
        (
            "i64.truncate(a)",
            "`i64.truncate` would widen `i32`: use `x as i64`, which always fits",
        ),
    ] {
        assert_error(&format!("fn f(i32 a) {{ {call}; }}"), message);
    }
    assert!(
        error("fn f(i32 a) { u9000000.checked(a); }")
            .to_string()
            .contains("8388608"),
    );
}

/// Names of the program come first, as everywhere.
#[test]
fn a_variable_may_have_the_name_of_a_type() {
    thir(
        "struct S { i32 x; } impl S { fn checked(&self, i32 y) -> i32 { return y; } }\n\
         fn truncate(i32 x) -> i32 { return x; }\n\
         fn f() -> i32 { let S u8 = S(x = 1); return truncate(u8.checked(300)); }",
    );
}

/// `256` keeps its low bits, 0: the range has two elements, as the other.
#[test]
fn a_truncated_constant_is_not_its_operand() {
    thir(
        "fn f([4]u8 b) { var [4]u8 a = b; \
         a[u8.truncate(256 as i32) until 2] = b[0 until 2]; }",
    );
}

#[test]
fn references_cannot_be_cast_to() {
    assert_error(
        "fn f(i32 a) { let i32 x = 0; let &i32 r = a as &i32; }",
        "cannot cast `i32` to `&i32`: nothing casts to a reference",
    );
    // Not from a raw pointer either.
    assert_error(
        "fn f(*i32 p) { let &i32 r = p as &i32; }",
        "cannot cast `*i32` to `&i32`: nothing casts to a reference",
    );
    assert_error(
        "fn f(*mut i32 p) { let &mut i32 r = p as &mut i32; }",
        "cannot cast `*mut i32` to `&mut i32`: nothing casts to a reference",
    );
}

#[test]
fn references_cast_to_raw_pointers_to_their_target() {
    let dump = thir("fn f(&i32 r) -> *i32 { return r as *i32; }");
    assert!(dump.contains("return (r@b0 as *i32 [PtrToPtr]);"), "{dump}");
    let dump = thir("fn f(&mut i32 r) -> *mut i32 { return r as *mut i32; }");
    assert!(
        dump.contains("return (r@b0 as *mut i32 [PtrToPtr]);"),
        "{dump}"
    );
    // The first level that is the matching reference is cast: through a
    // reference to a reference, or that reference itself.
    let dump = thir("fn f(&&i32 r) -> *i32 { return r as *i32; }");
    assert!(
        dump.contains("return ((*r@b0) as *i32 [PtrToPtr]);"),
        "{dump}"
    );
    let dump = thir("fn f(&&i32 r) -> *(&i32) { return r as *(&i32); }");
    assert!(
        dump.contains("return (r@b0 as *&i32 [PtrToPtr]);"),
        "{dump}"
    );
    // A reference field, and a reference's target passed on as a pointer.
    assert_checks(
        "struct View { &u8 at; }\n\
         fn read(*u8 p) -> u8 { return *p; }\n\
         fn f(View v) -> u8 { return read(v.at as *u8); }",
    );
}

#[test]
fn references_cast_only_to_the_matching_raw_pointer() {
    assert_error(
        "fn f(&i32 r) { let *mut i32 p = r as *mut i32; }",
        "cannot cast `&i32` to `*mut i32`: a `&T` casts only to `*T`, and a `&mut T` only to `*mut T`",
    );
    assert_error(
        "fn f(&mut i32 r) { let *i32 p = r as *i32; }",
        "cannot cast `&mut i32` to `*i32`: a `&T` casts only to `*T`, and a `&mut T` only to `*mut T`",
    );
    assert_error(
        "fn f(&i32 r) { let *u8 p = r as *u8; }",
        "cannot cast `&i32` to `*u8`: a `&T` casts only to `*T`, and a `&mut T` only to `*mut T`",
    );
    // A reference to a pointer still casts what it refers to.
    assert_checks("fn f(&*i32 r) { let *u8 p = r as *u8; }");
}

#[test]
fn references_do_not_convert_to_raw_pointers_implicitly() {
    assert_error(
        "fn f(&i32 r) { let *i32 p = r; }",
        "type mismatch: expected `*i32`, found `&i32`",
    );
    assert_error(
        "fn g(*mut i32 p) {}\nfn f(&mut i32 r) { g(r); }",
        "type mismatch: expected `*mut i32`, found `&mut i32`",
    );
}

#[test]
fn untyped_literal_operand_takes_the_target_type() {
    let dump = thir("fn f()->u8 { return 5 as u8; }");
    assert!(dump.contains("return 5_u8;"), "{dump}");
    let dump = thir("fn f()->f32 { return 1.5 as f32; }");
    assert!(!dump.contains("FloatToFloat"), "{dump}");
}

#[test]
fn untyped_literal_operand_is_range_checked_against_the_target() {
    for src in [
        "fn f()->u8 { return 300 as u8; }",
        "fn f()->u32 { return -1 as u32; }",
    ] {
        assert!(
            matches!(error(src), SemanticError::LiteralOutOfRange { .. }),
            "{src}"
        );
    }
}

#[test]
fn literal_of_another_kind_keeps_its_default_type() {
    let dump = thir("fn f()->i32 { return 2.5 as i32; }");
    assert!(dump.contains("as i32 [FloatToInt]"), "{dump}");
    let dump = thir("fn f()->f32 { return 3 as f32; }");
    assert!(dump.contains("as f32 [IntToFloat]"), "{dump}");
}

// ── Structs ───────────────────────────────────────────────────────────────────

const RECT: &str = "struct Rect { f64 width; f64 height; }\n";

/// A source and what its type error must look like.
type ErrorCase = (&'static str, fn(&SemanticError) -> bool);

/// The error of `src` checked after the declaration of `Rect`.
fn rect_error(src: &str) -> SemanticError {
    error(&format!("{RECT}{src}"))
}

#[test]
fn struct_construction_any_field_order() {
    let dump = thir(&format!(
        "{RECT}fn f()->Rect {{ return Rect(height = 4.0, width = 3.0); }}"
    ));
    // Arguments stay in source order; each takes the type of its field.
    assert!(
        dump.contains("Rect(height = 4.0_f64, width = 3.0_f64)"),
        "{dump}"
    );
    assert!(dump.contains("-> Rect"), "{dump}");
    // No fields, no arguments.
    check("struct Empty {}\nfn f()->Empty { return Empty(); }").expect("should check");
}

#[test]
fn field_read_and_write() {
    let dump = thir(&format!(
        "{RECT}fn f(Rect q)->f64 {{ var Rect r = q; r.height = 2.0; r.width += 1.0; return r.height; }}"
    ));
    assert!(dump.contains("r@b1.1 = 2.0_f64"), "{dump}");
    assert!(dump.contains("return r@b1.1"), "{dump}");
    // A field of a value that is no place can be read, not written.
    check(&format!(
        "{RECT}fn g()->Rect {{ return Rect(width = 1.0, height = 2.0); }}\n\
         fn f()->f64 {{ return g().width; }}"
    ))
    .expect("should check");
}

#[test]
fn nested_field_places() {
    let src = "struct Point { i32 x; i32 y; }\n\
               struct Line { Point from; (Point, i32) end; }\n\
               fn f(Line a, (Point, bool) b)->i32 {\n\
                   var Line l = a; var (Point, bool) t = b;\n\
                   l.from.x = 1; l.end.0.y += 2; l.end.1++; t.0.x = 3;\n\
                   return l.from.x + l.end.0.y + t.0.x;\n\
               }";
    let dump = thir(src);
    assert!(dump.contains("l@b2.0.0 = 1_i32"), "{dump}");
    assert!(dump.contains("t@b3.0.0 = 3_i32"), "{dump}");
}

#[test]
fn overlapping_struct_targets_rejected() {
    for body in [
        "r, r.width = r, 1.0;",
        "r.width, r.width = 1.0, 2.0;",
        "r.width, r = 1.0, r;",
    ] {
        let error = rect_error(&format!("fn f(Rect r) {{ {body} }}"));
        assert!(
            matches!(error, SemanticError::DuplicateAssignTarget { .. }),
            "{body}: {error}"
        );
    }
    // The target is named as written, by field name and tuple index.
    let error = error("struct P { (i32, i32) pair; }\nfn f(P p) { p.pair.1, p.pair = 1, (2, 3); }");
    assert_eq!(
        error.to_string(),
        "`p.pair` is assigned more than once in this assignment"
    );
    let error = rect_error("fn f(Rect r) { r.width, r.width = 1.0, 2.0; }");
    assert_eq!(
        error.to_string(),
        "`r.width` is assigned more than once in this assignment"
    );
    // Distinct fields do not overlap.
    check(&format!(
        "{RECT}fn f(Rect q) {{ var Rect r = q; r.width, r.height = r.height, r.width; }}"
    ))
    .expect("should check");
}

#[test]
fn struct_equality() {
    check(&format!(
        "{RECT}fn f(Rect a, Rect b)->bool {{ return a == b and a != Rect(width = 1.0, height = 2.0); }}"
    ))
    .expect("should check");
    let error = rect_error("fn f(Rect a, Rect b)->bool { return a < b; }");
    assert!(
        error
            .to_string()
            .contains("structs only support `==` and `!=`"),
        "{error}"
    );
    // Same fields, different structs: different types.
    let error = self::error(
        "struct A { i32 x; }\nstruct B { i32 x; }\nfn f(A a, B b)->bool { return a == b; }",
    );
    assert!(
        matches!(error, SemanticError::InvalidOperands { .. }),
        "{error}"
    );
    let error = rect_error("fn f(Rect a)->u8 { return a as u8; }");
    assert!(
        matches!(error, SemanticError::InvalidCast { .. }),
        "{error}"
    );
}

#[test]
fn struct_through_reference_auto_derefs() {
    let dump = thir(&format!(
        "{RECT}fn f(&mut Rect r)->f64 {{ r.width = 2.0; return r.width; }}"
    ));
    assert!(dump.contains("(*r@b0).0 = 2.0_f64"), "{dump}");
}

#[test]
fn field_on_pointer_is_rejected() {
    let error = rect_error("fn f(*Rect p)->f64 { return p.width; }");
    assert!(
        matches!(&error, SemanticError::NoSuchMember { name, found, .. }
            if name == "width" && found == "*Rect"),
        "{error}"
    );
    assert_eq!(error.to_string(), "`*Rect` has no member `width`");
    check(&format!(
        "{RECT}fn f(*Rect p)->f64 {{ return (*p).width; }}"
    ))
    .expect("should check");
}

#[test]
fn member_errors() {
    let error = rect_error("fn f(Rect r)->f64 { return r.depth; }");
    assert!(
        matches!(&error, SemanticError::NoSuchMember { name, found, .. }
            if name == "depth" && found == "Rect"),
        "{error}"
    );
    let error = rect_error("fn f(i32 x)->i32 { return x.width; }");
    assert!(
        matches!(error, SemanticError::NoSuchMember { .. }),
        "{error}"
    );
    // A tuple index on a struct, and a name on a tuple.
    let error = rect_error("fn f(Rect r)->f64 { return r.0; }");
    assert!(matches!(error, SemanticError::NotATuple { .. }), "{error}");
    let error = rect_error("fn f((i32, i32) t)->i32 { return t.width; }");
    assert!(
        matches!(error, SemanticError::NoSuchMember { .. }),
        "{error}"
    );
}

#[test]
fn construction_errors() {
    let cases: [ErrorCase; 8] = [
        (
            "return Rect(width = 1.0);",
            |e| matches!(e, SemanticError::MissingField { name, .. } if name == "height"),
        ),
        (
            "return Rect();",
            |e| matches!(e, SemanticError::MissingField { name, .. } if name == "width"),
        ),
        (
            "return Rect(width = 1.0, height = 2.0, depth = 3.0);",
            |e| matches!(e, SemanticError::UnknownField { name, .. } if name == "depth"),
        ),
        (
            "return Rect(width = 1.0, width = 2.0, height = 3.0);",
            |e| matches!(e, SemanticError::DuplicateFieldInit { name, .. } if name == "width"),
        ),
        ("return Rect(1.0, 2.0);", |e| {
            matches!(e, SemanticError::PositionalStructArgs { .. })
        }),
        ("return Rect(width = true, height = 2.0);", |e| {
            matches!(e, SemanticError::TypeMismatch { .. })
        }),
        (
            "return g(x = 1);",
            |e| matches!(e, SemanticError::NamedArgsOnFunction { name, .. } if name == "g"),
        ),
        (
            "return Nope(x = 1);",
            |e| matches!(e, SemanticError::UndefinedFunction { name, .. } if name == "Nope"),
        ),
    ];
    for (body, expected) in cases {
        let error = rect_error(&format!("fn g(i32 x)->Rect {{ {body} }}"));
        assert!(expected(&error), "{body}: {error:?}");
    }
    assert_eq!(
        rect_error("fn f()->Rect { return Rect(1.0, 2.0); }").to_string(),
        "`Rect` is a struct: name its fields, as in `Rect(field = value)`"
    );
}

#[test]
fn struct_declaration_errors() {
    let cases: [ErrorCase; 7] = [
        (
            "struct A {}\nstruct A {}",
            |e| matches!(e, SemanticError::DuplicateStruct { name, .. } if name == "A"),
        ),
        (
            "struct A {}\nfn A() {}",
            |e| matches!(e, SemanticError::NameConflict { name, .. } if name == "A"),
        ),
        (
            "fn A() {}\nstruct A {}",
            |e| matches!(e, SemanticError::NameConflict { name, .. } if name == "A"),
        ),
        (
            "struct i32 {}",
            |e| matches!(e, SemanticError::BuiltinTypeName { name, .. } if name == "i32"),
        ),
        (
            "struct bool {}",
            |e| matches!(e, SemanticError::BuiltinTypeName { name, .. } if name == "bool"),
        ),
        (
            "struct A { i32 x; bool x; }",
            |e| matches!(e, SemanticError::DuplicateMember { name, .. } if name == "x"),
        ),
        (
            "struct A { Missing m; }",
            |e| matches!(e, SemanticError::UnknownType { name, .. } if name == "Missing"),
        ),
    ];
    for (src, expected) in cases {
        let error = error(src);
        assert!(expected(&error), "{src}: {error:?}");
    }
}

#[test]
fn unknown_type_is_a_semantic_error() {
    let src = "fn f() { let foo x = 1; }";
    let error = self::error(src);
    assert_eq!(error.to_string(), "unknown type `foo`");
    let span = error.span().expect("span");
    assert_eq!(&src[span.start..span.end], "foo");
    for src in [
        "fn f(Missing m) {}",
        "fn f() -> *Missing { return @0x0; }",
        "fn f(i32 x) -> i32 { return x as Missing; }",
        "fn f((i32, Missing) t) {}",
        "fn f() { let i32 a, Missing b = 1, 2; }",
    ] {
        let error = self::error(src);
        assert!(
            matches!(&error, SemanticError::UnknownType { name, .. } if name == "Missing"),
            "{src}: {error:?}"
        );
    }
}

#[test]
fn mutually_recursive_structs_rejected() {
    for src in [
        "struct A { A a; }",
        "struct A { B b; }\nstruct B { A a; }",
        "struct A { (i32, B) t; }\nstruct B { i32 x; A a; }",
    ] {
        let error = self::error(src);
        assert!(
            matches!(error, SemanticError::RecursiveStruct { .. }),
            "{src}: {error:?}"
        );
    }
    assert_eq!(
        error("struct A { A a; }").to_string(),
        "struct `A` contains itself; use a pointer `*A` to refer to another `A`"
    );
}

#[test]
fn struct_via_pointer_may_be_recursive() {
    check(
        "struct Node { i32 value; *Node next; }\n\
         struct A { *B b; }\nstruct B { *A a; (i32, *B) t; }\n\
         fn f(*Node n)->i32 { return (*(*n).next).value; }",
    )
    .expect("should check");
}

#[test]
fn structs_may_be_declared_in_any_order() {
    check(
        "fn f(Outer o)->i32 { return o.inner.x; }\n\
         struct Outer { Inner inner; }\n\
         struct Inner { i32 x; }",
    )
    .expect("should check");
}

#[test]
fn local_named_like_struct_wins() {
    // `Rect` here is the parameter, a tuple, not the struct.
    let dump = thir(&format!(
        "{RECT}fn f((i32, i32) Rect)->i32 {{ return Rect.0; }}"
    ));
    assert!(dump.contains("return Rect@b0.0"), "{dump}");
}

#[test]
fn identifiers_starting_with_i_or_u_name_structs() {
    check(
        "struct user { i32 id; }\nstruct item { user owner; }\nstruct u { i32 index; }\n\
         struct index { u inner; }\n\
         fn f(item item, index i, u8 u)->i32 { let user user = item.owner; return user.id + i.inner.index; }",
    )
    .expect("should check");
    // Built-in integer names are still `i` or `u` followed by digits only.
    assert_eq!("i32".parse::<Type>().ok(), Some(Type::Int(32)));
    assert!("i3x".parse::<Type>().is_err() && "u".parse::<Type>().is_err());
}

#[test]
fn zero_sized_fields_and_empty_struct_equality() {
    check(
        "struct Empty {}\nstruct Unit { () nothing; u0 zero; Empty e; }\n\
         fn f(Unit a, Empty x, Empty y)->bool {\n\
             let Unit b = Unit(nothing = (), zero = 0, e = Empty());\n\
             return a == b and x == y;\n\
         }",
    )
    .expect("should check");
}

// ── Methods ───────────────────────────────────────────────────────────────────

const RECT_IMPL: &str = "struct Rect { f64 width; f64 height; }\n\
    impl Rect {\n\
        fn scaled(self, f64 k) -> Rect { return Rect(width = self.width * k, height = self.height * k); }\n\
        fn scale(&mut self, f64 k) { self.width *= k; self.height *= k; }\n\
        fn unit() -> Rect { return Rect(width = 1.0, height = 1.0); }\n\
    }\n";

fn method_error(src: &str) -> SemanticError {
    error(&format!("{RECT_IMPL}{src}"))
}

#[test]
fn method_desugars_to_call_with_receiver() {
    let dump = thir(&format!(
        "{RECT_IMPL}fn f(Rect q, &mut Rect s) -> Rect {{ var Rect r = q; r.scale(2.0); s.scale(3.0); return r.scaled(4.0); }}"
    ));
    // The methods are functions named after their struct.
    assert!(
        dump.contains("fn Rect.scaled(self@b0: Rect, k@b1: f64) -> Rect"),
        "{dump}"
    );
    assert!(
        dump.contains("fn Rect.scale(self@b0: &mut Rect, k@b1: f64)"),
        "{dump}"
    );
    assert!(dump.contains("(*self@b0).0"), "{dump}");
    // `&mut self` takes the address of the receiver; `self` takes its value.
    assert!(dump.contains("Rect.scale(&mut r@b2, 2.0_f64)"), "{dump}");
    assert!(dump.contains("Rect.scale(&mut (*s@b1), 3.0_f64)"), "{dump}");
    assert!(dump.contains("return Rect.scaled(r@b2, 4.0_f64)"), "{dump}");
}

#[test]
fn associated_function_call() {
    let dump = thir(&format!(
        "{RECT_IMPL}fn f() -> f64 {{ return Rect.unit().scaled(2.0).width; }}"
    ));
    assert!(
        dump.contains("return Rect.scaled(Rect.unit(), 2.0_f64).0"),
        "{dump}"
    );
    // A `&self` method works on a value that is no place.
    check(&format!(
        "{RECT_IMPL}impl Rect {{ fn wide(&self) -> bool {{ return self.width > 1.0; }} }}\n\
         fn f() -> bool {{ return Rect.unit().wide(); }}"
    ))
    .expect("should check");
}

#[test]
fn methods_and_free_functions_have_separate_names() {
    check(&format!(
        "{RECT_IMPL}fn scale(f64 k) -> f64 {{ return k; }}\n\
         fn f(Rect q) -> f64 {{ var Rect r = q; r.scale(scale(2.0)); return r.width; }}"
    ))
    .expect("should check");
    // A method is not in scope as a function, nor a function as a method.
    let error = method_error("fn f() { scaled(2.0); }");
    assert!(
        matches!(error, SemanticError::UndefinedFunction { .. }),
        "{error}"
    );
}

#[test]
fn several_impl_blocks_share_one_namespace() {
    check(
        "impl A { fn one(self) -> i32 { return self.two(); } }\n\
         struct A { i32 x; }\n\
         impl A { fn two(self) -> i32 { return self.x; } }",
    )
    .expect("should check");
    let cases: [ErrorCase; 3] = [
        // An associated function and a method of one name overload each
        // other, but not with the same parameters after the receiver.
        (
            "struct A {}\nimpl A { fn f() {} }\nimpl A { fn f(self) {} }",
            |e| matches!(e, SemanticError::DuplicateOverload { name, .. } if name == "A.f"),
        ),
        (
            "struct A { i32 x; }\nimpl A { fn x(self) {} }",
            |e| matches!(e, SemanticError::DuplicateMember { name, .. } if name == "x"),
        ),
        (
            "impl Missing { fn f() {} }",
            |e| matches!(e, SemanticError::UnknownImplTarget { name, .. } if name == "Missing"),
        ),
    ];
    for (src, expected) in cases {
        let error = error(src);
        assert!(expected(&error), "{src}: {error:?}");
    }
    let error = error("impl i32 { fn f() {} }");
    assert!(
        matches!(error, SemanticError::UnknownImplTarget { .. }),
        "{error}"
    );
}

#[test]
fn method_call_errors() {
    let cases: [ErrorCase; 11] = [
        (
            "fn f() { Rect.scale(2.0); }",
            |e| matches!(e, SemanticError::MethodNeedsReceiver { name, .. } if name == "scale"),
        ),
        (
            "fn f(Rect r) { r.unit(); }",
            |e| matches!(e, SemanticError::NotAMethod { name, .. } if name == "unit"),
        ),
        (
            "fn f(Rect r) { r.width(); }",
            |e| matches!(e, SemanticError::NotAMethod { name, .. } if name == "width"),
        ),
        (
            "fn f(Rect r) { r.nope(); }",
            |e| matches!(e, SemanticError::NoSuchMember { name, .. } if name == "nope"),
        ),
        (
            "fn f() { Rect.nope(); }",
            |e| matches!(e, SemanticError::NoSuchMember { name, .. } if name == "nope"),
        ),
        (
            "fn f(i32 x) { x.scale(2.0); }",
            |e| matches!(e, SemanticError::NoSuchMember { name, found, .. } if name == "scale" && found == "i32"),
        ),
        (
            "fn f(*Rect p) { p.scale(2.0); }",
            |e| matches!(e, SemanticError::NoSuchMember { found, .. } if found == "*Rect"),
        ),
        ("fn f(&mut Rect r) { r.scale(); }", |e| {
            matches!(
                e,
                SemanticError::ArgumentCountMismatch {
                    expected: 1,
                    got: 0,
                    ..
                }
            )
        }),
        ("fn f(&mut Rect r) { r.scale(true); }", |e| {
            matches!(e, SemanticError::TypeMismatch { .. })
        }),
        (
            "fn f(Rect r) -> f64 { return r.scale; }",
            |e| matches!(e, SemanticError::MethodNotCalled { name, .. } if name == "scale"),
        ),
        (
            "fn f() { Missing.unit(); }",
            |e| matches!(e, SemanticError::UndefinedVariable { name, .. } if name == "Missing"),
        ),
    ];
    for (body, expected) in cases {
        let error = method_error(body);
        assert!(expected(&error), "{body}: {error:?}");
    }
    assert_eq!(
        method_error("fn f() { Rect.scale(2.0); }").to_string(),
        "`scale` is used on a value of type `Rect`, not on `Rect` itself"
    );
    check(&format!(
        "{RECT_IMPL}fn f(*mut Rect p) {{ (*p).scale(2.0); }}"
    ))
    .expect("should check");
}

#[test]
fn self_outside_a_method_is_rejected() {
    for src in [
        "fn f() -> i32 { return self.x; }",
        "struct A { i32 x; }\nimpl A { fn f() -> i32 { return self.x; } }",
        "fn f() { self.go(); }",
    ] {
        let error = error(src);
        assert!(
            matches!(error, SemanticError::SelfOutsideMethod { .. }),
            "{src}: {error:?}"
        );
    }
    assert_eq!(
        error("fn f() { self.go(); }").to_string(),
        "`self` is only available in a method"
    );
}

#[test]
fn local_named_like_struct_hides_associated_functions() {
    // `Rect` is the parameter here, so `Rect.unit()` is a method call on it.
    let error = method_error("fn f(Rect Rect) { Rect.unit(); }");
    assert!(matches!(error, SemanticError::NotAMethod { .. }), "{error}");
}

#[test]
fn former_reserved_struct_names_are_allowed() {
    check("struct _xe {}\nstruct llvm {}").expect("backend prefixes are no longer reserved");
}

// ── Properties ────────────────────────────────────────────────────────────────

const SHAPE: &str = "struct Size { f64 w; f64 h; }\n\
    struct Shape { Size size; }\n\
    impl Shape {\n\
        f64 area { return self.size.w * self.size.h; }\n\
        Size doubled { return Size(w = self.size.w * 2.0, h = self.size.h * 2.0); }\n\
        f64 twice { return self.area * 2.0; }\n\
        fn unit() -> Shape { return Shape(size = Size(w = 1.0, h = 1.0)); }\n\
    }\n";

fn shape_error(src: &str) -> SemanticError {
    error(&format!("{SHAPE}{src}"))
}

#[test]
fn property_read_desugars_to_getter_call() {
    let dump = thir(&format!(
        "{SHAPE}fn f(Shape s, &Shape r) -> f64 {{ return s.area + r.area + Shape.unit().area; }}"
    ));
    // A getter is a function taking a reference to the value.
    assert!(
        dump.contains("fn Shape.area.get(self@b0: &Shape) -> f64"),
        "{dump}"
    );
    assert!(dump.contains("Shape.area.get(&s@b0)"), "{dump}");
    assert!(dump.contains("Shape.area.get(&(*r@b1))"), "{dump}");
    assert!(dump.contains("Shape.area.get(&Shape.unit())"), "{dump}");
    // A property reads other properties, of `self` and of its results.
    assert!(
        dump.contains("Mul(Shape.area.get(&(*self@b0)), 2.0_f64)"),
        "{dump}"
    );
    check(&format!(
        "{SHAPE}fn f(Shape s) -> f64 {{ return s.doubled.w + s.twice; }}"
    ))
    .expect("should check");
}

#[test]
fn property_is_not_assignable() {
    for body in [
        "s.area = 1.0;",
        "s.area += 1.0;",
        "s.area++;",
        "let *f64 p = @s.area;",
        "s.area, s.size.w = 1.0, 2.0;",
    ] {
        let error = shape_error(&format!("fn f(Shape s) {{ {body} }}"));
        assert!(
            matches!(&error, SemanticError::PropertyNotAssignable { name, .. } if name == "area"),
            "{body}: {error:?}"
        );
    }
    // Nor is a field of the value a property computes: it names the property.
    let error = shape_error("fn f(Shape s) { s.doubled.w = 1.0; }");
    assert!(
        matches!(&error, SemanticError::PropertyNotAssignable { name, .. } if name == "doubled"),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "`doubled` is a computed property of `Shape`: it cannot be assigned or have its address taken"
    );
    // A stored field next to it still is.
    check(&format!(
        "{SHAPE}fn f(Shape t) {{ var Shape s = t; s.size.w = s.area; }}"
    ))
    .expect("should check");
}

#[test]
fn property_is_read_without_parentheses() {
    let error = shape_error("fn f(Shape s) -> f64 { return s.area(); }");
    assert!(
        matches!(&error, SemanticError::PropertyCalled { name, .. } if name == "area"),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "`area` is a property of `Shape`: read it without parentheses, as `.area`"
    );
    let error = shape_error("fn f() -> f64 { return Shape.area; }");
    assert!(
        matches!(error, SemanticError::MethodNeedsReceiver { .. }),
        "{error:?}"
    );
    let error = shape_error("fn f(*Shape p) -> f64 { return p.area; }");
    assert!(
        matches!(error, SemanticError::NoSuchMember { .. }),
        "{error:?}"
    );
}

#[test]
fn property_shares_the_member_namespace() {
    let cases: [ErrorCase; 4] = [
        (
            "struct A { i32 x; }\nimpl A { i32 x { return 1; } }",
            |e| matches!(e, SemanticError::DuplicateMember { name, .. } if name == "x"),
        ),
        (
            "struct A {}\nimpl A { i32 x { return 1; } fn x(self) {} }",
            |e| matches!(e, SemanticError::DuplicateMember { name, .. } if name == "x"),
        ),
        (
            "struct A {}\nimpl A { Missing x { return 1; } }",
            |e| matches!(e, SemanticError::UnknownType { name, .. } if name == "Missing"),
        ),
        ("struct A {}\nimpl A { i32 x { return true; } }", |e| {
            matches!(
                e,
                SemanticError::TypeMismatch { .. } | SemanticError::ReturnTypeMismatch { .. }
            )
        }),
    ];
    for (src, expected) in cases {
        let error = error(src);
        assert!(expected(&error), "{src}: {error:?}");
    }
}

#[test]
fn overlapping_targets_are_found_through_a_reference() {
    // A `&T` variable denotes what it refers to, so its elements have
    // known paths, as in a `&self` method.
    for src in [
        "struct A { i32 x; i32 w; }\nimpl A { fn f(&mut self) { self.x, self.x = 1, 2; } }",
        "struct A { i32 x; }\nstruct B { A a; }\n\
         impl B { fn f(&mut self) { self.a.x, self.a = 1, A(x = 5); } }",
        "fn f(&(i32, i32) t) { t.0, t.0 = 1, 2; }",
        "fn f(&(i32, i32) t) { t, t.1 = (1, 2), 3; }",
    ] {
        let error = error(src);
        assert!(
            matches!(error, SemanticError::DuplicateAssignTarget { .. }),
            "{src}: {error:?}"
        );
    }
    assert_eq!(
        error("struct A { i32 x; }\nimpl A { fn f(&mut self) { self.x, self.x = 1, 2; } }")
            .to_string(),
        "`self.x` is assigned more than once in this assignment"
    );
    // Distinct fields, and places behind an explicit pointer, still pass.
    check(
        "struct A { i32 x; i32 w; }\nimpl A { fn f(&mut self) { self.x, self.w = self.w, self.x; } }\n\
         fn g(*mut A p, *mut A q) { (*p).x, (*q).x = 1, 2; }",
    )
    .expect("should check");
}

#[test]
fn former_backend_prefixes_are_valid_struct_names() {
    check("struct _xe {}\nstruct llvm {}\nstruct A { i32 llvm; }\nimpl A { fn trap() {} }")
        .expect("should check");
    check("fn llvm() {}\nstruct A { i32 llvm; }\nimpl A { fn trap() {} }")
        .expect("function and member names remain valid");
}

#[test]
fn shared_let_names_have_the_first_type() {
    let dump = thir("fn f()->i64 { let i64 a, b = 1, 2; return a + b; }");
    assert!(dump.contains("let a@b0: i64 = 1_i64"), "{dump}");
    assert!(dump.contains("let b@b1: i64 = 2_i64"), "{dump}");
    // A value of another type is a mismatch, as with a spelled-out type.
    let error = error("fn f() { let i32 a, b = 1, true; }");
    assert!(
        matches!(error, SemanticError::TypeMismatch { .. }),
        "{error}"
    );
}

// ── `repeat` and `for` ────────────────────────────────────────────────────────

#[test]
fn repeat_count_rules() {
    assert!(check("fn f(i32 n) { repeat n { } repeat 3 { } }").is_ok());
    assert!(matches!(
        error("fn f() { repeat true { } }"),
        SemanticError::NonIntegerRepeatCount { .. }
    ));
    assert!(matches!(
        error("fn f() { repeat -1 { } }"),
        SemanticError::NegativeRepeatCount { .. }
    ));
}

/// Whether `src` fails to type-check.
fn error_is_some(src: &str) -> bool {
    check(src).is_err()
}

#[test]
fn for_range_types() {
    // The loop variable takes the type of the typed bound.
    assert!(check("fn f(u8 n) { for i in 0 until n { let u8 a = i; } }").is_ok());
    assert!(check("fn f(u8 n) { for i in n to 9 { let u8 a = i; } }").is_ok());
    assert!(check("fn f() { for i16 i in 0 to 9 { let i16 a = i; } }").is_ok());
    assert!(check("fn f() { for u8 _ in 0 to 9 { } }").is_ok());
    assert!(matches!(
        error("fn f() { for i in 0 to 9 { } }"),
        SemanticError::RangeTypeUnknown { .. }
    ));
    assert!(matches!(
        error("fn f(bool b) { for i in b to b { } }"),
        SemanticError::NonIntegerRange { .. }
    ));
    assert!(matches!(
        error("fn f() { for f64 i in 0 to 9 { } }"),
        SemanticError::NonIntegerRange { .. }
    ));
    assert!(matches!(
        error("fn f() { for u8 i in 0 to 9 by 0 { } }"),
        SemanticError::ZeroRangeStep { .. }
    ));
    // Bounds of two different types.
    assert!(error_is_some("fn f(u8 a, i32 b) { for i in a to b { } }"));
    // A literal bound that does not fit the loop type.
    assert!(error_is_some("fn f() { for u8 i in 0 to 300 { } }"));
}

#[test]
fn a_step_must_agree_with_two_literal_bounds() {
    // Two literal bounds give the direction; a `by` against it is a
    // mistaken sign, reported at the step.
    for (src, message, at) in [
        (
            "fn f() { for u8 i in 10 to 0 by 2 { } }",
            "this range runs down, but its step is positive: write `by -2`",
            "2 {",
        ),
        (
            "fn f() { for i8 i in 0 until 10 by -3 { } }",
            "this range runs up, but its step is negative: write `by 3`",
            "-3",
        ),
    ] {
        let found = error(src);
        assert_eq!(found.to_string(), message, "{src}");
        let span = found.span().expect("the error has a span");
        let start = src.find(at).expect("the step is in the source");
        let len = at.trim_end_matches(" {").len();
        assert_eq!((span.start, span.end), (start, start + len), "{src}");
    }
    // A step that agrees, equal bounds, or bounds out of sight: `by` decides.
    for src in [
        "fn f() { for u8 i in 10 to 0 by -2 { } }",
        "fn f() { for u8 i in 0 to 10 by 2 { } }",
        "fn f() { for u8 i in 3 to 3 by -1 { } }",
        "fn f(u8 n) { for u8 i in n to 0 by 2 { } }",
        "fn f(u8 n) { for u8 i in 0 to n by -2 { } }",
    ] {
        assert!(!error_is_some(src), "{src}");
    }
}

#[test]
fn for_loop_names_are_read_only() {
    for stmt in ["i = 1;", "i += 1;", "i++;", "i, a = 1, 2;"] {
        let src = format!("fn f() {{ let u8 a = 0; for u8 i in 0 to 9 {{ {stmt} }} }}");
        assert!(
            matches!(
                error(&src),
                SemanticError::NotWritable {
                    root: WriteRoot::LoopVariable { .. },
                    ..
                }
            ),
            "{stmt}"
        );
    }
}

#[test]
fn for_scoping() {
    // Not visible after the loop, nor in its own bounds.
    assert!(error_is_some(
        "fn f() { for u8 i in 0 to 9 { } let u8 a = i; }"
    ));
    assert!(error_is_some("fn f() { for u8 i in 0 to i { } }"));
    assert!(check("fn f(u8 i) { for j in 0 until i { for j in 0 until j { } } }").is_ok());
    // A bound may read an outer variable the loop variable then shadows.
    assert!(check("fn f(u8 i) { for i in 0 until i { } }").is_ok());
}

#[test]
fn for_step_must_fit() {
    assert!(matches!(
        error("fn f() { for u8 i in 0 to 9 by 300 { } }"),
        SemanticError::LiteralOutOfRange { .. }
    ));
    assert!(check("fn f(i32 a, i32 b) { for i in a to b by -7 { } }").is_ok());
}

#[test]
fn for_array_rules() {
    assert!(check("fn f([4]u8 a) { for x in a { let u8 b = x; } }").is_ok());
    assert!(check("fn f([4]u8 a) { for u8 x in a { } for _ in a { } }").is_ok());
    assert!(check("fn f([2][3]u8 g) { for row in g { for x in row { let u8 b = x; } } }").is_ok());
    assert!(check("fn f(&[4]u8 a) { for x in a { let u8 b = x; } }").is_ok());
    assert!(matches!(
        error("fn f([4]u8 a) { for i32 x in a { } }"),
        SemanticError::LoopVariableType { .. }
    ));
    assert!(matches!(
        error("fn f(u8 a) { for x in a { } }"),
        SemanticError::NotIterable { .. }
    ));
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a { x = 1; } }"),
        SemanticError::NotWritable {
            root: WriteRoot::ElementCopy { .. },
            ..
        }
    ));
    assert!(matches!(
        error("fn f([2][3]u8 g) { for row in g { row[0] = 1; } }"),
        SemanticError::NotWritable {
            root: WriteRoot::ElementCopy { .. },
            ..
        }
    ));
    // The array itself stays assignable while it is walked.
    assert!(check("fn f([4]u8 b) { var [4]u8 a = b; for x in a { a[0] = x; } }").is_ok());
}

#[test]
fn for_clause_rules() {
    assert!(check("fn f([4]u8 a) { for x in a with i { let usize j = i; } }").is_ok());
    assert!(
        check("fn f([4]u8 a) { for x in a with u8 i where x > i with k { let usize j = k; } }")
            .is_ok()
    );
    assert!(check("fn f() { for u8 x in 0 to 9 where x % 2 == 0 with n { } }").is_ok());
    assert!(check("fn f([0]u8 a) { for x in a with i where i > 0 { } }").is_ok());
    // A `where` sees the names before it, not those after.
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a where k > 0 with k { } }"),
        SemanticError::UndefinedVariable { .. }
    ));
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a where x { } }"),
        SemanticError::ConditionNotBool { .. }
    ));
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a with bool i { } }"),
        SemanticError::NonIntegerCounter { .. }
    ));
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a with i { i += 1; } }"),
        SemanticError::NotWritable {
            root: WriteRoot::LoopVariable { .. },
            ..
        }
    ));
    // Counters are not visible after the loop.
    assert!(error_is_some(
        "fn f([4]u8 a) { for x in a with i { } let usize j = i; }"
    ));
}

#[test]
fn negative_step_may_be_the_signed_minimum() {
    // `-128` fits `i8`, although its magnitude does not.
    assert!(check("fn f() { for i8 i in 127 to -128 by -128 { } }").is_ok());
    // Going up, or in an unsigned type, the magnitude must fit.
    assert!(matches!(
        error("fn f() { for i8 i in -128 to 127 by 128 { } }"),
        SemanticError::LiteralOutOfRange { .. }
    ));
    assert!(matches!(
        error("fn f() { for u8 i in 255 to 0 by -256 { } }"),
        SemanticError::LiteralOutOfRange { .. }
    ));
}

#[test]
fn with_counters_count_one_past_their_type() {
    // The hidden counter holds one more than the largest value handed out.
    // From 64 bits up an unsigned counter counts in its own type, which
    // would need 2^64 elements to run out.
    for (clause, hidden) in [
        ("with i0 n", "0_u1"),
        ("with u0 n", "0_u1"),
        ("with i8 n", "0_u9"),
        ("with u32 n", "0_u33"),
        ("with isize n", "0_u64"),
        ("with i128 n", "0_u128"),
        ("with n", "0_usize"),
        ("with u64 n", "0_u64"),
    ] {
        let dump = thir(&format!("fn f([3]u8 a) {{ for x in a {clause} {{ }} }}"));
        assert!(
            dump.contains(hidden),
            "{clause}: expected {hidden} in\n{dump}"
        );
    }
}

#[test]
fn for_while_rules() {
    assert!(check("fn f([4]u8 a) { for x in a while x != 0 { } }").is_ok());
    assert!(
        check("fn f([4]u8 a) { for x in a with i while i < 2 with k { let usize j = k; } }")
            .is_ok()
    );
    assert!(check("fn f([0]u8 a) { for x in a while x > 0 { } }").is_ok());
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a while x { } }"),
        SemanticError::ConditionNotBool { .. }
    ));
    // A `while` sees the names before it, not those after.
    assert!(matches!(
        error("fn f([4]u8 a) { for x in a while k < 2 with k { } }"),
        SemanticError::UndefinedVariable { .. }
    ));
    // The loop it stops is the `for`, whatever surrounds it.
    assert!(
        check("fn f() -> u8 { loop { for u8 i in 0 to 9 while i < 3 { } break; } return 0; }")
            .is_ok()
    );
}

// ── Power ─────────────────────────────────────────────────────────────────────

#[test]
fn power_literal_exponent_is_u32_and_result_has_the_base_type() {
    let dump = thir("fn f(i32 x)->i32 { return x ** 2; }");
    assert!(dump.contains("Pow(x@b0, 2_u32)"), "{dump}");
    let dump = thir("fn f(u8 b, u64 e)->u8 { var u8 x = b; x **= e; return x; }");
    assert!(dump.contains("Pow"), "{dump}");
    let dump = thir("fn f()->i16 { return 2 ** 10; }");
    assert!(dump.contains("Pow(2_i16, 10_u32)"), "{dump}");
}

#[track_caller]
fn assert_power_error(src: &str, expected: &str) {
    let err = error(src);
    let SemanticError::InvalidOperands { detail, .. } = &err else {
        panic!("{src}: expected invalid operands, got {err}");
    };
    assert!(detail.contains(expected), "{src}: {detail}");
}

#[test]
fn power_rejects_invalid_operands() {
    for src in [
        "fn f(i32 x, i32 e)->i32 { return x ** e; }",
        "fn f(i32 x, i32 e)->i32 { return x ** -e; }",
        "fn f(i32 b, i32 e)->i32 { var i32 x = b; x **= e; return x; }",
    ] {
        assert_power_error(src, "exponent must be an unsigned integer, got `i32`");
    }
    assert_power_error(
        "fn f(u32 a, *u32 p)->u32 { return a**p; }",
        "did you mean `a * *p`",
    );
    assert_power_error(
        "fn f(f64 x)->f64 { return x ** 2; }",
        "base must be an integer",
    );
    assert_power_error(
        "fn f(bool b, u32 e)->bool { return b ** e; }",
        "base must be an integer",
    );
}

#[test]
fn power_rejects_a_negative_literal_exponent() {
    assert!(check("fn f(i32 x)->i32 { return x ** -1; }").is_err());
}

/// The result has the base's type, not the exponent's.
#[test]
fn power_result_type_mismatch_is_an_error() {
    assert!(check("fn f(u8 x, u32 e)->u32 { return x ** e; }").is_err());
}

// ── Writability ───────────────────────────────────────────────────────────────

/// Asserts that `src` fails to type-check with exactly `message`.
#[track_caller]
fn assert_error(src: &str, message: &str) {
    assert_eq!(error(src).to_string(), message, "{src}");
}

/// Asserts that `src` type-checks.
#[track_caller]
fn assert_checks(src: &str) {
    if let Err(error) = check(src) {
        panic!("{src}: {error}");
    }
}

#[test]
fn let_bindings_cannot_change() {
    for body in ["x = 2;", "x += 2;", "x++;", "x--;"] {
        assert_error(
            &format!("fn f() {{ let i32 x = 1; {body} }}"),
            "`x` is `let`; declare it with `var` to change it",
        );
        assert_checks(&format!("fn f() {{ var i32 x = 1; {body} }}"));
    }
}

#[test]
fn fields_and_elements_follow_their_holder() {
    for body in ["r.width = 2.0;", "r.width += 1.0;"] {
        assert_error(
            &format!("{RECT}fn f() {{ let Rect r = Rect(width = 1.0, height = 1.0); {body} }}"),
            "`r` is `let`; declare it with `var` to change it",
        );
        assert_checks(&format!(
            "{RECT}fn f() {{ var Rect r = Rect(width = 1.0, height = 1.0); {body} }}"
        ));
    }
    // Nested paths, tuple fields and array elements.
    for (decl, write) in [
        ("((i32, i32), bool) t = ((1, 2), true)", "t.0.1 = 5"),
        ("[2][2]u8 t = [[1, 2], [3, 4]]", "t[1][0] = 5"),
        ("[2]u8 t = [1, 2]", "t[0, 1] = 5"),
    ] {
        assert_error(
            &format!("fn f() {{ let {decl}; {write}; }}"),
            "`t` is `let`; declare it with `var` to change it",
        );
        assert_checks(&format!("fn f() {{ var {decl}; {write}; }}"));
    }
}

#[test]
fn parameters_and_loop_variables_cannot_change() {
    assert_error(
        "fn f(i32 n) { n = 1; }",
        "`n` is a parameter; copy it into a `var` to change it",
    );
    assert_error(
        "fn f(i32 n) { n += 1; }",
        "`n` is a parameter; copy it into a `var` to change it",
    );
    assert_checks("fn f(i32 n) { var i32 m = n; m += 1; }");
    assert_error(
        "fn f([3]u8 a) { for x in a { x = 1; } }",
        "`x` is a copy of the element; to change the elements, loop with `&mut u8 x`",
    );
    assert_error(
        "fn f() { for i32 x in 0 to 3 { x = 1; } }",
        "cannot assign to loop variable `x`",
    );
    assert_error(
        "fn f([3]u8 a) { for x in a with i { i = 1; } }",
        "cannot assign to loop variable `i`",
    );
    assert_error(
        "fn f() { for u8 i in 0 to 3 { i++; } }",
        "cannot assign to loop variable `i`",
    );
    // Named results can change.
    assert_checks("fn f() -> i32 r { r = 1; r += 1; return; }");
}

#[test]
fn parallel_assignment_needs_every_target_writable() {
    assert_error(
        "fn f() { var i32 a = 1; let i32 b = 2; a, b = b, a; }",
        "`b` is `let`; declare it with `var` to change it",
    );
    assert_checks("fn f() { var i32 a = 1; var i32 b = 2; a, b = b, a; }");
}

#[test]
fn writes_through_read_only_indirections_are_rejected() {
    assert_error(
        "fn f(&i32 r) { r = 1; }",
        "cannot write through `&i32`: `r` is read-only; make it `&mut i32`",
    );
    assert_error(
        "fn f(*i32 p) { *p = 1; }",
        "cannot write through `*i32`: `p` is read-only; make it `*mut i32`",
    );
    assert_error(
        &format!("{RECT}fn f(&Rect r) {{ r.width += 1.0; }}"),
        "cannot write through `&Rect`: `r` is read-only; make it `&mut Rect`",
    );
    assert_checks("fn f(&mut i32 r) { r = 1; r += 1; }");
    assert_checks("fn f(*mut i32 p) { *p = 1; *p += 1; }");
    assert_checks(&format!("{RECT}fn f(&mut Rect r) {{ r.width += 1.0; }}"));
    // A read-only pointer to a mutable pointer: the inner one can be written through.
    assert_checks("fn f(**mut i32 pp) { **pp = 1; }");
    assert_error(
        "fn f(**mut i32 pp, *mut i32 q) { *pp = q; }",
        "cannot write through `**mut i32`: `pp` is read-only; make it `*mut *mut i32`",
    );
}

#[test]
fn mutable_addresses_need_writable_places() {
    assert_error(
        "fn f() { let i32 y = 1; let &mut i32 r = @y; }",
        "`y` is `let`; declare it with `var` to change it through a reference",
    );
    assert_error(
        "fn f() { let i32 y = 1; let *mut i32 p = @y; }",
        "`y` is `let`; declare it with `var` to change it through a reference",
    );
    assert_checks("fn f() { var i32 y = 1; let &mut i32 r = @y; r = 2; }");
    assert_checks("fn f() { let i32 y = 1; let &i32 r = @y; let *i32 p = @y; }");
    let grow = format!("{RECT}fn grow(&mut Rect r) {{ r.width *= 2.0; }}\n");
    assert_error(
        &format!("{grow}fn f() {{ let Rect b = Rect(width = 1.0, height = 1.0); grow(@b); }}"),
        "`b` is `let`; declare it with `var` to change it through a reference",
    );
    assert_checks(&format!(
        "{grow}fn f() {{ var Rect b = Rect(width = 1.0, height = 1.0); grow(@b); }}"
    ));
}

#[test]
fn address_of_needs_a_destination_type() {
    assert_error(
        "fn f() { let i32 x = 1; let u64 n = @x as u64; }",
        "cannot tell what `@` makes here: give its destination a type, such as `&T`, \
         `&mut T`, `*T` or `*mut T`",
    );
}

#[test]
fn mutable_indirections_convert_to_read_only_ones() {
    assert_checks("fn g(&i32 r) {} fn f(&mut i32 r) { g(r); let &i32 s = r; }");
    assert_checks("fn g(*i32 p) {} fn f(*mut i32 p) { g(p); let *i32 q = p; }");
    assert_error(
        "fn g(&mut i32 r) {} fn f(&i32 r) { g(r); }",
        "type mismatch: expected `&mut i32`, found `&i32`",
    );
    assert_error(
        "fn f(*i32 p) { let *mut i32 q = p; }",
        "type mismatch: expected `*mut i32`, found `*i32`",
    );
}

#[test]
fn references_reseat_at_their_own_type() {
    // Level 0 reseats and needs a `var`; the value level writes through.
    assert_checks(
        "fn f() { var i32 a = 1; var i32 b = 2; var &i32 r = @a; let &i32 s = @b; r = s; }",
    );
    assert_error(
        "fn f() { var i32 a = 1; var i32 b = 2; let &mut i32 r = @a; let &mut i32 s = @b; r = s; }",
        "`r` is `let`; declare it with `var` to change it",
    );
    assert_checks("fn f() { var i32 a = 1; let &mut i32 r = @a; r = 5; r += 1; }");
    assert_error(
        "fn f() { var i32 a = 1; var &i32 r = @a; r = 5; }",
        "cannot write through `&i32`: `r` is read-only; make it `&mut i32`",
    );
    // `@b` takes the reference's own level: reseat.
    assert_checks("fn f() { var i32 a = 1; let i32 b = 2; var &i32 r = @a; r = @b; }");
    // No level of `r` is a `bool`.
    assert!(matches!(
        error("fn f() { var i32 a = 1; var &i32 r = @a; r = true; }"),
        SemanticError::TypeMismatch { .. }
    ));
}

#[test]
fn address_of_a_reference_variable_is_a_reference_to_it() {
    let dump =
        thir("fn f() { var i32 a = 1; let &i32 r = @a; let &&i32 rr = @r; let i32 v = rr; }");
    assert!(dump.contains("let rr@b2: &&i32 = &r@b1;"), "{dump}");
}

#[test]
fn explicit_dereference_is_for_pointers() {
    assert_error(
        "fn f(&i32 r) -> i32 { return *r; }",
        "`r` is a reference and dereferences automatically; remove the `*`",
    );
}

#[test]
fn receivers_follow_the_method_kind() {
    let calls = format!(
        "{RECT_IMPL}impl Rect {{ fn area(&self) -> f64 {{ return self.width * self.height; }} }}\n"
    );
    assert_error(
        &format!("{calls}fn f() {{ let Rect r = Rect.unit(); r.scale(2.0); }}"),
        "`scale` takes `&mut self`, but `r` is `let`; declare it with `var`",
    );
    assert_checks(&format!(
        "{calls}fn f() {{ var Rect r = Rect.unit(); r.scale(2.0); }}"
    ));
    assert_error(
        &format!("{calls}fn f() {{ Rect.unit().scale(2.0); }}"),
        "`scale` takes `&mut self`; calling it on a temporary would lose the change",
    );
    assert_error(
        &format!("{calls}fn f(&Rect r) {{ r.scale(2.0); }}"),
        "`scale` takes `&mut self`, but `r` is a read-only `&Rect`; make it `&mut Rect`",
    );
    // A `&self` method works on all of them.
    assert_checks(&format!(
        "{calls}fn f(&Rect s) -> f64 {{ let Rect r = Rect.unit(); \
         return r.area() + Rect.unit().area() + s.area(); }}"
    ));
}

#[test]
fn read_only_self_cannot_be_written() {
    assert_error(
        &format!("{RECT}impl Rect {{ fn widen(&self) {{ self.width = 2.0; }} }}"),
        "cannot write `self.width`: `widen` takes `&self`; take `&mut self` to change it",
    );
    assert_checks(&format!(
        "{RECT}impl Rect {{ fn widen(&mut self) {{ self.width = 2.0; }} }}"
    ));
    // A by-value `self` is a `let` parameter.
    assert_error(
        &format!("{RECT}impl Rect {{ fn widen(self) {{ self.width = 2.0; }} }}"),
        "`self` is a parameter; copy it into a `var` to change it",
    );
}

// `for &mut u8 x in a` was refused here until reference loop variables;
// see `tests/loops_and_last.rs`.

#[test]
fn deferred_declarations_are_assigned_later() {
    assert_checks("fn f() -> i32 { let i32 x; x = 1; return x; }");
    assert_checks("fn f() -> i32 { let i32 a, b; a, b = 1, 2; return a + b; }");
    assert_checks("fn f() -> i32 { let i32 a, bool b; a = 1; b = true; return a; }");
    assert_checks("fn f() -> i32 { var i32 x; x = 1; x = 2; return x; }");
    // Only `=` initializes a deferred `let`.
    assert_error(
        "fn f() { let i32 x; x += 1; }",
        "`x` is `let`; declare it with `var` to change it",
    );
}

#[test]
fn reference_fields_reseat_with_their_holder() {
    let cursor = "struct C { &i32 cur; }\n";
    assert_error(
        &format!(
            "{cursor}fn f() {{ let i32 a = 1; let i32 b = 2; let C c = C(cur = @a); c.cur = @b; }}"
        ),
        "`c` is `let`; declare it with `var` to change it",
    );
    assert_checks(&format!(
        "{cursor}fn f() {{ let i32 a = 1; let i32 b = 2; var C c = C(cur = @a); c.cur = @b; }}"
    ));
}

#[test]
fn reference_fields_write_through_with_their_type() {
    assert_checks(
        "struct M { &mut i32 r; }\n\
         fn f() { var i32 a = 1; let M m = M(r = @a); m.r = 5; m.r += 1; }",
    );
    assert_error(
        "struct R { &i32 r; }\nfn f() { var i32 a = 1; var R m = R(r = @a); m.r = 5; }",
        "cannot write through `&i32`: `m.r` is read-only; make it `&mut i32`",
    );
}

#[test]
fn reference_fields_are_set_at_construction() {
    assert_error(
        "struct C { &i32 cur; i32 n; }\nfn f() { let C c = C(n = 1); }",
        "missing field `cur` in `C(..)`",
    );
    assert_checks("struct C { &i32 cur; i32 n; }\nfn f(&i32 p) { let C c = C(n = 1, cur = p); }");
}

#[test]
fn views_follow_the_reference_rules_through_structs() {
    // Comparing views would be ambiguous between values and identities.
    assert_error(
        "struct C { &i32 cur; }\nfn f(C a, C b) -> bool { return a == b; }",
        "invalid operands for `Eq`: structs containing references cannot be compared: `C`",
    );
}

// ── Review follow-ups ─────────────────────────────────────────────────────────

#[test]
fn multi_index_assignment_checks_the_level_it_writes() {
    // Writing through `&mut` elements changes what they point to, not the
    // array, which may then be `let` or a parameter.
    assert_checks(
        "fn f() { var i32 a = 1; var i32 b = 2; let [2]&mut i32 refs = [@a, @b]; \
         refs[0, 1] = 5; }",
    );
    assert_checks("fn f([2]&mut i32 a) { a[0, 1] = 7; }");
    // Replacing the elements themselves still needs a writable array.
    assert_error(
        "fn f() { let [2]u8 a = [1, 2]; a[0, 1] = 3; }",
        "`a` is `let`; declare it with `var` to change it",
    );
    assert_error(
        "fn f(&i32 p, &i32 q) { let [2]&i32 refs = [p, p]; refs[0, 1] = q; }",
        "`refs` is `let`; declare it with `var` to change it",
    );
    // So does writing through read-only elements.
    assert_error(
        "fn f(&i32 p) { var [2]&i32 refs = [p, p]; refs[0, 1] = 3; }",
        "cannot write through `&i32`: `refs[0]` is read-only; make it `&mut i32`",
    );
}

#[test]
fn conditional_branches_and_tuple_elements_convert_to_shared() {
    assert_checks("fn f(bool c, &mut i32 a, &i32 b) -> &i32 { return a if c else b; }");
    assert_checks("fn f(&mut i32 p) -> (&i32,) { return (p,); }");
    assert_checks("fn f(bool c, *mut i32 a, *i32 b) -> *i32 { return a if c else b; }");
    // Never the other way.
    assert_error(
        "fn f(bool c, &i32 a, &mut i32 b) -> &mut i32 { return a if c else b; }",
        "type mismatch: expected `&i32`, found `&mut i32`",
    );
    assert_error(
        "fn f(&i32 p) -> (&mut i32,) { return (p,); }",
        "type mismatch: expected `(&mut i32,)`, found `(&i32,)`",
    );
}

#[test]
fn conditionals_are_assigned_at_the_level_of_their_branches() {
    let dump = thir(
        "fn f(bool c, &i32 a, &i32 b) { var i32 v = 0; var &i32 r = @v; \
         r = a if c else b; v = a if c else b; r = @v if c else @v; }",
    );
    // Reference branches reseat `r`; read as values, they assign `v`.
    assert!(
        dump.contains("r@b4 = (if c@b0 { a@b1 } else { b@b2 });"),
        "{dump}"
    );
    assert!(
        dump.contains("v@b3 = (if c@b0 { (*a@b1) } else { (*b@b2) });"),
        "{dump}"
    );
    assert!(
        dump.contains("r@b4 = (if c@b0 { &v@b3 } else { &v@b3 });"),
        "{dump}"
    );
    // A literal conditional writes the value at the end of the references.
    let dump = thir("fn f(bool c, &mut i32 r) { r = 1 if c else 2; }");
    assert!(dump.contains("(*r@b1) = (if c@b0"), "{dump}");
}

/// `+%` is typed as `+` is, on integers only.
#[test]
fn wrapping_operators_are_typed_as_plain_ones() {
    for ty in ["u8", "i8", "u10", "usize", "i128"] {
        let dump = thir(&format!(
            "fn f({ty} a) -> {ty} {{ var {ty} b = 1 +% a *% 2; b -%= 3; return b; }}"
        ));
        assert!(dump.contains("AddWrapping(1_"), "{dump}");
        assert!(dump.contains("MulWrapping(a@b0, 2_"), "{dump}");
    }
    // Literals take the type of the context.
    thir("fn f() -> u8 { return 200 +% 100; }");
    assert_error(
        "fn f(u8 a, i8 b) -> u8 { return a +% b; }",
        &error("fn f(u8 a, i8 b) -> u8 { return a + b; }")
            .to_string()
            .replace("Add", "AddWrapping"),
    );
    for src in [
        "fn f(f32 a) -> f32 { return a +% a; }",
        "fn f(bool a) -> bool { return a *% a; }",
        "fn f(f64 a) { var f64 b = a; b -%= a; }",
    ] {
        let message = error(src).to_string();
        assert!(message.contains("integer operands required"), "{message}");
    }
}

/// Each product of integers wider than 4096 bits gets a warning.
#[test]
fn wide_products_get_a_warning() {
    let warnings = |src: &str| -> Vec<(String, String)> {
        let tokens = lex(src).expect("lexing should succeed");
        let ast = Parser::new(&tokens).parse_program().expect("parses");
        let tree = xenonc::frontend::modules::ModuleTree::single(ast);
        let checked = xenonc::middle::typecheck::check_modules(&tree, &[], &TargetSpec::host());
        let warnings = checked.expect("checks").warnings;
        warnings
            .into_iter()
            .map(|warning| {
                assert_eq!(warning.code, "wide-multiplication");
                let at = src[warning.span.start..warning.span.end].to_owned();
                (warning.message, at)
            })
            .collect()
    };
    let expected = |op: &str, at: &str| {
        let message = format!("compiling `{op}` on `u4097` can take minutes");
        (message, at.to_owned())
    };
    assert_eq!(
        warnings(
            "fn f(u4097 a) -> u4097 { var u4097 r = a * a + a; r *= a; r *%= a ** 2; return r; }"
        ),
        [
            expected("*", "a * a"),
            expected("*", "r *= a;"),
            expected("*%", "r *%= a ** 2;"),
            expected("**", "a ** 2"),
        ]
    );
    assert_eq!(
        warnings(
            "fn f(u4096 a, u8388608 b) -> u4096 { let u8388608 c = b + b - b / b; return a * a; }"
        ),
        []
    );
}
