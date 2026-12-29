//! Checking of binary and compound-assignment operators.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, BinOp as AstOp};
use crate::middle::ops::{BinOp, CastKind};
use crate::middle::thir::{Expr, ExprKind, LogicalOp};
use crate::source::Span;
use crate::types::{MAX_INT_WIDTH, Mutability, Type};

use super::FnCtxt;
use super::literal::literal_class;
use super::place::convert;

/// What an operator does to its operands, for typing purposes.
enum OpClass {
    /// `+ - * / %`: one integer or float type. `+% -% *%`: one integer
    /// type.
    Arithmetic(BinOp),
    /// `& | ^`: one integer type.
    Bitwise(BinOp),
    /// `<< >>`: integer value, integer amount of any type.
    Shift(BinOp),
    /// `**`: integer base, unsigned integer exponent of any type.
    Power,
    /// `== != < > <= >=`: see [`FnCtxt::comparison`].
    Comparison(BinOp),
    /// `&& || ^^`: two `bool`s.
    Logical(LogicalOp),
}

fn classify(op: &AstOp) -> OpClass {
    match op {
        AstOp::Add => OpClass::Arithmetic(BinOp::Add),
        AstOp::Sub => OpClass::Arithmetic(BinOp::Sub),
        AstOp::Mul => OpClass::Arithmetic(BinOp::Mul),
        AstOp::Div => OpClass::Arithmetic(BinOp::Div),
        AstOp::Mod => OpClass::Arithmetic(BinOp::Rem),
        AstOp::AddWrapping => OpClass::Arithmetic(BinOp::AddWrapping),
        AstOp::SubWrapping => OpClass::Arithmetic(BinOp::SubWrapping),
        AstOp::MulWrapping => OpClass::Arithmetic(BinOp::MulWrapping),
        AstOp::BitwiseAnd => OpClass::Bitwise(BinOp::BitAnd),
        AstOp::BitwiseOr => OpClass::Bitwise(BinOp::BitOr),
        AstOp::BitwiseXor => OpClass::Bitwise(BinOp::BitXor),
        AstOp::LShift => OpClass::Shift(BinOp::Shl),
        AstOp::RShift => OpClass::Shift(BinOp::Shr),
        AstOp::Pow => OpClass::Power,
        AstOp::Eq => OpClass::Comparison(BinOp::Eq),
        AstOp::NotEq => OpClass::Comparison(BinOp::Ne),
        AstOp::Lt => OpClass::Comparison(BinOp::Lt),
        AstOp::Gt => OpClass::Comparison(BinOp::Gt),
        AstOp::LtEq => OpClass::Comparison(BinOp::Le),
        AstOp::GtEq => OpClass::Comparison(BinOp::Ge),
        AstOp::LogicalAnd => OpClass::Logical(LogicalOp::And),
        AstOp::LogicalOr => OpClass::Logical(LogicalOp::Or),
        AstOp::LogicalXor => OpClass::Logical(LogicalOp::Xor),
    }
}

