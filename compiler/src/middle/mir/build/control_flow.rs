//! Lowering of control flow: `if`, loops, `break`, `continue`, and
//! `return`.
//!
//! Block layout of the three loop forms:
//!
//! ```text
//! loop { B }           while c { B }               do { B } while c
//!
//!   body: B              header: c                   body: B
//!     goto body            switch -> body | exit       goto latch
//!                        body: B                     latch: c
//!                          goto header                 switch -> body | exit
//! ```
//!
//! `continue` jumps to `body`, `header`, and `latch` respectively; `until`
//! loops swap the switch targets. A `while` loop with an increment (what
//! `for` and `repeat` become) ends its body with `goto latch`, where the
//! latch runs the increment and goes back to the header; `continue` jumps
//! to that latch. Exit and latch blocks are only created
//! when something jumps to them, so a loop that is never left diverges.

use crate::middle::ops::UnOp;
use crate::middle::thir::{Block, ConditionPlacement, Expr, ExprKind, LogicalOp, LoopCondition};
use crate::source::Span;

use super::super::{
    BasicBlock, Constant, Operand, Place, RETURN_PLACE, Rvalue, SwitchTargets, TerminatorKind,
};
use super::scope::{LoopJump, LoopScope};
use super::{Builder, Flow, LowerErrorKind, LowerResult};

/// The pieces of a THIR loop.
pub(super) struct LoopParts<'thir> {
    pub(super) label: Option<&'thir str>,
    pub(super) condition: Option<&'thir LoopCondition>,
    /// Run after each iteration and on `continue`.
    pub(super) increment: Option<&'thir Block>,
    pub(super) body: &'thir Block,
}

