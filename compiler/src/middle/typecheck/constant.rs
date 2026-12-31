//! Integer constants the type checker needs the value of: how many elements
//! `[0 repeat n]` has, or the bounds of a range that says so.
//!
//! What each operation computes, and when it traps, is
//! [`interpret`](crate::middle::mir::interpret)'s to say, so a constant is
//! what the same expression is anywhere else, and fails with the same
//! message. This module only walks the expression.

use num_bigint::BigInt;

use crate::error::{SemanticError, SemanticResult};
use crate::middle::mir::interpret::{
    EvalResult, KnownTrap, eval_binary, eval_conversion, eval_unary,
};
use crate::middle::mir::syntax::{ConstValue, Constant};
use crate::middle::ops::{BinOp, CastKind};
use crate::middle::thir::{Expr, ExprKind, Literal, LogicalOp};
use crate::types::Type;

use super::FnCtxt;

impl FnCtxt<'_, '_> {
    /// The value of the integer expression `expr`, `None` if it is not a
    /// constant: literals, lengths of arrays, operators and conversions
    /// between integers on them, and conditional expressions.
    ///
    /// Fails if an operation of it always traps.
    pub(super) fn constant_int(&self, expr: &Expr) -> SemanticResult<Option<BigInt>> {
        Ok(match self.constant(expr)?.map(|constant| constant.value) {
            Some(ConstValue::Int(value)) => Some(value),
            _ => None,
        })
    }

    fn constant(&self, expr: &Expr) -> SemanticResult<Option<Constant>> {
        let target = self.target();
        let value = |operand: &Option<Constant>| operand.as_ref().map(|c| c.value.clone());
        let (result, trap): (_, &dyn Fn(_) -> _) = match &expr.kind {
            ExprKind::Literal(Literal::Int(value))
            | ExprKind::ArrayLength { length: value, .. } => {
                return Ok(Some(Constant::int(value.clone(), expr.ty.clone())));
            }
            ExprKind::Literal(Literal::Bool(value)) => return Ok(Some(Constant::bool(*value))),
            ExprKind::Unary { op, operand } => {
                let Some(operand) = self.constant(operand)? else {
                    return Ok(None);
                };
                (eval_unary(*op, &operand.value, &expr.ty, target), &|kind| {
                    KnownTrap::of_unary(kind, &expr.ty)
                })
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let ty = &lhs.ty;
                let (lhs, rhs) = (value(&self.constant(lhs)?), value(&self.constant(rhs)?));
                (
                    eval_binary(*op, lhs.as_ref(), rhs.as_ref(), ty, target),
                    &|kind| KnownTrap::of_binary(kind, *op, ty),
                )
            }
            ExprKind::Cast { kind, operand } if is_integer_cast(*kind) => {
                let Some(operand) = self.constant(operand)? else {
                    return Ok(None);
                };
                (
                    eval_conversion(*kind, &operand, &expr.ty, target),
                    &KnownTrap::new,
                )
            }
            ExprKind::Logical { op, lhs, rhs } => {
                let left = self.constant(lhs)?;
                let decided = matches!(
                    (op, value(&left)),
                    (LogicalOp::And, Some(ConstValue::Bool(false)))
                        | (LogicalOp::Or, Some(ConstValue::Bool(true)))
                );
                if decided {
                    return Ok(left.filter(|_| is_constant(rhs)));
                }
                let right = self.constant(rhs)?;
                return Ok(match op {
                    // The left side lets the right one say.
                    LogicalOp::And | LogicalOp::Or => left.and(right),
                    LogicalOp::Xor => {
                        let (left, right) = (value(&left), value(&right));
                        match eval_binary(
                            BinOp::BitXor,
                            left.as_ref(),
                            right.as_ref(),
                            &Type::Bool,
                            target,
                        ) {
                            EvalResult::Value(constant) => Some(constant),
                            _ => None,
                        }
                    }
                });
            }
            ExprKind::If {
                condition,
                then_expr,
                else_expr,
            } => {
                let (taken, other) = match value(&self.constant(condition)?) {
                    Some(ConstValue::Bool(true)) => (then_expr, else_expr),
                    Some(ConstValue::Bool(false)) => (else_expr, then_expr),
                    _ => {
                        // Either may run, and trap.
                        self.constant(then_expr)?;
                        self.constant(else_expr)?;
                        return Ok(None);
                    }
                };
                return Ok(self.constant(taken)?.filter(|_| is_constant(other)));
            }
            _ => return Ok(None),
        };
        match result {
            EvalResult::Value(constant) => Ok(Some(constant)),
            EvalResult::Trap(kind) => Err(SemanticError::ConstantTraps {
                trap: Box::new(trap(kind)),
                span: expr.span,
            }),
            EvalResult::Unknown => Ok(None),
        }
    }
}

/// Whether `expr`, which never runs, is made of what
/// [`FnCtxt::constant_int`] takes. It may trap: it is not evaluated.
fn is_constant(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(Literal::Int(_) | Literal::Bool(_)) | ExprKind::ArrayLength { .. } => {
            true
        }
        ExprKind::Unary { operand, .. } => is_constant(operand),
        ExprKind::Cast { kind, operand } => is_integer_cast(*kind) && is_constant(operand),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Logical { lhs, rhs, .. } => {
            is_constant(lhs) && is_constant(rhs)
        }
        ExprKind::If {
            condition,
            then_expr,
            else_expr,
        } => is_constant(condition) && is_constant(then_expr) && is_constant(else_expr),
        _ => false,
    }
}

fn is_integer_cast(kind: CastKind) -> bool {
    matches!(
        kind,
        CastKind::IntToInt | CastKind::Truncate | CastKind::BoolToInt
    )
}