impl FnCtxt<'_, '_> {
    /// Checks `lhs op rhs`.
    pub(super) fn check_binary(
        &mut self,
        op: &AstOp,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        expected: Option<&Type>,
        span: Span,
    ) -> SemanticResult<Expr> {
        match classify(op) {
            OpClass::Arithmetic(bin_op) | OpClass::Bitwise(bin_op) => {
                let (lhs, rhs) = self.check_pair(lhs, rhs, expected)?;
                require_same_type(op, &lhs.ty, &rhs.ty, bin_op.is_arithmetic(), span)?;
                Ok(binary(bin_op, lhs.ty.clone(), lhs, rhs, span))
            }
            OpClass::Shift(bin_op) => {
                let lhs = self.check_expr(lhs, expected)?;
                let rhs = self.check_shift_amount(rhs, &lhs.ty)?;
                require_shift_operands(op, &lhs.ty, &rhs.ty, span)?;
                Ok(binary(bin_op, lhs.ty.clone(), lhs, rhs, span))
            }
            OpClass::Power => {
                let lhs = self.check_expr(lhs, expected)?;
                let rhs = self.check_exponent(rhs)?;
                require_power_operands(&lhs.ty, &rhs.ty, span)?;
                Ok(binary(BinOp::Pow, lhs.ty.clone(), lhs, rhs, span))
            }
            OpClass::Comparison(bin_op)
                if super::range_place::is_range_place(lhs)
                    || super::range_place::is_range_place(rhs) =>
            {
                let (lhs, rhs) = self.check_sequence_pair(lhs, rhs)?;
                self.sequence_comparison(op, bin_op, lhs, rhs, span)
            }
            OpClass::Comparison(bin_op) => {
                // Comparing reads: `s == @a` borrows `a` shared even when
                // `s` is a `[]mut T`.
                let shared = |ty: &Type| match ty.as_slice() {
                    Some((elem, _)) => Type::slice(elem.clone(), Mutability::Not),
                    None => ty.clone(),
                };
                let (lhs, rhs) = self.check_pair_with(lhs, rhs, None, shared)?;
                self.comparison(op, bin_op, lhs, rhs, span)
            }
            OpClass::Logical(logical_op) => {
                let lhs = self.check_expr(lhs, Some(&Type::Bool))?;
                let rhs = self.check_expr(rhs, Some(&Type::Bool))?;
                if !lhs.ty.is_bool() || !rhs.ty.is_bool() {
                    return Err(SemanticError::InvalidOperands {
                        op: format!("{op:?}"),
                        detail: format!("expected `bool`, got `{}` and `{}`", lhs.ty, rhs.ty),
                        span,
                    });
                }
                Ok(Expr {
                    kind: ExprKind::Logical {
                        op: logical_op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    ty: Type::Bool,
                    span,
                })
            }
        }
    }

    /// Checks the operand of `place op= value` and returns the operator.
    ///
    /// The operation must produce the place's own type, so `value` is
    /// checked exactly like the right operand of `place op value`.
    pub(super) fn check_compound(
        &mut self,
        op: &AstOp,
        place: &Expr,
        value: &ast::Expr,
        span: Span,
    ) -> SemanticResult<(BinOp, Expr)> {
        match classify(op) {
            OpClass::Arithmetic(bin_op) | OpClass::Bitwise(bin_op) => {
                let value = self.check_expr(value, Some(&place.ty))?;
                require_same_type(op, &place.ty, &value.ty, bin_op.is_arithmetic(), span)?;
                Ok((bin_op, value))
            }
            OpClass::Shift(bin_op) => {
                let value = self.check_shift_amount(value, &place.ty)?;
                require_shift_operands(op, &place.ty, &value.ty, span)?;
                Ok((bin_op, value))
            }
            OpClass::Power => {
                let value = self.check_exponent(value)?;
                require_power_operands(&place.ty, &value.ty, span)?;
                Ok((BinOp::Pow, value))
            }
            OpClass::Comparison(_) | OpClass::Logical(_) => Err(SemanticError::InvalidOperands {
                op: format!("{op:?}"),
                detail: "not a compound assignment operator".to_owned(),
                span,
            }),
        }
    }

    /// Checks a shift amount; an untyped literal amount takes the type of
    /// the shifted value.
    fn check_shift_amount(&mut self, amount: &ast::Expr, value_ty: &Type) -> SemanticResult<Expr> {
        let expected = literal_class(amount).map(|_| value_ty);
        self.check_expr(amount, expected)
    }

    /// Checks an exponent; an untyped literal exponent is a `u32`.
    fn check_exponent(&mut self, exponent: &ast::Expr) -> SemanticResult<Expr> {
        let u32_ty = Type::UInt(32);
        let expected = literal_class(exponent).map(|_| &u32_ty);
        self.check_expr(exponent, expected)
    }

    /// Checks a comparison, making any operand conversion explicit.
    ///
    /// Integers of different types compare after widening both operands
    /// to a type that holds every value of each (see
    /// [`Self::common_int_type`]).
    /// Floats of different widths compare at the wider width. Pointers only
    /// support `==` and `!=` between identical types.
    /// Checks `lhs == rhs` or `lhs != rhs` between sequences, one of them
    /// a range place: as many elements, pairwise equal.
    fn sequence_comparison(
        &self,
        op: &AstOp,
        bin_op: BinOp,
        lhs: Expr,
        rhs: Expr,
        span: Span,
    ) -> SemanticResult<Expr> {
        let invalid = |detail: String| SemanticError::InvalidOperands {
            op: format!("{op:?}"),
            detail,
            span,
        };
        if lhs.ty != rhs.ty {
            return Err(invalid(format!(
                "incompatible types `{}` and `{}`",
                lhs.ty, rhs.ty
            )));
        }
        if !matches!(bin_op, BinOp::Eq | BinOp::Ne) {
            return Err(invalid(format!(
                "ranges only support `==` and `!=`, not `{op:?}`"
            )));
        }
        if lhs.ty.contains_reference(&self.globals.structs.table) {
            return Err(invalid(format!(
                "ranges of references cannot be compared: `{}`",
                lhs.ty
            )));
        }
        Ok(binary(bin_op, Type::Bool, lhs, rhs, span))
    }

    fn comparison(
        &self,
        op: &AstOp,
        bin_op: BinOp,
        lhs: Expr,
        rhs: Expr,
        span: Span,
    ) -> SemanticResult<Expr> {
        let invalid = |detail: String| SemanticError::InvalidOperands {
            op: format!("{op:?}"),
            detail,
            span,
        };
        let (l, r) = (&lhs.ty, &rhs.ty);

        // Tuples and structs compare element-wise with `==` and `!=` only,
        // and without widening: both sides must have the same type. MIR
        // construction evaluates both sides fully before comparing any
        // element.
        if l.is_aggregate() || r.is_aggregate() {
            if l != r {
                return Err(invalid(format!("incompatible types `{l}` and `{r}`")));
            }
            if !matches!(bin_op, BinOp::Eq | BinOp::Ne) {
                let kinds = match l {
                    Type::Struct(_) => "structs",
                    _ => "tuples",
                };
                return Err(invalid(format!(
                    "{kinds} only support `==` and `!=`, not `{op:?}`"
                )));
            }
            if l.contains_reference(&self.globals.structs.table) {
                let kinds = match l {
                    Type::Struct(_) => "structs",
                    _ => "tuples",
                };
                return Err(invalid(format!(
                    "{kinds} containing references cannot be compared: `{l}`"
                )));
            }
            return Ok(binary(bin_op, Type::Bool, lhs, rhs, span));
        }

        // Texts compare as their bytes: UTF-8 has one encoding per text.
        let bytes = Type::slice(Type::UInt(8), Mutability::Not);
        if l.is_str() && r.is_str() {
            if !matches!(bin_op, BinOp::Eq | BinOp::Ne) {
                return Err(invalid(format!(
                    "`str` only supports `==` and `!=`, not `{op:?}`"
                )));
            }
            let as_bytes = |expr: Expr| Expr {
                span: expr.span,
                kind: ExprKind::Cast {
                    kind: CastKind::PtrToPtr,
                    operand: Box::new(expr),
                },
                ty: bytes.clone(),
            };
            return Ok(binary(
                bin_op,
                Type::Bool,
                as_bytes(lhs),
                as_bytes(rhs),
                span,
            ));
        }
        if (l.is_str() && r.is_slice()) || (l.is_slice() && r.is_str()) {
            return Err(invalid(format!(
                "`{l}` and `{r}` are different types; compare the bytes of the `str` with \
                 `.bytes()`"
            )));
        }

        // Slices compare their lengths, then their elements, with `==` and
        // `!=` only: a `[]mut T` as a `[]T`.
        if let (Some((l_elem, _)), Some((r_elem, _))) = (l.as_slice(), r.as_slice()) {
            if l_elem != r_elem {
                return Err(invalid(format!("incompatible types `{l}` and `{r}`")));
            }
            if !matches!(bin_op, BinOp::Eq | BinOp::Ne) {
                return Err(invalid(format!(
                    "slices only support `==` and `!=`, not `{op:?}`"
                )));
            }
            if l_elem.contains_reference(&self.globals.structs.table) {
                return Err(invalid(format!(
                    "slices of references cannot be compared: `{l}`"
                )));
            }
            let shared = Type::slice(l_elem.clone(), Mutability::Not);
            let lhs = convert(lhs, &shared);
            let rhs = convert(rhs, &shared);
            return Ok(binary(bin_op, Type::Bool, lhs, rhs, span));
        }

        if l.is_indirect() || r.is_indirect() {
            if l != r || !matches!(bin_op, BinOp::Eq | BinOp::Ne) {
                return Err(invalid(format!(
                    "operator not supported for `{l}` and `{r}`"
                )));
            }
            return Ok(binary(bin_op, Type::Bool, lhs, rhs, span));
        }

        let common = if l == r && (l.is_integer() || l.is_float() || l.is_bool()) {
            l.clone()
        } else if l.is_integer() && r.is_integer() {
            self.common_int_type(l, r).ok_or_else(|| {
                invalid(format!(
                    "comparison of `{l}` and `{r}` requires an integer wider than \
                     {MAX_INT_WIDTH} bits"
                ))
            })?
        } else if l.is_float() && r.is_float() {
            common_float_type(l, r)
                .ok_or_else(|| invalid(format!("incompatible types `{l}` and `{r}`")))?
        } else {
            return Err(invalid(format!("incompatible types `{l}` and `{r}`")));
        };

        let lhs = widen(lhs, &common);
        let rhs = widen(rhs, &common);
        Ok(binary(bin_op, Type::Bool, lhs, rhs, span))
    }

    /// The type two different integer types are compared at: the wider one
    /// if both have the same signedness, otherwise a signed type one bit
    /// wider than the unsigned operand (or as wide as the signed one, if
    /// wider), so negative values never compare as large unsigned ones.
    /// `None` if no integer is that wide.
    fn common_int_type(&self, lhs: &Type, rhs: &Type) -> Option<Type> {
        let target = self.target();
        let (lw, rw) = (target.int_width(lhs), target.int_width(rhs));
        if lhs.is_signed_integer() == rhs.is_signed_integer() {
            return Some(if rw > lw { rhs.clone() } else { lhs.clone() });
        }
        let (signed, unsigned) = if lhs.is_signed_integer() {
            (lhs, rhs)
        } else {
            (rhs, lhs)
        };
        match (target.int_width(signed), target.int_width(unsigned)) {
            (Some(sw), Some(uw)) if sw <= uw => (uw < MAX_INT_WIDTH).then(|| Type::Int(uw + 1)),
            _ => Some(signed.clone()),
        }
    }
}

/// The type two different float types are compared at, `None` if neither
/// is wider (e.g. `f16` and `bf16`).
fn common_float_type(lhs: &Type, rhs: &Type) -> Option<Type> {
    let (lw, rw) = (lhs.float_width()?, rhs.float_width()?);
    match lw.cmp(&rw) {
        std::cmp::Ordering::Greater => Some(lhs.clone()),
        std::cmp::Ordering::Less => Some(rhs.clone()),
        std::cmp::Ordering::Equal => None,
    }
}

/// Converts `expr` to the numeric type `ty` with an explicit cast, if its
/// type differs.
pub(super) fn widen(expr: Expr, ty: &Type) -> Expr {
    if &expr.ty == ty {
        return expr;
    }
    let kind = if ty.is_float() {
        CastKind::FloatToFloat
    } else {
        CastKind::IntToInt
    };
    Expr {
        span: expr.span,
        ty: ty.clone(),
        kind: ExprKind::Cast {
            kind,
            operand: Box::new(expr),
        },
    }
}

pub(super) fn binary(op: BinOp, ty: Type, lhs: Expr, rhs: Expr, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        ty,
        span,
    }
}

