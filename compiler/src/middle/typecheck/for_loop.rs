//! Checking of `for` and `repeat`.
//!
//! Both desugar to hidden temporaries and one counted THIR loop: a
//! condition tested before each iteration, and an increment that runs after
//! it, also on `continue`. Nothing below THIR knows about them.

use num_bigint::BigInt;

use crate::error::{SemanticError, SemanticResult, WriteAccess};
use crate::frontend::ast::{self, ExprKind as Ast};
use crate::middle::ids::BindingId;
use crate::middle::ops::{BinOp, CastKind, IndirectionKind};
use crate::middle::thir::{
    BindingKind, Block, ConditionPlacement, EmptyWalk, Expr, ExprKind, Literal, LoopCondition,
    Stmt, StmtKind,
};
use crate::source::Span;
use crate::types::{MAX_INT_WIDTH, Mutability, Type};

use super::FnCtxt;
use super::expr::needs_context;
use super::operator::{binary, widen};
use super::place::{convert, deref_all};

/// What a loop does with each element: checked once, in the scope of the
/// names its header declares.
pub(super) trait LoopBody {
    /// Tells how many iterations the loop makes, before anything the body
    /// holds is checked; an error if that is not a constant.
    fn count(&mut self, _count: SemanticResult<BigInt>) -> SemanticResult<()> {
        Ok(())
    }

    /// Checks the body, appending its statements.
    fn check(&mut self, cx: &mut FnCtxt<'_, '_>, stmts: &mut Vec<Stmt>) -> SemanticResult<()>;
}

/// The written body of a loop statement.
pub(super) struct Statements<'ast>(pub(super) &'ast [ast::Stmt]);

impl LoopBody for Statements<'_> {
    fn check(&mut self, cx: &mut FnCtxt<'_, '_>, stmts: &mut Vec<Stmt>) -> SemanticResult<()> {
        self.0
            .iter()
            .try_for_each(|stmt| cx.check_stmt(stmt, stmts))
    }
}

impl FnCtxt<'_, '_> {
    /// Checks a `for` loop, appending what it desugars to.
    pub(super) fn check_for(
        &mut self,
        label: Option<&ast::Label>,
        header: &ast::ForHeader,
        body: &mut dyn LoopBody,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        match &header.iterable {
            ast::ForIterable::Range(range) => {
                self.check_for_range(label, header, range, body, span, out)
            }
            ast::ForIterable::Value(value) => {
                self.check_for_array(label, header, value, body, span, out)
            }
        }
    }

    /// Checks a `for` loop over a range:
    ///
    /// ```text
    /// let counter = start; let end = end;
    /// while counter < end { let x = counter; body } step { counter += 1; }
    /// ```
    ///
    /// The condition and the increment depend on the direction and on
    /// whether the end is included (see [`Self::range_increment`]). The
    /// increment never computes a value past the end, so no valid range can
    /// overflow its type.
    fn check_for_range(
        &mut self,
        label: Option<&ast::Label>,
        header: &ast::ForHeader,
        range: &ast::RangeExpr,
        body: &mut dyn LoopBody,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        let bounds_span = range.start.span.to(range.end.span);
        let direction = range_direction(range, bounds_span, false)?;
        let (start, end) = self.check_range_bounds(header, range)?;
        let bounds = self
            .constant_int(&start)
            .and_then(|start| Ok((start, self.constant_int(&end)?)));
        body.count(bounds.and_then(|bounds| match bounds {
            (Some(start), Some(end)) => Ok(direction.count(&start, &end, range.inclusive)),
            (start, _) => Err(SemanticError::ElementCountNotConstant {
                span: if start.is_none() {
                    range.start.span
                } else {
                    range.end.span
                },
            }),
        }))?;
        let ty = start.ty.clone();
        let counter = self.let_temp(start, out);
        let end = self.let_temp(end, out);

        let op = match (direction.descending, range.inclusive) {
            (false, false) => BinOp::Lt,
            (false, true) => BinOp::Le,
            (true, false) => BinOp::Gt,
            (true, true) => BinOp::Ge,
        };
        let condition = self.compare(op, counter, end, span);
        let increment = self.range_increment(counter, end, range, &direction, span)?;
        let stmt = self.counted_loop(label, condition, increment, body, span, |this, stmts| {
            let value = this.read(counter, header.name_span);
            this.declare_loop_variable(header, ty, value, stmts)?;
            this.check_clauses(header, out, stmts)
        })?;
        out.push(stmt);
        Ok(())
    }

