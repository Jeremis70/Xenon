use num_bigint::BigInt;
use xenonc::frontend::ast::{BinOp, Expr, ExprKind, StmtKind, TypeExpr, TypeExprKind, UnaryOp};
use xenonc::frontend::tokens::Span;
use xenonc::types::Type;

fn ternary(then_branch: Expr, condition: Expr, else_branch: Expr) -> Expr {
    Expr {
        kind: ExprKind::IfElse {
            condition: Box::new(condition),
            then_branch: Box::new(then_branch),
            else_branch: Box::new(else_branch),
        },
        span: Span::ZERO,
    }
}
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;

// Helper functions

fn parse_expr(expr_src: &str) -> Expr {
    let src = format!("fn x()->u32{{return {};}}", expr_src);
    let tokens = lex(&src).expect("lexing should succeed");
    let mut parser = Parser::new(&tokens);
    let program = parser.parse_program().expect("parsing should succeed");
    match program.functions[0].body[0].kind.clone() {
        StmtKind::Return(Some(expr)) => *expr,
        other => panic!("expected return statement, got {:?}", other),
    }
}

fn int(n: i64) -> Expr {
    Expr {
        kind: ExprKind::Int(BigInt::from(n)),
        span: Span::ZERO,
    }
}

fn binop(lhs: Expr, op: BinOp, rhs: Expr) -> Expr {
    Expr {
        kind: ExprKind::BinOp {
            lhs: Box::new(lhs),
            op,
            rhs: Box::new(rhs),
        },
        span: Span::ZERO,
    }
}

fn unary(op: UnaryOp, operand: Expr) -> Expr {
    Expr {
        kind: ExprKind::UnaryOp {
            op,
            operand: Box::new(operand),
        },
        span: Span::ZERO,
    }
}

// Tests

#[test]
fn mul_binds_tighter_than_add() {
    assert_eq!(
        parse_expr("1 + 2 * 3"),
        binop(int(1), BinOp::Add, binop(int(2), BinOp::Mul, int(3)))
    );
}

#[test]
fn div_binds_tighter_than_sub() {
    assert_eq!(
        parse_expr("6 - 4 / 2"),
        binop(int(6), BinOp::Sub, binop(int(4), BinOp::Div, int(2)))
    );
}

#[test]
fn mod_binds_tighter_than_sub() {
    assert_eq!(
        parse_expr("7 - 3 % 2"),
        binop(int(7), BinOp::Sub, binop(int(3), BinOp::Mod, int(2)))
    );
}

#[test]
fn add_binds_tighter_than_lshift() {
    assert_eq!(
        parse_expr("1 + 2 << 3"),
        binop(binop(int(1), BinOp::Add, int(2)), BinOp::LShift, int(3))
    );
}

#[test]
fn add_binds_tighter_than_rshift() {
    assert_eq!(
        parse_expr("8 >> 1 + 1"),
        binop(int(8), BinOp::RShift, binop(int(1), BinOp::Add, int(1)))
    );
}

#[test]
fn mul_binds_tighter_than_rshift() {
    assert_eq!(
        parse_expr("2 * 3 >> 1"),
        binop(binop(int(2), BinOp::Mul, int(3)), BinOp::RShift, int(1))
    );
}

#[test]
fn shift_binds_tighter_than_bitwise_and() {
    assert_eq!(
        parse_expr("1 << 2 & 3"),
        binop(
            binop(int(1), BinOp::LShift, int(2)),
            BinOp::BitwiseAnd,
            int(3)
        )
    );
}

#[test]
fn bitwise_and_binds_tighter_than_or() {
    assert_eq!(
        parse_expr("1 & 2 | 3"),
        binop(
            binop(int(1), BinOp::BitwiseAnd, int(2)),
            BinOp::BitwiseOr,
            int(3)
        )
    );
}

#[test]
fn bitwise_and_binds_tighter_than_or_rhs() {
    assert_eq!(
        parse_expr("1 | 2 & 3"),
        binop(
            int(1),
            BinOp::BitwiseOr,
            binop(int(2), BinOp::BitwiseAnd, int(3))
        )
    );
}

#[test]
fn bitwise_and_binds_tighter_than_xor() {
    assert_eq!(
        parse_expr("1 ^ 2 & 3"),
        binop(
            int(1),
            BinOp::BitwiseXor,
            binop(int(2), BinOp::BitwiseAnd, int(3))
        )
    );
}

