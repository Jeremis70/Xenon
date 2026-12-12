//! Checking of statements, blocks, and loops.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, ExprKind as Ast, StmtKind as AstStmt};
use crate::middle::ops::BinOp;
use crate::middle::thir::{
    BindingKind, Block, ConditionPlacement, Expr, ExprKind, Literal, LoopCondition, Stmt, StmtKind,
};
use crate::source::Span;
use crate::types::Type;

use super::{Expectation, FnCtxt, LoopFrame};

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
                let ty = self.globals.resolve(&binding.ty)?;
                let init = match &binding.default {
                    Some(init) => Some(self.check_initializer(binding, &ty, init)?),
                    None => None,
                };
                // Declared only after the initializer, which therefore
                // still sees any shadowed binding of the same name.
                let deferred = init.is_none();
                let binding = self.declare(binding, ty, BindingKind::Local);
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
                return self.check_parallel_assign(target, value, span, out);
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
            AstStmt::For { header, body } => {
                return self.check_for(header, body, span, out);
            }
            AstStmt::Repeat { count, body } => {
                return self.check_repeat(count, body, span, out);
            }
            AstStmt::Break(value) => StmtKind::Break(self.check_break(value.as_deref(), span)?),
            AstStmt::Continue => {
                if self.loops.is_empty() {
                    return Err(SemanticError::ContinueOutsideLoop { span });
                }
                StmtKind::Continue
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

    /// Checks `break value`, unifying its type with the innermost loop.
    ///
    /// The first `break` fixes the loop's type: from its value, or for a
    /// bare `break` from the context of the loop (`i64` without one).
    fn check_break(
        &mut self,
        value: Option<&ast::Expr>,
        span: Span,
    ) -> SemanticResult<Option<Expr>> {
        let Some(frame) = self.loops.last() else {
            return Err(SemanticError::BreakOutsideLoop { span });
        };
        let expected = match &frame.break_ty {
            Some(ty) => Expectation::Type(ty.clone()),
            None => frame.contextual.clone(),
        };

        let value = match value {
            Some(value) => Some(self.check_expr_expecting(value, &expected)?),
            None => None,
        };
        let (ty, ty_span) = match &value {
            Some(value) => (value.ty.clone(), value.span),
            None => (expected.to_type().unwrap_or(Type::Int(64)), span),
        };

        let Some(frame) = self.loops.last_mut() else {
            return Err(SemanticError::BreakOutsideLoop { span });
        };
        match &frame.break_ty {
            None => frame.break_ty = Some(ty),
            Some(earlier) if *earlier == ty => {}
            Some(earlier) => {
                return Err(SemanticError::BreakTypeConflict {
                    earlier: earlier.to_string(),
                    found: ty.to_string(),
                    span: ty_span,
                });
            }
        }
        Ok(value)
    }

    /// Checks a loop expression. `condition` is `(condition, post, inverted)`
    /// for `while`/`until` loops and their `do` forms.
    ///
    /// The loop's type is fixed by its first `break`; without one, it is
    /// the type its context expects, or `i64`.
    pub(super) fn check_loop(
        &mut self,
        condition: Option<(&ast::Expr, bool, bool)>,
        body: &[ast::Stmt],
        expected: Expectation,
        span: Span,
    ) -> SemanticResult<Expr> {
        let condition = match condition {
            Some((expr, post, inverted)) => Some(Box::new(LoopCondition {
                expr: self.check_condition(expr)?,
                placement: if post {
                    ConditionPlacement::After
                } else {
                    ConditionPlacement::Before
                },
                continue_if: !inverted,
            })),
            None => None,
        };

        self.loops.push(LoopFrame {
            contextual: expected,
            break_ty: None,
        });
        let body = self.check_block(body, span);
        let frame = self.loops.pop();
        let body = body?;

        let ty = frame
            .and_then(|frame| frame.break_ty.or_else(|| frame.contextual.to_type()))
            .unwrap_or(Type::Int(64));
        // A loop left through its condition produces the zero value of its
        // type, and a reference has none, not even inside a tuple.
        if ty.contains_reference(&self.globals.structs.table) {
            return Err(SemanticError::ReferenceLoop { ty, span });
        }
        Ok(Expr {
            kind: ExprKind::Loop {
                condition,
                increment: None,
                body,
            },
            ty,
            span,
        })
    }
}