    /// Checks a `for` loop over an array:
    ///
    /// ```text
    /// let index = 0;
    /// while index < len { let x = array[index]; body } step { index += 1; }
    /// ```
    ///
    /// The array is walked in place, as the hand-written loop would: each
    /// element is read at the start of its iteration, so a write made by
    /// the body is seen by the iterations after it. Which array is walked
    /// is decided once, before the loop.
    fn check_for_array(
        &mut self,
        label: Option<&ast::Label>,
        header: &ast::ForHeader,
        value: &ast::Expr,
        body: &mut dyn LoopBody,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        // A written loop-variable type gives an array literal its element
        // type, as a declared type would: `for u8 x in [1, 2, 3]`.
        let written = match &header.ty {
            Some(written) => Some((self.resolve_ty(written)?, written.span)),
            None => None,
        };
        let literal_len = match (&written, &value.kind) {
            (Some(_), Ast::Array(_) | Ast::Comprehension(_)) => self.literal_len(value),
            _ => None,
        };
        let literal_of =
            |elem: &Type| literal_len.map(|len| Type::Array(Box::new(elem.clone()), len));
        let mut expected = written.as_ref().and_then(|(ty, _)| literal_of(ty));
        // `for &mut u8 x in [1, 2]`: elements of the referent's type, when
        // they cannot have the written one.
        if let (Some(guess), Some((Type::Reference(referent, _), _))) = (&expected, &written)
            && self
                .speculate(|cx| cx.check_expr_has_type(value, guess))
                .is_err()
        {
            expected = literal_of(referent);
        }
        // A range place is walked through a slice of the range it lies in,
        // in the order of the walk.
        let (array, walk) = if super::range_place::is_range_place(value) {
            let sequence = self.check_sequence(value, super::expr::Access::Value, None)?;
            match sequence.kind {
                // Down until its other bound, the loop refers to the walk
                // itself, whose place is the range it lies in, which may be
                // empty where its hull is not.
                ExprKind::Walk {
                    hull,
                    step,
                    descending,
                    empty: empty @ EmptyWalk::Until,
                    range_span,
                } => (
                    Expr {
                        ty: hull.ty.clone(),
                        span: hull.span,
                        kind: ExprKind::Walk {
                            hull,
                            step: None,
                            descending: false,
                            empty,
                            range_span,
                        },
                    },
                    Some((step, descending)),
                ),
                ExprKind::Walk {
                    hull,
                    step,
                    descending,
                    ..
                } => (*hull, Some((step, descending))),
                _ => (sequence, Some((None, false))),
            }
        } else {
            (self.check_expr(value, expected.as_ref())?, None)
        };
        // An array has its length in its type; a slice and a range, at
        // runtime.
        let (elem, len) = match (&array.ty, array.ty.as_slice()) {
            (Type::Array(elem, len), _) => ((**elem).clone(), Some(*len)),
            (_, Some((elem, _))) => (elem.clone(), None),
            (Type::Elements(elem), _) => ((**elem).clone(), None),
            _ if array.ty.is_str() => {
                return Err(SemanticError::StrNotIterable { span: value.span });
            }
            _ => {
                return Err(SemanticError::NotIterable {
                    ty: array.ty,
                    span: value.span,
                });
            }
        };
        body.count(
            len.map(BigInt::from)
                .ok_or(SemanticError::ElementsOfSlice { span: value.span }),
        )?;
        // The written type picks what the loop variable is: the element
        // type, a copy of each element; `&E` or `&mut E`, a reference to
        // it. Nothing in the body decides it.
        let reference = match &written {
            Some((found, _)) if *found == elem => None,
            Some((Type::Reference(referent, mutability), _)) if **referent == elem => {
                Some(*mutability)
            }
            Some((found, span)) => {
                return Err(SemanticError::LoopVariableType {
                    expected: elem,
                    found: found.clone(),
                    span: *span,
                });
            }
            None => None,
        };
        // The loop borrows the array `&mut` when its variable gives
        // mutable access to something in it: a `&mut` to each element, or
        // a copy of an element that holds a `&mut`, which the copy
        // reborrows.
        let borrow = match reference {
            Some(mutability) => mutability,
            None if elem.contains_mut_reference(&self.globals.structs.table) => Mutability::Mut,
            None => Mutability::Not,
        };
        // Changing the elements needs an array that can change. A copy of a
        // `&mut` writes through it, not into the array.
        // An array value owns its elements, and nothing refers to it after
        // the loop: changing them would be lost. A `[]mut` or `&mut [N]T`
        // result refers to elements that outlive it.
        if reference == Some(Mutability::Mut) && {
            let owner = owner_of(&array);
            !owner.is_place() && !owner.ty.is_view() && !matches!(owner.ty, Type::Reference(..))
        } {
            return Err(SemanticError::MutLoopOverTemporary { span: value.span });
        }
        if reference == Some(Mutability::Mut) && walk.is_some() {
            self.check_writable(&array, WriteAccess::Borrow, false)?;
        } else if reference == Some(Mutability::Mut) && array.ty.is_slice() {
            let elements = Expr {
                ty: Type::Elements(Box::new(elem.clone())),
                span: array.span,
                kind: ExprKind::Deref(Box::new(array.clone())),
            };
            self.check_writable(&elements, WriteAccess::Borrow, false)?;
        } else if reference == Some(Mutability::Mut) && array.is_place() {
            self.check_writable(&array, WriteAccess::Borrow, false)?;
        }

        let array = match &array.kind {
            // A range is reached through a slice of it, which borrows its
            // elements for the whole loop.
            _ if walk.is_some() => {
                let view_ty = Type::slice(elem.clone(), borrow);
                let view = Expr {
                    ty: view_ty,
                    span: array.span,
                    kind: ExprKind::AddressOf {
                        kind: IndirectionKind::Reference,
                        place: Box::new(array),
                        two_phase: false,
                    },
                };
                let view = self.let_temp(view, out);
                Expr {
                    ty: Type::Elements(Box::new(elem.clone())),
                    span: value.span,
                    kind: ExprKind::Deref(Box::new(self.read(view, value.span))),
                }
            }
            // A slice is copied, as a `[]T` unless the loop changes what it
            // refers to: the copy borrows the elements for the whole loop.
            _ if array.ty.is_slice() => {
                let shared = !matches!(array.ty.as_slice(), Some((_, Mutability::Mut)));
                let view_ty =
                    Type::slice(elem.clone(), if shared { Mutability::Not } else { borrow });
                let view = self.let_temp(convert(array, &view_ty), out);
                Expr {
                    ty: Type::Elements(Box::new(elem.clone())),
                    span: value.span,
                    kind: ExprKind::Deref(Box::new(self.read(view, value.span))),
                }
            }
            // A place is located once and reached through a reference,
            // without copying the array. The reference also borrows the
            // array for the whole loop: a shared one keeps the body from
            // writing it, a `&mut` from reaching it another way.
            _ if array.is_place() => {
                let reference = Expr {
                    ty: Type::Reference(Box::new(array.ty.clone()), borrow),
                    span: value.span,
                    kind: ExprKind::AddressOf {
                        kind: IndirectionKind::Reference,
                        place: Box::new(array),
                        two_phase: false,
                    },
                };
                let reference = self.let_temp(reference, out);
                deref_all(self.read(reference, value.span))
            }
            // A value has no location: it is stored once.
            _ => {
                let stored = self.let_temp(array, out);
                self.read(stored, value.span)
            }
        };

        if len == Some(0) {
            // Nothing to walk, and no element to read: the body is checked
            // but never runs, so no loop is emitted. An element access here
            // would be reported as an index that is always out of bounds.
            let never = Expr {
                kind: ExprKind::Literal(Literal::Bool(false)),
                ty: Type::Bool,
                span,
            };
            let ty = match reference {
                Some(mutability) => Type::Reference(Box::new(elem), mutability),
                None => elem,
            };
            self.counted_loop(label, never, Vec::new(), body, span, |this, _| {
                if header.name.is_some() {
                    let name = header.name.clone();
                    this.declare_named(name, ty, BindingKind::LoopName, header.name_span)?;
                }
                this.check_clauses(header, &mut Vec::new(), &mut Vec::new())
            })?;
            return Ok(());
        }

        // The index has the type element accesses compare with the length.
        let index_ty = Type::UInt(self.target().pointer_width().max(32));
        let zero = self.int_literal(BigInt::ZERO, index_ty.clone(), span)?;
        let index = self.let_temp(zero, out);
        let len = match (len, &array.kind) {
            (Some(len), _) => self.int_literal(BigInt::from(len), index_ty, span)?,
            (None, ExprKind::Deref(view)) => {
                let length = Expr {
                    kind: ExprKind::Cast {
                        kind: CastKind::SliceLength,
                        operand: view.clone(),
                    },
                    ty: Type::USize,
                    span,
                };
                let length = Expr {
                    kind: ExprKind::Cast {
                        kind: CastKind::IntToInt,
                        operand: Box::new(length),
                    },
                    ty: index_ty,
                    span,
                };
                let length = self.let_temp(length, out);
                self.read(length, span)
            }
            (None, _) => unreachable!("a slice is read through its copy"),
        };
        // A walk visits `(len - 1) / step + 1` elements, none of none, the
        // `k`-th at `k * step` from its first: up from the start, or down
        // from the end. No sum can overflow, whatever the step.
        let (step, descending) = match walk {
            Some((Some(step), descending)) => (Some(*step), descending),
            Some((None, descending)) => (None, descending),
            None => (None, false),
        };
        let step = step.map(|step| widen_to_index(step, &len.ty));
        let count = match &step {
            Some(step) => {
                let ty = len.ty.clone();
                let zero = self.int_literal(BigInt::from(0), ty.clone(), span)?;
                let one = self.int_literal(BigInt::from(1), ty.clone(), span)?;
                let before = binary(
                    BinOp::SubWrapping,
                    ty.clone(),
                    len.clone(),
                    one.clone(),
                    span,
                );
                let quotient = binary(BinOp::Div, ty.clone(), before, step.clone(), span);
                let some = binary(BinOp::AddWrapping, ty.clone(), quotient, one, span);
                let empty = binary(BinOp::Eq, Type::Bool, len.clone(), zero.clone(), span);
                Expr {
                    kind: ExprKind::If {
                        condition: Box::new(empty),
                        then_expr: Box::new(zero),
                        else_expr: Box::new(some),
                    },
                    ty,
                    span,
                }
            }
            None => len.clone(),
        };
        let position = |this: &mut Self, k: Expr| -> SemanticResult<Expr> {
            let offset = match &step {
                Some(step) => binary(BinOp::MulWrapping, k.ty.clone(), k, step.clone(), span),
                None => k,
            };
            if !descending {
                return Ok(offset);
            }
            let one = this.int_literal(BigInt::from(1), len.ty.clone(), span)?;
            let last = binary(BinOp::SubWrapping, len.ty.clone(), len.clone(), one, span);
            Ok(binary(
                BinOp::SubWrapping,
                len.ty.clone(),
                last,
                offset,
                span,
            ))
        };
        let condition = binary(BinOp::Lt, Type::Bool, self.read(index, span), count, span);
        let increment = vec![self.advance(index, &BigInt::from(1), false, span)];
        // The element is read where the array is named: the loop's use of
        // its reference to the array.
        let array_span = value.span;
        let stmt = self.counted_loop(label, condition, increment, body, span, |this, stmts| {
            let at = position(this, this.read(index, header.name_span))?;
            let element = Expr {
                kind: ExprKind::Index {
                    base: Box::new(array),
                    index: Box::new(at),
                },
                ty: elem.clone(),
                span: array_span,
            };
            match reference {
                // Each iteration's variable reborrows its element through
                // the loop's reference to the array.
                Some(mutability) => {
                    let ty = Type::Reference(Box::new(elem), mutability);
                    let element = Expr {
                        ty: ty.clone(),
                        span: array_span,
                        kind: ExprKind::AddressOf {
                            kind: IndirectionKind::Reference,
                            place: Box::new(element),
                            two_phase: false,
                        },
                    };
                    this.declare_loop_variable(header, ty, element, stmts)?;
                }
                None => {
                    if let Some(binding) =
                        this.declare_loop_variable(header, elem, element, stmts)?
                    {
                        this.element_copies.insert(binding);
                    }
                }
            }
            this.check_clauses(header, out, stmts)
        })?;
        out.push(stmt);
        Ok(())
    }

