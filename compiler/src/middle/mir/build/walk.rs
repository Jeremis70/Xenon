//! Lowering of range places used element by element: copies between them
//! and comparisons of them.
//!
//! A range place is a [`Walk`]: contiguous elements, checked like any
//! range, visited up or down, every element or every `step`-th one. Copies
//! and comparisons are loops over the position `k` of each element in its
//! walk; nothing is copied anywhere else first.

use crate::middle::ops::{BinOp, CastKind, UnOp};
use crate::middle::thir::{EmptyWalk, Expr, ExprKind, Overlap};
use crate::source::Span;
use crate::types::Type;

use super::super::{
    AssertKind, BasicBlock, Constant, Local, Operand, Place, ProjectionElem, Rvalue, TerminatorKind,
};
use super::{Builder, Flow, LowerErrorKind, LowerResult};

/// A range place, located and counted.
pub(super) struct Walk {
    /// The contiguous elements the walk lies in.
    elements: Place,
    /// Where they start in what they were taken of, a `usize`.
    start: Local,
    /// Their number, a `usize`.
    len: Local,
    /// How many of them the walk visits, a `usize`.
    count: Local,
    /// Every `step`-th element, a `usize`; every element without one.
    step: Option<Local>,
    /// From the last element down, rather than from the first up.
    descending: bool,
    /// The type of an element.
    elem: Type,
}