impl Builder<'_> {
    /// Lowers an `if` statement.
    pub(super) fn lower_if_stmt(
        &mut self,
        block: BasicBlock,
        condition: &Expr,
        then_block: &Block,
        else_block: Option<&Block>,
        span: Span,
    ) -> LowerResult<()> {
        let Some((then_start, else_start)) = self.branch(block, condition, span)? else {
            return Ok(Flow::Diverge);
        };
        let then_flow = self.lower_block(then_start, then_block)?;
        let else_flow = match else_block {
            Some(else_block) => self.lower_block(else_start, else_block)?,
            None => Flow::Continue(else_start, ()),
        };
        Ok(self.join([then_flow, else_flow], span))
    }

    /// Lowers a conditional expression into `destination`.
    pub(super) fn lower_if_expr(
        &mut self,
        block: BasicBlock,
        destination: Place,
        condition: &Expr,
        then_expr: &Expr,
        else_expr: &Expr,
        span: Span,
    ) -> LowerResult<()> {
        let Some((then_start, else_start)) = self.branch(block, condition, span)? else {
            return Ok(Flow::Diverge);
        };
        let then_flow = self.into(then_start, destination.clone(), then_expr)?;
        let else_flow = self.into(else_start, destination, else_expr)?;
        Ok(self.join([then_flow, else_flow], span))
    }

    /// Evaluates `condition` and branches on it to two new blocks, returned
    /// as `(taken if true, taken if false)`; `None` if `condition` diverges.
    fn branch(
        &mut self,
        block: BasicBlock,
        condition: &Expr,
        span: Span,
    ) -> Result<Option<(BasicBlock, BasicBlock)>, LowerErrorKind> {
        if short_circuits(condition) {
            let if_true = self.cfg.new_block();
            let if_false = self.cfg.new_block();
            self.branch_to(block, condition, if_true, if_false, span)?;
            return Ok(Some((if_true, if_false)));
        }
        let Flow::Continue(block, discr) = self.as_operand(block, condition)? else {
            return Ok(None);
        };
        let if_true = self.cfg.new_block();
        let if_false = self.cfg.new_block();
        self.switch_bool(block, discr, if_true, if_false, span);
        Ok(Some((if_true, if_false)))
    }

    /// Evaluates `condition` and jumps to `if_true` or `if_false`. The
    /// operands of `and`, `or`, and of a `not` around them, branch there
    /// themselves: no `bool` is built, and a right side the left one makes
    /// useless is never reached.
    fn branch_to(
        &mut self,
        block: BasicBlock,
        condition: &Expr,
        if_true: BasicBlock,
        if_false: BasicBlock,
        span: Span,
    ) -> Result<(), LowerErrorKind> {
        match &condition.kind {
            ExprKind::Logical {
                op: LogicalOp::And,
                lhs,
                rhs,
            } => {
                let right = self.cfg.new_block();
                self.branch_to(block, lhs, right, if_false, span)?;
                self.branch_to(right, rhs, if_true, if_false, span)
            }
            ExprKind::Logical {
                op: LogicalOp::Or,
                lhs,
                rhs,
            } => {
                let right = self.cfg.new_block();
                self.branch_to(block, lhs, if_true, right, span)?;
                self.branch_to(right, rhs, if_true, if_false, span)
            }
            ExprKind::Unary {
                op: UnOp::Not,
                operand,
            } => self.branch_to(block, operand, if_false, if_true, span),
            _ => {
                if let Flow::Continue(block, discr) = self.as_operand(block, condition)? {
                    self.switch_bool(block, discr, if_true, if_false, span);
                }
                Ok(())
            }
        }
    }

    /// Lowers `lhs and rhs`, or `lhs or rhs` if `op` is `Or`, into
    /// `destination`: the right side is evaluated only if the left one
    /// does not decide the result.
    pub(super) fn lower_short_circuit(
        &mut self,
        block: BasicBlock,
        destination: Place,
        op: LogicalOp,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
    ) -> LowerResult<()> {
        let Some((if_true, if_false)) = self.branch(block, lhs, span)? else {
            return Ok(Flow::Diverge);
        };
        let is_or = op == LogicalOp::Or;
        let (right, decided) = if is_or {
            (if_false, if_true)
        } else {
            (if_true, if_false)
        };
        let source_info = self.source_info(span);
        self.cfg.push_assign(
            decided,
            source_info,
            destination.clone(),
            Rvalue::Use(Operand::constant(Constant::bool(is_or))),
        );
        let right = self.into(right, destination, rhs)?;
        Ok(self.join([right, Flow::Continue(decided, ())], span))
    }

    /// Ends `block` with a branch on the `bool` operand `discr`.
    pub(super) fn switch_bool(
        &mut self,
        block: BasicBlock,
        discr: Operand,
        if_true: BasicBlock,
        if_false: BasicBlock,
        span: Span,
    ) {
        let source_info = self.source_info(span);
        self.cfg.terminate(
            block,
            source_info,
            TerminatorKind::SwitchInt {
                discr,
                targets: SwitchTargets::bool(if_true, if_false),
            },
        );
    }

    /// Merges the paths that continue into one block.
    ///
    /// With a single continuing path no join block is needed; with none,
    /// the construct diverges.
    fn join<const N: usize>(&mut self, flows: [Flow<()>; N], span: Span) -> Flow<()> {
        let ends: Vec<BasicBlock> = flows
            .into_iter()
            .filter_map(|flow| match flow {
                Flow::Continue(block, ()) => Some(block),
                Flow::Diverge => None,
            })
            .collect();
        match ends.as_slice() {
            [] => Flow::Diverge,
            [end] => Flow::Continue(*end, ()),
            ends => {
                let join = self.cfg.new_block();
                let source_info = self.source_info(span);
                for &end in ends {
                    self.cfg.goto(end, source_info, join);
                }
                Flow::Continue(join, ())
            }
        }
    }

    /// Lowers a loop statement.
    pub(super) fn lower_loop(
        &mut self,
        block: BasicBlock,
        parts: LoopParts<'_>,
        span: Span,
    ) -> LowerResult<()> {
        let LoopParts {
            label,
            condition,
            increment,
            body,
        } = parts;
        let source_info = self.source_info(span);

        let start = self.cfg.new_block();
        self.cfg.goto(block, source_info, start);

        let frame = match condition {
            None => {
                self.push_loop(label, Some(start), None);
                self.lower_loop_body(start, start, body)?
            }
            Some(condition) if condition.placement == ConditionPlacement::Before => {
                // `start` is the header testing the condition.
                let body_start = self.cfg.new_block();
                let exit = self.cfg.new_block();
                self.branch_loop(start, condition, body_start, exit, span)?;
                match increment {
                    None => {
                        self.push_loop(label, Some(start), Some(exit));
                        self.lower_loop_body(body_start, start, body)?
                    }
                    Some(increment) => {
                        // The latch running the increment is the continue
                        // target, created if anything reaches it.
                        self.push_loop(label, None, Some(exit));
                        if let Flow::Continue(end, ()) = self.lower_block(body_start, body)? {
                            let (_, latch) = self.loop_target(LoopJump::Continue, None)?;
                            self.cfg.goto(end, source_info, latch);
                        }
                        // Lowered inside the loop, so that a `break` in the
                        // increment leaves this loop.
                        if let Some(latch) = self.innermost_loop()?.continue_block
                            && let Flow::Continue(end, ()) = self.lower_block(latch, increment)?
                        {
                            self.cfg.goto(end, source_info, start);
                        }
                        self.pop_loop()?
                    }
                }
            }
            Some(condition) => {
                // `start` is the body; the latch testing the condition is
                // the continue target, created if anything reaches it.
                self.push_loop(label, None, None);
                let body_flow = self.lower_block(start, body)?;
                if let Flow::Continue(end, ()) = body_flow {
                    let (_, latch) = self.loop_target(LoopJump::Continue, None)?;
                    self.cfg.goto(end, source_info, latch);
                }
                let mut frame = self.pop_loop()?;
                if let Some(latch) = frame.continue_block {
                    let exit = *frame
                        .break_block
                        .get_or_insert_with(|| self.cfg.new_block());
                    self.branch_loop(latch, condition, start, exit, span)?;
                }
                frame
            }
        };

        Ok(match frame.break_block {
            Some(exit) => Flow::Continue(exit, ()),
            None => Flow::Diverge,
        })
    }

    /// Lowers the body of the innermost loop, which jumps back to `back_edge`
    /// when it completes, then leaves the loop.
    fn lower_loop_body(
        &mut self,
        start: BasicBlock,
        back_edge: BasicBlock,
        body: &Block,
    ) -> Result<LoopScope, LowerErrorKind> {
        if let Flow::Continue(end, ()) = self.lower_block(start, body)? {
            let source_info = self.source_info(body.span);
            self.cfg.goto(end, source_info, back_edge);
        }
        self.pop_loop()
    }

    /// Evaluates a loop condition from `block` and jumps to `body` or
    /// `exit`.
    fn branch_loop(
        &mut self,
        block: BasicBlock,
        condition: &LoopCondition,
        body: BasicBlock,
        exit: BasicBlock,
        span: Span,
    ) -> Result<(), LowerErrorKind> {
        let (if_true, if_false) = if condition.continue_if {
            (body, exit)
        } else {
            (exit, body)
        };
        self.branch_to(block, &condition.expr, if_true, if_false, span)
    }

    /// Lowers `break` or `continue`: leaves the scopes inside the loop
    /// labeled `label`, or the innermost one, and jumps to the target of
    /// `jump`.
    pub(super) fn lower_loop_jump(
        &mut self,
        block: BasicBlock,
        jump: LoopJump,
        label: Option<&str>,
        span: Span,
    ) -> LowerResult<()> {
        let (depth, target) = self.loop_target(jump, label)?;
        self.exit_scopes(block, depth, span);
        let source_info = self.source_info(span);
        self.cfg.goto(block, source_info, target);
        Ok(Flow::Diverge)
    }

    /// Lowers `return value`.
    pub(super) fn lower_return(
        &mut self,
        block: BasicBlock,
        value: &Expr,
        span: Span,
    ) -> LowerResult<()> {
        let (block, ()) = unpack!(self.into(block, RETURN_PLACE.into(), value));
        self.exit_scopes(block, 0, span);
        let source_info = self.source_info(span);
        self.cfg
            .terminate(block, source_info, TerminatorKind::Return);
        Ok(Flow::Diverge)
    }
}

/// Whether `condition` is an `and` or an `or`, or the `not` of one.
fn short_circuits(condition: &Expr) -> bool {
    match &condition.kind {
        ExprKind::Logical { op, .. } => matches!(op, LogicalOp::And | LogicalOp::Or),
        ExprKind::Unary {
            op: UnOp::Not,
            operand,
        } => short_circuits(operand),
        _ => false,
    }
}