    /// Checks the bounds of `range`, which share one integer type: the
    /// written type of the loop variable, else the type of whichever bound
    /// has one of its own.
    fn check_range_bounds(
        &mut self,
        header: &ast::ForHeader,
        range: &ast::RangeExpr,
    ) -> SemanticResult<(Expr, Expr)> {
        let (start, end) = (&*range.start, &*range.end);
        let non_integer = |ty: Type, span: Span| {
            if ty.is_integer() {
                Ok(ty)
            } else {
                Err(SemanticError::NonIntegerRange { ty, span })
            }
        };
        if let Some(written) = &header.ty {
            let ty = non_integer(self.resolve_ty(written)?, written.span)?;
            let start = self.check_expr_has_type(start, &ty)?;
            let end = self.check_expr_has_type(end, &ty)?;
            return Ok((start, end));
        }
        match (needs_context(start), needs_context(end)) {
            (true, true) => Err(SemanticError::RangeTypeUnknown {
                span: start.span.to(end.span),
            }),
            (true, false) => {
                let end_expr = self.check_expr(end, None)?;
                let ty = non_integer(end_expr.ty.clone(), end.span)?;
                let start = self.check_expr_has_type(start, &ty)?;
                Ok((start, end_expr))
            }
            (false, _) => {
                let start_expr = self.check_expr(start, None)?;
                let ty = non_integer(start_expr.ty.clone(), start.span)?;
                let end = self.check_expr_has_type(end, &ty)?;
                Ok((start_expr, end))
            }
        }
    }

