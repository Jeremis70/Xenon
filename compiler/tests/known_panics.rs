//! Tests for MIR constant evaluation and the known-panics pass.

use num_bigint::BigInt;
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::index::{Idx, IndexVec};
use xenonc::middle::mir::analysis::{analyze_program, check_known_panics};
use xenonc::middle::mir::{
    AssertKind, BinOp, CastKind, Constant, EvalResult, Local, LocalDecl, Operand, Rvalue, UnOp,
    build_mir, eval_rvalue,
};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::source::Span;
use xenonc::types::{StructTable, Type};

const TARGET: TargetSpec = TargetSpec::new(64);

#[test]
fn arrays_report_propagated_and_computed_out_of_bounds_indices() {
    for index in ["let i32 i = 2;", "let i32 i = 1 + 1;", "let i32 i = -1;"] {
        assert_eq!(
            known_panics(&format!(
                "fn f()->u8 {{ let [2]u8 a = [1, 2]; {index} return a[i]; }}"
            )),
            vec![AssertKind::BoundsCheck]
        );
    }
    assert_eq!(
        known_panics("fn f(i32 i)->u8 { let [0]u8 a = []; return a[i]; }"),
        vec![AssertKind::BoundsCheck]
    );
    assert!(known_panics(
        "fn f()->u8 { let [2]u8 a = [1, 2]; if false { let i32 i = 2; return a[i]; } return a[0]; }"
    ).is_empty());
}

/// The right side of `and` and `or` may not run: a panic in it is only
/// known when the left side lets it run.
#[test]
fn a_right_side_never_reached_reports_nothing() {
    for (condition, reached) in [
        ("false and 1 / z == 1", false),
        ("true or 1 / z == 1", false),
        ("z != 0 and 1 / z == 1", false),
        ("z == 0 or 1 / z == 1", false),
        ("true and 1 / z == 1", true),
        ("false or 1 / z == 1", true),
        ("false xor 1 / z == 1", true),
        ("1 / z == 1 and false", true),
        ("false and (true or false) and 1 / z == 1", false),
    ] {
        for use_of in ["let bool b = CONDITION;", "if CONDITION { }"] {
            let stmt = use_of.replace("CONDITION", condition);
            let found = known_panics(&format!("fn f() {{ let i32 z = 0; {stmt} }}"));
            let expected = if reached {
                vec![AssertKind::DivisionByZero]
            } else {
                vec![]
            };
            assert_eq!(found, expected, "{stmt}");
        }
    }
}

#[test]
fn ranges_report_constant_bounds_outside_the_array() {
    for range in ["2 until 5", "4 to 4", "1 to 4", "3 until 2"] {
        let src = format!(
            "fn f()->u8 {{ let [4]u8 a = [1, 2, 3, 4]; let usize i = 0; \
             let []u8 s = @a[{range} as usize + i]; return 0; }}"
        );
        assert_eq!(known_panics(&src), vec![AssertKind::RangeCheck], "{src}");
    }
    for range in ["0 until 4", "4 until 4", "1 to 3", "2 to last"] {
        let src = format!(
            "fn f()->u8 {{ let [4]u8 a = [1, 2, 3, 4]; let []u8 s = @a[{range}]; return 0; }}"
        );
        assert!(known_panics(&src).is_empty(), "{src}");
    }
}

#[test]
fn range_places_report_constant_bounds_and_lengths() {
    // Down, the bounds are checked as the mirror of up.
    for range in ["4 to 0", "5 until 0", "last to 5", "4 to 0 by -5"] {
        let src = format!(
            "fn f()->u8 {{ var [4]u8 a = [1, 2, 3, 4]; for u8 x in a[{range}] {{ }} return 0; }}"
        );
        assert_eq!(known_panics(&src), vec![AssertKind::RangeCheck], "{src}");
    }
    for range in [
        "3 to 0",
        "3 until 0",
        "last to 4",
        "3 until 3 by -1",
        "last to 0 by -3",
        "3 to 0 by -5",
    ] {
        let src = format!(
            "fn f()->u8 {{ var [4]u8 a = [1, 2, 3, 4]; for u8 x in a[{range}] {{ }} return 0; }}"
        );
        assert!(known_panics(&src).is_empty(), "{src}");
    }
}

