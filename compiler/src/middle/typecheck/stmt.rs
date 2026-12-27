//! Checking of statements, blocks, and loops.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, ExprKind as Ast, StmtKind as AstStmt};
use crate::middle::ops::BinOp;
use crate::middle::thir::{
    BindingKind, Block, ConditionPlacement, Expr, ExprKind, Literal, LoopCondition, Stmt, StmtKind,
};
use crate::source::Span;
use crate::types::Type;

use super::for_loop::Statements;
use super::{FnCtxt, LoopFrame};

impl FnCtxt<'_, '_> {
    /// Checks `stmts` as one lexical scope.
    ///
    /// `fallback` is the span used if the block has no statements.
    pub(super) fn check_block(
        &mut self,
        stmts: &[ast::Stmt],
        fallback: Span,
    ) -> SemanticResult<Block> {
        self.scopes.push();
        let mut out = Vec::with_capacity(stmts.len());
        let result = stmts
            .iter()
            .try_for_each(|stmt| self.check_stmt(stmt, &mut out));
        self.scopes.pop();
        result?;
        Ok(Block {
            stmts: out,
            span: Self::block_span(stmts, fallback),
        })
    }

    /// Checks `stmt`, appending the THIR statements it becomes to `out`.
    ///
    /// Most statements become one THIR statement; destructuring and
    /// parallel assignment become several (see the `tuple` module).
    pub(super) fn check_stmt(
        &mut self,
        stmt: &ast::Stmt,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        let span = stmt.span;
        let kind = match &stmt.kind {
            AstStmt::VarDecl(binding) => {
                let ty = self.resolve_ty(&binding.ty)?;
                let init = match &binding.default {
                    Some(init) => Some(self.check_initializer(binding, &ty, init)?),
                    None => None,
                };
                // Declared only after the initializer, which therefore
                // still sees any shadowed binding of the same name.
                let deferred = init.is_none();
                let binding = self.declare(binding, ty, BindingKind::Local)?;
                self.bindings[binding].deferred = deferred;
                StmtKind::Let { binding, init }
            }
            AstStmt::Destructure {
                pattern,
                init: Some(init),
            } => {
                return self.check_destructure(pattern, init, span, out);
            }
            AstStmt::Destructure {
                pattern,
                init: None,
            } => {
                return self.check_deferred_list(pattern, span, out);
            }
            AstStmt::Expr(expr) => StmtKind::Expr(self.check_expr(expr, None)?),
            AstStmt::Assign { target, value } if super::range_place::is_range_place(target) => {
                self.check_copy(target, value, span)?
            }
            AstStmt::Assign { target, value } if matches!(&target.kind, Ast::Index { indices, .. } if indices.len() > 1) =>
            {
                return self.check_multi_index_assign(target, value, span, out);
            }
            AstStmt::Assign { target, value } if target.is_place() => {
                let place = self.check_place(target)?;
                let (place, value) = self.check_assignment(place, value)?;
                StmtKind::Assign { place, value }
            }
            AstStmt::Assign { target, value } => {
                if let Some(range) = super::range_place::find_range_place(target)
                    .or_else(|| super::range_place::find_range_place(value))
                {
                    return Err(SemanticError::NotSupportedYet {
                        what: "a range of elements in a multiple assignment",
                        span: range.span,
                    });
                }
                return self.check_parallel_assign(target, value, span, out);
            }
            AstStmt::CompoundAssign { target, .. } | AstStmt::IncDec { target, .. }
                if super::range_place::is_range_place(target) =>
            {
                return Err(SemanticError::NotSupportedYet {
                    what: "updating every element of a range",
                    span: target.span,
                });
            }
            AstStmt::CompoundAssign { target, op, value } => {
                let place = self.check_update_target(target)?;
                let (op, value) = self.check_compound(op, &place, value, span)?;
                StmtKind::CompoundAssign { op, place, value }
            }
            AstStmt::IncDec { target, op } => {
                let place = self.check_update_target(target)?;
                if !place.ty.is_integer() && !place.ty.is_float() {
                    return Err(SemanticError::InvalidOperands {
                        op: format!("{op:?}"),
                        detail: format!("expected numeric type, found `{}`", place.ty),
                        span,
                    });
                }
                let one = self.one(&place.ty, span)?;
                let op = match op {
                    ast::IncDecOp::Increment => BinOp::Add,
                    ast::IncDecOp::Decrement => BinOp::Sub,
                };
                StmtKind::CompoundAssign {
                    op,
                    place,
                    value: one,
                }
            }
            AstStmt::Return(Some(value)) => {
                let return_ty = self.return_ty.clone();
                StmtKind::Return(self.check_expr_has_type(value, &return_ty)?)
            }
            AstStmt::Return(None) => StmtKind::Return(self.bare_return_value(span)?),
            AstStmt::If {
                inverted,
                condition,
                then_branch,
                else_branch,
            } => {
                // An inverted `if` runs its body on the false edge, so the
                // body becomes the else block of an empty then block.
                let (then_branch, else_branch) = if *inverted {
                    (&[][..], Some(then_branch))
                } else {
                    (then_branch.as_slice(), else_branch.as_ref())
                };
                StmtKind::If {
                    condition: self.check_condition(condition)?,
                    then_block: self.check_block(then_branch, span)?,
                    else_block: else_branch
                        .map(|branch| self.check_block(branch, span))
                        .transpose()?,
                }
            }
            AstStmt::Loop {
                label,
                condition,
                body,
            } => self.check_loop(label.as_ref(), condition.as_ref(), body, span)?,
            AstStmt::For {
                label,
                header,
                body,
            } => {
                return self.check_for(label.as_ref(), header, &mut Statements(body), span, out);
            }
            AstStmt::Repeat { label, count, body } => {
                return self.check_repeat(label.as_ref(), count, &mut Statements(body), span, out);
            }
            AstStmt::Break(label) => {
                StmtKind::Break(self.jump_target(label.as_ref(), true, span)?)
            }
            AstStmt::Continue(label) => {
                StmtKind::Continue(self.jump_target(label.as_ref(), false, span)?)
            }
        };
        out.push(Stmt { kind, span });
        Ok(())
    }