    /// The statements that move `counter` to the next value of `range`, or
    /// leave the loop when there is none.
    ///
    /// | end      | increment                                   |
    /// |----------|---------------------------------------------|
    /// | `until`  | `counter += 1`                              |
    /// | `to`     | `if counter == end { break; } counter += 1` |
    ///
    /// The loop condition already keeps an `until` counter short of the
    /// end. A `to` counter may sit on the last value of its type, so the
    /// step is only taken when another value follows.
    ///
    /// A step `m` larger than one could jump past the end and out of the
    /// type, so the distance left is tested first (`end - counter` going
    /// up, `counter - end` going down):
    ///
    /// | end      | increment                                          |
    /// |----------|----------------------------------------------------|
    /// | `until`  | `if distance <= m { break; } counter += m`         |
    /// | `to`     | `if distance < m { break; } counter += m`          |
    ///
    /// The distance is never negative, because the loop condition held. In
    /// a signed type it may still not fit (`127 - -128`), so there it is
    /// computed one bit wider.
    fn range_increment(
        &mut self,
        counter: BindingId,
        end: BindingId,
        range: &ast::RangeExpr,
        direction: &Direction,
        span: Span,
    ) -> SemanticResult<Vec<Stmt>> {
        let mut increment = Vec::with_capacity(2);
        if direction.magnitude != BigInt::from(1) {
            let step_span = range.step.as_ref().map_or(span, |step| step.span);
            let ty = self.bindings[counter].ty.clone();
            // The step is also added to the counter, so it must fit, as
            // written: `by -128` fits `i8`, although `128` does not. In an
            // unsigned type the sign only gives the direction.
            let negated = -&direction.magnitude;
            let fits_negated =
                direction.descending && self.int_literal(negated, ty.clone(), step_span).is_ok();
            if !fits_negated {
                self.int_literal(direction.magnitude.clone(), ty.clone(), step_span)?;
            }
            let wide = match self.target().int_width(&ty) {
                Some(MAX_INT_WIDTH) if ty.is_signed_integer() => {
                    return Err(SemanticError::CheckTooWide {
                        what: "step",
                        ty,
                        span: step_span,
                    });
                }
                Some(width) if ty.is_signed_integer() => Type::Int(width + 1),
                _ => ty,
            };
            let (far, near) = if direction.descending {
                (counter, end)
            } else {
                (end, counter)
            };
            let distance = binary(
                BinOp::SubWrapping,
                wide.clone(),
                widen(self.read(far, span), &wide),
                widen(self.read(near, span), &wide),
                span,
            );
            let step = self.int_literal(direction.magnitude.clone(), wide, step_span)?;
            let op = if range.inclusive {
                BinOp::Lt
            } else {
                BinOp::Le
            };
            increment.push(break_if(binary(op, Type::Bool, distance, step, span), span));
        } else if range.inclusive {
            increment.push(break_if(self.compare(BinOp::Eq, counter, end, span), span));
        }
        increment.push(self.advance(counter, &direction.magnitude, direction.descending, span));
        Ok(increment)
    }