#[test]
fn bitwise_xor_binds_tighter_than_or() {
    assert_eq!(
        parse_expr("1 | 2 ^ 3"),
        binop(
            int(1),
            BinOp::BitwiseOr,
            binop(int(2), BinOp::BitwiseXor, int(3))
        )
    );
}

#[test]
fn full_bitwise_chain() {
    assert_eq!(
        parse_expr("1 & 2 ^ 3 | 4"),
        binop(
            binop(
                binop(int(1), BinOp::BitwiseAnd, int(2)),
                BinOp::BitwiseXor,
                int(3)
            ),
            BinOp::BitwiseOr,
            int(4)
        )
    );
}

#[test]
fn bitwise_and_binds_tighter_than_equality() {
    assert_eq!(
        parse_expr("1 & 2 == 3"),
        binop(binop(int(1), BinOp::BitwiseAnd, int(2)), BinOp::Eq, int(3))
    );
}

#[test]
fn bitwise_and_binds_tighter_than_equality_rhs() {
    assert_eq!(
        parse_expr("1 == 2 & 3"),
        binop(int(1), BinOp::Eq, binop(int(2), BinOp::BitwiseAnd, int(3)))
    );
}

#[test]
fn bitwise_or_binds_tighter_than_equality() {
    assert_eq!(
        parse_expr("1 | 2 == 3"),
        binop(binop(int(1), BinOp::BitwiseOr, int(2)), BinOp::Eq, int(3))
    );
}

#[test]
fn relational_binds_tighter_than_eq() {
    assert_eq!(
        parse_expr("1 < 2 == 3"),
        binop(binop(int(1), BinOp::Lt, int(2)), BinOp::Eq, int(3))
    );
}

#[test]
fn relational_binds_tighter_than_eq_rhs() {
    assert_eq!(
        parse_expr("1 == 2 < 3"),
        binop(int(1), BinOp::Eq, binop(int(2), BinOp::Lt, int(3)))
    );
}

#[test]
fn relational_binds_tighter_than_neq() {
    assert_eq!(
        parse_expr("1 != 2 >= 3"),
        binop(int(1), BinOp::NotEq, binop(int(2), BinOp::GtEq, int(3)))
    );
}

#[test]
fn shift_binds_tighter_than_lt() {
    assert_eq!(
        parse_expr("1 < 2 << 3"),
        binop(int(1), BinOp::Lt, binop(int(2), BinOp::LShift, int(3)))
    );
}

#[test]
fn equality_binds_tighter_than_logical_and() {
    assert_eq!(
        parse_expr("1 == 2 and 3 == 4"),
        binop(
            binop(int(1), BinOp::Eq, int(2)),
            BinOp::LogicalAnd,
            binop(int(3), BinOp::Eq, int(4))
        )
    );
}

#[test]
fn logical_and_binds_tighter_than_or_rhs() {
    assert_eq!(
        parse_expr("1 or 2 and 3"),
        binop(
            int(1),
            BinOp::LogicalOr,
            binop(int(2), BinOp::LogicalAnd, int(3))
        )
    );
}

#[test]
fn logical_and_binds_tighter_than_or_lhs() {
    assert_eq!(
        parse_expr("1 and 2 or 3"),
        binop(
            binop(int(1), BinOp::LogicalAnd, int(2)),
            BinOp::LogicalOr,
            int(3)
        )
    );
}

#[test]
fn logical_and_binds_tighter_than_xor() {
    assert_eq!(
        parse_expr("1 xor 2 and 3"),
        binop(
            int(1),
            BinOp::LogicalXor,
            binop(int(2), BinOp::LogicalAnd, int(3))
        )
    );
}

#[test]
fn logical_xor_binds_tighter_than_or() {
    assert_eq!(
        parse_expr("1 or 2 xor 3"),
        binop(
            int(1),
            BinOp::LogicalOr,
            binop(int(2), BinOp::LogicalXor, int(3))
        )
    );
}

#[test]
fn bitwise_or_binds_tighter_than_logical_or() {
    assert_eq!(
        parse_expr("1 | 2 or 3"),
        binop(
            binop(int(1), BinOp::BitwiseOr, int(2)),
            BinOp::LogicalOr,
            int(3)
        )
    );
}

