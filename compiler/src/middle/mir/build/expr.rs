//! Lowering of expressions in each category: place, operand, rvalue, and
//! into a destination.

use crate::middle::ops::{BinOp, CastKind, UnOp};
use crate::middle::thir::visit::{Visitor, walk_expr};
use crate::middle::thir::{EmptyWalk, Expr, ExprKind, Literal, LogicalOp, RangeEnd};
use crate::source::Span;
use crate::types::Type;

use super::super::{
    AggregateKind, AssertKind, BasicBlock, Constant, Local, LocalDecl, Operand, Place,
    ProjectionElem, Rvalue, TerminatorKind,
};
use super::array::{builds_in_place, constant_of};
use super::{Builder, Flow, LowerErrorKind, LowerResult};

impl Builder<'_> {
    /// Lowers `expr` to the place it denotes.
    ///
    /// Value expressions are stored in a temporary, whose place is returned.
    pub(super) fn as_place(&mut self, block: BasicBlock, expr: &Expr) -> LowerResult<Place> {
        match &expr.kind {
            ExprKind::Binding(binding) => {
                Ok(Flow::Continue(block, self.local_of(*binding)?.into()))
            }
            ExprKind::Deref(pointer) if pointer.is_place() => {
                let (block, place) = unpack!(self.as_place(block, pointer));
                Ok(Flow::Continue(block, place.deref()))
            }
            ExprKind::Deref(pointer) => {
                let (block, temp) = unpack!(self.as_temp(block, pointer));
                Ok(Flow::Continue(block, Place::from(temp).deref()))
            }
            // An element of a place is a place; an element of a value is
            // read from a temporary holding the value.
            ExprKind::Field { base, index } => {
                let (block, base) = unpack!(self.as_place(block, base));
                Ok(Flow::Continue(block, base.field(*index)))
            }
            ExprKind::Index { base, index } => {
                self.index_place(block, base, index, expr.span, false)
            }
            ExprKind::Range { .. } => self.range_place(block, expr, false, EmptyWalk::Hull),
            // The place of a walk is the range it lies in, which a `for`
            // loop over it refers to.
            ExprKind::Walk { hull, empty, .. } => self.range_place(block, hull, false, *empty),
            _ => {
                let (block, temp) = unpack!(self.as_temp(block, expr));
                Ok(Flow::Continue(block, temp.into()))
            }
        }
    }

    /// Lowers `expr` to a place that later evaluation cannot move: the
    /// pointer of a dereference is copied into a temporary first.
    ///
    /// Used for assignment targets whose value has side effects, so that
    /// `*p = f()` stores through the `p` from before the call. A compiler
    /// temporary cannot be changed by the program: it is used as it is.
    pub(super) fn as_stable_place(&mut self, block: BasicBlock, expr: &Expr) -> LowerResult<Place> {
        match &expr.kind {
            ExprKind::Deref(pointer)
                if matches!(pointer.kind, ExprKind::Binding(binding)
                    if self.function.bindings[binding].name.is_none()) =>
            {
                self.as_place(block, expr)
            }
            ExprKind::Deref(pointer) => {
                let (block, temp) = unpack!(self.as_temp(block, pointer));
                Ok(Flow::Continue(block, Place::from(temp).deref()))
            }
            ExprKind::Field { base, index } => {
                let (block, base) = unpack!(self.as_stable_place(block, base));
                Ok(Flow::Continue(block, base.field(*index)))
            }
            ExprKind::Index { base, index } => {
                self.index_place(block, base, index, expr.span, true)
            }
            ExprKind::Range { .. } => self.range_place(block, expr, true, EmptyWalk::Hull),
            _ => self.as_place(block, expr),
        }
    }

    /// Lowers `expr` to an operand: a constant, a copy of a place, or a
    /// copy of a temporary holding the value.
    pub(super) fn as_operand(&mut self, block: BasicBlock, expr: &Expr) -> LowerResult<Operand> {
        match &expr.kind {
            ExprKind::Literal(literal) => Ok(Flow::Continue(
                block,
                Operand::constant(constant(literal, expr)),
            )),
            // The pointer is read, though its value is not used.
            ExprKind::ArrayLength { pointer, length } => {
                let (block, pointer) = unpack!(self.as_operand(block, pointer));
                let address = self.cfg.new_temp(Type::USize, expr.span);
                self.cfg.push_assign(
                    block,
                    self.source_info(expr.span),
                    address.into(),
                    Rvalue::Cast(CastKind::PtrToInt, pointer, Type::USize),
                );
                let length = Constant::int(length.clone(), Type::USize);
                Ok(Flow::Continue(block, Operand::constant(length)))
            }
            ExprKind::Binding(_)
            | ExprKind::Deref(_)
            | ExprKind::Field { .. }
            | ExprKind::Index { .. } => {
                let (block, place) = unpack!(self.as_place(block, expr));
                Ok(Flow::Continue(block, Operand::Copy(place)))
            }
            _ => {
                let (block, temp) = unpack!(self.as_temp(block, expr));
                Ok(Flow::Continue(block, Operand::Copy(temp.into())))
            }
        }
    }

    /// Lowers `exprs` to operands, left to right.
    pub(super) fn as_operands<'e>(
        &mut self,
        mut block: BasicBlock,
        exprs: impl IntoIterator<Item = &'e Expr>,
    ) -> LowerResult<Vec<Operand>> {
        let exprs: Vec<&Expr> = exprs.into_iter().collect();
        // `effects_after[i]`: whether an operand after `i` has side effects.
        let mut effects_after = vec![false; exprs.len()];
        for index in (1..exprs.len()).rev() {
            effects_after[index - 1] = effects_after[index] || has_side_effects(exprs[index]);
        }

        let mut operands = Vec::with_capacity(exprs.len());
        for (expr, effects_after) in exprs.into_iter().zip(effects_after) {
            let (next, operand) = unpack!(self.as_ordered_operand(block, expr, effects_after));
            block = next;
            operands.push(operand);
        }
        Ok(Flow::Continue(block, operands))
    }

    /// Lowers `expr` to an operand evaluated before other operands.
    ///
    /// If `effects_after` (an operand evaluated later has side effects), a
    /// place is read into a temporary immediately, so that it observes the
    /// state of its own turn rather than the state after those effects.
    fn as_ordered_operand(
        &mut self,
        block: BasicBlock,
        expr: &Expr,
        effects_after: bool,
    ) -> LowerResult<Operand> {
        if effects_after && expr.is_place() {
            let (block, temp) = unpack!(self.as_temp(block, expr));
            return Ok(Flow::Continue(block, Operand::Copy(temp.into())));
        }
        self.as_operand(block, expr)
    }

    /// Lowers `expr` to a single computation.
    pub(super) fn as_rvalue(&mut self, block: BasicBlock, expr: &Expr) -> LowerResult<Rvalue> {
        let (block, rvalue) = match &expr.kind {
            ExprKind::Literal(_)
            | ExprKind::ArrayLength { .. }
            | ExprKind::Binding(_)
            | ExprKind::Deref(_)
            | ExprKind::Field { .. }
            | ExprKind::Index { .. } => {
                let (block, operand) = unpack!(self.as_operand(block, expr));
                (block, Rvalue::Use(operand))
            }
            ExprKind::Range { .. } | ExprKind::Walk { .. } => {
                return Err(LowerErrorKind::ElementsAsValue(expr.ty.clone()));
            }
            &ExprKind::LastIndex { or_zero } => {
                let (place, ty) = self
                    .brackets
                    .last()
                    .cloned()
                    .ok_or(LowerErrorKind::LastOutsideBrackets)?;
                let (block, len) = unpack!(self.elements_len(block, &place, &ty, expr.span));
                let source_info = self.source_info(expr.span);
                if or_zero {
                    // `len - 1`, or 0 of no elements.
                    let index = self.cfg.new_temp(Type::USize, expr.span);
                    let zero = Operand::constant(Constant::int(0, Type::USize));
                    self.cfg.push_assign(
                        block,
                        source_info,
                        index.into(),
                        Rvalue::Use(zero.clone()),
                    );
                    let empty = self.cfg.new_temp(Type::Bool, expr.span);
                    self.cfg.push_assign(
                        block,
                        source_info,
                        empty.into(),
                        Rvalue::binary(BinOp::Eq, len.clone(), zero),
                    );
                    let some = self.cfg.new_block();
                    let next = self.cfg.new_block();
                    self.switch_bool(block, Operand::Copy(empty.into()), next, some, expr.span);
                    self.cfg.push_assign(
                        some,
                        source_info,
                        index.into(),
                        Rvalue::binary(
                            BinOp::SubWrapping,
                            len,
                            Operand::constant(Constant::int(1, Type::USize)),
                        ),
                    );
                    self.cfg
                        .terminate(some, source_info, TerminatorKind::Goto { target: next });
                    return Ok(Flow::Continue(
                        next,
                        Rvalue::Use(Operand::Copy(index.into())),
                    ));
                }
                let nonempty = self.cfg.new_temp(Type::Bool, expr.span);
                self.cfg.push_assign(
                    block,
                    source_info,
                    nonempty.into(),
                    Rvalue::binary(
                        BinOp::Ne,
                        len.clone(),
                        Operand::constant(Constant::int(0, Type::USize)),
                    ),
                );
                let next = self.cfg.new_block();
                self.cfg.terminate(
                    block,
                    source_info,
                    TerminatorKind::Assert {
                        cond: Operand::Copy(nonempty.into()),
                        expected: true,
                        kind: AssertKind::LastOfEmpty,
                        target: next,
                    },
                );
                (
                    next,
                    Rvalue::binary(
                        BinOp::SubWrapping,
                        len,
                        Operand::constant(Constant::int(1, Type::USize)),
                    ),
                )
            }
            ExprKind::Tuple(elems) => {
                let (block, operands) = unpack!(self.as_operands(block, elems));
                (block, Rvalue::Aggregate(AggregateKind::Tuple, operands))
            }
            ExprKind::Array(elems) => {
                let (block, operands) = unpack!(self.as_operands(block, elems));
                let Type::Array(elem, len) = &expr.ty else {
                    return Err(LowerErrorKind::MalformedArray(expr.ty.clone()));
                };
                (
                    block,
                    Rvalue::Aggregate(AggregateKind::Array(elem.clone(), *len), operands),
                )
            }
            ExprKind::Repeat { .. } => {
                let constant = constant_of(expr)
                    .ok_or_else(|| LowerErrorKind::MalformedArray(expr.ty.clone()))?;
                (block, Rvalue::Use(Operand::constant(constant)))
            }
            ExprKind::Struct { fields } => {
                // Evaluated as written, stored as declared.
                let values = fields.iter().map(|(_, value)| value);
                let (block, operands) = unpack!(self.as_operands(block, values));
                let mut ordered: Vec<Option<Operand>> = vec![None; operands.len()];
                for ((index, _), operand) in fields.iter().zip(operands) {
                    let slot = ordered
                        .get_mut(*index as usize)
                        .ok_or_else(|| LowerErrorKind::MalformedStruct(expr.ty.clone()))?;
                    *slot = Some(operand);
                }
                let operands = ordered
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| LowerErrorKind::MalformedStruct(expr.ty.clone()))?;
                let Type::Struct(struct_ty) = &expr.ty else {
                    return Err(LowerErrorKind::MalformedStruct(expr.ty.clone()));
                };
                (
                    block,
                    Rvalue::Aggregate(AggregateKind::Struct(struct_ty.clone()), operands),
                )
            }
            ExprKind::Binary { op, lhs, rhs } if lhs.ty.is_aggregate() => {
                unpack!(self.tuple_comparison(block, *op, lhs, rhs, expr.span))
            }
            ExprKind::Binary { op, lhs, rhs } if lhs.ty.is_unsized() => {
                unpack!(self.walk_comparison(block, *op, lhs, rhs, expr.span))
            }
            ExprKind::Binary { op, lhs, rhs } if lhs.ty.is_slice() => {
                unpack!(self.slice_comparison(block, *op, lhs, rhs, expr.span))
            }
            ExprKind::Unary { op, operand } => {
                let (block, operand) = unpack!(self.as_operand(block, operand));
                (block, Rvalue::UnaryOp(*op, operand))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                unpack!(self.binary_rvalue(block, *op, lhs, rhs))
            }
            ExprKind::Logical {
                op: LogicalOp::Xor,
                lhs,
                rhs,
            } => {
                unpack!(self.binary_rvalue(block, BinOp::BitXor, lhs, rhs))
            }
            ExprKind::Cast { kind, operand } => {
                let (block, operand) = unpack!(self.as_operand(block, operand));
                (block, Rvalue::Cast(*kind, operand, expr.ty.clone()))
            }
            ExprKind::AddressOf { kind, place, .. } => {
                let mutability = expr
                    .ty
                    .indirect_mutability()
                    .expect("an address has a pointer or reference type");
                let (block, place) = unpack!(self.as_place(block, place));
                (block, Rvalue::AddressOf(*kind, mutability, place))
            }
            ExprKind::Call { .. }
            | ExprKind::Comprehension(_)
            | ExprKind::If { .. }
            | ExprKind::Logical {
                op: LogicalOp::And | LogicalOp::Or,
                ..
            } => {
                let (block, temp) = unpack!(self.as_temp(block, expr));
                (block, Rvalue::Use(Operand::Copy(temp.into())))
            }
        };
        Ok(Flow::Continue(block, rvalue))
    }

    fn binary_rvalue(
        &mut self,
        block: BasicBlock,
        op: BinOp,
        lhs: &Expr,
        rhs: &Expr,
    ) -> LowerResult<Rvalue> {
        let (block, lhs) = unpack!(self.as_ordered_operand(block, lhs, has_side_effects(rhs)));
        let (block, rhs) = unpack!(self.as_operand(block, rhs));
        Ok(Flow::Continue(block, Rvalue::binary(op, lhs, rhs)))
    }

    /// Lowers `base[index]` to a place, after checking that the index lies
    /// within `base`. A `stable` place is an assignment target: see
    /// [`Self::as_stable_place`].
    fn index_place(
        &mut self,
        block: BasicBlock,
        base: &Expr,
        index: &Expr,
        span: Span,
        stable: bool,
    ) -> LowerResult<Place> {
        if base.ty.elem_ty().is_none() {
            return Err(LowerErrorKind::MalformedArray(base.ty.clone()));
        }
        // An index that may change what the base is reached through comes
        // after the base: the base is kept as it was.
        let stable = stable || has_side_effects(index);
        let (block, base_place) = unpack!(self.base_place(block, base, stable));
        self.brackets.push((base_place.clone(), base.ty.clone()));
        let index_temp = self.as_temp(block, index);
        self.brackets.pop();
        let (block, local) = unpack!(index_temp);
        let operand = Operand::Copy(local.into());
        let (block, len) =
            unpack!(self.elements_len_as(block, &base_place, &base.ty, &index.ty, span));
        let mut conditions = vec![(BinOp::Lt, operand.clone(), len)];
        if index.ty.is_signed_integer() {
            conditions.push((
                BinOp::Ge,
                operand,
                Operand::constant(Constant::int(0, index.ty.clone())),
            ));
        }
        // No index is within an empty array.
        if matches!(base.ty, Type::Array(_, 0)) {
            conditions = vec![(
                BinOp::Ne,
                Operand::constant(Constant::bool(true)),
                Operand::constant(Constant::bool(true)),
            )];
        }
        let next = self.assert_all(block, conditions, AssertKind::BoundsCheck, span);
        Ok(Flow::Continue(next, base_place.index(local)))
    }

    /// Lowers the range `base[start ..]` of elements to a place, after
    /// checking that it lies within `base` and does not end before it
    /// starts.
    ///
    /// `empty` says what a walk down allows beyond that: see [`EmptyWalk`].
    pub(super) fn range_place(
        &mut self,
        block: BasicBlock,
        range: &Expr,
        stable: bool,
        empty: EmptyWalk,
    ) -> LowerResult<Place> {
        let span = range.span;
        let ExprKind::Range {
            base,
            start,
            end,
            end_first,
        } = &range.kind
        else {
            return Err(LowerErrorKind::ElementsAsValue(range.ty.clone()));
        };
        if base.ty.elem_ty().is_none() {
            return Err(LowerErrorKind::MalformedArray(base.ty.clone()));
        }
        let ty = start.ty.clone();
        let zero = || Operand::constant(Constant::int(0, ty.clone()));
        // As for an index: bounds come after the base.
        let stable = stable
            || has_side_effects(start)
            || matches!(end, RangeEnd::Exclusive(end) | RangeEnd::Inclusive(end)
                if has_side_effects(end));
        let (block, base_place) = unpack!(self.base_place(block, base, stable));
        self.brackets.push((base_place.clone(), base.ty.clone()));
        let bounds = self.range_bounds(block, start, end, *end_first);
        self.brackets.pop();
        let end_kind = end;
        let (block, (start, end)) = unpack!(bounds);
        let (mut block, len) =
            unpack!(self.elements_len_as(block, &base_place, &base.ty, &ty, span));
        // `s until e` down starts at `e + 1`: `e` is a bound too, so it is
        // not negative, though no element below 0 would be reached.
        if empty == EmptyWalk::Until && ty.is_signed_integer() {
            let one = Operand::constant(Constant::int(1, ty.clone()));
            block = self.assert_all(
                block,
                vec![(BinOp::Ge, Operand::Copy(start.into()), one)],
                AssertKind::RangeCheck,
                span,
            );
        }
        // An array has elements: `last` of none is refused before.
        // `last until e` down, the hull `e + 1` to the end: `e` at the end
        // is an empty range there, not a start past it.
        if empty == EmptyWalk::Until && end.is_none() {
            let source_info = self.source_info(span);
            let bound = self.cfg.new_temp(ty.clone(), span);
            self.cfg.push_assign(
                block,
                source_info,
                bound.into(),
                Rvalue::binary(
                    BinOp::SubWrapping,
                    Operand::Copy(start.into()),
                    Operand::constant(Constant::int(1, ty.clone())),
                ),
            );
            let at_end = self.cfg.new_temp(Type::Bool, span);
            self.cfg.push_assign(
                block,
                source_info,
                at_end.into(),
                Rvalue::binary(BinOp::Eq, Operand::Copy(bound.into()), len.clone()),
            );
            let clamp = self.cfg.new_block();
            let next = self.cfg.new_block();
            self.switch_bool(block, Operand::Copy(at_end.into()), clamp, next, span);
            self.cfg.push_assign(
                clamp,
                source_info,
                start.into(),
                Rvalue::Use(Operand::Copy(bound.into())),
            );
            self.cfg
                .terminate(clamp, source_info, TerminatorKind::Goto { target: next });
            block = next;
        }
        let text_len = (base.ty == Type::Text).then(|| len.clone());
        let start_operand = Operand::Copy(start.into());
        let mut conditions = Vec::new();
        if ty.is_signed_integer() {
            conditions.push((BinOp::Ge, start_operand.clone(), zero()));
        }
        let (block, end) = match end {
            // `s until e` down, the hull `e + 1 to s`: at the end of the
            // elements, `s` must equal `e`, and the range is empty there.
            Some((end, true)) if empty == EmptyWalk::Until => {
                let source_info = self.source_info(span);
                let end_operand = Operand::Copy(end.into());
                let one = Operand::constant(Constant::int(1, ty.clone()));
                let after = self.cfg.new_temp(ty.clone(), span);
                let at_end = self.cfg.new_temp(Type::Bool, span);
                self.cfg.push_assign(
                    block,
                    source_info,
                    at_end.into(),
                    Rvalue::binary(BinOp::Eq, end_operand.clone(), len.clone()),
                );
                let edge = self.cfg.new_block();
                let inside = self.cfg.new_block();
                let join = self.cfg.new_block();
                self.switch_bool(block, Operand::Copy(at_end.into()), edge, inside, span);
                // At the end: `e + 1` is past `s` by one, and the range
                // starts and ends at `s`. `e + 1` is at least one.
                let other = self.cfg.new_temp(ty.clone(), span);
                self.cfg.push_assign(
                    edge,
                    source_info,
                    other.into(),
                    Rvalue::binary(BinOp::SubWrapping, start_operand.clone(), one.clone()),
                );
                let edge = self.assert_all(
                    edge,
                    vec![(BinOp::Eq, Operand::Copy(other.into()), end_operand.clone())],
                    AssertKind::RangeCheck,
                    span,
                );
                self.cfg.push_assign(
                    edge,
                    source_info,
                    start.into(),
                    Rvalue::Use(end_operand.clone()),
                );
                self.cfg.push_assign(
                    edge,
                    source_info,
                    after.into(),
                    Rvalue::Use(end_operand.clone()),
                );
                self.cfg
                    .terminate(edge, source_info, TerminatorKind::Goto { target: join });
                // Within: as any `to`.
                let mut first = vec![(BinOp::Lt, end_operand.clone(), len)];
                if ty.is_signed_integer() {
                    first.push((BinOp::Ge, end_operand.clone(), zero()));
                }
                let inside = self.assert_all(inside, first, AssertKind::RangeCheck, span);
                self.cfg.push_assign(
                    inside,
                    source_info,
                    after.into(),
                    Rvalue::binary(BinOp::AddWrapping, end_operand, one),
                );
                self.cfg
                    .terminate(inside, source_info, TerminatorKind::Goto { target: join });
                (join, after)
            }
            Some((end, true)) => {
                // `to end`: `end` is an index, and `end + 1` cannot
                // overflow once it is below the length.
                let end_operand = Operand::Copy(end.into());
                let mut first = vec![(BinOp::Lt, end_operand.clone(), len)];
                if ty.is_signed_integer() {
                    first.push((BinOp::Ge, end_operand.clone(), zero()));
                }
                let block = self.assert_all(block, first, AssertKind::RangeCheck, span);
                let after = self.cfg.new_temp(ty.clone(), span);
                self.cfg.push_assign(
                    block,
                    self.source_info(span),
                    after.into(),
                    Rvalue::binary(
                        BinOp::AddWrapping,
                        end_operand,
                        Operand::constant(Constant::int(1, ty.clone())),
                    ),
                );
                (block, after)
            }
            Some((end, false)) => {
                conditions.push((BinOp::Le, Operand::Copy(end.into()), len));
                (block, end)
            }
            None => {
                let end = self.cfg.new_temp(ty.clone(), span);
                self.cfg
                    .push_assign(block, self.source_info(span), end.into(), Rvalue::Use(len));
                (block, end)
            }
        };
        conditions.push((BinOp::Le, start_operand, Operand::Copy(end.into())));
        let mut next = self.assert_all(block, conditions, AssertKind::RangeCheck, span);
        // A `str` is cut only between characters. The end of the text is
        // between characters, so `to last` needs no check.
        if let Some(len) = text_len {
            next = self.assert_char_boundary(next, &base_place, start, &len, span);
            if !matches!(end_kind, RangeEnd::Length) {
                next = self.assert_char_boundary(next, &base_place, end, &len, span);
            }
        }
        let mut place = base_place;
        place
            .projection
            .push(ProjectionElem::Subrange { start, end });
        Ok(Flow::Continue(next, place))
    }

    /// Asserts that `cut`, at most `len`, is between two characters of the
    /// text at `text`: at its end, or at a byte that starts a character
    /// (not `0b10xxxxxx`). Returns the block after the check.
    fn assert_char_boundary(
        &mut self,
        block: BasicBlock,
        text: &Place,
        cut: Local,
        len: &Operand,
        span: Span,
    ) -> BasicBlock {
        let source_info = self.source_info(span);
        let at_end = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            block,
            source_info,
            at_end.into(),
            Rvalue::binary(BinOp::Eq, Operand::Copy(cut.into()), len.clone()),
        );
        let check = self.cfg.new_block();
        let next = self.cfg.new_block();
        self.switch_bool(block, Operand::Copy(at_end.into()), next, check, span);
        let byte = Operand::Copy(text.clone().index(cut));
        let high = self.cfg.new_temp(Type::UInt(8), span);
        self.cfg.push_assign(
            check,
            source_info,
            high.into(),
            Rvalue::binary(
                BinOp::BitAnd,
                byte,
                Operand::constant(Constant::int(0xC0, Type::UInt(8))),
            ),
        );
        let after = self.assert_all(
            check,
            vec![(
                BinOp::Ne,
                Operand::Copy(high.into()),
                Operand::constant(Constant::int(0x80, Type::UInt(8))),
            )],
            AssertKind::CharBoundary,
            span,
        );
        self.cfg
            .terminate(after, source_info, TerminatorKind::Goto { target: next });
        next
    }

    /// The place of the array or elements an index or range is taken of.
    fn base_place(&mut self, block: BasicBlock, base: &Expr, stable: bool) -> LowerResult<Place> {
        if stable {
            self.as_stable_place(block, base)
        } else {
            self.as_place(block, base)
        }
    }

    /// Lowers the bounds of a range into temporaries: the start, and the
    /// end with whether it is inclusive, unless the range runs to the end.
    fn range_bounds(
        &mut self,
        block: BasicBlock,
        start: &Expr,
        end: &RangeEnd,
        end_first: bool,
    ) -> LowerResult<(Local, Option<(Local, bool)>)> {
        let (end, inclusive) = match end {
            RangeEnd::Exclusive(end) => (Some(&**end), false),
            RangeEnd::Inclusive(end) => (Some(&**end), true),
            RangeEnd::Length => (None, false),
        };
        let (block, first) = match end {
            Some(end) if end_first => {
                let (block, local) = unpack!(self.as_temp(block, end));
                (block, Some(local))
            }
            _ => (block, None),
        };
        let (block, start) = unpack!(self.as_temp(block, start));
        let (block, end) = match (end, first) {
            (_, Some(local)) => (block, Some((local, inclusive))),
            (Some(end), None) => {
                let (block, local) = unpack!(self.as_temp(block, end));
                (block, Some((local, inclusive)))
            }
            (None, _) => (block, None),
        };
        Ok(Flow::Continue(block, (start, end)))
    }

    /// The number of elements of `place`, of type `ty`, as a `usize`.
    pub(super) fn elements_len(
        &mut self,
        block: BasicBlock,
        place: &Place,
        ty: &Type,
        span: Span,
    ) -> LowerResult<Operand> {
        if let Type::Array(_, len) = ty {
            return Ok(Flow::Continue(
                block,
                Operand::constant(Constant::int(*len, Type::USize)),
            ));
        }
        let source_info = self.source_info(span);
        let mut outer = place.clone();
        let rvalue = match outer.projection.pop() {
            Some(ProjectionElem::Deref) => {
                Rvalue::Cast(CastKind::SliceLength, Operand::Copy(outer), Type::USize)
            }
            Some(ProjectionElem::Subrange { start, end }) => {
                let bound = self.cfg.local_ty(start).clone();
                let count = self.cfg.new_temp(bound, span);
                self.cfg.push_assign(
                    block,
                    source_info,
                    count.into(),
                    Rvalue::binary(
                        BinOp::SubWrapping,
                        Operand::Copy(end.into()),
                        Operand::Copy(start.into()),
                    ),
                );
                Rvalue::Cast(CastKind::IntToInt, Operand::Copy(count.into()), Type::USize)
            }
            _ => return Err(LowerErrorKind::MalformedArray(ty.clone())),
        };
        let len = self.cfg.new_temp(Type::USize, span);
        self.cfg.push_assign(block, source_info, len.into(), rvalue);
        Ok(Flow::Continue(block, Operand::Copy(len.into())))
    }

    /// [`Self::elements_len`] as a value of the integer type `ty`, which
    /// holds every `usize`.
    fn elements_len_as(
        &mut self,
        block: BasicBlock,
        place: &Place,
        ty: &Type,
        index_ty: &Type,
        span: Span,
    ) -> LowerResult<Operand> {
        if let Type::Array(_, len) = ty {
            return Ok(Flow::Continue(
                block,
                Operand::constant(Constant::int(*len, index_ty.clone())),
            ));
        }
        let (block, len) = unpack!(self.elements_len(block, place, ty, span));
        if *index_ty == Type::USize {
            return Ok(Flow::Continue(block, len));
        }
        let wide = self.cfg.new_temp(index_ty.clone(), span);
        self.cfg.push_assign(
            block,
            self.source_info(span),
            wide.into(),
            Rvalue::Cast(CastKind::IntToInt, len, index_ty.clone()),
        );
        Ok(Flow::Continue(block, Operand::Copy(wide.into())))
    }

    /// Asserts that every comparison of `conditions` holds, failing with
    /// `kind`; returns the block after the check.
    pub(super) fn assert_all(
        &mut self,
        block: BasicBlock,
        conditions: Vec<(BinOp, Operand, Operand)>,
        kind: AssertKind,
        span: Span,
    ) -> BasicBlock {
        let source_info = self.source_info(span);
        let mut valid: Option<Operand> = None;
        for (op, lhs, rhs) in conditions {
            let holds = self.cfg.new_temp(Type::Bool, span);
            self.cfg.push_assign(
                block,
                source_info,
                holds.into(),
                Rvalue::binary(op, lhs, rhs),
            );
            valid = Some(match valid {
                None => Operand::Copy(holds.into()),
                Some(before) => {
                    let both = self.cfg.new_temp(Type::Bool, span);
                    self.cfg.push_assign(
                        block,
                        source_info,
                        both.into(),
                        Rvalue::binary(BinOp::BitAnd, before, Operand::Copy(holds.into())),
                    );
                    Operand::Copy(both.into())
                }
            });
        }
        let next = self.cfg.new_block();
        self.cfg.terminate(
            block,
            source_info,
            TerminatorKind::Assert {
                cond: valid.unwrap_or_else(|| Operand::constant(Constant::bool(true))),
                expected: true,
                kind,
                target: next,
            },
        );
        next
    }

    /// Lowers `lhs == rhs` or `lhs != rhs` on aggregates of the same type.
    ///
    /// Both sides are evaluated completely, left to right, before any
    /// element is compared: every call in them runs exactly once and in
    /// source order. The elements are then compared with plain reads of the
    /// two stored tuples, and the results combined with a non-short-circuit
    /// `&`; since those reads have no side effects, switching to a
    /// short-circuit combination later would not change what is evaluated.
    fn tuple_comparison(
        &mut self,
        block: BasicBlock,
        op: BinOp,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
    ) -> LowerResult<Rvalue> {
        let (block, lhs_place) = unpack!(self.as_stored_tuple(block, lhs, has_side_effects(rhs)));
        let (block, rhs_place) = unpack!(self.as_stored_tuple(block, rhs, false));
        let (block, equal) =
            unpack!(self.elements_equal(block, lhs_place, rhs_place, &lhs.ty, span));
        Ok(Flow::Continue(
            block,
            match op {
                BinOp::Ne => Rvalue::UnaryOp(UnOp::Not, equal),
                _ => Rvalue::Use(equal),
            },
        ))
    }

    /// Lowers `lhs == rhs` or `lhs != rhs` on slices: equal when they have
    /// the same length and equal elements, compared only when the lengths
    /// match.
    fn slice_comparison(
        &mut self,
        block: BasicBlock,
        op: BinOp,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
    ) -> LowerResult<Rvalue> {
        let (elem, _) = lhs
            .ty
            .as_slice()
            .ok_or_else(|| LowerErrorKind::MalformedArray(lhs.ty.clone()))?;
        let elem = elem.clone();
        let source_info = self.source_info(span);
        let (block, lhs) = unpack!(self.as_temp(block, lhs));
        let (block, rhs) = unpack!(self.as_temp(block, rhs));
        let length = |builder: &mut Self, slice: Local| {
            let len = builder.cfg.new_temp(Type::USize, span);
            builder.cfg.push_assign(
                block,
                source_info,
                len.into(),
                Rvalue::Cast(
                    CastKind::SliceLength,
                    Operand::Copy(slice.into()),
                    Type::USize,
                ),
            );
            len
        };
        let lhs_len = length(self, lhs);
        let rhs_len = length(self, rhs);
        let equal = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            block,
            source_info,
            equal.into(),
            Rvalue::binary(
                BinOp::Eq,
                Operand::Copy(lhs_len.into()),
                Operand::Copy(rhs_len.into()),
            ),
        );
        let compare = self.cfg.new_block();
        let exit = self.cfg.new_block();
        self.switch_bool(block, Operand::Copy(equal.into()), compare, exit, span);
        let (compared, elements) = unpack!(self.array_elements_equal(
            compare,
            Place::from(lhs).deref(),
            Place::from(rhs).deref(),
            &elem,
            Operand::Copy(lhs_len.into()),
            span,
        ));
        self.cfg
            .push_assign(compared, source_info, equal.into(), Rvalue::Use(elements));
        self.cfg
            .terminate(compared, source_info, TerminatorKind::Goto { target: exit });
        let equal = Operand::Copy(equal.into());
        Ok(Flow::Continue(
            exit,
            match op {
                BinOp::Ne => Rvalue::UnaryOp(UnOp::Not, equal),
                _ => Rvalue::Use(equal),
            },
        ))
    }

    /// A place holding the fully evaluated aggregate `expr`: the place itself
    /// if it is one and no later evaluation can change it (`snapshot` is
    /// false), otherwise a temporary.
    ///
    /// A zero-sized value such as `()` is always copied: comparing it reads
    /// no element, so the copy is the only read definite-initialization
    /// analysis can see.
    fn as_stored_tuple(
        &mut self,
        block: BasicBlock,
        expr: &Expr,
        snapshot: bool,
    ) -> LowerResult<Place> {
        if expr.is_place() && !snapshot && !expr.ty.is_zero_sized(self.structs) {
            return self.as_place(block, expr);
        }
        let (block, temp) = unpack!(self.as_temp(block, expr));
        Ok(Flow::Continue(block, temp.into()))
    }

    /// Compares the values of type `ty` at `lhs` and `rhs`, element by
    /// element for tuples, structs, and arrays, and returns the `bool` result.
    pub(super) fn elements_equal(
        &mut self,
        mut block: BasicBlock,
        lhs: Place,
        rhs: Place,
        ty: &Type,
        span: Span,
    ) -> LowerResult<Operand> {
        let source_info = self.source_info(span);
        // Values without data are always equal. Their fields are not
        // compared one by one: there can be an enormous tree of them.
        if ty.is_aggregate() && ty.is_zero_sized(self.structs) {
            return Ok(Flow::Continue(
                block,
                Operand::constant(Constant::bool(true)),
            ));
        }
        if let Type::Array(elem, len) = ty {
            let len = Operand::constant(Constant::int(*len, Type::UInt(32)));
            return self.array_elements_equal(block, lhs, rhs, elem, len, span);
        }
        let Some(elems) = self.structs.field_tys(ty) else {
            let equal = self.cfg.new_temp(Type::Bool, span);
            let rvalue = Rvalue::binary(BinOp::Eq, Operand::Copy(lhs), Operand::Copy(rhs));
            self.cfg
                .push_assign(block, source_info, equal.into(), rvalue);
            return Ok(Flow::Continue(block, Operand::Copy(equal.into())));
        };
        let mut all_equal: Option<Operand> = None;
        for (index, elem_ty) in elems.iter().enumerate() {
            let index = index as u32;
            let (next, equal) = unpack!(self.elements_equal(
                block,
                lhs.clone().field(index),
                rhs.clone().field(index),
                elem_ty,
                span,
            ));
            block = next;
            all_equal = Some(match all_equal {
                None => equal,
                Some(previous) => {
                    let both = self.cfg.new_temp(Type::Bool, span);
                    let rvalue = Rvalue::binary(BinOp::BitAnd, previous, equal);
                    self.cfg
                        .push_assign(block, source_info, both.into(), rvalue);
                    Operand::Copy(both.into())
                }
            });
        }
        // `()` has a single value, so two units are always equal.
        Ok(Flow::Continue(
            block,
            all_equal.unwrap_or_else(|| Operand::constant(Constant::bool(true))),
        ))
    }

    fn array_elements_equal(
        &mut self,
        block: BasicBlock,
        lhs: Place,
        rhs: Place,
        elem: &Type,
        len: Operand,
        span: Span,
    ) -> LowerResult<Operand> {
        let source_info = self.source_info(span);
        let index_ty = match &len {
            Operand::Constant(constant) => constant.ty.clone(),
            Operand::Copy(_) => Type::USize,
        };
        let index = self.cfg.new_temp(index_ty.clone(), span);
        let all_equal = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            block,
            source_info,
            index.into(),
            Rvalue::Use(Operand::constant(Constant::int(0, index_ty.clone()))),
        );
        self.cfg.push_assign(
            block,
            source_info,
            all_equal.into(),
            Rvalue::Use(Operand::constant(Constant::bool(true))),
        );
        let head = self.cfg.new_block();
        let body = self.cfg.new_block();
        let exit = self.cfg.new_block();
        self.cfg
            .terminate(block, source_info, TerminatorKind::Goto { target: head });
        let in_bounds = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            head,
            source_info,
            in_bounds.into(),
            Rvalue::binary(BinOp::Lt, Operand::Copy(index.into()), len),
        );
        self.switch_bool(head, Operand::Copy(in_bounds.into()), body, exit, span);
        let (body, equal) =
            unpack!(self.elements_equal(body, lhs.index(index), rhs.index(index), elem, span));
        self.cfg.push_assign(
            body,
            source_info,
            all_equal.into(),
            Rvalue::binary(BinOp::BitAnd, Operand::Copy(all_equal.into()), equal),
        );
        // The body only runs for index < len, so even the largest length
        // cannot overflow.
        self.cfg.push_assign(
            body,
            source_info,
            index.into(),
            Rvalue::binary(
                BinOp::AddWrapping,
                Operand::Copy(index.into()),
                Operand::constant(Constant::int(1, index_ty)),
            ),
        );
        self.cfg
            .terminate(body, source_info, TerminatorKind::Goto { target: head });
        Ok(Flow::Continue(exit, Operand::Copy(all_equal.into())))
    }

    /// Lowers `expr` into a new temporary.
    pub(super) fn as_temp(&mut self, block: BasicBlock, expr: &Expr) -> LowerResult<Local> {
        let mut decl = LocalDecl::temp(expr.ty.clone(), expr.span);
        decl.two_phase_borrow = matches!(
            expr.kind,
            ExprKind::AddressOf {
                two_phase: true,
                ..
            }
        );
        let temp = self.cfg.new_local(decl);
        let (block, ()) = unpack!(self.into(block, temp.into(), expr));
        Ok(Flow::Continue(block, temp))
    }

    /// Lowers `expr`, writing its value into `destination`.
    ///
    /// `destination` must be fresh: nothing in `expr` may read it, because
    /// conditional expressions and loops write it before they finish.
    pub(super) fn into(
        &mut self,
        block: BasicBlock,
        destination: Place,
        expr: &Expr,
    ) -> LowerResult<()> {
        match &expr.kind {
            ExprKind::Call { callee, args } => {
                let (block, args) = unpack!(self.as_operands(block, args));
                let next = self.cfg.new_block();
                let source_info = self.source_info(expr.span);
                self.cfg.terminate(
                    block,
                    source_info,
                    TerminatorKind::Call {
                        func: *callee,
                        args,
                        destination,
                        target: Some(next),
                    },
                );
                Ok(Flow::Continue(next, ()))
            }
            ExprKind::If {
                condition,
                then_expr,
                else_expr,
            } => self.lower_if_expr(
                block,
                destination,
                condition,
                then_expr,
                else_expr,
                expr.span,
            ),
            ExprKind::Logical {
                op: op @ (LogicalOp::And | LogicalOp::Or),
                lhs,
                rhs,
            } => self.lower_short_circuit(block, destination, *op, lhs, rhs, expr.span),
            ExprKind::Comprehension(elements) => {
                self.build_array(block, destination, elements, expr)
            }
            ExprKind::Tuple(_) | ExprKind::Array(_) | ExprKind::Struct { .. }
                if builds_in_place(expr) =>
            {
                self.build_parts(block, destination, expr)
            }
            _ => {
                let (block, rvalue) = unpack!(self.as_rvalue(block, expr));
                let source_info = self.source_info(expr.span);
                self.cfg
                    .push_assign(block, source_info, destination, rvalue);
                Ok(Flow::Continue(block, ()))
            }
        }
    }
}

/// Returns `true` if evaluating `expr` may change the value of a place:
/// it contains a call.
pub(super) fn has_side_effects(expr: &Expr) -> bool {
    struct Finder {
        found: bool,
    }

    impl<'thir> Visitor<'thir> for Finder {
        fn visit_expr(&mut self, expr: &'thir Expr) {
            if matches!(expr.kind, ExprKind::Call { .. }) {
                self.found = true;
            } else if !self.found {
                walk_expr(self, expr);
            }
        }
    }

    let mut finder = Finder { found: false };
    finder.visit_expr(expr);
    finder.found
}

/// The MIR constant of a literal expression.
pub(super) fn constant(literal: &Literal, expr: &Expr) -> Constant {
    match literal {
        Literal::Bool(value) => Constant::bool(*value),
        Literal::Int(value) => Constant::int(value.clone(), expr.ty.clone()),
        Literal::Float(value) => Constant::float(*value, expr.ty.clone()),
        Literal::Address(value) => Constant::address(value.clone(), expr.ty.clone()),
        Literal::Bytes(bytes) => Constant {
            ty: expr.ty.clone(),
            value: crate::middle::mir::syntax::ConstValue::Bytes(bytes.clone()),
        },
    }
}
