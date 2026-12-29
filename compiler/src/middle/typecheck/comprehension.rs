//! Checking of arrays whose elements one expression gives: `[0 repeat 64]`
//! and `[n * n for u64 n in 0 until 10]`.
//!
//! Both desugar to the loop their header would be as a statement, whose
//! body gives one element and counts it:
//!
//! ```text
//! let position = 0;
//! for u64 n in 0 until 10 { element[position] = n * n; position += 1; }
//! ```
//!
//! The number of elements is known before the value is checked, so a wrong
//! one is reported first. A constant value needs no loop.

use num_bigint::BigInt;

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, ComprehensionHeader as Header};
use crate::middle::ids::BindingId;
use crate::middle::ops::{BinOp, CastKind, UnOp};
use crate::middle::thir::visit::{Visitor, walk_expr};
use crate::middle::thir::{Block, Expr, ExprKind, Stmt, StmtKind};
use crate::source::Span;
use crate::types::Type;

use super::FnCtxt;
use super::expr::needs_context;
use super::for_loop::{LoopBody, literal_value};
use super::operator::binary;

/// The body of the loop an array is built by.
struct Elements<'ast> {
    value: &'ast ast::Expr,
    /// The type the context gives the elements, and how many it wants.
    expected: Option<(Type, u32)>,
    span: Span,
    /// The index of the next element.
    position: BindingId,
    /// Set by [`LoopBody::count`].
    count: u32,
    /// The value, once checked.
    checked: Option<Expr>,
}

impl LoopBody for Elements<'_> {
    fn count(&mut self, count: SemanticResult<BigInt>) -> SemanticResult<()> {
        let count = count?;
        if let Some((_, expected)) = &self.expected
            && BigInt::from(*expected) != count
        {
            return Err(SemanticError::ArrayLengthMismatch {
                expected: *expected,
                found: usize::try_from(count).unwrap_or(usize::MAX),
                span: self.span,
            });
        }
        self.count = u32::try_from(&count).map_err(|_| SemanticError::ArrayTooLong {
            count,
            span: self.span,
        })?;
        Ok(())
    }

    fn check(&mut self, cx: &mut FnCtxt<'_, '_>, stmts: &mut Vec<Stmt>) -> SemanticResult<()> {
        let value = match &self.expected {
            Some((elem, _)) => cx.check_expr_has_type(self.value, elem)?,
            None => cx.check_expr(self.value, None)?,
        };
        self.checked = Some(value.clone());
        stmts.push(Stmt {
            kind: StmtKind::Element {
                index: self.position,
                value,
            },
            span: self.span,
        });
        stmts.push(cx.advance(self.position, &BigInt::from(1), false, self.span));
        Ok(())
    }
}

/// A body that is not checked: only the count is wanted.
#[derive(Default)]
struct CountOnly(Option<BigInt>);

impl LoopBody for CountOnly {
    fn count(&mut self, count: SemanticResult<BigInt>) -> SemanticResult<()> {
        self.0 = Some(count?);
        Ok(())
    }

    fn check(&mut self, _cx: &mut FnCtxt<'_, '_>, _stmts: &mut Vec<Stmt>) -> SemanticResult<()> {
        Ok(())
    }
}

impl FnCtxt<'_, '_> {
    pub(super) fn check_comprehension(
        &mut self,
        array: &ast::Comprehension,
        expected: Option<&Type>,
        span: Span,
    ) -> SemanticResult<Expr> {
        let mut stmts = Vec::new();
        let zero = self.int_literal(BigInt::ZERO, Type::USize, span)?;
        let position = self.let_temp(zero, &mut stmts);
        let mut elements = Elements {
            value: &array.value,
            expected: match expected {
                Some(Type::Array(elem, len)) => Some(((**elem).clone(), *len)),
                _ => None,
            },
            span,
            position,
            count: 0,
            checked: None,
        };
        // Whether evaluating the header only counts.
        let only_counts = match &array.header {
            Header::Repeat(count) => {
                self.repeat_elements(count, position, &mut elements, span, &mut stmts)?;
                true
            }
            Header::For(header) => {
                self.for_elements(header, &mut elements, span, &mut stmts)?;
                matches!(header.iterable, ast::ForIterable::Range(_)) && header.clauses.is_empty()
            }
        };
        let value = elements.checked.expect("the body of the loop was checked");
        let ty = Type::Array(Box::new(value.ty.clone()), elements.count);
        // The length of an array behind a reference reads the reference,
        // which must be initialized.
        let mut lengths = LengthFinder(false);
        stmts.iter().for_each(|stmt| lengths.visit_stmt(stmt));
        let reads = lengths.0;
        let kind = if only_counts && value.is_constant() && !reads {
            ExprKind::Repeat {
                value: Box::new(value),
            }
        } else if elements.count <= 1 && matches!(array.header, Header::Repeat(_)) {
            // `[]` or `[value]`: the borrow check would take a loop to run
            // more than once, and refuse `[@x repeat 1]`.
            let count = elements.count as usize;
            if reads {
                stmts.pop();
                stmts.extend((count == 1).then_some(Stmt {
                    kind: StmtKind::Element {
                        index: position,
                        value,
                    },
                    span,
                }));
                ExprKind::Comprehension(Block { stmts, span })
            } else {
                ExprKind::Array(std::iter::once(value).take(count).collect())
            }
        } else {
            ExprKind::Comprehension(Block { stmts, span })
        };
        Ok(Expr { kind, ty, span })
    }