#[test]
fn bitwise_and_binds_tighter_than_logical_and() {
    assert_eq!(
        parse_expr("1 & 2 and 3"),
        binop(
            binop(int(1), BinOp::BitwiseAnd, int(2)),
            BinOp::LogicalAnd,
            int(3)
        )
    );
}

#[test]
fn add_is_left_associative() {
    assert_eq!(
        parse_expr("1 + 2 + 3"),
        binop(binop(int(1), BinOp::Add, int(2)), BinOp::Add, int(3))
    );
}

#[test]
fn sub_is_left_associative() {
    assert_eq!(
        parse_expr("8 - 3 - 2"),
        binop(binop(int(8), BinOp::Sub, int(3)), BinOp::Sub, int(2))
    );
}

#[test]
fn mul_is_left_associative() {
    assert_eq!(
        parse_expr("2 * 3 * 4"),
        binop(binop(int(2), BinOp::Mul, int(3)), BinOp::Mul, int(4))
    );
}

#[test]
fn div_is_left_associative() {
    assert_eq!(
        parse_expr("12 / 3 / 2"),
        binop(binop(int(12), BinOp::Div, int(3)), BinOp::Div, int(2))
    );
}

#[test]
fn lshift_is_left_associative() {
    assert_eq!(
        parse_expr("1 << 2 << 3"),
        binop(binop(int(1), BinOp::LShift, int(2)), BinOp::LShift, int(3))
    );
}

#[test]
fn bitwise_and_is_left_associative() {
    assert_eq!(
        parse_expr("1 & 2 & 3"),
        binop(
            binop(int(1), BinOp::BitwiseAnd, int(2)),
            BinOp::BitwiseAnd,
            int(3)
        )
    );
}

#[test]
fn bitwise_or_is_left_associative() {
    assert_eq!(
        parse_expr("1 | 2 | 3"),
        binop(
            binop(int(1), BinOp::BitwiseOr, int(2)),
            BinOp::BitwiseOr,
            int(3)
        )
    );
}

#[test]
fn logical_and_is_left_associative() {
    assert_eq!(
        parse_expr("1 and 2 and 3"),
        binop(
            binop(int(1), BinOp::LogicalAnd, int(2)),
            BinOp::LogicalAnd,
            int(3)
        )
    );
}

#[test]
fn logical_or_is_left_associative() {
    assert_eq!(
        parse_expr("1 or 2 or 3"),
        binop(
            binop(int(1), BinOp::LogicalOr, int(2)),
            BinOp::LogicalOr,
            int(3)
        )
    );
}

#[test]
fn parens_override_mul_over_add() {
    assert_eq!(
        parse_expr("(1 + 2) * 3"),
        binop(binop(int(1), BinOp::Add, int(2)), BinOp::Mul, int(3))
    );
}

#[test]
fn parens_on_rhs_override_precedence() {
    assert_eq!(
        parse_expr("2 * (3 + 4)"),
        binop(int(2), BinOp::Mul, binop(int(3), BinOp::Add, int(4)))
    );
}

#[test]
fn parens_on_both_sides_of_eq() {
    assert_eq!(
        parse_expr("(1 + 2) == (3 + 4)"),
        binop(
            binop(int(1), BinOp::Add, int(2)),
            BinOp::Eq,
            binop(int(3), BinOp::Add, int(4))
        )
    );
}

#[test]
fn unary_neg_binds_tighter_than_add() {
    assert_eq!(
        parse_expr("-1 + 2"),
        binop(unary(UnaryOp::Neg, int(1)), BinOp::Add, int(2))
    );
}

#[test]
fn unary_not_binds_tighter_than_add() {
    assert_eq!(
        parse_expr("not 1 + 2"),
        binop(unary(UnaryOp::Not, int(1)), BinOp::Add, int(2))
    );
}

#[test]
fn unary_bitwise_not_binds_tighter_than_add() {
    assert_eq!(
        parse_expr("~1 + 2"),
        binop(unary(UnaryOp::BitwiseNot, int(1)), BinOp::Add, int(2))
    );
}

#[test]
fn ternary_is_lowest_precedence() {
    assert_eq!(
        parse_expr("1 + 2 if 3 else 4"),
        ternary(binop(int(1), BinOp::Add, int(2)), int(3), int(4),)
    );
}

#[test]
fn ternary_rhs_is_full_expression() {
    assert_eq!(
        parse_expr("1 if 2 else 3 + 4"),
        ternary(int(1), int(2), binop(int(3), BinOp::Add, int(4)))
    );
}

