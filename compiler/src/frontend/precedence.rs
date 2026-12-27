use crate::frontend::ast::BinOp;
use crate::frontend::tokens::TokenKind;

/// Binding power of the value prefix operators (`-`, `not`, `~`).
///
/// Higher than every infix binding power except `**` and than `as`, so
/// `-x + 1` parses as `(-x) + 1` and `-x as u8` as `(-x) as u8`, but
/// `-2 ** 2` parses as `-(2 ** 2)`, as in mathematics.
pub(crate) const UNARY_BP: u8 = 25;

/// Binding power of the place prefix operators (`*`, `@`).
///
/// Higher than `**`, so `*p ** 2` parses as `(*p) ** 2`.
pub(crate) const PLACE_PREFIX_BP: u8 = 29;

/// Left binding power of the postfix cast `expr as Type`.
///
/// Higher than every binary operator, so `a + b as u8` parses as
/// `a + (b as u8)`, and lower than prefix operators. Casts chain left to
/// right: `x as u16 as u8` is `(x as u16) as u8`.
pub(crate) const AS_BP: u8 = 23;

/// Binding powers and operator for a binary infix token.
pub(crate) struct OpInfo {
    pub(crate) left_bp: u8,
    pub(crate) right_bp: u8,
    pub(crate) op: BinOp,
}

/// Returns the [`OpInfo`] for binary infix operators.
/// Ternary `if` is handled separately in `led`.
pub(crate) fn infix_info(kind: &TokenKind) -> Option<OpInfo> {
    match kind {
        TokenKind::Or => Some(OpInfo {
            left_bp: 1,
            right_bp: 2,
            op: BinOp::LogicalOr,
        }),
        TokenKind::Xor => Some(OpInfo {
            left_bp: 3,
            right_bp: 4,
            op: BinOp::LogicalXor,
        }),
        TokenKind::And => Some(OpInfo {
            left_bp: 5,
            right_bp: 6,
            op: BinOp::LogicalAnd,
        }),
        TokenKind::EqEq => Some(OpInfo {
            left_bp: 7,
            right_bp: 8,
            op: BinOp::Eq,
        }),
        TokenKind::NotEq => Some(OpInfo {
            left_bp: 7,
            right_bp: 8,
            op: BinOp::NotEq,
        }),
        TokenKind::Pipe => Some(OpInfo {
            left_bp: 9,
            right_bp: 10,
            op: BinOp::BitwiseOr,
        }),
        TokenKind::Caret => Some(OpInfo {
            left_bp: 11,
            right_bp: 12,
            op: BinOp::BitwiseXor,
        }),
        TokenKind::Ampersand => Some(OpInfo {
            left_bp: 13,
            right_bp: 14,
            op: BinOp::BitwiseAnd,
        }),
        TokenKind::Lt => Some(OpInfo {
            left_bp: 15,
            right_bp: 16,
            op: BinOp::Lt,
        }),
        TokenKind::Gt => Some(OpInfo {
            left_bp: 15,
            right_bp: 16,
            op: BinOp::Gt,
        }),
        TokenKind::LtEq => Some(OpInfo {
            left_bp: 15,
            right_bp: 16,
            op: BinOp::LtEq,
        }),
        TokenKind::GtEq => Some(OpInfo {
            left_bp: 15,
            right_bp: 16,
            op: BinOp::GtEq,
        }),
        TokenKind::LShift => Some(OpInfo {
            left_bp: 17,
            right_bp: 18,
            op: BinOp::LShift,
        }),
        TokenKind::RShift => Some(OpInfo {
            left_bp: 17,
            right_bp: 18,
            op: BinOp::RShift,
        }),
        TokenKind::PlusPercent => Some(OpInfo {
            left_bp: 19,
            right_bp: 20,
            op: BinOp::AddWrapping,
        }),
        TokenKind::MinusPercent => Some(OpInfo {
            left_bp: 19,
            right_bp: 20,
            op: BinOp::SubWrapping,
        }),
        TokenKind::StarPercent => Some(OpInfo {
            left_bp: 21,
            right_bp: 22,
            op: BinOp::MulWrapping,
        }),
        TokenKind::Plus => Some(OpInfo {
            left_bp: 19,
            right_bp: 20,
            op: BinOp::Add,
        }),
        TokenKind::Minus => Some(OpInfo {
            left_bp: 19,
            right_bp: 20,
            op: BinOp::Sub,
        }),
        TokenKind::Star => Some(OpInfo {
            left_bp: 21,
            right_bp: 22,
            op: BinOp::Mul,
        }),
        TokenKind::Slash => Some(OpInfo {
            left_bp: 21,
            right_bp: 22,
            op: BinOp::Div,
        }),
        TokenKind::Percent => Some(OpInfo {
            left_bp: 21,
            right_bp: 22,
            op: BinOp::Mod,
        }),
        // Right-associative: `2 ** 3 ** 2` is `2 ** (3 ** 2)`.
        TokenKind::Pow => Some(OpInfo {
            left_bp: 27,
            right_bp: 26,
            op: BinOp::Pow,
        }),
        _ => None,
    }
}