#[test]
fn cuts_of_a_known_literal_inside_a_character_are_known() {
    // `é` is the bytes 1 and 2 of `héllo`.
    for (range, known) in [
        ("0 until 2", true),
        ("2 to last", true),
        ("1 to 1", true),
        ("0 until 1", false),
        ("1 to 2", false),
        ("3 to last", false),
        ("6 until 6", false),
    ] {
        let src = format!(
            "fn f() -> usize {{ let str s = \"h\\u{{e9}}llo\"; let str t = @s[{range}]; return t.length; }}"
        );
        let expected = if known {
            vec![AssertKind::CharBoundary]
        } else {
            Vec::new()
        };
        assert_eq!(known_panics(&src), expected, "{range}");
    }
}

// ---------------------------------------------------------------------------
// Constant evaluation
// ---------------------------------------------------------------------------

fn int(value: i64, ty: Type) -> Operand {
    Operand::constant(Constant::int(value, ty))
}

fn eval(rvalue: Rvalue) -> EvalResult {
    let decls: IndexVec<Local, LocalDecl> = IndexVec::new();
    let value_of = |operand: &Operand| match operand {
        Operand::Constant(constant) => Some((**constant).clone()),
        Operand::Copy(_) => None,
    };
    eval_rvalue(&rvalue, &decls, &StructTable::default(), &TARGET, value_of)
        .expect("rvalue should type")
}

fn value(value: i64, ty: Type) -> EvalResult {
    EvalResult::Value(Constant::int(value, ty))
}

fn binary(op: BinOp, lhs: i64, rhs: i64, ty: Type) -> EvalResult {
    eval(Rvalue::binary(op, int(lhs, ty.clone()), int(rhs, ty)))
}

#[test]
fn arithmetic_is_checked_against_the_type() {
    assert_eq!(
        binary(BinOp::Add, 200, 55, Type::UInt(8)),
        value(255, Type::UInt(8))
    );
    assert_eq!(
        binary(BinOp::Add, 200, 56, Type::UInt(8)),
        EvalResult::Trap(AssertKind::Overflow(BinOp::Add))
    );
    assert_eq!(
        binary(BinOp::Sub, 0, 1, Type::UInt(32)),
        EvalResult::Trap(AssertKind::Overflow(BinOp::Sub))
    );
    assert_eq!(
        binary(BinOp::Mul, 64, 2, Type::Int(8)),
        EvalResult::Trap(AssertKind::Overflow(BinOp::Mul))
    );
    assert_eq!(
        binary(BinOp::Mul, -64, 2, Type::Int(8)),
        value(-128, Type::Int(8))
    );
}

#[test]
fn division_truncates_and_traps() {
    assert_eq!(
        binary(BinOp::Div, -7, 2, Type::Int(32)),
        value(-3, Type::Int(32))
    );
    assert_eq!(
        binary(BinOp::Rem, -7, 2, Type::Int(32)),
        value(-1, Type::Int(32))
    );
    assert_eq!(
        binary(BinOp::Div, 1, 0, Type::Int(32)),
        EvalResult::Trap(AssertKind::DivisionByZero)
    );
    assert_eq!(
        binary(BinOp::Rem, 1, 0, Type::UInt(32)),
        EvalResult::Trap(AssertKind::RemainderByZero)
    );
    assert_eq!(
        binary(BinOp::Div, -128, -1, Type::Int(8)),
        EvalResult::Trap(AssertKind::SignedDivisionOverflow)
    );
    assert_eq!(
        binary(BinOp::Rem, -128, -1, Type::Int(8)),
        EvalResult::Trap(AssertKind::SignedRemainderOverflow)
    );
}

/// A known zero divisor traps whatever the dividend holds.
#[test]
fn zero_divisor_traps_with_unknown_dividend() {
    let unknown = Operand::Copy(Local::new(0).into());
    let decls: IndexVec<Local, LocalDecl> =
        IndexVec::from_raw(vec![LocalDecl::temp(Type::Int(32), Span::ZERO)]);
    let rvalue = Rvalue::binary(BinOp::Div, unknown, int(0, Type::Int(32)));
    let value_of = |operand: &Operand| match operand {
        Operand::Constant(constant) => Some((**constant).clone()),
        Operand::Copy(_) => None,
    };
    assert_eq!(
        eval_rvalue(&rvalue, &decls, &StructTable::default(), &TARGET, value_of)
            .expect("rvalue should type"),
        EvalResult::Trap(AssertKind::DivisionByZero)
    );
}