    /// Declares the loop variable of `header`, unless it is `_`, as a copy
    /// of `init` made at the start of each iteration.
    fn declare_loop_variable(
        &mut self,
        header: &ast::ForHeader,
        ty: Type,
        init: Expr,
        stmts: &mut Vec<Stmt>,
    ) -> SemanticResult<Option<BindingId>> {
        if header.name.is_none() {
            return Ok(None);
        }
        let span = header.name_span;
        let binding = self.declare_named(header.name.clone(), ty, BindingKind::LoopName, span)?;
        stmts.push(Stmt {
            kind: StmtKind::Let {
                binding,
                init: Some(init),
            },
            span,
        });
        Ok(Some(binding))
    }

    /// Checks the `with`, `where` and `while` clauses of `header`, in order.
    ///
    /// `stmts` is the body of the loop, where the loop variable is already
    /// declared; `before` receives what must run once, before the loop.
    ///
    /// - `with [T] name` keeps a hidden counter, starting at zero. Each
    ///   element that reaches the clause copies it into `name`, then adds
    ///   one: `let name = counter as T; counter += 1;`.
    /// - `where condition` skips the element when the condition is false:
    ///   `if condition { } else { continue; }`.
    /// - `while condition` ends the loop when the condition is false:
    ///   `if condition { } else { break; }`.
    ///
    /// A clause only sees the names declared before it, and an element
    /// that a `where` skips or a `while` stops reaches no clause after it.
    fn check_clauses(
        &mut self,
        header: &ast::ForHeader,
        before: &mut Vec<Stmt>,
        stmts: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        for clause in &header.clauses {
            match clause {
                ast::ForClause::With { ty, name, span } => {
                    let span = *span;
                    let ty = match ty {
                        Some(written) => {
                            let ty = self.resolve_ty(written)?;
                            if !ty.is_integer() {
                                return Err(SemanticError::NonIntegerCounter {
                                    ty,
                                    span: written.span,
                                });
                            }
                            ty
                        }
                        None => Type::USize,
                    };
                    let zero = self.int_literal(BigInt::ZERO, self.counter_type(&ty), span)?;
                    let counter = self.let_temp(zero, before);
                    // An exact-or-panic conversion: counting one element
                    // more than `ty` holds traps here.
                    let init = widen(self.read(counter, span), &ty);
                    let binding =
                        self.declare_named(Some(name.clone()), ty, BindingKind::LoopName, span)?;
                    stmts.push(Stmt {
                        kind: StmtKind::Let {
                            binding,
                            init: Some(init),
                        },
                        span,
                    });
                    stmts.push(self.advance(counter, &BigInt::from(1), false, span));
                }
                ast::ForClause::Where(condition) => {
                    let condition = self.check_condition(condition)?;
                    stmts.push(unless(condition, StmtKind::Continue(None)));
                }
                ast::ForClause::While(condition) => {
                    let condition = self.check_condition(condition)?;
                    stmts.push(unless(condition, StmtKind::Break(None)));
                }
            }
        }
        Ok(())
    }

