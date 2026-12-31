//! Checking of expressions and places.

use num_bigint::BigInt;

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast::{self, ExprKind as Ast};
use crate::middle::ids::DefId;
use crate::middle::ops::{IndirectionKind, UnOp};
use crate::middle::thir::{Expr, ExprKind, Literal};
use crate::source::Span;
use crate::types::{Mutability, Type};

use super::literal::{LiteralClass, literal_class};
use super::overload::Resolved;
use super::place::{convert, deref_all, deref_to};
use super::resolve::Decl;
use super::tuple::tuple_expr;
use super::{Expectation, FnCtxt, LastOf, SELF_NAME};

/// What the context needs of an element or member access `base.x`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    /// Its value. The result is still a place when it can be: an element
    /// of a variable is read in place rather than copied.
    Value,
    /// A memory location, to assign to or take the address of. Every
    /// `base` along the way must be one too, which a computed property is
    /// not.
    Place,
}

impl FnCtxt<'_, '_> {
    /// Checks the `base` of an element or member access, following every
    /// reference to the aggregate or struct it leads to.
    ///
    /// `@` takes what is reached through the base, not the base: a range in
    /// it is no slice.
    pub(super) fn check_base(&mut self, base: &ast::Expr, access: Access) -> SemanticResult<Expr> {
        let slicing = std::mem::replace(&mut self.slicing, false);
        let checked = self.check_base_inner(base, access);
        self.slicing = slicing;
        checked
    }

    fn check_base_inner(&mut self, base: &ast::Expr, access: Access) -> SemanticResult<Expr> {
        // A range of elements is no value, but its elements can be reached:
        // `a[1 until 3][0]` reads `a[1]`.
        if let Ast::Index {
            base: inner,
            indices,
        } = &base.kind
            && super::range_place::is_range_place(base)
        {
            let inner = self.check_base(inner, access)?;
            return self.check_index(inner, &indices[0], base.span);
        }
        Ok(deref_all(match access {
            Access::Place => self.check_place(base)?,
            Access::Value => self.check_expr_raw(base, None)?,
        }))
    }

    /// Checks `expr`, using `expected` to type untyped literals and to pick
    /// the flavor of `@place`.
    ///
    /// A reference is read as far as `expected` asks: up to a level of the
    /// expected type, or else down to the value it leads to.
    ///
    /// A `&mut T` or `*mut T` read where a `&T` or `*T` is expected is
    /// converted here, so that the branches of a conditional and the
    /// elements of a tuple are converted before they are combined.
    ///
    /// The expectation is only a hint: the result may have another type,
    /// which callers that require `expected` reject with [`Self::coerce`].
    pub(super) fn check_expr(
        &mut self,
        expr: &ast::Expr,
        expected: Option<&Type>,
    ) -> SemanticResult<Expr> {
        let checked = deref_to(self.check_expr_raw(expr, expected)?, expected);
        Ok(match expected {
            Some(expected) => convert(checked, expected),
            None => checked,
        })
    }

