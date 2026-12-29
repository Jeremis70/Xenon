//! Fixed-size array literals, indexing, and broadcast assignment.

use num_bigint::BigInt;

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, ExprKind as Ast};
use crate::middle::ops::{BinOp, CastKind, IndirectionKind};
use crate::middle::thir::{EmptyWalk, Expr, ExprKind, Literal, RangeEnd, Stmt, StmtKind};
use crate::source::Span;
use crate::types::{MAX_INT_WIDTH, Mutability, Type};

use super::expr::needs_context;
use super::place::{deref_n, deref_to_elements, levels};
use super::tuple::binding_expr;
use super::{FnCtxt, LastOf};

impl FnCtxt<'_, '_> {
    pub(super) fn check_array(
        &mut self,
        elems: &[ast::Expr],
        expected: Option<&Type>,
        span: Span,
    ) -> SemanticResult<Expr> {
        let mut inferred = None;
        let elem_ty = match expected {
            Some(Type::Array(elem, len)) => {
                if elems.len() != *len as usize {
                    return Err(SemanticError::ArrayLengthMismatch {
                        expected: *len,
                        found: elems.len(),
                        span,
                    });
                }
                (**elem).clone()
            }
            _ => {
                let (position, first) = elems
                    .iter()
                    .enumerate()
                    .find(|(_, elem)| !needs_context(elem))
                    .or_else(|| elems.iter().enumerate().next())
                    .ok_or(SemanticError::EmptyArrayWithoutType { span })?;
                let first = self.check_expr(first, None)?;
                let ty = first.ty.clone();
                inferred = Some((position, first));
                ty
            }
        };
        let elems = elems
            .iter()
            .enumerate()
            .map(|(position, elem)| match &inferred {
                Some((index, expr)) if *index == position => Ok(expr.clone()),
                _ => self.check_expr_has_type(elem, &elem_ty),
            })
            .collect::<SemanticResult<Vec<_>>>()?;
        let len = u32::try_from(elems.len()).map_err(|_| SemanticError::ArrayLengthMismatch {
            expected: u32::MAX,
            found: elems.len(),
            span,
        })?;
        Ok(Expr {
            ty: Type::Array(Box::new(elem_ty), len),
            kind: ExprKind::Array(elems),
            span,
        })
    }

    /// Checks `base[index]`: an element of an array or of elements, or a
    /// range of them.
    pub(super) fn check_index(
        &mut self,
        base: Expr,
        index: &ast::Expr,
        span: Span,
    ) -> SemanticResult<Expr> {
        let base = deref_to_elements(base);
        // Elements are numbered as they lie, not as a walk visits them.
        if let ExprKind::Walk { range_span, .. } = base.kind {
            return Err(SemanticError::WalkIndexed { span: range_span });
        }
        let (ty, len) = match &base.ty {
            Type::Array(elem, len) => ((**elem).clone(), Some(*len)),
            Type::Elements(elem) => ((**elem).clone(), None),
            Type::Text if matches!(index.kind, Ast::Range(_)) => (Type::Text, None),
            Type::Text => return Err(SemanticError::StrIndex { span }),
            _ => return Err(SemanticError::IndexOfNonArray { ty: base.ty, span }),
        };
        if let Ast::Range(range) = &index.kind {
            return self.check_range(base, range, index.span, span);
        }
        let index = self.within_brackets(&base, |cx| cx.check_expr(index, Some(&Type::ISize)))?;
        if !index.ty.is_integer() {
            return Err(SemanticError::InvalidArrayIndex {
                ty: index.ty,
                span: index.span,
            });
        }
        let value = match &index.kind {
            ExprKind::Unary {
                op: crate::middle::ops::UnOp::Neg,
                operand,
            } => operand.as_int().map(|value| -value),
            _ => index.as_int().cloned(),
        };
        if let (Some(value), Some(len)) = (value, len)
            && (value < BigInt::from(0) || value >= BigInt::from(len))
        {
            return Err(SemanticError::ArrayIndexOutOfBounds {
                index: value,
                len,
                span: index.span,
            });
        }
        // Widen before comparing with the length, even for narrow integer indices.
        let wide = self.index_type(&[&index], len.is_some(), false)?;
        let index = widen_to(index, &wide);
        Ok(Expr {
            kind: ExprKind::Index {
                base: Box::new(base),
                index: Box::new(index),
            },
            ty,
            span,
        })
    }