/// Requires both operands of an arithmetic or bitwise operator to have one
/// integer (or, with `allow_float`, float) type.
fn require_same_type(
    op: &AstOp,
    lhs: &Type,
    rhs: &Type,
    allow_float: bool,
    span: Span,
) -> SemanticResult<()> {
    let numeric = |ty: &Type| ty.is_integer() || (allow_float && ty.is_float());
    let detail = if lhs == rhs && numeric(lhs) {
        return Ok(());
    } else if lhs.is_str() || rhs.is_str() {
        // A `str` refers to text it does not own: there is nowhere to put
        // a joined one.
        "a `str` refers to text it does not own, so `str`s cannot be joined or computed on"
            .to_owned()
    } else if lhs.is_indirect() || rhs.is_indirect() {
        format!("operator not supported for `{lhs}` and `{rhs}`")
    } else if numeric(lhs) && numeric(rhs) && lhs.is_float() == rhs.is_float() {
        let kind = if lhs.is_float() { "float" } else { "integer" };
        format!("mixed {kind} types `{lhs}` and `{rhs}`")
    } else if !allow_float {
        format!("integer operands required, got `{lhs}` and `{rhs}`")
    } else {
        format!("cannot combine `{lhs}` and `{rhs}`")
    };
    Err(SemanticError::InvalidOperands {
        op: format!("{op:?}"),
        detail,
        span,
    })
}

/// Requires a shift's value and amount to both be integers.
fn require_shift_operands(
    op: &AstOp,
    value: &Type,
    amount: &Type,
    span: Span,
) -> SemanticResult<()> {
    if value.is_integer() && amount.is_integer() {
        return Ok(());
    }
    Err(SemanticError::InvalidOperands {
        op: format!("{op:?}"),
        detail: format!("expected integer operands, got `{value}` and `{amount}`"),
        span,
    })
}

/// Requires an integer base and an unsigned integer exponent.
fn require_power_operands(base: &Type, exponent: &Type, span: Span) -> SemanticResult<()> {
    let detail = if !base.is_integer() {
        format!("the base must be an integer (floats are not supported yet), got `{base}`")
    } else if exponent.is_indirect() {
        format!(
            "the exponent must be an unsigned integer, got `{exponent}`; \
             did you mean `a * *p` (multiply by a dereference)?"
        )
    } else if !exponent.is_unsigned_integer() {
        format!("the exponent must be an unsigned integer, got `{exponent}`")
    } else {
        return Ok(());
    };
    Err(SemanticError::InvalidOperands {
        op: "Pow".to_owned(),
        detail,
        span,
    })
}