    /// Checks `expr` like [`Self::check_expr`], but without following the
    /// references its result leads to: a reference variable is the
    /// reference itself.
    pub(super) fn check_expr_raw(
        &mut self,
        expr: &ast::Expr,
        expected: Option<&Type>,
    ) -> SemanticResult<Expr> {
        if let Some(typed) = self
            .typed_once
            .get(&(std::ptr::from_ref(expr) as usize, false))
        {
            return Ok(typed.clone());
        }
        super::EXPRESSION_CHECKS.set(super::EXPRESSION_CHECKS.get() + 1);
        let span = expr.span;
        match &expr.kind {
            Ast::Int(value) => {
                self.int_literal(value.clone(), LiteralClass::Int.ty_for(expected), span)
            }
            Ast::Float(value) => Ok(float_literal(*value, expected, span)),
            Ast::Bool(value) => Ok(Expr {
                kind: ExprKind::Literal(Literal::Bool(*value)),
                ty: Type::Bool,
                span,
            }),
            Ast::Address(value) => self.address_literal(value, expected, span),
            Ast::Str(bytes) => string_literal(bytes, expected, self.speculating, span),
            Ast::Ident(_) | Ast::Deref(_) => self.check_place(expr),
            Ast::Field { base, index } => self.check_field(base, *index, Access::Value, span),
            Ast::Member { base, name, .. } => self.check_member(base, name, Access::Value, span),
            Ast::MethodCall(call) => self.check_method_call(call, span),
            Ast::NamedCall { name, args } => match self.lookup(name, span)? {
                Some(Decl::Struct(id)) => {
                    let ty = self.globals.struct_ty(id);
                    self.check_construct(ty, args, span)
                }
                Some(Decl::Fn(_)) => Err(SemanticError::NamedArgsOnFunction {
                    name: name.clone(),
                    span,
                }),
                Some(Decl::Module(_)) => Err(SemanticError::ModuleNotValue {
                    name: name.clone(),
                    what: "a struct",
                    span,
                }),
                None => Err(self.undefined_function(name, span)),
            },
            Ast::Tuple(elems) => self.check_tuple(elems, expected, span),
            Ast::Array(elems) => self.check_array(elems, expected, span),
            Ast::Comprehension(array) => self.check_comprehension(array, expected, span),
            Ast::Index { base, indices } => {
                if indices.len() != 1 {
                    return Err(SemanticError::MultiIndexAsValue { span });
                }
                let base = self.check_base(base, Access::Value)?;
                let element = self.check_index(base, &indices[0], span)?;
                if element.ty == Type::Text {
                    return Err(SemanticError::TextRangeAsValue { span });
                }
                if let Type::Elements(_) = element.ty {
                    return Err(SemanticError::RangeAsValue { span });
                }
                Ok(element)
            }
            Ast::Wildcard => Err(SemanticError::WildcardAsValue { span }),
            // The last index of the innermost `[]`, a `usize`: a constant
            // for an array.
            Ast::Last => match self.lasts.last() {
                None => Err(SemanticError::LastOutsideBrackets { span }),
                Some(LastOf::Array(ty, 0)) => Err(SemanticError::LastOfEmpty {
                    ty: ty.clone(),
                    span,
                }),
                Some(&LastOf::Array(_, len)) => {
                    self.int_literal(BigInt::from(len - 1), Type::USize, span)
                }
                // `length - 1`, computed where -1 fits: of no elements, the
                // conversion back traps, whatever the overflow mode.
                Some(LastOf::Length(length)) => {
                    let wide = Type::Int(self.target().pointer_width() + 1);
                    let length = super::operator::widen(length.clone(), &wide);
                    let one = self.int_literal(BigInt::from(1), wide.clone(), span)?;
                    let op = crate::middle::ops::BinOp::SubWrapping;
                    let last = super::operator::binary(op, wide, length, one, span);
                    Ok(super::operator::widen(last, &Type::USize))
                }
                Some(LastOf::Elements) => Ok(Expr {
                    kind: ExprKind::LastIndex { or_zero: false },
                    ty: Type::USize,
                    span,
                }),
            },
            // The parser makes ranges only as indices, which
            // `check_index` takes.
            Ast::Range(_) => Err(SemanticError::NotSupportedYet {
                what: "a range here",
                span,
            }),
            // `(x)` is `x`, but `(net)` is a module used as a value.
            Ast::Group(inner) => self.check_expr_raw(inner, expected),
            Ast::AddressOf(operand) => {
                // The destination picks the flavor, `&T`, `&mut T`, `*T`
                // or `*mut T`, as it picks the type of a literal.
                let place = self.check_addressed_place(operand)?;
                self.address_of(place, expected, span)
            }
            Ast::UnaryOp { op, operand } => self.check_unary(op, operand, expected, span),
            Ast::Cast { operand, ty } => self.check_cast(operand, ty, span),
            Ast::BinOp { lhs, op, rhs } => self.check_binary(op, lhs, rhs, expected, span),
            Ast::Call { name, args } => self.check_call(name, args, span),
            Ast::IfElse {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.check_condition(condition)?;
                let (then_expr, else_expr) = self.check_pair(then_branch, else_branch, expected)?;
                if_else(condition, then_expr, else_expr, span)
            }
        }
    }