#[test]
fn shifts_follow_the_bit_width() {
    assert_eq!(
        binary(BinOp::Shl, 1, 7, Type::UInt(8)),
        value(128, Type::UInt(8))
    );
    assert_eq!(
        binary(BinOp::Shl, 3, 7, Type::UInt(8)),
        value(128, Type::UInt(8))
    );
    assert_eq!(
        binary(BinOp::Shl, 1, 7, Type::Int(8)),
        value(-128, Type::Int(8))
    );
    assert_eq!(
        binary(BinOp::Shr, -128, 7, Type::Int(8)),
        value(-1, Type::Int(8))
    );
    assert_eq!(
        binary(BinOp::Shr, 128, 7, Type::UInt(8)),
        value(1, Type::UInt(8))
    );
    for (lhs, amount, ty) in [
        (1, 8, Type::UInt(8)),
        (1, -1, Type::Int(8)),
        (1, 64, Type::Int(64)),
        (0, 0, Type::UInt(0)),
        (0, 0, Type::Int(0)),
    ] {
        assert_eq!(
            binary(BinOp::Shl, lhs, amount, ty),
            EvalResult::Trap(AssertKind::ShiftOutOfRange)
        );
    }
}

#[test]
fn unary_operations_follow_the_bit_width() {
    let not = |operand: i64, ty: Type| eval(Rvalue::UnaryOp(UnOp::Not, int(operand, ty)));
    assert_eq!(not(0, Type::UInt(8)), value(255, Type::UInt(8)));
    assert_eq!(not(0, Type::Int(8)), value(-1, Type::Int(8)));
    assert_eq!(not(0, Type::UInt(0)), value(0, Type::UInt(0)));
    assert_eq!(not(0, Type::Int(0)), value(0, Type::Int(0)));
    assert_eq!(
        eval(Rvalue::UnaryOp(UnOp::Neg, int(-128, Type::Int(8)))),
        EvalResult::Trap(AssertKind::Overflow(BinOp::Sub))
    );
    assert_eq!(
        eval(Rvalue::UnaryOp(UnOp::Neg, int(0, Type::Int(0)))),
        value(0, Type::Int(0))
    );
}

#[test]
fn comparisons_and_overflow_checks() {
    assert_eq!(
        binary(BinOp::Lt, -1, 0, Type::Int(8)),
        EvalResult::Value(Constant::bool(true))
    );
    assert_eq!(
        eval(Rvalue::overflows(
            BinOp::Add,
            int(255, Type::UInt(8)),
            int(1, Type::UInt(8))
        )),
        EvalResult::Value(Constant::bool(true))
    );
}

/// Casts are exact or trap: they never wrap.
#[test]
fn integer_casts_are_exact_or_trap() {
    let cast = |operand: i64, from: Type, to: Type| {
        eval(Rvalue::Cast(CastKind::IntToInt, int(operand, from), to))
    };
    let lossy = EvalResult::Trap(AssertKind::LossyCast);
    assert_eq!(cast(-1, Type::Int(32), Type::UInt(8)), lossy);
    assert_eq!(cast(255, Type::UInt(8), Type::Int(8)), lossy);
    assert_eq!(cast(300, Type::Int(32), Type::UInt(8)), lossy);
    assert_eq!(
        cast(255, Type::Int(32), Type::UInt(8)),
        value(255, Type::UInt(8))
    );
    assert_eq!(
        cast(-128, Type::Int(32), Type::Int(8)),
        value(-128, Type::Int(8))
    );
    assert_eq!(
        cast(0, Type::Int(32), Type::UInt(0)),
        value(0, Type::UInt(0))
    );
    assert_eq!(cast(1, Type::Int(32), Type::UInt(0)), lossy);
    assert_eq!(
        eval(Rvalue::CastLoses(
            CastKind::IntToInt,
            int(256, Type::Int(32)),
            Type::UInt(8)
        )),
        EvalResult::Value(Constant::bool(true))
    );
    assert_eq!(
        eval(Rvalue::CastLoses(
            CastKind::IntToInt,
            Operand::constant(Constant::int(BigInt::from(255), Type::UInt(8))),
            Type::Int(16)
        )),
        EvalResult::Value(Constant::bool(false))
    );
}

