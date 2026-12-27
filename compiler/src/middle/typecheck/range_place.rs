//! Range places: `a[range]` without `@`, the elements of a range one by one,
//! in any direction or step.
//!
//! They are copied into each other, compared, and looped over (see
//! `for_loop.rs`), never held: a copy needs no buffer, so only the shapes
//! that can be copied in place are allowed. Two ranges that share no
//! element are copied in any order; two that may, both up (or both down)
//! one element at a time, are copied in the direction that reads each
//! element before storing over it, as `memmove` does. Any other shape that
//! may share elements is refused.

use std::collections::BTreeSet;

use num_bigint::BigInt;

use crate::error::{SemanticError, SemanticResult, WriteAccess};
use crate::frontend::ast::{self, ExprKind as Ast};
use crate::middle::ops::CastKind;
use crate::middle::thir::{Expr, ExprKind, Overlap, RangeEnd, StmtKind};
use crate::source::Span;
use crate::types::Type;

use super::FnCtxt;
use super::expr::Access;
use super::place::{deref_all, deref_to_elements, whole_range};

/// The most elements whose positions are compared one by one to tell
/// whether two constant ranges share any.
const COMPARED_ELEMENTS: usize = 4096;

/// Whether `expr` is a range place as written: `a[range]`.
pub(super) fn is_range_place(expr: &ast::Expr) -> bool {
    match &expr.kind {
        Ast::Group(inner) => is_range_place(inner),
        Ast::Index { indices, .. } => {
            matches!(indices.as_slice(), [index] if matches!(index.kind, Ast::Range(_)))
        }
        _ => false,
    }
}

/// The first range place among the elements of the tuple `expr`, or `expr`
/// itself.
pub(super) fn find_range_place(expr: &ast::Expr) -> Option<&ast::Expr> {
    match &expr.kind {
        _ if is_range_place(expr) => Some(expr),
        Ast::Group(inner) => find_range_place(inner),
        Ast::Tuple(elems) => elems.iter().find_map(find_range_place),
        _ => None,
    }
}

impl FnCtxt<'_, '_> {
    /// Checks `expr` as elements one by one: a range place, or every
    /// element of an array or slice. `expected` types the literals of
    /// anything else.
    pub(super) fn check_sequence(
        &mut self,
        expr: &ast::Expr,
        access: Access,
        expected: Option<&Type>,
    ) -> SemanticResult<Expr> {
        let sequence = match &expr.kind {
            Ast::Group(inner) => return self.check_sequence(inner, access, expected),
            Ast::Index { base, indices } if is_range_place(expr) => {
                let base = self.check_base(base, access)?;
                self.check_index(base, &indices[0], expr.span)?
            }
            _ => {
                let value = match expected {
                    Some(expected) => self.check_expr(expr, Some(expected))?,
                    None => self.check_expr_raw(expr, None)?,
                };
                let value = deref_all(value);
                let elements = deref_to_elements(value);
                match &elements.ty {
                    Type::Array(..) | Type::Elements(_) => whole_range(elements),
                    Type::Text => elements,
                    _ => {
                        return Err(SemanticError::NotASequence {
                            ty: elements.ty,
                            span: expr.span,
                        });
                    }
                }
            }
        };
        if sequence.ty == Type::Text {
            return Err(SemanticError::RangePlaceOfStr { span: expr.span });
        }
        Ok(sequence)
    }

    /// Checks the operands of a comparison, one of them a range place, as
    /// sequences. The other one's literals get its element type.
    pub(super) fn check_sequence_pair(
        &mut self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
    ) -> SemanticResult<(Expr, Expr)> {
        if is_range_place(lhs) {
            let lhs = self.check_sequence(lhs, Access::Value, None)?;
            let expected = self.like(&lhs, rhs);
            let rhs = self.check_sequence(rhs, Access::Value, Some(&expected))?;
            Ok((lhs, rhs))
        } else {
            let rhs = self.check_sequence(rhs, Access::Value, None)?;
            let expected = self.like(&rhs, lhs);
            let lhs = self.check_sequence(lhs, Access::Value, Some(&expected))?;
            Ok((lhs, rhs))
        }
    }