    /// Checks `expr` against an expectation that may leave some elements of
    /// a tuple unknown, as the pattern `u8 a, _` does.
    ///
    /// A fully known expectation is the plain [`Self::check_expr`]. A
    /// partial one reaches the elements of tuple literals through
    /// conditional expressions; anything else is checked without
    /// expectation.
    pub(super) fn check_expr_expecting(
        &mut self,
        expr: &ast::Expr,
        expected: &Expectation,
    ) -> SemanticResult<Expr> {
        if let Some(ty) = expected.to_type() {
            return self.check_expr(expr, Some(&ty));
        }
        let Expectation::Tuple(parts) = expected else {
            return self.check_expr(expr, None);
        };
        let span = expr.span;
        match &expr.kind {
            Ast::Tuple(elems) if elems.len() == parts.len() => {
                let elems = elems
                    .iter()
                    .zip(parts)
                    .map(|(elem, part)| self.check_expr_expecting(elem, part))
                    .collect::<SemanticResult<Vec<_>>>()?;
                Ok(tuple_expr(elems, span))
            }
            Ast::IfElse {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.check_condition(condition)?;
                // As in `check_pair`: a branch of known type gives its type
                // to a context-dependent one.
                let (then_expr, else_expr) =
                    match (needs_context(then_branch), needs_context(else_branch)) {
                        (false, true) => {
                            let then_expr = self.check_expr_expecting(then_branch, expected)?;
                            let else_expr = self.check_expr(else_branch, Some(&then_expr.ty))?;
                            (then_expr, else_expr)
                        }
                        (true, false) => {
                            let else_expr = self.check_expr_expecting(else_branch, expected)?;
                            let then_expr = self.check_expr(then_branch, Some(&else_expr.ty))?;
                            (then_expr, else_expr)
                        }
                        _ => (
                            self.check_expr_expecting(then_branch, expected)?,
                            self.check_expr_expecting(else_branch, expected)?,
                        ),
                    };
                if_else(condition, then_expr, else_expr, span)
            }
            _ => self.check_expr(expr, None),
        }
    }

    /// Checks `expr` and requires it to have type `expected`.
    pub(super) fn check_expr_has_type(
        &mut self,
        expr: &ast::Expr,
        expected: &Type,
    ) -> SemanticResult<Expr> {
        // A tuple literal of the wrong length is reported by counting
        // values: `return a, b;` in a function returning `i32` expects 1.
        if let Ast::Tuple(elems) = &expr.kind {
            let arity = expected.tuple_elems().map_or(1, <[Type]>::len);
            if arity != elems.len() {
                return Err(SemanticError::TupleArityMismatch {
                    expected: arity,
                    found: elems.len(),
                    span: expr.span,
                });
            }
        }
        let checked = self.check_expr(expr, Some(expected))?;
        self.coerce(checked, expected)
    }

    /// Checks a `bool` condition.
    pub(super) fn check_condition(&mut self, expr: &ast::Expr) -> SemanticResult<Expr> {
        let condition = self.check_expr(expr, Some(&Type::Bool))?;
        if !condition.ty.is_bool() {
            return Err(SemanticError::ConditionNotBool {
                found: condition.ty.to_string(),
                span: expr.span,
            });
        }
        Ok(condition)
    }

    /// Checks two expressions that must end up with the same type, such as
    /// the operands of `+` or the branches of an `if`.
    ///
    /// If exactly one side is context-dependent (a numeric literal expression,
    /// address literal, or address-of expression), it uses the type of the
    /// other side. Otherwise both sides are checked against `expected`.
    /// The caller decides whether the resulting types agree.
    pub(super) fn check_pair(
        &mut self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        expected: Option<&Type>,
    ) -> SemanticResult<(Expr, Expr)> {
        self.check_pair_with(lhs, rhs, expected, Type::clone)
    }

    /// [`check_pair`](Self::check_pair), where the type one operand gives
    /// the other is `context` of its own type.
    pub(super) fn check_pair_with(
        &mut self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        expected: Option<&Type>,
        context: impl Fn(&Type) -> Type,
    ) -> SemanticResult<(Expr, Expr)> {
        match (needs_context(lhs), needs_context(rhs)) {
            (false, true) => {
                let lhs = self.check_expr(lhs, expected)?;
                let rhs = self.check_expr(rhs, Some(&context(&lhs.ty)))?;
                Ok((lhs, rhs))
            }
            (true, false) => {
                let rhs = self.check_expr(rhs, expected)?;
                let lhs = self.check_expr(lhs, Some(&context(&rhs.ty)))?;
                Ok((lhs, rhs))
            }
            _ => Ok((
                self.check_expr(lhs, expected)?,
                self.check_expr(rhs, expected)?,
            )),
        }
    }

    /// [`Self::check_place`] for the operand of an `@`: a range in it is a
    /// slice.
    pub(super) fn check_addressed_place(&mut self, expr: &ast::Expr) -> SemanticResult<Expr> {
        let slicing = std::mem::replace(&mut self.slicing, true);
        let place = self.check_place(expr);
        self.slicing = slicing;
        place
    }

