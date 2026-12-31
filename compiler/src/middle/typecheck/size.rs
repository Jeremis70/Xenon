//! Refuses the types whose size in bytes does not fit in `isize`, whether
//! a value of them is ever made or not.
//!
//! The innermost type that is too large is the one blamed: where it is
//! written, the declaration of a struct whose fields are too large
//! together, or an expression whose type is written nowhere.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, TypeExprKind as Written};
use crate::middle::layout::Layouts;
use crate::middle::thir::visit::{Visitor, walk_expr};
use crate::middle::thir::{Expr, Function};
use crate::source::Span;
use crate::types::Type;

/// An error if `ty`, whose parts were checked, is too large.
pub(super) fn check_size(layouts: &Layouts, ty: &Type, span: Span) -> SemanticResult<()> {
    match layouts.of(ty) {
        Some(_) => Ok(()),
        None => Err(SemanticError::TypeTooLarge {
            ty: ty.clone(),
            span,
        }),
    }
}

/// Checks `ty`, written as `written`, and every type in it, behind
/// references and pointers too. A struct that is too large is blamed where
/// it is declared, not here.
pub(super) fn check_written(
    layouts: &Layouts,
    written: &ast::TypeExpr,
    ty: &Type,
) -> SemanticResult<()> {
    let parts_fit = match (&written.kind, ty) {
        (Written::Array(written, _), Type::Array(elem, _)) => {
            check_written(layouts, written, elem)?;
            layouts.of(elem).is_some()
        }
        (Written::Tuple(written), Type::Tuple(elems)) => {
            for (written, elem) in written.iter().zip(elems) {
                check_written(layouts, written, elem)?;
            }
            elems.iter().all(|elem| layouts.of(elem).is_some())
        }
        (
            Written::Pointer(written, _) | Written::Reference(written, _),
            Type::Pointer(inner, _) | Type::Reference(inner, _),
        ) => return check_written(layouts, written, inner),
        (Written::Slice(written, _), slice) => {
            return match slice.as_slice() {
                Some((elem, _)) => check_written(layouts, written, elem),
                None => Ok(()),
            };
        }
        _ => return Ok(()),
    };
    if parts_fit {
        check_size(layouts, ty, written.span)?;
    }
    Ok(())
}

/// Checks the type of every expression of `function`: those of `[0 repeat
/// n]` or `(a, b)` may be written nowhere.
pub(super) fn check_expressions(layouts: &Layouts, function: &Function) -> SemanticResult<()> {
    let mut sizes = ExprSizes {
        layouts,
        result: Ok(()),
    };
    sizes.visit_function(function);
    sizes.result
}

struct ExprSizes<'a> {
    layouts: &'a Layouts,
    result: SemanticResult<()>,
}

impl<'thir> Visitor<'thir> for ExprSizes<'_> {
    fn visit_expr(&mut self, expr: &'thir Expr) {
        walk_expr(self, expr);
        if self.result.is_ok() {
            self.result = check_size(self.layouts, &expr.ty, expr.span);
        }
    }
}