    /// Checks `target = value` where `target` is a range place: a copy of
    /// the elements of `value`, a range place, an array or a slice.
    pub(super) fn check_copy(
        &mut self,
        target: &ast::Expr,
        value: &ast::Expr,
        span: Span,
    ) -> SemanticResult<StmtKind> {
        let dst = self.check_sequence(target, Access::Place, None)?;
        self.check_writable(hull(&dst), WriteAccess::Assign, false)?;
        let expected = self.like(&dst, value);
        let src = self.check_sequence(value, Access::Value, Some(&expected))?;
        if dst.ty != src.ty {
            return Err(SemanticError::TypeMismatch {
                expected: dst.ty.to_string(),
                found: src.ty.to_string(),
                span: value.span,
            });
        }
        if let (Some(to), Some(from)) = (constant_count(&dst), constant_count(&src))
            && to != from
        {
            return Err(SemanticError::RangeLengthMismatch {
                target: to,
                value: from,
                span,
            });
        }
        let blocks = !dst.ty.contains_reference(&self.globals.structs.table);
        let overlap =
            overlap(&dst, &src, blocks).ok_or(SemanticError::RangesMayOverlap { span })?;
        Ok(StmtKind::CopyElements { dst, src, overlap })
    }

    /// What `other`, compared with or copied to `sequence`, is expected to
    /// be: elements of its type, as many as an array literal has, else as
    /// many as `sequence` has when known, else a slice. Lengths are compared
    /// after.
    fn like(&mut self, sequence: &Expr, other: &ast::Expr) -> Type {
        let elem = sequence
            .ty
            .elem_ty()
            .cloned()
            .expect("a sequence has elements");
        if let Some(len) = self.literal_len(other) {
            return Type::Array(Box::new(elem), len);
        }
        match constant_count(sequence).and_then(|count| u32::try_from(count).ok()) {
            Some(count) => Type::Array(Box::new(elem), count),
            None => Type::slice(elem, crate::types::Mutability::Not),
        }
    }

    /// The number of elements of the array literal `expr`, if it is one, or
    /// a conditional whose first branch is one.
    pub(super) fn literal_len(&mut self, expr: &ast::Expr) -> Option<u32> {
        match &expr.kind {
            Ast::Array(elems) => u32::try_from(elems.len()).ok(),
            Ast::Comprehension(array) => self.comprehension_len(array),
            Ast::Group(inner) => self.literal_len(inner),
            Ast::IfElse { then_branch, .. } => self.literal_len(then_branch),
            _ => None,
        }
    }
}

/// The contiguous range a range place lies in.
pub(super) fn hull(sequence: &Expr) -> &Expr {
    match &sequence.kind {
        ExprKind::Walk { hull, .. } => hull,
        _ => sequence,
    }
}

/// How the elements of `dst` and `src` may share elements, if they can be
/// copied in place: `None` when a copy would need a buffer.
///
/// `blocks` says the elements hold no reference, so that two ranges by one
/// in the same direction are copied as blocks of memory, with `memmove`,
/// which compares their addresses: then where they lie need not be known.
fn overlap(dst: &Expr, src: &Expr, blocks: bool) -> Option<Overlap> {
    let (dst_hull, src_hull) = (hull(dst), hull(src));
    let (ExprKind::Range { base: dst_base, .. }, ExprKind::Range { base: src_base, .. }) =
        (&dst_hull.kind, &src_hull.kind)
    else {
        return Some(Overlap::None);
    };
    if !may_alias(dst_base, src_base) {
        return Some(Overlap::None);
    }
    let (dst_step, dst_down) = shape(dst);
    let (src_step, src_down) = shape(src);
    let by_one_alike = !dst_step && !src_step && dst_down == src_down;
    // Positions compare only in one coordinate system: the same elements.
    // Else only a `memmove` can find the direction.
    if !same_shape(dst_base, src_base) {
        return (by_one_alike && blocks).then_some(Overlap::SameDirection);
    }
    if same_place(dst_base, src_base)
        && let (Some(to), Some(from)) = (positions(dst), positions(src))
        && to.is_disjoint(&from)
    {
        return Some(Overlap::None);
    }
    by_one_alike.then_some(Overlap::SameDirection)
}