    /// Checks an expression that must denote a memory location, which it
    /// denotes exactly: a variable of type `&T` is the reference itself.
    /// Field access and indexing follow the references to their base; a
    /// `*T` must be dereferenced with an explicit `*p`, and a reference is
    /// never: it dereferences automatically.
    pub(super) fn check_place(&mut self, expr: &ast::Expr) -> SemanticResult<Expr> {
        if let Some(typed) = self
            .typed_once
            .get(&(std::ptr::from_ref(expr) as usize, true))
        {
            return Ok(typed.clone());
        }
        let span = expr.span;
        match &expr.kind {
            Ast::Group(inner) => self.check_place(inner),
            Ast::Ident(name) => {
                let Some(binding) = self.scopes.lookup(name) else {
                    if name == SELF_NAME {
                        return Err(SemanticError::SelfOutsideMethod { span });
                    }
                    if let Some(decl @ Decl::Module(_)) = self.lookup(name, span)? {
                        return Err(super::structs::not_a_value(name.clone(), &decl, span));
                    }
                    self.globals.resolver.check_imported(name, span)?;
                    return Err(SemanticError::UndefinedVariable {
                        name: name.clone(),
                        span,
                    });
                };
                Ok(Expr {
                    kind: ExprKind::Binding(binding),
                    ty: self.bindings[binding].ty.clone(),
                    span,
                })
            }
            Ast::Deref(operand) => {
                // The pointer is a value: a range in it is not what `@` takes.
                let slicing = std::mem::replace(&mut self.slicing, false);
                let raw = self.check_expr_raw(operand, None);
                self.slicing = slicing;
                let raw = raw?;
                let refers = matches!(raw.ty, Type::Reference(..));
                let pointer = deref_all(raw);
                if pointer.ty.is_view() {
                    return Err(SemanticError::DerefOfReference {
                        what: match &operand.kind {
                            Ast::Ident(name) => format!("`{name}`"),
                            _ => "this".to_owned(),
                        },
                        span,
                    });
                }
                let Some(pointee) = pointer.ty.pointee().cloned() else {
                    if refers {
                        let what = match &operand.kind {
                            Ast::Ident(name) => format!("`{name}`"),
                            _ => "this".to_owned(),
                        };
                        return Err(SemanticError::DerefOfReference { what, span });
                    }
                    return Err(SemanticError::CannotDereference {
                        found: pointer.ty.to_string(),
                        span,
                    });
                };
                Ok(Expr {
                    kind: ExprKind::Deref(Box::new(pointer)),
                    ty: pointee,
                    span,
                })
            }
            Ast::Field { base, index } if base.is_place() => {
                self.check_field(base, *index, Access::Place, span)
            }
            Ast::Index { base, indices } if base.is_place() && indices.len() == 1 => {
                let base = self.check_base(base, Access::Place)?;
                self.check_index(base, &indices[0], span)
            }
            Ast::Member { base, name, .. } if base.is_place() => {
                self.check_member(base, name, Access::Place, span)
            }
            _ => Err(SemanticError::NotAPlaceExpression { span }),
        }
    }

    /// Builds an integer literal of type `ty`, checking that it fits.
    pub(super) fn int_literal(&self, value: BigInt, ty: Type, span: Span) -> SemanticResult<Expr> {
        let fits = self
            .target()
            .int_bounds(&ty)
            .is_some_and(|(min, max)| min <= value && value <= max);
        if !fits {
            return Err(SemanticError::LiteralOutOfRange { value, ty, span });
        }
        Ok(Expr {
            kind: ExprKind::Literal(Literal::Int(value)),
            ty,
            span,
        })
    }

    fn address_literal(
        &self,
        value: &BigInt,
        expected: Option<&Type>,
        span: Span,
    ) -> SemanticResult<Expr> {
        let ty = match expected {
            Some(ty) if ty.is_view() => {
                return Err(SemanticError::AddressLiteralAsView {
                    ty: ty.clone(),
                    span,
                });
            }
            Some(ty) if ty.is_indirect() => ty.clone(),
            _ => return Err(SemanticError::AddressLiteralWithoutPointerType { span }),
        };
        let (min, max) = self.target().address_bounds();
        if *value < min || *value > max {
            return Err(SemanticError::LiteralOutOfRange {
                value: value.clone(),
                ty,
                span,
            });
        }
        Ok(Expr {
            kind: ExprKind::Literal(Literal::Address(value.clone())),
            ty,
            span,
        })
    }

