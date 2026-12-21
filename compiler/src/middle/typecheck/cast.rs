//! Checking of explicit conversions `operand as Type`.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast;
use crate::middle::cast::cast_kind;
use crate::middle::ops::CastKind;
use crate::middle::thir::{Expr, ExprKind};
use crate::source::Span;
use crate::types::{StructTable, Type};

use super::FnCtxt;
use super::literal::literal_class;
use super::place::{deref_n, deref_to, levels};

impl FnCtxt<'_, '_> {
    /// Checks `operand as ty`.
    ///
    /// A reference operand cast to a pointer, `&T as *T` or
    /// `&mut T as *mut T`, gives the address it holds. An untyped literal
    /// operand takes the target type when it can, so
    /// `300 as u8` is range-checked like `let u8 x = 300;`. Any other
    /// operand is checked without expectation: the cast does not reach into
    /// it.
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
        if from == ty {
            return Ok(operand);
        }
        Ok(Expr {
            ty: ty.clone(),
            kind: ExprKind::Cast {
                kind,
                operand: Box::new(operand),
            },
            span,
        })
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
    } else if from.is_bool() || to.is_bool() {
        Some("`bool` has no casts; compare with `==` or use a conditional expression")
    } else if (pointer(from) && to.is_integer()) || (from.is_integer() && pointer(to)) {
        Some("pointers only convert to and from `usize`; cast through `usize`")
    } else {
        None
    }
}