    /// Checks `f` inside the `[]` of `base`, where `last` is its last index.
    fn within_brackets<T>(
        &mut self,
        base: &Expr,
        f: impl FnOnce(&mut Self) -> SemanticResult<T>,
    ) -> SemanticResult<T> {
        self.lasts.push(match (&base.ty, &base.kind) {
            (Type::Array(_, len), _) => LastOf::Array(base.ty.clone(), *len),
            // The elements of a slice: its length is the slice's.
            (_, ExprKind::Deref(slice)) if self.index_list && slice.ty.is_view() => {
                LastOf::Length(Expr {
                    kind: ExprKind::Cast {
                        kind: CastKind::SliceLength,
                        operand: slice.clone(),
                    },
                    ty: Type::USize,
                    span: base.span,
                })
            }
            _ => LastOf::Elements,
        });
        // Brackets inside an index are no index list, and no slice.
        let index_list = std::mem::replace(&mut self.index_list, false);
        let slicing = std::mem::replace(&mut self.slicing, false);
        let result = f(self);
        self.index_list = index_list;
        self.slicing = slicing;
        self.lasts.pop();
        result
    }

    /// `bound` as a value of `ty` when it is a literal that fits the
    /// unsigned `ty`; `bound` otherwise.
    fn literal_like(&self, bound: Expr, ty: &Type) -> Expr {
        match (&bound.kind, ty) {
            (ExprKind::Literal(Literal::Int(value)), Type::UInt(_) | Type::USize)
                if bound.ty != *ty
                    && self
                        .int_literal(value.clone(), ty.clone(), bound.span)
                        .is_ok() =>
            {
                Expr {
                    ty: ty.clone(),
                    ..bound
                }
            }
            _ => bound,
        }
    }

    /// The integer type indices of `indices`' types are compared with a
    /// length in: wide enough to hold all of them and every length, an
    /// array's (`u32`) or any (`usize`). With `plus_one`, one more than any
    /// of them too. An error if no supported integer is that wide.
    fn index_type(&self, indices: &[&Expr], array: bool, plus_one: bool) -> SemanticResult<Type> {
        let signed = indices.iter().any(|index| index.ty.is_signed_integer());
        let mut width = if array {
            32
        } else {
            self.target().pointer_width()
        } + u32::from(signed)
            + u32::from(plus_one);
        for index in indices {
            let bits = self.target().int_width(&index.ty).ok_or_else(|| {
                SemanticError::InvalidArrayIndex {
                    ty: index.ty.clone(),
                    span: index.span,
                }
            })?;
            let bits =
                bits + u32::from(signed && !index.ty.is_signed_integer()) + u32::from(plus_one);
            if bits > MAX_INT_WIDTH {
                return Err(SemanticError::CheckTooWide {
                    what: "index",
                    ty: index.ty.clone(),
                    span: index.span,
                });
            }
            width = width.max(bits);
        }
        Ok(if signed {
            Type::Int(width)
        } else {
            Type::UInt(width)
        })
    }