    fn check_unary(
        &mut self,
        op: &ast::UnaryOp,
        operand: &ast::Expr,
        expected: Option<&Type>,
        span: Span,
    ) -> SemanticResult<Expr> {
        // `-literal` is a negative literal, so that e.g. `-128` fits `i8`.
        if *op == ast::UnaryOp::Neg {
            match &operand.kind {
                Ast::Int(value) => {
                    return self.int_literal(-value, LiteralClass::Int.ty_for(expected), span);
                }
                Ast::Float(value) => return Ok(float_literal(-value, expected, span)),
                _ => {}
            }
        }

        let operand = self.check_expr(operand, expected)?;
        let ty = &operand.ty;
        let (mir_op, symbol, requirement, valid) = match op {
            ast::UnaryOp::Neg => (
                UnOp::Neg,
                "-",
                "numeric type",
                ty.is_integer() || ty.is_float(),
            ),
            ast::UnaryOp::Not => (UnOp::Not, "not", "`bool`", ty.is_bool()),
            ast::UnaryOp::BitwiseNot => (UnOp::Not, "~", "integer type", ty.is_integer()),
        };
        if !valid {
            return Err(SemanticError::InvalidOperands {
                op: symbol.to_owned(),
                detail: format!("expected {requirement}, found `{}`", operand.ty),
                span,
            });
        }
        Ok(Expr {
            ty: operand.ty.clone(),
            kind: ExprKind::Unary {
                op: mir_op,
                operand: Box::new(operand),
            },
            span,
        })
    }

    fn check_call(&mut self, name: &str, args: &[ast::Expr], span: Span) -> SemanticResult<Expr> {
        let decl = self.lookup(name, span)?;
        self.call_decl(decl, name, args, span)
    }

    /// Checks the call `name(args)` of what `name` denotes, `decl`.
    pub(super) fn call_decl(
        &mut self,
        decl: Option<Decl>,
        name: &str,
        args: &[ast::Expr],
        span: Span,
    ) -> SemanticResult<Expr> {
        match decl {
            // A struct is built from named fields; without arguments there
            // is nothing to name, so `Empty()` builds a struct without
            // fields.
            Some(Decl::Struct(id)) => {
                if args.is_empty() {
                    let ty = self.globals.struct_ty(id);
                    return self.check_construct(ty, &[], span);
                }
                Err(SemanticError::PositionalStructArgs {
                    ty: name.to_owned(),
                    span,
                })
            }
            Some(Decl::Fn(set)) => {
                let resolved = self.resolve_overload(&set, name, false, args, span)?;
                self.call_resolved(resolved, name, None, args, span)
            }
            Some(Decl::Module(_)) => Err(SemanticError::ModuleNotValue {
                name: name.to_owned(),
                what: "a function",
                span,
            }),
            None => Err(self.undefined_function(name, span)),
        }
    }

    /// The error for a call of `name`, which nothing defines: with the
    /// import to add if std has it.
    pub(super) fn undefined_function(&self, name: &str, span: Span) -> SemanticError {
        if self.globals.resolver.std_exports(name) {
            return SemanticError::NotDefinedInStd {
                name: name.to_owned(),
                span,
            };
        }
        SemanticError::UndefinedFunction {
            name: name.to_owned(),
            span,
        }
    }

    /// Builds the call of `callee`, written `name`, checking `args` against
    /// its parameters. A method call passes its already checked `receiver`
    /// first, in front of the arguments the user wrote.
    pub(super) fn call(
        &mut self,
        callee: DefId,
        name: &str,
        receiver: Option<Expr>,
        args: &[ast::Expr],
        span: Span,
    ) -> SemanticResult<Expr> {
        let typed = args.iter().map(|_| None).collect();
        self.call_resolved(Resolved { callee, typed }, name, receiver, args, span)
    }