/// Whether `sequence` has a step, and whether it runs down.
fn shape(sequence: &Expr) -> (bool, bool) {
    match &sequence.kind {
        ExprKind::Walk {
            step, descending, ..
        } => (step.is_some(), *descending),
        _ => (false, false),
    }
}

/// Whether the places `a` and `b` may be the same memory as far as the
/// program can make them so. Places reached through different references,
/// or one through a reference and one not, are different: the borrow
/// checker refuses a write through one while the other is in use. A raw
/// pointer may lead anywhere.
fn may_alias(a: &Expr, b: &Expr) -> bool {
    if through_pointer(a) || through_pointer(b) {
        return true;
    }
    match (&a.kind, &b.kind) {
        (ExprKind::Binding(a), ExprKind::Binding(b)) => a == b,
        (ExprKind::Deref(a), ExprKind::Deref(b)) => may_be_same_slot(a, b),
        (ExprKind::Field { base: a, index: i }, ExprKind::Field { base: b, index: j }) => {
            i == j && may_alias(a, b)
        }
        (
            ExprKind::Field { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Range { base, .. },
            _,
        ) => may_alias(base, b),
        (
            _,
            ExprKind::Field { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Range { base, .. },
        ) => may_alias(a, base),
        _ => false,
    }
}

/// Whether the place `expr` is reached through a raw pointer.
fn through_pointer(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Deref(pointer) => {
            matches!(pointer.ty, Type::Pointer(..)) || through_pointer(pointer)
        }
        ExprKind::Field { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::Range { base, .. } => through_pointer(base),
        _ => false,
    }
}

/// Whether `a` and `b` are the same kind of path from the same root, so
/// that positions in them count from the same element.
fn same_shape(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Binding(a), ExprKind::Binding(b)) => a == b,
        (ExprKind::Deref(a), ExprKind::Deref(b)) => same_place(a, b),
        (ExprKind::Field { base: a, index: i }, ExprKind::Field { base: b, index: j }) => {
            i == j && same_shape(a, b)
        }
        (ExprKind::Index { base: a, .. }, ExprKind::Index { base: b, .. }) => same_shape(a, b),
        _ => false,
    }
}

/// Whether the reference slots `a` and `b` may be the same one: the same
/// path, with indices that are not two different constants. `refs[i]` and
/// `refs[j]` are the same slot when `i` equals `j`.
fn may_be_same_slot(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Binding(a), ExprKind::Binding(b)) => a == b,
        (ExprKind::Deref(a), ExprKind::Deref(b)) => may_be_same_slot(a, b),
        (ExprKind::Field { base: a, index: i }, ExprKind::Field { base: b, index: j }) => {
            i == j && may_be_same_slot(a, b)
        }
        (ExprKind::Index { base: a, index: i }, ExprKind::Index { base: b, index: j }) => {
            let (a, i) = element_of(a, i);
            let (b, j) = element_of(b, j);
            let different = matches!((i, j), (Some(i), Some(j)) if i != j);
            !different && may_be_same_slot(a, b)
        }
        _ => false,
    }
}

/// Element `index` of `base`, as an element of what `base` is a range of,
/// past every range: `refs[1 until 3][1]` is `refs[2]`. Its index there,
/// if every offset is a constant.
fn element_of<'a>(mut base: &'a Expr, index: &Expr) -> (&'a Expr, Option<BigInt>) {
    let mut position = constant(index);
    while let ExprKind::Range {
        base: whole, start, ..
    } = &base.kind
    {
        position = position.zip(constant(start)).map(|(i, start)| i + start);
        base = whole;
    }
    (base, position)
}