    /// Checks `base[range]`, a range of elements.
    ///
    /// A range that runs up one element at a time is an
    /// [`ExprKind::Range`]: a place that can be sliced. Any other is an
    /// [`ExprKind::Walk`] of the ascending range it lies in. The direction
    /// is the one a `for` loop over the range has:
    /// [`range_direction`](super::for_loop::range_direction).
    fn check_range(
        &mut self,
        base: Expr,
        range: &ast::RangeExpr,
        range_span: Span,
        span: Span,
    ) -> SemanticResult<Expr> {
        let ty = base.ty.subrange_ty().expect("checked by the caller");
        let direction = super::for_loop::range_direction(range, range_span, self.slicing)?;
        let descending = direction.descending;
        // Down from a bare `last`: the hull runs to the end, and no `last`
        // is computed, so a walk of no elements is empty.
        let from_last = matches!(range.start.kind, Ast::Last);
        let to_end = range.inclusive && matches!(range.end.kind, Ast::Last);
        let check_bound = |cx: &mut Self, bound: &ast::Expr| {
            // A bare `last` bound computes no `last` of no elements: the
            // range is empty there.
            if matches!(bound.kind, Ast::Last) {
                match cx.lasts.last() {
                    Some(LastOf::Array(_, 0)) => {
                        return cx.int_literal(BigInt::from(0), Type::USize, bound.span);
                    }
                    Some(LastOf::Elements) => {
                        return Ok(Expr {
                            kind: ExprKind::LastIndex { or_zero: true },
                            ty: Type::USize,
                            span: bound.span,
                        });
                    }
                    _ => {}
                }
            }
            let bound = cx.check_expr(bound, Some(&Type::ISize))?;
            if bound.ty.is_integer() {
                Ok(bound)
            } else {
                Err(SemanticError::InvalidArrayIndex {
                    ty: bound.ty,
                    span: bound.span,
                })
            }
        };
        let (start, end) = self.within_brackets(&base, |cx| {
            let start = check_bound(cx, &range.start)?;
            let end = if to_end {
                None
            } else {
                Some(check_bound(cx, &range.end)?)
            };
            Ok((start, end))
        })?;
        // A literal bound takes the type of an unsigned other one: `last to
        // 0` compares two `usize`s.
        let (start, end) = match end {
            Some(end) => {
                let start = self.literal_like(start, &end.ty);
                let end = self.literal_like(end, &start.ty);
                (start, Some(end))
            }
            None => (start, None),
        };
        let constants = (
            start.as_int().cloned(),
            end.as_ref().and_then(Expr::as_int).cloned(),
        );
        // `last until -1`, as a loop over numbers would be written.
        if descending
            && !range.inclusive
            && let Some(bound) = &constants.1
            && *bound < BigInt::ZERO
        {
            return Err(SemanticError::NegativeUntil {
                bound: bound.clone(),
                span: range.end.span,
            });
        }
        // A range up from past its end is empty or a trap: never a walk
        // down.
        if !descending
            && let (Some(first), Some(last)) = &constants
            && first > last
        {
            // Constants the source does not show, such as an array's
            // length: `a[b.length to 2]`.
            return Err(if self.slicing || range.step.is_some() {
                SemanticError::SliceNotAscending { span: range_span }
            } else {
                SemanticError::RangeNeedsStep { span: range_span }
            });
        }
        let bounds: Vec<&Expr> = std::iter::once(&start).chain(&end).collect();
        // `s until e` down starts at `e + 1`: one more bit holds it for any
        // `e`, which must fail the bounds check, not wrap to 0 before it.
        let wide = self.index_type(
            &bounds,
            matches!(base.ty, Type::Array(..)),
            descending && !range.inclusive,
        )?;
        let one = |span| Expr {
            kind: ExprKind::Literal(Literal::Int(BigInt::from(1))),
            ty: wide.clone(),
            span,
        };
        let start = widen_to(start, &wide);
        let end = end.map(|end| widen_to(end, &wide));
        // The ascending range the elements lie in.
        let (hull_start, hull_end) = match (descending, end) {
            (false, None) => (start, RangeEnd::Length),
            (false, Some(end)) if range.inclusive => (start, RangeEnd::Inclusive(Box::new(end))),
            (false, Some(end)) => (start, RangeEnd::Exclusive(Box::new(end))),
            // `s to e` down: `e to s` up; `s until e` down: past `e` to `s`.
            // `last to last` down: the last element, or none of none.
            (true, None) if from_last => (start, RangeEnd::Length),
            (true, None) => return Err(SemanticError::SliceNotAscending { span: range_span }),
            (true, Some(end)) => {
                let low = if range.inclusive {
                    end
                } else {
                    let span = end.span;
                    super::operator::binary(BinOp::AddWrapping, wide.clone(), end, one(span), span)
                };
                let high = if from_last {
                    RangeEnd::Length
                } else {
                    RangeEnd::Inclusive(Box::new(start))
                };
                (low, high)
            }
        };
        let hull = Expr {
            kind: ExprKind::Range {
                base: Box::new(base),
                start: Box::new(hull_start),
                // Down, the written start is the hull's end.
                end_first: descending && matches!(hull_end, RangeEnd::Inclusive(_)),
                end: hull_end,
            },
            ty: ty.clone(),
            span,
        };
        let step = Some(direction.magnitude).filter(|magnitude| *magnitude != BigInt::from(1));
        if !descending && step.is_none() {
            return Ok(hull);
        }
        let step = step
            .map(|magnitude| self.int_literal(magnitude, Type::USize, range_span))
            .transpose()?;
        Ok(Expr {
            kind: ExprKind::Walk {
                hull: Box::new(hull),
                step: step.map(Box::new),
                descending,
                empty: if descending && !range.inclusive {
                    EmptyWalk::Until
                } else {
                    EmptyWalk::Hull
                },
                range_span,
            },
            ty,
            span,
        })
    }