    /// The type of the hidden counter behind a `with` counter of type `ty`.
    ///
    /// The hidden counter is one ahead of the last value handed out, and
    /// never negative, so it is unsigned and holds one past the largest
    /// value of `ty`: `u1` for `i0`, `u9` for `i8` or `u8`. Only the
    /// conversion to `ty` can then fail, on the element after the last one
    /// `ty` holds.
    ///
    /// From 64 bits up, reaching the end of `ty` takes at least 2^63
    /// elements. A signed `ty` then counts in the unsigned type of its
    /// width, which still holds one past its largest value. An unsigned
    /// `ty` counts in itself: it would only run out after 2^64 elements,
    /// which no loop reaches, and a wider counter would slow every loop
    /// that has one. So does the widest signed type, whose conversion could
    /// not be checked.
    fn counter_type(&self, ty: &Type) -> Type {
        let width = self.target().int_width(ty).unwrap_or(0);
        if width < 64 {
            Type::UInt(width + 1)
        } else if ty.is_unsigned_integer() || width == MAX_INT_WIDTH {
            ty.clone()
        } else {
            Type::UInt(width)
        }
    }

    /// Checks `repeat count { body }`, appending what it desugars to:
    ///
    /// ```text
    /// let limit = count; let counter = 0;
    /// while counter < limit { body } step { counter += 1; }
    /// ```
    pub(super) fn check_repeat(
        &mut self,
        label: Option<&ast::Label>,
        count: &ast::Expr,
        body: &mut dyn LoopBody,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        if literal_value(count).is_some_and(|value| value < BigInt::ZERO) {
            return Err(SemanticError::NegativeRepeatCount { span: count.span });
        }
        let expected = needs_context(count).then_some(Type::USize);
        let limit = self.check_expr(count, expected.as_ref())?;
        if !limit.ty.is_integer() {
            return Err(SemanticError::NonIntegerRepeatCount {
                ty: limit.ty,
                span: count.span,
            });
        }
        let ty = limit.ty.clone();
        let limit = self.let_temp(limit, out);
        let zero = self.int_literal(BigInt::ZERO, ty, span)?;
        let counter = self.let_temp(zero, out);

        let condition = self.compare(BinOp::Lt, counter, limit, span);
        let increment = vec![self.advance(counter, &BigInt::from(1), false, span)];
        let stmt = self.counted_loop(label, condition, increment, body, span, |_, _| Ok(()))?;
        out.push(stmt);
        Ok(())
    }

    /// Builds the statement
    /// `while condition { prelude; body } step { increment }`.
    ///
    /// `prelude` appends the statements that open every iteration; it runs
    /// inside the scope of the body, so the names it declares are visible
    /// to `body` and to nothing after the loop.
    pub(super) fn counted_loop(
        &mut self,
        label: Option<&ast::Label>,
        condition: Expr,
        increment: Vec<Stmt>,
        body: &mut dyn LoopBody,
        span: Span,
        prelude: impl FnOnce(&mut Self, &mut Vec<Stmt>) -> SemanticResult<()>,
    ) -> SemanticResult<Stmt> {
        self.push_loop(label)?;
        self.scopes.push();
        let mut stmts = Vec::new();
        let result = prelude(self, &mut stmts).and_then(|()| body.check(self, &mut stmts));
        self.scopes.pop();
        self.loops.pop();
        result?;

        let condition = Box::new(LoopCondition {
            expr: condition,
            placement: ConditionPlacement::Before,
            continue_if: true,
        });
        let kind = StmtKind::Loop {
            label: label.map(|label| label.name.clone()),
            condition: Some(condition),
            increment: Some(Block {
                stmts: increment,
                span,
            }),
            body: Block { stmts, span },
        };
        Ok(Stmt { kind, span })
    }

