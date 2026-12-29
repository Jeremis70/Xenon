//! Checking of explicit conversions `operand as Type`.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast;
use crate::middle::cast::{cannot_trap, cast_kind};
use crate::middle::ops::CastKind;
use crate::middle::thir::{Expr, ExprKind};
use crate::source::Span;
use crate::types::{MAX_INT_WIDTH, StructTable, Type};

use super::FnCtxt;
use super::literal::literal_class;
use super::place::{deref_n, deref_to, levels};

impl FnCtxt<'_, '_> {
    /// Checks `operand as ty`.
    ///
    /// A reference operand cast to a pointer, `&T as *T` or
    /// `&mut T as *mut T`, gives the address it holds. Between
    /// integers, the target must hold every value of the operand's type:
    /// such a cast cannot fail. An untyped literal operand takes the target
    /// type when it can, so `300 as u8` is range-checked like
    /// `let u8 x = 300;`. Any other operand is checked without expectation:
    /// the cast does not reach into it.
    pub(super) fn check_cast(
        &mut self,
        operand: &ast::Expr,
        ty: &ast::TypeExpr,
        span: Span,
    ) -> SemanticResult<Expr> {
        let ty = &self.resolve_ty(ty)?;
        let hint = literal_class(operand)
            .filter(|class| class.accepts(ty))
            .map(|_| ty);
        let operand = self.check_expr_raw(operand, hint)?;
        // `&T as *T` and `&mut T as *mut T` take the address the reference
        // holds, at the first level of the operand that is that reference.
        if let Type::Pointer(pointee, mutability) = ty
            && let Some(level) = levels(&operand.ty).iter().position(
                |level| matches!(level, Type::Reference(inner, m) if inner == pointee && m == mutability),
            )
        {
            return Ok(Expr {
                ty: ty.clone(),
                kind: ExprKind::Cast {
                    kind: CastKind::PtrToPtr,
                    operand: Box::new(deref_n(operand, level)),
                },
                span,
            });
        }
        let written = operand.ty.clone();
        let operand = deref_to(operand, hint);
        let from = &operand.ty;
        let Some(kind) = cast_kind(from, ty) else {
            // A reference that casts to no pointer is reported as written.
            let from = if matches!(written, Type::Reference(..)) && matches!(ty, Type::Pointer(..))
            {
                &written
            } else {
                from
            };
            return Err(SemanticError::InvalidCast {
                from: from.clone(),
                to: ty.clone(),
                note: invalid_cast_note(from, ty, &self.globals.structs.table),
                span,
            });
        };
        if kind == CastKind::IntToInt && !cannot_trap(kind, from, ty, self.target()) {
            return Err(self.narrowing_cast(from, ty, span));
        }
        Ok(converted(operand, kind, ty, span))
    }

    /// The error for `from as to`, between integers, when `to` does not
    /// hold every value of `from`.
    fn narrowing_cast(&self, from: &Type, to: &Type, span: Span) -> SemanticError {
        let width = self.width(to);
        // `truncate` never widens: `i8` to `u32` goes through `i32`.
        let truncate = if self.width(from) < width {
            let signed = if *to == Type::USize {
                Type::ISize
            } else {
                Type::Int(width)
            };
            format!("`{to}.truncate(x as {signed})`")
        } else {
            format!("`{to}.truncate(x)`")
        };
        SemanticError::NarrowingCast {
            from: from.clone(),
            to: to.clone(),
            truncate,
            width,
            span,
        }
    }

    /// The width of the integer type `ty`.
    fn width(&self, ty: &Type) -> u32 {
        self.target().int_width(ty).unwrap_or(0)
    }

    /// Checks `ty.name(args)`, a function of a built-in type. Integer types
    /// have two, conversions of any integer:
    ///
    /// - `T.checked(x)` traps if `T` does not hold `x`;
    /// - `T.truncate(x)` keeps the low bits of `x`, where `T` is not wider.
    ///
    /// `x` is typed on its own, except that a literal must fit `T`.
    pub(super) fn check_type_call(
        &mut self,
        ty: Type,
        name: &str,
        name_span: Span,
        args: &[ast::Expr],
        span: Span,
    ) -> SemanticResult<Expr> {
        let (function, kind) = match name {
            "checked" if ty.is_integer() => ("checked", CastKind::IntToInt),
            "truncate" if ty.is_integer() => ("truncate", CastKind::Truncate),
            _ => {
                return Err(SemanticError::UnknownTypeFunction {
                    has_any: ty.is_integer(),
                    ty,
                    name: name.to_owned(),
                    span: name_span,
                });
            }
        };
        let [arg] = args else {
            return Err(SemanticError::ArgumentCountMismatch {
                name: format!("{ty}.{function}"),
                expected: 1,
                got: args.len(),
                span,
            });
        };
        let hint = literal_class(arg)
            .filter(|class| class.accepts(&ty))
            .map(|_| &ty);
        let operand = self.check_expr(arg, hint)?;
        let from = &operand.ty;
        if !from.is_integer() {
            return Err(SemanticError::IntegerConversion {
                to: ty,
                function,
                found: from.clone(),
                span: operand.span,
            });
        }
        if kind == CastKind::Truncate && self.width(&ty) > self.width(from) {
            let instead = if cannot_trap(CastKind::IntToInt, from, &ty, self.target()) {
                format!("use `x as {ty}`, which always fits")
            } else {
                format!("use `{ty}.checked(x)` to trap if it doesn't fit")
            };
            return Err(SemanticError::WideningTruncate {
                from: from.clone(),
                to: ty,
                instead,
                span,
            });
        }
        // The check compares in a type one bit wider than both.
        if kind == CastKind::IntToInt && !cannot_trap(kind, from, &ty, self.target()) {
            for wide in [from, &ty] {
                if self.width(wide) == MAX_INT_WIDTH {
                    return Err(SemanticError::CheckTooWide {
                        what: "conversion",
                        ty: wide.clone(),
                        span,
                    });
                }
            }
        }
        Ok(converted(operand, kind, &ty, span))
    }
}

/// `operand` converted to `ty`, itself if it has that type.
fn converted(operand: Expr, kind: CastKind, ty: &Type, span: Span) -> Expr {
    if operand.ty == *ty {
        return operand;
    }
    Expr {
        ty: ty.clone(),
        kind: ExprKind::Cast {
            kind,
            operand: Box::new(operand),
        },
        span,
    }
}

/// A hint for a cast that [`cast_kind`] rejects.
fn invalid_cast_note(from: &Type, to: &Type, structs: &StructTable) -> Option<&'static str> {
    let pointer = |ty: &Type| matches!(ty, Type::Pointer(..));
    if matches!(from, Type::Reference(..)) && pointer(to) {
        Some("a `&T` casts only to `*T`, and a `&mut T` only to `*mut T`")
    } else if to.is_str() {
        Some("nothing casts to `str`, which is always valid UTF-8: text comes from a literal")
    } else if to.contains_reference(structs) {
        Some("nothing casts to a reference")
    } else if from.contains_reference(structs) {
        Some("references cannot be cast")
    } else if to.is_bool() {
        Some("nothing casts to `bool`; compare, as in `x != 0`")
    } else if from.is_bool() && to.is_integer() {
        Some("it does not hold both 0 and 1")
    } else if from.is_bool() {
        Some("`bool` only casts to integers")
    } else if (pointer(from) && to.is_integer()) || (from.is_integer() && pointer(to)) {
        Some("pointers only convert to and from `usize`; cast through `usize`")
    } else {
        None
    }
}