impl Builder<'_> {
    /// Locates and counts the range place `expr`, a range or a walk of one,
    /// checking its bounds.
    pub(super) fn walk(
        &mut self,
        block: BasicBlock,
        expr: &Expr,
        stable: bool,
    ) -> LowerResult<Walk> {
        let (hull, step, descending, empty) = match &expr.kind {
            ExprKind::Walk {
                hull,
                step,
                descending,
                empty,
                ..
            } => (&**hull, step.as_deref(), *descending, *empty),
            ExprKind::Range { .. } => (expr, None, false, EmptyWalk::Hull),
            _ => return Err(LowerErrorKind::ElementsAsValue(expr.ty.clone())),
        };
        let elem = hull
            .ty
            .elem_ty()
            .cloned()
            .ok_or_else(|| LowerErrorKind::MalformedArray(hull.ty.clone()))?;
        let span = expr.span;
        let source_info = self.source_info(span);
        let (block, elements) = unpack!(self.range_place(block, hull, stable, empty));
        let Some(&ProjectionElem::Subrange { start, .. }) = elements.projection.last() else {
            return Err(LowerErrorKind::MalformedArray(hull.ty.clone()));
        };
        let at = self.cfg.new_temp(Type::USize, span);
        self.cfg.push_assign(
            block,
            source_info,
            at.into(),
            Rvalue::Cast(CastKind::IntToInt, Operand::Copy(start.into()), Type::USize),
        );
        let (block, len) = unpack!(self.elements_len(block, &elements, &hull.ty, span));
        let len = self.usize_temp(block, len, span);
        // The step is a constant above zero.
        let (block, step) = match step {
            Some(step) => {
                let (block, step) = unpack!(self.as_temp(block, step));
                (block, Some(step))
            }
            None => (block, None),
        };
        let count = match step {
            None => len,
            Some(step) => {
                // `(len - 1) / step + 1` elements, none of none: no sum
                // that could overflow.
                let count = self.cfg.new_temp(Type::USize, span);
                self.cfg.push_assign(
                    block,
                    source_info,
                    count.into(),
                    Rvalue::Use(Operand::constant(Constant::int(0, Type::USize))),
                );
                let empty = self.compare(block, BinOp::Eq, len, 0, span);
                let some = self.cfg.new_block();
                let next = self.cfg.new_block();
                self.switch_bool(block, Operand::Copy(empty.into()), next, some, span);
                let before = self.arithmetic(some, BinOp::SubWrapping, len.into(), 1, span);
                let quotient = self.cfg.new_temp(Type::USize, span);
                self.cfg.push_assign(
                    some,
                    source_info,
                    quotient.into(),
                    Rvalue::binary(
                        BinOp::Div,
                        Operand::Copy(before.into()),
                        Operand::Copy(step.into()),
                    ),
                );
                self.cfg.push_assign(
                    some,
                    source_info,
                    count.into(),
                    Rvalue::binary(
                        BinOp::AddWrapping,
                        Operand::Copy(quotient.into()),
                        Operand::constant(Constant::int(1, Type::USize)),
                    ),
                );
                self.cfg
                    .terminate(some, source_info, TerminatorKind::Goto { target: next });
                return Ok(Flow::Continue(
                    next,
                    Walk {
                        elements,
                        start: at,
                        len,
                        count,
                        step: Some(step),
                        descending,
                        elem,
                    },
                ));
            }
        };
        Ok(Flow::Continue(
            block,
            Walk {
                elements,
                start: at,
                len,
                count,
                step,
                descending,
                elem,
            },
        ))
    }

    /// The place of the element at position `k` of `walk`, `k` below its
    /// count: no bounds to check.
    fn walk_element(&mut self, block: BasicBlock, walk: &Walk, k: Local, span: Span) -> Place {
        let source_info = self.source_info(span);
        let offset = match walk.step {
            None => k,
            Some(step) => {
                let offset = self.cfg.new_temp(Type::USize, span);
                self.cfg.push_assign(
                    block,
                    source_info,
                    offset.into(),
                    Rvalue::binary(
                        BinOp::MulWrapping,
                        Operand::Copy(k.into()),
                        Operand::Copy(step.into()),
                    ),
                );
                offset
            }
        };
        let index = if walk.descending {
            let last = self.arithmetic(block, BinOp::SubWrapping, walk.len.into(), 1, span);
            let index = self.cfg.new_temp(Type::USize, span);
            self.cfg.push_assign(
                block,
                source_info,
                index.into(),
                Rvalue::binary(
                    BinOp::SubWrapping,
                    Operand::Copy(last.into()),
                    Operand::Copy(offset.into()),
                ),
            );
            index
        } else {
            offset
        };
        walk.elements.clone().index(index)
    }

    /// Copies the elements of `src` into `dst`, after checking that they
    /// have as many. Elements both may share are read before they are
    /// stored over: the copy runs in the direction that does so.
    pub(super) fn copy_elements(
        &mut self,
        block: BasicBlock,
        dst: &Expr,
        src: &Expr,
        overlap: Overlap,
        span: Span,
    ) -> LowerResult<()> {
        // As in an assignment, the target is located before the value is
        // evaluated, and kept from moving only if the value could move it.
        let stable = super::expr::has_side_effects(src);
        let (block, dst) = unpack!(self.walk(block, dst, stable));
        let (block, src) = unpack!(self.walk(block, src, false));
        let same = vec![(
            BinOp::Eq,
            Operand::Copy(dst.count.into()),
            Operand::Copy(src.count.into()),
        )];
        let block = self.assert_all(block, same, AssertKind::LengthMismatch, span);
        let source_info = self.source_info(span);
        // Contiguous elements in the same order are one block of memory
        // over another: the copy is `memcpy`, or `memmove` if they may
        // overlap. Elements holding references are copied one by one, as
        // the borrow check follows each reference stored.
        if dst.step.is_none()
            && src.step.is_none()
            && dst.descending == src.descending
            && !dst.elem.contains_reference(self.structs)
        {
            self.cfg.push_copy_elements(
                block,
                source_info,
                dst.elements,
                src.elements,
                overlap == Overlap::SameDirection,
            );
            return Ok(Flow::Continue(block, ()));
        }
        let copy = |this: &mut Self, block: BasicBlock, k: Local| {
            let to = this.walk_element(block, &dst, k, span);
            let from = this.walk_element(block, &src, k, span);
            this.cfg
                .push_assign(block, source_info, to, Rvalue::Use(Operand::Copy(from)));
            Ok(Flow::Continue(block, ()))
        };
        match overlap {
            Overlap::None => self.count_loop(block, dst.count, false, span, copy),
            Overlap::SameDirection => {
                // Up, an element moves down when the copy starts lower:
                // copy it first. Down, the other way.
                let op = if dst.descending { BinOp::Ge } else { BinOp::Le };
                let forward = self.cfg.new_temp(Type::Bool, span);
                self.cfg.push_assign(
                    block,
                    source_info,
                    forward.into(),
                    Rvalue::binary(
                        op,
                        Operand::Copy(dst.start.into()),
                        Operand::Copy(src.start.into()),
                    ),
                );
                let ahead = self.cfg.new_block();
                let back = self.cfg.new_block();
                self.switch_bool(block, Operand::Copy(forward.into()), ahead, back, span);
                let (ahead, ()) = unpack!(self.count_loop(ahead, dst.count, false, span, copy));
                let (back, ()) = unpack!(self.count_loop(back, dst.count, true, span, copy));
                let next = self.cfg.new_block();
                self.cfg
                    .terminate(ahead, source_info, TerminatorKind::Goto { target: next });
                self.cfg
                    .terminate(back, source_info, TerminatorKind::Goto { target: next });
                Ok(Flow::Continue(next, ()))
            }
        }
    }

    /// Lowers `lhs == rhs` or `lhs != rhs` on range places: as many
    /// elements, pairwise equal, compared without copying any.
    pub(super) fn walk_comparison(
        &mut self,
        block: BasicBlock,
        op: BinOp,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
    ) -> LowerResult<Rvalue> {
        // The left elements are those from before the right operand runs.
        let stable = super::expr::has_side_effects(rhs);
        let (block, lhs) = unpack!(self.walk(block, lhs, stable));
        let (block, rhs) = unpack!(self.walk(block, rhs, false));
        let source_info = self.source_info(span);
        let equal = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            block,
            source_info,
            equal.into(),
            Rvalue::binary(
                BinOp::Eq,
                Operand::Copy(lhs.count.into()),
                Operand::Copy(rhs.count.into()),
            ),
        );
        let compare = self.cfg.new_block();
        let exit = self.cfg.new_block();
        self.switch_bool(block, Operand::Copy(equal.into()), compare, exit, span);
        let elem = lhs.elem.clone();
        let (compared, ()) =
            unpack!(
                self.count_loop(compare, lhs.count, false, span, |this, block, k| {
                    let left = this.walk_element(block, &lhs, k, span);
                    let right = this.walk_element(block, &rhs, k, span);
                    let (block, same) =
                        unpack!(this.elements_equal(block, left, right, &elem, span));
                    this.cfg.push_assign(
                        block,
                        source_info,
                        equal.into(),
                        Rvalue::binary(BinOp::BitAnd, Operand::Copy(equal.into()), same),
                    );
                    Ok(Flow::Continue(block, ()))
                })
            );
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

    /// Runs `body` for `k` from 0 below `count`, or from `count - 1` down
    /// to 0 when `backward`; returns the block after the loop.
    fn count_loop(
        &mut self,
        block: BasicBlock,
        count: Local,
        backward: bool,
        span: Span,
        mut body: impl FnMut(&mut Self, BasicBlock, Local) -> LowerResult<()>,
    ) -> LowerResult<()> {
        let source_info = self.source_info(span);
        let i = self.cfg.new_temp(Type::USize, span);
        self.cfg.push_assign(
            block,
            source_info,
            i.into(),
            Rvalue::Use(Operand::constant(Constant::int(0, Type::USize))),
        );
        let head = self.cfg.new_block();
        let inside = self.cfg.new_block();
        let exit = self.cfg.new_block();
        self.cfg
            .terminate(block, source_info, TerminatorKind::Goto { target: head });
        let more = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            head,
            source_info,
            more.into(),
            Rvalue::binary(
                BinOp::Lt,
                Operand::Copy(i.into()),
                Operand::Copy(count.into()),
            ),
        );
        self.switch_bool(head, Operand::Copy(more.into()), inside, exit, span);
        let k = if backward {
            // `count - 1 - i`: below `count`, as `i` is.
            let last = self.arithmetic(inside, BinOp::SubWrapping, count.into(), 1, span);
            let k = self.cfg.new_temp(Type::USize, span);
            self.cfg.push_assign(
                inside,
                source_info,
                k.into(),
                Rvalue::binary(
                    BinOp::SubWrapping,
                    Operand::Copy(last.into()),
                    Operand::Copy(i.into()),
                ),
            );
            k
        } else {
            i
        };
        let (inside, ()) = unpack!(body(self, inside, k));
        self.cfg.push_assign(
            inside,
            source_info,
            i.into(),
            Rvalue::binary(
                BinOp::AddWrapping,
                Operand::Copy(i.into()),
                Operand::constant(Constant::int(1, Type::USize)),
            ),
        );
        self.cfg
            .terminate(inside, source_info, TerminatorKind::Goto { target: head });
        Ok(Flow::Continue(exit, ()))
    }

    /// `operand` in a `usize` temporary.
    fn usize_temp(&mut self, block: BasicBlock, operand: Operand, span: Span) -> Local {
        let temp = self.cfg.new_temp(Type::USize, span);
        self.cfg.push_assign(
            block,
            self.source_info(span),
            temp.into(),
            Rvalue::Use(operand),
        );
        temp
    }

    /// `value op constant`, in a new `usize` temporary.
    fn arithmetic(
        &mut self,
        block: BasicBlock,
        op: BinOp,
        value: Place,
        constant: u32,
        span: Span,
    ) -> Local {
        let temp = self.cfg.new_temp(Type::USize, span);
        self.cfg.push_assign(
            block,
            self.source_info(span),
            temp.into(),
            Rvalue::binary(
                op,
                Operand::Copy(value),
                Operand::constant(Constant::int(constant, Type::USize)),
            ),
        );
        temp
    }

    /// `value op constant`, a `usize` compared, in a new `bool` temporary.
    fn compare(
        &mut self,
        block: BasicBlock,
        op: BinOp,
        value: Local,
        constant: u32,
        span: Span,
    ) -> Local {
        let temp = self.cfg.new_temp(Type::Bool, span);
        self.cfg.push_assign(
            block,
            self.source_info(span),
            temp.into(),
            Rvalue::binary(
                op,
                Operand::Copy(value.into()),
                Operand::constant(Constant::int(constant, Type::USize)),
            ),
        );
        temp
    }
}