// ── Prefix `*` / `@` vs infix `*` / `&` ───────────────────────────────────────

/// Prefix `*` binds tighter than infix `*`, so `*p * b` is `(*p) * b`.
#[test]
fn deref_binds_tighter_than_multiplication() {
    match parse_expr("*p * b").kind {
        ExprKind::BinOp { lhs, op, rhs } => {
            assert_eq!(op, BinOp::Mul);
            assert!(matches!(&lhs.kind, ExprKind::Deref(_)));
            assert!(matches!(&rhs.kind, ExprKind::Ident(s) if s == "b"));
        }
        other => panic!("expected BinOp, got {other:?}"),
    }
}

/// `*p + 1` must parse as `(*p) + 1`, not `*(p + 1)`.
#[test]
fn deref_binds_tighter_than_addition() {
    match parse_expr("*p + 1").kind {
        ExprKind::BinOp { lhs, op, .. } => {
            assert_eq!(op, BinOp::Add);
            assert!(matches!(&lhs.kind, ExprKind::Deref(_)));
        }
        other => panic!("expected BinOp, got {other:?}"),
    }
}

/// Infix `&` remains bitwise AND; only `&T` in type position marks a reference.
#[test]
fn address_of_binds_tighter_than_bitwise_and() {
    match parse_expr("@x & mask").kind {
        ExprKind::BinOp { lhs, op, rhs } => {
            assert_eq!(op, BinOp::BitwiseAnd);
            assert!(matches!(&lhs.kind, ExprKind::AddressOf(_)));
            assert!(matches!(&rhs.kind, ExprKind::Ident(s) if s == "mask"));
        }
        other => panic!("expected BinOp, got {other:?}"),
    }
}

/// Infix `*` after an identifier is still multiplication.
#[test]
fn infix_multiplication_is_unaffected_by_prefix_deref() {
    match parse_expr("a * b").kind {
        ExprKind::BinOp { lhs, op, rhs } => {
            assert_eq!(op, BinOp::Mul);
            assert!(matches!(&lhs.kind, ExprKind::Ident(s) if s == "a"));
            assert!(matches!(&rhs.kind, ExprKind::Ident(s) if s == "b"));
        }
        other => panic!("expected BinOp, got {other:?}"),
    }
}

/// `**p` is a nested dereference, not an infix operator.
#[test]
fn double_deref_nests() {
    match parse_expr("**p").kind {
        ExprKind::Deref(outer) => match &outer.kind {
            ExprKind::Deref(inner) => {
                assert!(matches!(&inner.kind, ExprKind::Ident(s) if s == "p"));
            }
            other => panic!("expected nested Deref, got {other:?}"),
        },
        other => panic!("expected Deref, got {other:?}"),
    }
}

fn ident(name: &str) -> Expr {
    Expr {
        kind: ExprKind::Ident(name.to_owned()),
        span: Span::ZERO,
    }
}

fn cast(operand: Expr, ty: Type) -> Expr {
    Expr {
        kind: ExprKind::Cast {
            operand: Box::new(operand),
            ty: TypeExpr {
                kind: TypeExprKind::Primitive(ty),
                span: Span::ZERO,
            },
        },
        span: Span::ZERO,
    }
}

/// `as` binds looser than prefix operators: `-x as u8` is `(-x) as u8`.
#[test]
fn cast_binds_looser_than_prefix_operators() {
    assert_eq!(
        parse_expr("-x as u8"),
        cast(unary(UnaryOp::Neg, ident("x")), Type::UInt(8))
    );
    match parse_expr("*p as usize").kind {
        ExprKind::Cast { operand, ty } => {
            assert_eq!(ty, Type::USize);
            assert!(matches!(operand.kind, ExprKind::Deref(_)));
        }
        other => panic!("expected Cast, got {other:?}"),
    }
}

/// `as` binds tighter than every binary operator.
#[test]
fn cast_binds_tighter_than_binary_operators() {
    for (op_src, op) in [("+", BinOp::Add), ("*", BinOp::Mul), ("<<", BinOp::LShift)] {
        assert_eq!(
            parse_expr(&format!("a {op_src} b as u8")),
            binop(ident("a"), op, cast(ident("b"), Type::UInt(8))),
            "{op_src}"
        );
    }
    assert_eq!(
        parse_expr("a as u8 < b"),
        binop(cast(ident("a"), Type::UInt(8)), BinOp::Lt, ident("b"))
    );
}