#[test]
fn float_casts_are_exact_or_trap() {
    let float = |value, ty| Operand::constant(Constant::float(value, ty));
    let lossy = EvalResult::Trap(AssertKind::LossyCast);
    let to_int = |value: f64| {
        eval(Rvalue::Cast(
            CastKind::FloatToInt,
            float(value, Type::Float64),
            Type::Int(32),
        ))
    };
    assert_eq!(to_int(2.0), value(2, Type::Int(32)));
    assert_eq!(to_int(-2147483648.0), value(-2147483648, Type::Int(32)));
    assert_eq!(to_int(2.5), lossy);
    assert_eq!(to_int(2147483648.0), lossy);
    assert_eq!(to_int(f64::NAN), lossy);
    assert_eq!(to_int(f64::INFINITY), lossy);

    let to_float = |operand: i64, to: Type| {
        eval(Rvalue::Cast(
            CastKind::IntToFloat,
            int(operand, Type::Int(64)),
            to,
        ))
    };
    // 2^24 + 1 needs 25 significand bits; `f32` has 24.
    assert_eq!(to_float(16_777_217, Type::Float32), lossy);
    assert_eq!(
        to_float(16_777_216, Type::Float32),
        EvalResult::Value(Constant::float(16_777_216.0, Type::Float32))
    );
    // 65504 is the largest finite `f16`; 65536 overflows it.
    assert!(matches!(
        to_float(65504, Type::Float16),
        EvalResult::Value(_)
    ));
    assert_eq!(to_float(65536, Type::Float16), lossy);

    let narrow = |value: f64| {
        eval(Rvalue::Cast(
            CastKind::FloatToFloat,
            float(value, Type::Float64),
            Type::Float32,
        ))
    };
    assert_eq!(narrow(0.1), lossy);
    assert_eq!(narrow(1e300), lossy);
    assert_eq!(
        narrow(0.5),
        EvalResult::Value(Constant::float(0.5, Type::Float32))
    );
    assert!(matches!(narrow(f64::NAN), EvalResult::Value(_)));
}

/// `f16` and `bf16` constants are rounded to their format before a cast.
#[test]
fn half_float_casts_round_to_their_format() {
    let lossy = EvalResult::Trap(AssertKind::LossyCast);
    let cast = |kind, value: f64, from: Type, to: Type| {
        eval(Rvalue::Cast(
            kind,
            Operand::constant(Constant::float(value, from)),
            to,
        ))
    };
    let narrow = |value, to| cast(CastKind::FloatToFloat, value, Type::Float64, to);
    // 0.1 rounds in both; 0.5, 2048, and 65504 (the largest `f16`) do not.
    assert_eq!(narrow(0.1, Type::Float16), lossy);
    assert_eq!(narrow(0.1, Type::BFloat16), lossy);
    for value in [0.5, 2048.0, 65504.0, -65504.0] {
        assert!(
            matches!(narrow(value, Type::Float16), EvalResult::Value(_)),
            "{value}"
        );
        assert_eq!(
            known_panics("fn f() { var [2]u8 a = [1, 2]; let i32 i = 2; a[0, i] = 1 / 0; }"),
            vec![AssertKind::BoundsCheck],
            "the value must not be evaluated after a failed bounds check"
        );
    }
    // 2049 needs 12 significand bits; 65520 rounds up to infinity.
    assert_eq!(narrow(2049.0, Type::Float16), lossy);
    assert_eq!(narrow(65520.0, Type::Float16), lossy);
    // 2^-24 is the smallest `f16` subnormal; 2^-25 rounds to zero.
    assert!(matches!(
        narrow(2f64.powi(-24), Type::Float16),
        EvalResult::Value(_)
    ));
    assert_eq!(narrow(2f64.powi(-25), Type::Float16), lossy);
    // bf16 keeps f32's range with 8 significand bits.
    assert!(matches!(
        narrow(2f64.powi(127), Type::BFloat16),
        EvalResult::Value(_)
    ));
    assert_eq!(narrow(2f64.powi(128), Type::BFloat16), lossy);
    assert_eq!(narrow(257.0, Type::BFloat16), lossy);
    assert!(matches!(
        narrow(256.0, Type::BFloat16),
        EvalResult::Value(_)
    ));

    // A typed `f16` literal holds its rounded value: 2.5 is exact, so
    // casting it to an integer traps, while 2049.0 rounds to 2048.
    let to_int = |value, from| cast(CastKind::FloatToInt, value, from, Type::Int(32));
    assert_eq!(to_int(2.5, Type::Float16), lossy);
    assert_eq!(to_int(2049.0, Type::Float16), value(2048, Type::Int(32)));
    assert_eq!(to_int(-3.0, Type::BFloat16), value(-3, Type::Int(32)));
}