/// Whether `a` and `b` are certainly the same place: the same path, with
/// the same constant indices.
fn same_place(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Binding(a), ExprKind::Binding(b)) => a == b,
        (ExprKind::Deref(a), ExprKind::Deref(b)) => same_place(a, b),
        (ExprKind::Field { base: a, index: i }, ExprKind::Field { base: b, index: j }) => {
            i == j && same_place(a, b)
        }
        (ExprKind::Index { base: a, index: i }, ExprKind::Index { base: b, index: j }) => {
            constant(i).is_some() && constant(i) == constant(j) && same_place(a, b)
        }
        _ => false,
    }
}

/// The positions of the elements of `sequence` in what it is a range of,
/// when its bounds are constants and there are not too many.
fn positions(sequence: &Expr) -> Option<BTreeSet<BigInt>> {
    let (start, count) = constant_hull(hull(sequence))?;
    let step = match &sequence.kind {
        ExprKind::Walk {
            step: Some(step), ..
        } => constant(step)?,
        _ => BigInt::from(1),
    };
    let visited = walked(&count, &step);
    if visited > BigInt::from(COMPARED_ELEMENTS) {
        return None;
    }
    // A walk down starts at the hull's last element: `5 to 0 by -2` is 5,
    // 3 and 1, not 0, 2 and 4.
    let descending = matches!(
        sequence.kind,
        ExprKind::Walk {
            descending: true,
            ..
        }
    );
    let last = &start + &count - 1;
    let mut positions = BTreeSet::new();
    let mut offset = BigInt::ZERO;
    while offset < count {
        positions.insert(if descending {
            &last - &offset
        } else {
            &start + &offset
        });
        offset += &step;
    }
    Some(positions)
}

/// How many elements `sequence` visits, when its bounds are constants.
pub(super) fn constant_count(sequence: &Expr) -> Option<BigInt> {
    let (_, count) = constant_hull(hull(sequence))?;
    Some(match &sequence.kind {
        ExprKind::Walk {
            step: Some(step), ..
        } => walked(&count, &constant(step)?),
        // An empty walk down `until` its start has a hull one past it.
        _ => count.max(BigInt::ZERO),
    })
}

/// How many of `count` elements a walk by `step` visits.
fn walked(count: &BigInt, step: &BigInt) -> BigInt {
    if *count <= BigInt::ZERO {
        BigInt::ZERO
    } else {
        (count - 1) / step + 1
    }
}

/// The first position and the number of elements of the range `hull`,
/// when its bounds are constants.
fn constant_hull(hull: &Expr) -> Option<(BigInt, BigInt)> {
    let ExprKind::Range {
        base, start, end, ..
    } = &hull.kind
    else {
        return None;
    };
    let start = constant(start)?;
    let end = match end {
        RangeEnd::Exclusive(end) => constant(end)?,
        RangeEnd::Inclusive(end) => constant(end)? + 1,
        RangeEnd::Length => match &base.ty {
            Type::Array(_, len) => BigInt::from(*len),
            _ => return None,
        },
    };
    Some((start.clone(), end - start))
}

/// The value of `expr` when it is a constant integer, through widening
/// casts and sums.
fn constant(expr: &Expr) -> Option<BigInt> {
    match &expr.kind {
        ExprKind::Cast {
            kind: CastKind::IntToInt,
            operand,
        } => constant(operand),
        ExprKind::Binary {
            op: crate::middle::ops::BinOp::Add,
            lhs,
            rhs,
        } => Some(constant(lhs)? + constant(rhs)?),
        // The `+ 1` of a range run down, or a `+%` that does not wrap.
        ExprKind::Binary {
            op: crate::middle::ops::BinOp::AddWrapping,
            lhs,
            rhs,
        } => {
            let sum = constant(lhs)? + constant(rhs)?;
            let (min, max) = expr.ty.bounds()?;
            (min <= sum && sum <= max).then_some(sum)
        }
        _ => expr.as_int().cloned(),
    }
}