    /// Declares a hidden temporary initialized with `init`.
    pub(super) fn let_temp(&mut self, init: Expr, out: &mut Vec<Stmt>) -> BindingId {
        let span = init.span;
        let binding = self.declare_temp(init.ty.clone(), span);
        out.push(Stmt {
            kind: StmtKind::Let {
                binding,
                init: Some(init),
            },
            span,
        });
        binding
    }

    /// The value of `binding`.
    pub(super) fn read(&self, binding: BindingId, span: Span) -> Expr {
        Expr {
            kind: ExprKind::Binding(binding),
            ty: self.bindings[binding].ty.clone(),
            span,
        }
    }

    /// `lhs op rhs` for two bindings of one integer type.
    pub(super) fn compare(&self, op: BinOp, lhs: BindingId, rhs: BindingId, span: Span) -> Expr {
        binary(
            op,
            Type::Bool,
            self.read(lhs, span),
            self.read(rhs, span),
            span,
        )
    }

    /// The statement moving `counter` by `magnitude`, down if `descending`.
    ///
    /// Callers only run it when the result fits the counter's type. In a
    /// type too narrow for `magnitude` itself (`1` in an `i1`) the step is
    /// written with the negated literal, and where even that does not fit
    /// no step can ever be taken, so the statement leaves the loop.
    pub(super) fn advance(
        &self,
        counter: BindingId,
        magnitude: &BigInt,
        descending: bool,
        span: Span,
    ) -> Stmt {
        let ty = &self.bindings[counter].ty;
        let (forward, backward) = if descending {
            (BinOp::SubWrapping, BinOp::AddWrapping)
        } else {
            (BinOp::AddWrapping, BinOp::SubWrapping)
        };
        let step = self
            .int_literal(magnitude.clone(), ty.clone(), span)
            .map(|value| (forward, value))
            .or_else(|_| {
                self.int_literal(-magnitude, ty.clone(), span)
                    .map(|value| (backward, value))
            });
        let kind = match step {
            Ok((op, value)) => StmtKind::CompoundAssign {
                op,
                place: self.read(counter, span),
                value,
            },
            Err(_) => StmtKind::Break(None),
        };
        Stmt { kind, span }
    }
}

/// The value of an integer literal, possibly negated: `5` or `-5`.
pub(super) fn literal_value(expr: &ast::Expr) -> Option<BigInt> {
    match &expr.kind {
        Ast::Int(value) => Some(value.clone()),
        Ast::Group(inner) => literal_value(inner),
        Ast::UnaryOp {
            op: ast::UnaryOp::Neg,
            operand,
        } => match &operand.kind {
            Ast::Int(value) => Some(-value),
            _ => None,
        },
        _ => None,
    }
}

/// Which way a range runs, and by how much each step.
#[derive(Debug)]
pub(super) struct Direction {
    pub(super) descending: bool,
    /// The absolute value of the step; never zero.
    pub(super) magnitude: BigInt,
}

impl Direction {
    /// How many values a range from `start` to `end` has, `end` itself
    /// included if `inclusive`.
    fn count(&self, start: &BigInt, end: &BigInt, inclusive: bool) -> BigInt {
        let distance = if self.descending {
            start - end
        } else {
            end - start
        };
        let last = if inclusive { distance } else { distance - 1 };
        if last < BigInt::ZERO {
            BigInt::ZERO
        } else {
            last / &self.magnitude + 1
        }
    }
}

/// What the source shows of a bound of a range.
#[derive(Debug)]
enum Bound {
    /// An integer literal.
    Constant(BigInt),
    /// `last` alone.
    Last,
    /// `last` and a constant offset: -1 for `last - 1`.
    FromLast(BigInt),
    /// Any other expression with `last` in it: `last - k`.
    WithLast,
    /// Anything else.
    Other,
}

impl Bound {
    fn of(expr: &ast::Expr) -> Self {
        if matches!(expr.kind, Ast::Last) {
            Bound::Last
        } else if let Some(value) = literal_value(expr) {
            Bound::Constant(value)
        } else if let Some(offset) = offset_from_last(expr) {
            Bound::FromLast(offset)
        } else if super::array::mentions_last(expr) {
            Bound::WithLast
        } else {
            Bound::Other
        }
    }
}

/// `n` when `expr` is `last` plus the constant `n`.
fn offset_from_last(expr: &ast::Expr) -> Option<BigInt> {
    match &expr.kind {
        Ast::Last => Some(BigInt::ZERO),
        Ast::Group(inner) => offset_from_last(inner),
        Ast::BinOp { lhs, op, rhs } => match op {
            ast::BinOp::Add => match (offset_from_last(lhs), literal_value(rhs)) {
                (Some(offset), Some(value)) => Some(offset + value),
                _ => Some(literal_value(lhs)? + offset_from_last(rhs)?),
            },
            ast::BinOp::Sub => Some(offset_from_last(lhs)? - literal_value(rhs)?),
            _ => None,
        },
        _ => None,
    }
}