    /// Checks the initializer of a variable declared with type `ty`.
    pub(super) fn check_initializer(
        &mut self,
        binding: &ast::Binding,
        ty: &Type,
        init: &ast::Expr,
    ) -> SemanticResult<Expr> {
        let is_literal = match &init.kind {
            Ast::Int(_) => true,
            Ast::UnaryOp {
                op: ast::UnaryOp::Neg,
                operand,
            } => matches!(operand.kind, Ast::Int(_)),
            _ => false,
        };
        let init = self.check_expr_has_type(init, ty);
        // A literal initializer that does not fit names the variable.
        if let (true, Err(SemanticError::LiteralOutOfRange { value, ty, .. })) = (is_literal, &init)
        {
            return Err(SemanticError::ConstantOutOfRange {
                name: binding.name.clone().unwrap_or_else(|| "_".to_owned()),
                value: value.clone(),
                ty: ty.clone(),
                span: binding.span,
            });
        }
        init
    }

    /// The value `1` of the numeric type `ty`, for `++` and `--`.
    fn one(&self, ty: &Type, span: Span) -> SemanticResult<Expr> {
        if ty.is_float() {
            return Ok(Expr {
                kind: ExprKind::Literal(Literal::Float(1.0)),
                ty: ty.clone(),
                span,
            });
        }
        self.int_literal(1.into(), ty.clone(), span)
    }

    /// Resolves the loop a `break` (`is_break`) or `continue` jumps out
    /// of: the innermost one, or the enclosing one with `label`.
    fn jump_target(
        &self,
        label: Option<&ast::Label>,
        is_break: bool,
        span: Span,
    ) -> SemanticResult<Option<String>> {
        if self.loops.is_empty() {
            return Err(if is_break {
                SemanticError::BreakOutsideLoop { span }
            } else {
                SemanticError::ContinueOutsideLoop { span }
            });
        }
        let Some(label) = label else {
            return Ok(None);
        };
        if self
            .loops
            .iter()
            .any(|frame| frame.label.as_deref() == Some(label.name.as_str()))
        {
            return Ok(Some(label.name.clone()));
        }
        // `break x;` with a variable `x` reads as a loop value.
        if is_break && self.scopes.lookup(&label.name).is_some() {
            return Err(SemanticError::LoopValue { span: label.span });
        }
        Err(SemanticError::UnknownLabel {
            name: label.name.clone(),
            span: label.span,
        })
    }

    /// Enters a loop labeled `label`. A label names one loop among those
    /// around it.
    pub(super) fn push_loop(&mut self, label: Option<&ast::Label>) -> SemanticResult<()> {
        if let Some(label) = label
            && self
                .loops
                .iter()
                .any(|frame| frame.label.as_deref() == Some(label.name.as_str()))
        {
            return Err(SemanticError::DuplicateLabel {
                name: label.name.clone(),
                span: label.span,
            });
        }
        self.loops.push(LoopFrame {
            label: label.map(|label| label.name.clone()),
        });
        Ok(())
    }

    /// Checks `loop`, `while`, `until` and their `do` forms.
    fn check_loop(
        &mut self,
        label: Option<&ast::Label>,
        condition: Option<&ast::LoopCondition>,
        body: &[ast::Stmt],
        span: Span,
    ) -> SemanticResult<StmtKind> {
        let condition = match condition {
            Some(condition) => Some(Box::new(LoopCondition {
                expr: self.check_condition(&condition.condition)?,
                placement: if condition.post {
                    ConditionPlacement::After
                } else {
                    ConditionPlacement::Before
                },
                continue_if: !condition.inverted,
            })),
            None => None,
        };

        self.push_loop(label)?;
        let body = self.check_block(body, span);
        self.loops.pop();
        Ok(StmtKind::Loop {
            label: label.map(|label| label.name.clone()),
            condition,
            increment: None,
            body: body?,
        })
    }
}