#[test]
fn floats_are_not_evaluated() {
    let float = |value| Operand::constant(Constant::float(value, Type::Float64));
    assert_eq!(
        eval(Rvalue::binary(BinOp::Div, float(1.0), float(0.0))),
        EvalResult::Unknown
    );
}

// ---------------------------------------------------------------------------
// Known panics
// ---------------------------------------------------------------------------

/// The assertions that the operations of `src` are known to fail.
fn known_panics(src: &str) -> Vec<AssertKind> {
    let tokens = lex(src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let thir = check_program(&ast, &TARGET).expect("type checking should succeed");
    let mut mir = build_mir(&thir).expect("MIR construction should succeed");
    analyze_program(&mut mir, &TARGET).expect("flow analysis should succeed");
    check_known_panics(&mir, &TARGET)
        .expect("the pass should accept Checked MIR")
        .into_iter()
        .map(|panic| panic.trap.kind)
        .collect()
}

#[test]
fn reports_operations_that_always_trap() {
    for (src, kind) in [
        ("fn f()->i32 { return 1 / 0; }", AssertKind::DivisionByZero),
        ("fn f()->i32 { return 1 % 0; }", AssertKind::RemainderByZero),
        (
            "fn f()->i32 { return 1 / (1 - 1); }",
            AssertKind::DivisionByZero,
        ),
        (
            "fn f(i32 a)->i32 { return a / 0; }",
            AssertKind::DivisionByZero,
        ),
        (
            "fn f()->u8 { let u8 x = 255; return x + 1; }",
            AssertKind::Overflow(BinOp::Add),
        ),
        (
            "fn f()->u8 { let u8 x = 200 + 100; return x; }",
            AssertKind::Overflow(BinOp::Add),
        ),
        (
            "fn f()->i8 { let i8 x = -128; return -x; }",
            AssertKind::Overflow(BinOp::Sub),
        ),
        (
            "fn f()->i8 { let i8 x = -128; return x / -1; }",
            AssertKind::SignedDivisionOverflow,
        ),
        (
            "fn f()->i64 { return 1 << 64; }",
            AssertKind::ShiftOutOfRange,
        ),
        (
            "fn f(u8 a)->u8 { return a << 8; }",
            AssertKind::ShiftOutOfRange,
        ),
        (
            "fn f(u0 a, u0 b)->u0 { return a / b; }",
            AssertKind::DivisionByZero,
        ),
        ("fn f()->u0 { return 0 << 0; }", AssertKind::ShiftOutOfRange),
        ("fn f()->i0 { return 0 >> 0; }", AssertKind::ShiftOutOfRange),
    ] {
        assert_eq!(known_panics(src), [kind], "{src}");
    }
}

#[test]
fn accepts_operations_that_may_succeed() {
    for src in [
        "fn f(i32 a)->i32 { return 1 / a; }",
        "fn f(bool set, i32 a0)->i32 { var i32 a = a0; if set { a = 0; } return 1 / a; }",
        "fn f(i32 a)->i32 { var i32 z = 0; z = a; return 1 / z; }",
        "fn f()->i32 { var i32 z = 0; let *mut i32 p = @z; *p = 1; return 1 / z; }",
        "fn f(i8 a, u8 b)->bool { return a < b; }",
        "fn f()->f64 { return 1.0 / 0.0; }",
        "fn f()->u8 { return 2 + 3; }",
        "fn f()->u8 { return ~0; }",
        "fn f()->u0 { return ~0; }",
        "fn f(i32 a)->i32 { if false { return 1 / 0; } return a; }",
        "fn f()->i32 { let i32 z = 0; if z != 0 { return 1 / z; } return 0; }",
    ] {
        assert_eq!(known_panics(src), [], "{src}");
    }
}

#[test]
fn reports_every_known_panic_in_order() {
    let src = "fn f()->i32 { let i32 a = 1 / 0; let i32 b = 1 % 0; return 0; }";
    assert_eq!(
        known_panics(src),
        [AssertKind::DivisionByZero, AssertKind::RemainderByZero]
    );
}

fn power(base: i64, exponent: i64, ty: Type) -> EvalResult {
    eval(Rvalue::binary(
        BinOp::Pow,
        int(base, ty),
        int(exponent, Type::UInt(32)),
    ))
}

#[test]
fn powers_are_checked_against_the_type() {
    assert_eq!(power(2, 10, Type::Int(32)), value(1024, Type::Int(32)));
    assert_eq!(
        power(10, 9, Type::Int(32)),
        value(1_000_000_000, Type::Int(32))
    );
    assert_eq!(power(0, 0, Type::UInt(8)), value(1, Type::UInt(8)));
    assert_eq!(power(7, 0, Type::Int(8)), value(1, Type::Int(8)));
    assert_eq!(power(-2, 7, Type::Int(8)), value(-128, Type::Int(8)));
    assert_eq!(
        power(-1, 4_000_000_001, Type::Int(8)),
        value(-1, Type::Int(8))
    );
    assert_eq!(
        power(0, 4_000_000_000, Type::Int(8)),
        value(0, Type::Int(8))
    );
    for (base, exponent, ty) in [
        (10, 10, Type::Int(32)),
        (2, 7, Type::Int(8)),
        (2, 64, Type::UInt(64)),
        // Too large to compute, and certain to overflow.
        (3, 4_000_000_000, Type::UInt(64)),
    ] {
        assert_eq!(
            power(base, exponent, ty),
            EvalResult::Trap(AssertKind::Overflow(BinOp::Pow)),
            "{base} ** {exponent}"
        );
    }
}

#[test]
fn constant_power_overflow_is_a_known_panic() {
    for src in [
        "fn f()->u64 { return 2 ** 64; }",
        "fn f()->i32 { return 10 ** 10; }",
        "fn f()->u8 { let u8 x = 16; return x ** 2; }",
    ] {
        assert_eq!(
            known_panics(src),
            [AssertKind::Overflow(BinOp::Pow)],
            "{src}"
        );
    }
    for src in [
        "fn f()->u64 { return 2 ** 63; }",
        "fn f()->i32 { return 10 ** 9; }",
        "fn f(u32 e)->u8 { return 2 ** e; }",
    ] {
        assert_eq!(known_panics(src), [], "{src}");
    }
}

/// `1` does not fit `i1`, `i0` or `u0`, so a result of `1` overflows.
#[test]
fn powers_of_one_overflow_types_that_cannot_hold_one() {
    assert_eq!(
        power(-1, 2, Type::Int(1)),
        EvalResult::Trap(AssertKind::Overflow(BinOp::Pow))
    );
    assert_eq!(power(-1, 3, Type::Int(1)), value(-1, Type::Int(1)));
    assert_eq!(power(0, 2, Type::Int(1)), value(0, Type::Int(1)));
    for ty in [Type::Int(1), Type::Int(0), Type::UInt(0)] {
        assert_eq!(
            power(0, 0, ty.clone()),
            EvalResult::Trap(AssertKind::Overflow(BinOp::Pow)),
            "{ty}"
        );
    }
}

/// Evaluation stops once overflow is certain instead of computing the
/// full power: this one would need a 128 GiB integer.
#[test]
fn huge_power_overflow_is_found_without_computing_it() {
    let ty = Type::UInt(1 << 20);
    let base = Operand::constant(Constant::int(BigInt::from(1) << ((1 << 20) - 1), ty));
    let rvalue = Rvalue::binary(BinOp::Pow, base, int((1 << 20) - 1, Type::UInt(32)));
    assert_eq!(
        eval(rvalue),
        EvalResult::Trap(AssertKind::Overflow(BinOp::Pow))
    );
}