    /// The number of elements `array` has, if that is known.
    pub(super) fn comprehension_len(&mut self, array: &ast::Comprehension) -> Option<u32> {
        let mut count = CountOnly::default();
        let span = array.value.span;
        self.speculate(|cx| match &array.header {
            Header::Repeat(repeated) => {
                count.count(cx.repeat_count(repeated).map(|(count, _)| count))
            }
            Header::For(header) => cx.for_elements(header, &mut count, span, &mut Vec::new()),
        })
        .ok()?;
        u32::try_from(count.0?).ok()
    }

    /// `for ..` as an array's header: a loop whose clauses skip nothing.
    fn for_elements(
        &mut self,
        header: &ast::ForHeader,
        body: &mut dyn LoopBody,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        for clause in &header.clauses {
            let (clause, condition) = match clause {
                ast::ForClause::With { .. } => continue,
                ast::ForClause::Where(condition) => ("where", condition),
                ast::ForClause::While(condition) => ("while", condition),
            };
            return Err(SemanticError::ArrayClause {
                clause,
                span: condition.span,
            });
        }
        self.check_for(None, header, body, span, out)
    }

    /// `repeat count` as an array's header: `while position < count`, where
    /// the body counts.
    fn repeat_elements(
        &mut self,
        count: &ast::Expr,
        position: BindingId,
        body: &mut dyn LoopBody,
        span: Span,
        out: &mut Vec<Stmt>,
    ) -> SemanticResult<()> {
        let (count, written) = self.repeat_count(count)?;
        body.count(Ok(count.clone()))?;
        let mut finder = LengthFinder(false);
        finder.visit_expr(&written);
        if finder.0 {
            self.let_temp(written, out);
        }
        let limit = self.int_literal(count, Type::USize, span)?;
        let condition = binary(
            BinOp::Lt,
            Type::Bool,
            self.read(position, span),
            limit,
            span,
        );
        let stmt = self.counted_loop(None, condition, Vec::new(), body, span, |_, _| Ok(()))?;
        out.push(stmt);
        Ok(())
    }

    /// The value of the constant after `repeat`, and the expression.
    fn repeat_count(&mut self, count: &ast::Expr) -> SemanticResult<(BigInt, Expr)> {
        let negative = Err(SemanticError::NegativeRepeatCount { span: count.span });
        if literal_value(count).is_some_and(|value| value < BigInt::ZERO) {
            return negative;
        }
        let expected = needs_context(count).then_some(Type::USize);
        let checked = self.check_expr(count, expected.as_ref())?;
        if !checked.ty.is_integer() {
            return Err(SemanticError::NonIntegerRepeatCount {
                ty: checked.ty,
                span: count.span,
            });
        }
        match self.constant_int(&checked) {
            Some(value) if value < BigInt::ZERO => negative,
            Some(value) => Ok((value, checked)),
            None => Err(SemanticError::ElementCountNotConstant { span: count.span }),
        }
    }

    /// The value of the integer expression `expr` if it is a constant:
    /// literals, lengths of arrays, and arithmetic on them that fits its
    /// type.
    pub(super) fn constant_int(&self, expr: &Expr) -> Option<BigInt> {
        if let Some(value) = expr.as_int() {
            return Some(value.clone());
        }
        let value = match &expr.kind {
            ExprKind::Unary {
                op: UnOp::Neg,
                operand,
            } => -self.constant_int(operand)?,
            ExprKind::Cast {
                kind: CastKind::IntToInt,
                operand,
            } => self.constant_int(operand)?,
            ExprKind::Binary { op, lhs, rhs } => {
                let (lhs, rhs) = (self.constant_int(lhs)?, self.constant_int(rhs)?);
                match op {
                    BinOp::Add => lhs + rhs,
                    BinOp::Sub => lhs - rhs,
                    BinOp::Mul => lhs * rhs,
                    BinOp::Div if rhs != BigInt::ZERO => lhs / rhs,
                    BinOp::Rem if rhs != BigInt::ZERO => lhs % rhs,
                    _ => return None,
                }
            }
            _ => return None,
        };
        let (min, max) = self.target().int_bounds(&expr.ty)?;
        (min <= value && value <= max).then_some(value)
    }
}

/// Whether what it visits has the length of an array in it.
struct LengthFinder(bool);

impl<'thir> Visitor<'thir> for LengthFinder {
    fn visit_expr(&mut self, expr: &'thir Expr) {
        self.0 |= matches!(expr.kind, ExprKind::ArrayLength { .. });
        walk_expr(self, expr);
    }
}