    /// [`Self::call`] of the function overload resolution picked, with
    /// the arguments it already typed.
    pub(super) fn call_resolved(
        &mut self,
        resolved: Resolved,
        name: &str,
        receiver: Option<Expr>,
        args: &[ast::Expr],
        span: Span,
    ) -> SemanticResult<Expr> {
        let Resolved { callee, typed } = resolved;
        let globals = self.globals;
        let signature = &globals.signatures[callee];
        let params = &signature.params[usize::from(receiver.is_some())..];
        if args.len() != params.len() {
            return Err(SemanticError::ArgumentCountMismatch {
                name: name.to_owned(),
                expected: params.len(),
                got: args.len(),
                span,
            });
        }
        let mut checked = Vec::with_capacity(signature.params.len());
        checked.extend(receiver);
        for ((arg, typed), param_ty) in args.iter().zip(typed).zip(params) {
            let mut arg = match typed {
                Some(arg) => self.coerce(arg, param_ty)?,
                None => self.check_expr_has_type(arg, param_ty)?,
            };
            // An `@place` passed to a `&mut` parameter is two-phase, like a
            // receiver: the arguments after it may still read the place.
            if let ExprKind::AddressOf {
                kind: IndirectionKind::Reference,
                two_phase,
                ..
            } = &mut arg.kind
                && matches!(param_ty, Type::Reference(_, Mutability::Mut))
            {
                *two_phase = true;
            }
            checked.push(arg);
        }
        Ok(Expr {
            kind: ExprKind::Call {
                callee,
                args: checked,
            },
            ty: signature.return_ty.clone(),
            span,
        })
    }
}

/// Whether `expr` takes its type from context: a numeric literal
/// expression, an address literal, an address-of expression, a tuple
/// literal containing one of those, an array whose elements all need
/// context, whether listed or given by one expression, or a conditional
/// expression whose branches both do.
pub(super) fn needs_context(expr: &ast::Expr) -> bool {
    match &expr.kind {
        Ast::Address(_) | Ast::AddressOf(_) | Ast::Str(_) => true,
        Ast::Tuple(elems) => elems.iter().any(needs_context),
        Ast::Array(elems) => elems.iter().all(needs_context),
        Ast::Comprehension(array) => needs_context(&array.value),
        Ast::IfElse {
            then_branch,
            else_branch,
            ..
        } => needs_context(then_branch) && needs_context(else_branch),
        _ => literal_class(expr).is_some(),
    }
}

/// The conditional expression `then_expr if condition else else_expr`,
/// whose branches must have one type.
pub(super) fn if_else(
    condition: Expr,
    then_expr: Expr,
    else_expr: Expr,
    span: Span,
) -> SemanticResult<Expr> {
    if then_expr.ty != else_expr.ty {
        return Err(SemanticError::TypeMismatch {
            expected: then_expr.ty.to_string(),
            found: else_expr.ty.to_string(),
            span: else_expr.span,
        });
    }
    Ok(Expr {
        ty: then_expr.ty.clone(),
        kind: ExprKind::If {
            condition: Box::new(condition),
            then_expr: Box::new(then_expr),
            else_expr: Box::new(else_expr),
        },
        span,
    })
}

/// A string literal, typed by its destination: `[]u8` holds any bytes, a
/// `[N]u8` copies exactly `N`, and anything else gets the default type,
/// `str`, which must be valid UTF-8.
fn string_literal(
    bytes: &[u8],
    expected: Option<&Type>,
    speculating: bool,
    span: Span,
) -> SemanticResult<Expr> {
    let byte = Type::UInt(8);
    let literal = |ty: Type| Expr {
        kind: ExprKind::Literal(Literal::Bytes(bytes.into())),
        ty,
        span,
    };
    match expected {
        Some(Type::Array(elem, len)) if **elem == byte => {
            if bytes.len() != *len as usize {
                return Err(SemanticError::StringLengthMismatch {
                    expected: *len,
                    found: bytes.len(),
                    span,
                });
            }
            // A copy of the bytes, which the array owns.
            let elems = bytes
                .iter()
                .map(|&value| Expr {
                    kind: ExprKind::Literal(Literal::Int(value.into())),
                    ty: byte.clone(),
                    span,
                })
                .collect();
            Ok(Expr {
                kind: ExprKind::Array(elems),
                ty: Type::Array(Box::new(byte), *len),
                span,
            })
        }
        Some(ty) if ty.as_slice() == Some((&byte, Mutability::Not)) => Ok(literal(ty.clone())),
        Some(ty) if ty.as_slice() == Some((&byte, Mutability::Mut)) => {
            Err(SemanticError::StringLiteralNotMutable { span })
        }
        _ => match std::str::from_utf8(bytes) {
            Ok(_) => Ok(literal(Type::str())),
            Err(_) if speculating => Ok(literal(Type::str())),
            Err(error) => Err(SemanticError::StringNotUtf8 {
                byte: bytes[error.valid_up_to()],
                span,
            }),
        },
    }
}

fn float_literal(value: f64, expected: Option<&Type>, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Literal(Literal::Float(value)),
        ty: LiteralClass::Float.ty_for(expected),
        span,
    }
}