/// What the bounds of a range say about its direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Down,
    Up,
    /// Nothing: it runs up unless a `by` says otherwise.
    Nothing,
    /// Nothing, and running up is a likely mistake: `n to 0`.
    Unclear,
}

/// The direction the bounds of `range` show: the one rule for loops and
/// for `[]`.
///
/// - Two constants, or two constant offsets from `last`, are compared.
/// - A bare `last` settles it alone: down from it, up to it.
/// - `last - n` to a constant runs down.
/// - Other bounds computed from `last` at the start, and the literal 0
///   after a start that is not a constant, are unclear: such a range was
///   likely meant to run down, and running up it would be silently empty.
fn shown_direction(range: &ast::RangeExpr) -> Shown {
    let compared = |start: &BigInt, end: &BigInt| match start.cmp(end) {
        std::cmp::Ordering::Greater => Shown::Down,
        std::cmp::Ordering::Less => Shown::Up,
        std::cmp::Ordering::Equal => Shown::Nothing,
    };
    match (Bound::of(&range.start), Bound::of(&range.end)) {
        (Bound::Constant(start), Bound::Constant(end))
        | (Bound::FromLast(start), Bound::FromLast(end)) => compared(&start, &end),
        (Bound::Last, Bound::Last) => Shown::Nothing,
        (Bound::Last, _) => Shown::Down,
        (_, Bound::Last) => Shown::Up,
        (Bound::FromLast(_) | Bound::WithLast, Bound::Constant(_)) => Shown::Down,
        (Bound::FromLast(_) | Bound::WithLast, _) => Shown::Unclear,
        (Bound::Other, Bound::Constant(end)) if end == BigInt::ZERO => Shown::Unclear,
        (Bound::Constant(_) | Bound::Other, _) => Shown::Nothing,
    }
}

/// The direction of `range`, which is always known at compile time: the
/// one its `by` gives, which must agree with what the bounds show
/// ([`shown_direction`]), or else the one the bounds show.
///
/// A `slice` range, one taken by `@`, only runs up: bounds that leave the
/// direction unclear are not an error there.
pub(super) fn range_direction(
    range: &ast::RangeExpr,
    range_span: Span,
    slice: bool,
) -> SemanticResult<Direction> {
    let shown = shown_direction(range);
    if let Some(step) = &range.step {
        if step.magnitude == BigInt::ZERO {
            return Err(SemanticError::ZeroRangeStep { span: step.span });
        }
        // A step against the bounds would make the range empty, or trap: a
        // mistaken sign.
        if (shown == Shown::Down && !step.negative) || (shown == Shown::Up && step.negative) {
            return Err(SemanticError::RangeStepDirection {
                step: step.magnitude.clone(),
                descending: shown == Shown::Down,
                span: step.span,
            });
        }
        return Ok(Direction {
            descending: step.negative,
            magnitude: step.magnitude.clone(),
        });
    }
    if shown == Shown::Unclear && !slice {
        return Err(SemanticError::RangeNeedsStep { span: range_span });
    }
    Ok(Direction {
        descending: shown == Shown::Down,
        magnitude: BigInt::from(1),
    })
}

/// `if condition { } else { leave; }`, where `leave` is `continue` or
/// `break`.
fn unless(condition: Expr, leave: StmtKind) -> Stmt {
    let span = condition.span;
    Stmt {
        kind: StmtKind::If {
            condition,
            then_block: Block {
                stmts: Vec::new(),
                span,
            },
            else_block: Some(Block {
                stmts: vec![Stmt { kind: leave, span }],
                span,
            }),
        },
        span,
    }
}

/// `if condition { break; }`
fn break_if(condition: Expr, span: Span) -> Stmt {
    let leave = Stmt {
        kind: StmtKind::Break(None),
        span,
    };
    Stmt {
        kind: StmtKind::If {
            condition,
            then_block: Block {
                stmts: vec![leave],
                span,
            },
            else_block: None,
        },
        span,
    }
}

/// The step of a walk, a `usize` constant, as a value of the loop's index
/// type.
fn widen_to_index(step: Expr, ty: &Type) -> Expr {
    match step.kind {
        ExprKind::Literal(Literal::Int(value)) => Expr {
            kind: ExprKind::Literal(Literal::Int(value)),
            ty: ty.clone(),
            span: step.span,
        },
        _ => step,
    }
}

/// What owns the elements of `sequence`: itself, or what a range of it,
/// an element or a field of it is taken of, down to a dereference.
fn owner_of(sequence: &Expr) -> &Expr {
    match &sequence.kind {
        ExprKind::Range { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::Field { base, .. } => owner_of(base),
        ExprKind::Walk { hull, .. } => owner_of(hull),
        _ => sequence,
    }
}