    pub(super) fn check_multi_index_assign(
        &mut self,
        target: &ast::Expr,
        value: &ast::Expr,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        let Ast::Index { base, indices } = &target.kind else {
            return Err(SemanticError::NotAPlaceExpression { span });
        };
        if let Some(range) = indices
            .iter()
            .find(|index| matches!(index.kind, Ast::Range(_)))
            .filter(|_| indices.len() > 1)
        {
            return Err(SemanticError::NotSupportedYet {
                what: "a range in an index list",
                span: range.span,
            });
        }
        // Of a slice, its elements: the reference to them saved below is the
        // slice as it is now, even if the value assigns the slice anew.
        let base = deref_to_elements(self.check_place(base)?);
        let first = indices
            .first()
            .ok_or(SemanticError::NotAPlaceExpression { span })?;
        // The first element, on the path as written, picks the level every
        // element is written at and checks that it can be written: the
        // other elements share its base and its types.
        let probe = self.check_index(base.clone(), first, span)?;
        let depth = levels(&probe.ty).len();
        let (probe, value) = self.check_assignment(probe, value)?;
        let level = depth - levels(&probe.ty).len();

        // Each target is located and bounds-checked before the value is
        // evaluated: the base once, through a reference, and each index
        // into a temporary. The writes then go through that one reference,
        // so no two element references are live at once.
        let base_ty = base.ty.clone();
        let mutability = if level == 0 {
            Mutability::Mut
        } else {
            Mutability::Not
        };
        // The `&mut` is two-phase: the value may still read the array, and
        // the writes activate it.
        let pointer = Expr {
            ty: Type::Reference(Box::new(base_ty.clone()), mutability),
            span,
            kind: ExprKind::AddressOf {
                kind: IndirectionKind::Reference,
                place: Box::new(base),
                two_phase: mutability.is_mut(),
            },
        };
        let base = self.array_temp(pointer, out);
        let base = Expr {
            kind: ExprKind::Deref(Box::new(base)),
            ty: base_ty,
            span,
        };
        let mut places = Vec::with_capacity(indices.len());
        for index in indices {
            self.index_list = true;
            let element = self.check_index(base.clone(), index, span);
            self.index_list = false;
            let element = element?;
            let ExprKind::Index { base, index } = element.kind else {
                return Err(SemanticError::NotAPlaceExpression { span });
            };
            let index = self.array_temp(*index, out);
            let element = Expr {
                kind: ExprKind::Index {
                    base,
                    index: Box::new(index),
                },
                ..element
            };
            // Only the bounds check of this reference matters: it is never
            // used, so it borrows nothing past this point.
            let check = Expr {
                ty: Type::Reference(Box::new(element.ty.clone()), Mutability::Not),
                span,
                kind: ExprKind::AddressOf {
                    kind: IndirectionKind::Reference,
                    place: Box::new(element.clone()),
                    two_phase: false,
                },
            };
            self.array_temp(check, out);
            places.push(deref_n(element, level));
        }
        let value = self.array_temp(value, out);
        for place in places {
            out.push(Stmt {
                kind: StmtKind::Assign {
                    place,
                    value: value.clone(),
                },
                span,
            });
        }
        Ok(())
    }