/// Casts chain left to right, and `.N` binds tighter than `as`.
#[test]
fn casts_chain_left_to_right() {
    assert_eq!(
        parse_expr("x as u16 as u8"),
        cast(cast(ident("x"), Type::UInt(16)), Type::UInt(8))
    );
    match parse_expr("t.0 as u8").kind {
        ExprKind::Cast { operand, .. } => {
            assert!(matches!(operand.kind, ExprKind::Field { index: 0, .. }));
        }
        other => panic!("expected Cast, got {other:?}"),
    }
}

/// A cast spans its operand and its type.
#[test]
fn cast_span_covers_operand_and_type() {
    let src = "fn x()->u32{return (a + b) as *u8;}";
    let tokens = lex(src).expect("lexing should succeed");
    let program = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let StmtKind::Return(Some(expr)) = &program.functions[0].body[0].kind else {
        panic!("expected return statement");
    };
    assert_eq!(&src[expr.span.start..expr.span.end], "(a + b) as *u8");
}

#[test]
fn cast_requires_a_type() {
    for src in ["fn x()->u32{return a as;}", "fn x()->u32{return a as 3;}"] {
        let tokens = lex(src).expect("lexing should succeed");
        assert!(Parser::new(&tokens).parse_program().is_err(), "{src}");
    }
}

// ── Power `**` ────────────────────────────────────────────────────────────────

fn deref(operand: Expr) -> Expr {
    Expr {
        kind: ExprKind::Deref(Box::new(operand)),
        span: Span::ZERO,
    }
}

fn derefs(count: usize, operand: Expr) -> Expr {
    (0..count).fold(operand, |expr, _| deref(expr))
}

#[track_caller]
fn assert_parses_as(src: &str, expected: Expr) {
    assert_eq!(parse_expr(src), expected, "{src}");
}

#[test]
fn pow_binds_tighter_than_mul() {
    assert_parses_as(
        "2 ** 3 * 4",
        binop(binop(int(2), BinOp::Pow, int(3)), BinOp::Mul, int(4)),
    );
}

#[test]
fn pow_is_right_associative() {
    assert_parses_as(
        "2 ** 3 ** 2",
        binop(int(2), BinOp::Pow, binop(int(3), BinOp::Pow, int(2))),
    );
}

/// `-2 ** 2` is `-(2 ** 2)`, as in mathematics; so are `~` and `not`.
#[test]
fn pow_binds_tighter_than_value_prefix_operators() {
    assert_parses_as(
        "-2 ** 2",
        unary(UnaryOp::Neg, binop(int(2), BinOp::Pow, int(2))),
    );
    assert_parses_as(
        "~x ** 2",
        unary(UnaryOp::BitwiseNot, binop(ident("x"), BinOp::Pow, int(2))),
    );
}

#[test]
fn pow_exponent_may_start_with_a_prefix_operator() {
    assert_parses_as(
        "2 ** -x",
        binop(int(2), BinOp::Pow, unary(UnaryOp::Neg, ident("x"))),
    );
    assert_parses_as(
        "2 ** -x ** 2",
        binop(
            int(2),
            BinOp::Pow,
            unary(UnaryOp::Neg, binop(ident("x"), BinOp::Pow, int(2))),
        ),
    );
}

#[test]
fn deref_binds_tighter_than_pow() {
    assert_parses_as("*p ** 2", binop(deref(ident("p")), BinOp::Pow, int(2)));
    assert_parses_as("**p ** 2", binop(derefs(2, ident("p")), BinOp::Pow, int(2)));
}

#[test]
fn pow_binds_looser_than_as() {
    assert_parses_as(
        "x ** 2 as u8",
        cast(binop(ident("x"), BinOp::Pow, int(2)), Type::UInt(8)),
    );
}

/// Runs of prefix `*` split into dereferences whatever their length.
#[test]
fn star_runs_are_nested_derefs() {
    assert_parses_as("********p", derefs(8, ident("p")));
    assert_parses_as("*******p", derefs(7, ident("p")));
}

#[test]
fn star_runs_after_an_operand_start_with_pow() {
    assert_parses_as("a***p", binop(ident("a"), BinOp::Pow, deref(ident("p"))));
    assert_parses_as(
        "a****p",
        binop(ident("a"), BinOp::Pow, derefs(2, ident("p"))),
    );
}