    fn array_temp(&mut self, init: Expr, out: &mut Vec<Stmt>) -> Expr {
        let span = init.span;
        let binding = self.declare_temp(init.ty.clone(), span);
        let value = binding_expr(binding, init.ty.clone(), span);
        out.push(Stmt {
            kind: StmtKind::Let {
                binding,
                init: Some(init),
            },
            span,
        });
        value
    }
}

/// Whether `expr` mentions `last` of the brackets it is in, not of
/// brackets inside it: anywhere but in the indices of a nested `[]`.
///
/// Every kind is listed, with no catch-all, so that a new one that holds
/// expressions does not compile until it is searched too.
pub(super) fn mentions_last(expr: &ast::Expr) -> bool {
    let any = |exprs: &[ast::Expr]| exprs.iter().any(mentions_last);
    match &expr.kind {
        Ast::Last => true,
        Ast::Group(inner)
        | Ast::AddressOf(inner)
        | Ast::Deref(inner)
        | Ast::UnaryOp { operand: inner, .. }
        | Ast::Cast { operand: inner, .. }
        | Ast::Field { base: inner, .. }
        | Ast::Member { base: inner, .. } => mentions_last(inner),
        // The base is outside the nested brackets; the indices are theirs.
        Ast::Index { base, .. } => mentions_last(base),
        Ast::Range(range) => mentions_last(&range.start) || mentions_last(&range.end),
        Ast::BinOp { lhs, rhs, .. } => mentions_last(lhs) || mentions_last(rhs),
        Ast::IfElse {
            condition,
            then_branch,
            else_branch,
        } => mentions_last(condition) || mentions_last(then_branch) || mentions_last(else_branch),
        Ast::Tuple(elems) | Ast::Array(elems) | Ast::Call { args: elems, .. } => any(elems),
        Ast::Comprehension(array) => {
            mentions_last(&array.value)
                || match &array.header {
                    ast::ComprehensionHeader::Repeat(count) => mentions_last(count),
                    ast::ComprehensionHeader::For(header) => for_mentions_last(header),
                }
        }
        Ast::NamedCall { args, .. } => args.iter().any(|arg| mentions_last(&arg.value)),
        Ast::MethodCall(call) => {
            mentions_last(&call.receiver)
                || any(&call.args)
                || call.named.iter().any(|arg| mentions_last(&arg.value))
        }
        Ast::Int(_)
        | Ast::Bool(_)
        | Ast::Str(_)
        | Ast::Float(_)
        | Ast::Address(_)
        | Ast::Ident(_)
        | Ast::Wildcard => false,
    }
}

/// Whether an expression of `header` mentions `last`: see [`mentions_last`].
fn for_mentions_last(header: &ast::ForHeader) -> bool {
    let iterable = match &header.iterable {
        ast::ForIterable::Range(range) => mentions_last(&range.start) || mentions_last(&range.end),
        ast::ForIterable::Value(value) => mentions_last(value),
    };
    iterable
        || header.clauses.iter().any(|clause| match clause {
            ast::ForClause::With { .. } => false,
            ast::ForClause::Where(condition) | ast::ForClause::While(condition) => {
                mentions_last(condition)
            }
        })
}

/// `expr` converted to the integer type `ty`, which holds all its values.
fn widen_to(expr: Expr, ty: &Type) -> Expr {
    if expr.ty == *ty {
        return expr;
    }
    Expr {
        span: expr.span,
        ty: ty.clone(),
        kind: ExprKind::Cast {
            kind: CastKind::IntToInt,
            operand: Box::new(expr),
        },
    }
}
