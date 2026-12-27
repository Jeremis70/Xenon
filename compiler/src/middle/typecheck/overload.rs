//! Overload resolution: which function of a set a call means.
//!
//! Resolution has no ranking and no implicit conversion. The argument count
//! decides first, then the types: an argument with a type of its own must
//! have exactly the parameter's type (after following references as any
//! argument does), and an argument that takes its type from context
//! ([`needs_context`]) must be able to take the parameter's type. Exactly
//! one candidate may remain.
//!
//! Every argument, and every part of an argument that takes its type from
//! context that has a type of its own (an element of a tuple or array, the
//! condition or a branch of a conditional, an operand such as `n` in
//! `1 << n`, the place of `@place`), is typed once, without an expected
//! type, before any candidate is tried. The checker reuses those for the
//! rest of the resolution: trying a candidate only types the literals and
//! puts the parts together, so nested overloaded calls are checked once
//! however many candidates each level tries.
//!
//! An argument that takes its type from context is tried against each
//! candidate by the real checker, in a mode that commits nothing: the
//! bindings, scopes and import marks it would make are discarded. Marking
//! the imports the parts use while they are typed first is right: they
//! belong to the call whichever candidate wins. The winner's arguments are
//! checked for real before resolution ends.

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast;
use crate::middle::ids::DefId;
use crate::middle::thir::Expr;
use crate::source::Span;
use crate::types::Type;

use super::FnCtxt;
use super::expr::needs_context;
use super::place::{convert, deref_to, passes_as};

/// An argument as resolution sees it.
enum Arg {
    /// Typed once, without an expected type, references kept: its kind
    /// never reads an expected type, so this is how a single candidate
    /// would type it too.
    Typed(Expr),
    /// Takes its type from the parameter.
    Context,
    /// Has a type of its own, but its kind hands the expected type to its
    /// parts ([`shaped`]): tried against each candidate like a context
    /// argument, so that it is typed as a single candidate would type it.
    /// Messages show it by its type, as a typed argument.
    Shaped,
}

/// The winner of a resolution, with the arguments already typed.
pub(super) struct Resolved {
    pub(super) callee: DefId,
    /// Per argument, its checked expression if resolution typed it; the
    /// others are checked against the winner's parameters.
    pub(super) typed: Vec<Option<Expr>>,
}

impl FnCtxt<'_, '_> {
    /// The parameters of `def` a caller writes: after the receiver, if
    /// `skip_receiver`.
    fn written_params(&self, def: DefId, skip_receiver: bool) -> &[Type] {
        let params = &self.globals.signatures[def].params;
        let receiver = skip_receiver && self.globals.items[def].receiver.is_some();
        &params[usize::from(receiver)..]
    }

    /// `name(T1, T2)`, for messages.
    fn overload_signature(&self, def: DefId, name: &str, skip_receiver: bool) -> String {
        let params = self
            .written_params(def, skip_receiver)
            .iter()
            .map(Type::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!("{name}({params})")
    }

    /// Picks the function of `set` that `name(args)` calls. A set of one
    /// function is that function: the call is checked against it as
    /// before, with its messages. `skip_receiver` leaves out the receiver
    /// of methods, which the caller already has.
    pub(super) fn resolve_overload(
        &mut self,
        set: &[DefId],
        name: &str,
        skip_receiver: bool,
        args: &[ast::Expr],
        span: Span,
    ) -> SemanticResult<Resolved> {
        if let [callee] = set {
            return Ok(Resolved {
                callee: *callee,
                typed: args.iter().map(|_| None).collect(),
            });
        }
        let mut kept = Vec::new();
        let resolved = self.resolve_among(set, name, skip_receiver, args, span, &mut kept);
        for key in kept {
            self.typed_once.remove(&key);
        }
        resolved
    }

    /// [`Self::resolve_overload`] for a set of several functions, keeping
    /// the parts it types once under the keys it adds to `kept`.
    fn resolve_among(
        &mut self,
        set: &[DefId],
        name: &str,
        skip_receiver: bool,
        args: &[ast::Expr],
        span: Span,
        kept: &mut Vec<(usize, bool)>,
    ) -> SemanticResult<Resolved> {
        let typed = args
            .iter()
            .map(|arg| {
                Ok(if needs_context(arg) {
                    self.type_parts(arg, kept)?;
                    Arg::Context
                } else if shaped(arg) {
                    self.type_parts(arg, kept)?;
                    Arg::Shaped
                } else {
                    Arg::Typed(self.check_expr_raw(arg, None)?)
                })
            })
            .collect::<SemanticResult<Vec<_>>>()?;
        let counted: Vec<DefId> = set
            .iter()
            .copied()
            .filter(|&def| self.written_params(def, skip_receiver).len() == args.len())
            .collect();
        // Per candidate, the first context argument it cannot take, with
        // the error the checker gave.
        let mut survivors = Vec::new();
        let mut refusals: Vec<Option<SemanticError>> = Vec::new();
        for &def in &counted {
            let params = self.written_params(def, skip_receiver).to_vec();
            let mut fits = true;
            let mut refusal = None;
            for ((arg, typed), param) in args.iter().zip(&typed).zip(&params) {
                match typed {
                    Arg::Typed(expr) => {
                        if !passes_as(&expr.ty, param) {
                            fits = false;
                            break;
                        }
                    }
                    Arg::Context => {
                        if let Err(error) = self.could_take(arg, param) {
                            refusal = Some(error);
                            fits = false;
                            break;
                        }
                    }
                    Arg::Shaped => {
                        if self.could_take(arg, param).is_err() {
                            fits = false;
                            break;
                        }
                    }
                }
            }
            if fits {
                survivors.push(def);
            }
            refusals.push(refusal);
        }
        if survivors.len() > 1 {
            survivors = self.prefer_str(&survivors, args, skip_receiver);
        }
        match survivors.as_slice() {
            [callee] => {
                let params = self.written_params(*callee, skip_receiver).to_vec();
                // The context arguments are checked here, while their parts
                // are still kept.
                let typed = typed
                    .into_iter()
                    .zip(args)
                    .zip(&params)
                    .map(|((typed, arg), param)| {
                        Ok(Some(match typed {
                            Arg::Typed(expr) => convert(deref_to(expr, Some(param)), param),
                            Arg::Context | Arg::Shaped => self.check_expr_has_type(arg, param)?,
                        }))
                    })
                    .collect::<SemanticResult<_>>()?;
                Ok(Resolved {
                    callee: *callee,
                    typed,
                })
            }
            [] => {
                // A context argument every candidate refused for the same
                // reason, whatever its type: the reason is the error, such
                // as an undefined variable in `@x`.
                if let [Some(first), rest @ ..] = refusals.as_slice()
                    && rest
                        .iter()
                        .all(|other| other.as_ref().is_some_and(|other| same_error(first, other)))
                {
                    return Err(refusals.swap_remove(0).expect("just matched"));
                }
                let seen = args
                    .iter()
                    .zip(&typed)
                    .map(|(arg, typed)| match typed {
                        Arg::Typed(expr) => format!("`{}`", expr.ty),
                        // Its own type, from its parts already typed.
                        Arg::Shaped => match self.check_expr(arg, None) {
                            Ok(expr) => format!("`{}`", expr.ty),
                            Err(_) => describe_context(arg).to_owned(),
                        },
                        Arg::Context => describe_context(arg).to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(SemanticError::NoMatchingOverload {
                    name: name.to_owned(),
                    arguments: seen,
                    candidates: set
                        .iter()
                        .map(|&def| {
                            (
                                self.overload_signature(def, name, skip_receiver),
                                self.globals.items[def].span,
                            )
                        })
                        .collect(),
                    span,
                })
            }
            several => Err(SemanticError::AmbiguousCall {
                hint: self.ambiguity_hint(several, &typed, skip_receiver),
                name: name.to_owned(),
                candidates: several
                    .iter()
                    .map(|&def| {
                        (
                            self.overload_signature(def, name, skip_receiver),
                            self.globals.items[def].span,
                        )
                    })
                    .collect(),
                span,
            }),
        }
    }

    /// How to pick one of `candidates`: give a type of its own to the first
    /// argument that takes its type from context and that they take with
    /// different types.
    fn ambiguity_hint(&self, candidates: &[DefId], typed: &[Arg], skip_receiver: bool) -> String {
        let params: Vec<&[Type]> = candidates
            .iter()
            .map(|&def| self.written_params(def, skip_receiver))
            .collect();
        let differing = typed.iter().enumerate().find_map(|(index, arg)| {
            let first = params[0].get(index)?;
            (matches!(arg, Arg::Context)
                && params.iter().any(|other| other.get(index) != Some(first)))
            .then_some(first)
        });
        match differing {
            Some(ty) => format!(
                "give that argument a type of its own with a typed variable, as \
                 `let {ty} x = ...;`, and pass `x`"
            ),
            None => "no argument tells them apart, since each passes where all of them \
                     expect it"
                .to_owned(),
        }
    }

    /// Types once each part of `expr`, which takes its type from context,
    /// that has a type of its own, and keeps it for the checker, adding its
    /// key to `kept`. The literals are left to be typed per candidate.
    fn type_parts(
        &mut self,
        expr: &ast::Expr,
        kept: &mut Vec<(usize, bool)>,
    ) -> SemanticResult<()> {
        use ast::ExprKind as Ast;
        let key = |expr: &ast::Expr, place: bool| (std::ptr::from_ref(expr) as usize, place);
        if !needs_context(expr) && !shaped(expr) {
            let typed = self.check_expr_raw(expr, None)?;
            self.keep(key(expr, false), typed, kept);
            return Ok(());
        }
        match &expr.kind {
            Ast::Tuple(elems) | Ast::Array(elems) => {
                for elem in elems {
                    self.type_parts(elem, kept)?;
                }
            }
            // The value of a `for` sees names that only exist inside it: it
            // is typed whole, per candidate.
            Ast::Comprehension(array) => {
                if let ast::ComprehensionHeader::Repeat(_) = array.header {
                    self.type_parts(&array.value, kept)?;
                }
            }
            Ast::IfElse {
                condition,
                then_branch,
                else_branch,
            } => {
                self.type_parts(condition, kept)?;
                self.type_parts(then_branch, kept)?;
                self.type_parts(else_branch, kept)?;
            }
            Ast::BinOp { lhs, rhs, .. } => {
                self.type_parts(lhs, kept)?;
                self.type_parts(rhs, kept)?;
            }
            Ast::Group(inner) | Ast::UnaryOp { operand: inner, .. } => {
                self.type_parts(inner, kept)?;
            }
            Ast::AddressOf(operand) => {
                let place = self.check_addressed_place(operand)?;
                self.keep(key(operand, true), place, kept);
            }
            _ => {}
        }
        Ok(())
    }

    /// Keeps `typed` under `key` for the resolution that owns `kept`.
    ///
    /// Each resolution removes only the keys it added, not a stack of
    /// caches: an inner call is resolved while the outer one types the part
    /// holding it, so the inner keys lie inside that part, and the outer
    /// entries for the parts before it stay. A key already kept belongs to
    /// the resolution that added it, which alone removes it.
    fn keep(&mut self, key: (usize, bool), typed: Expr, kept: &mut Vec<(usize, bool)>) {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.typed_once.entry(key) {
            entry.insert(typed);
            kept.push(key);
        }
    }

    /// Whether the context argument `arg` can take the type `param`: the
    /// checker's error if not. Nothing it does is kept.
    fn could_take(&mut self, arg: &ast::Expr, param: &Type) -> SemanticResult<()> {
        self.speculate(|cx| cx.check_expr_has_type(arg, param).map(drop))
    }

    /// Runs `f` and discards every binding, scope and import mark it made.
    pub(super) fn speculate<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let bindings = self.bindings.len();
        let scopes = self.scopes.clone();
        let loops = self.loops.len();
        let globals = self.globals;
        let speculating = std::mem::replace(&mut self.speculating, true);
        let result = globals.resolver.quietly(|| f(self));
        self.speculating = speculating;
        self.bindings.truncate(bindings);
        self.scopes = scopes;
        self.loops.truncate(loops);
        result
    }

    /// Of several candidates, those where every string literal among the
    /// arguments takes its default type, `str`, if any do; else all of
    /// them. A literal's default type is not a ranking of overloads: a call
    /// mixing `str` and other types for its literals stays ambiguous.
    fn prefer_str(
        &self,
        survivors: &[DefId],
        args: &[ast::Expr],
        skip_receiver: bool,
    ) -> Vec<DefId> {
        if !args.iter().any(has_string_literal) {
            return survivors.to_vec();
        }
        let preferred: Vec<DefId> = survivors
            .iter()
            .copied()
            .filter(|&def| {
                args.iter()
                    .zip(self.written_params(def, skip_receiver))
                    .all(|(arg, param)| literals_get_str(arg, param))
            })
            .collect();
        if preferred.is_empty() {
            survivors.to_vec()
        } else {
            preferred
        }
    }
}

/// Whether the checker hands the expected type of `expr` on to its parts:
/// a tuple, an array, a conditional, a group, a unary operation, or an
/// arithmetic, bitwise, shift or power operation.
///
/// Every kind and operator is listed, with no catch-all, so that a new one
/// does not compile until someone decides: a kind that reads its expected
/// type and is not listed here would be typed differently once a second
/// overload exists. The literals and `@` read it too, but take their type
/// from it, so [`needs_context`] covers them.
fn shaped(expr: &ast::Expr) -> bool {
    use ast::BinOp as Op;
    use ast::ExprKind as Ast;
    match &expr.kind {
        Ast::Tuple(_)
        | Ast::Array(_)
        | Ast::Comprehension(_)
        | Ast::IfElse { .. }
        | Ast::Group(_)
        | Ast::UnaryOp { .. } => true,
        Ast::BinOp { op, .. } => match op {
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::AddWrapping
            | Op::SubWrapping
            | Op::MulWrapping
            | Op::BitwiseAnd
            | Op::BitwiseOr
            | Op::BitwiseXor
            | Op::LShift
            | Op::RShift
            | Op::Pow => true,
            // Their operands take each other's type, never the result's.
            Op::Eq
            | Op::NotEq
            | Op::Lt
            | Op::Gt
            | Op::LtEq
            | Op::GtEq
            | Op::LogicalAnd
            | Op::LogicalOr
            | Op::LogicalXor => false,
        },
        // Taken care of by `needs_context`.
        Ast::Int(_) | Ast::Float(_) | Ast::Str(_) | Ast::Address(_) | Ast::AddressOf(_) => false,
        // Typed the same with or without an expected type.
        Ast::Bool(_)
        | Ast::Ident(_)
        | Ast::Deref(_)
        | Ast::Index { .. }
        | Ast::Field { .. }
        | Ast::Member { .. }
        | Ast::MethodCall(_)
        | Ast::Wildcard
        | Ast::Last
        | Ast::Range(_)
        | Ast::Call { .. }
        | Ast::NamedCall { .. }
        | Ast::Cast { .. } => false,
    }
}

/// Whether two errors are the same error at the same place.
fn same_error(a: &SemanticError, b: &SemanticError) -> bool {
    a.to_string() == b.to_string() && a.span() == b.span()
}

/// What a context argument is, for messages.
fn describe_context(arg: &ast::Expr) -> &'static str {
    use ast::ExprKind as Ast;
    match &arg.kind {
        Ast::Int(_) => "an integer literal",
        Ast::Float(_) => "a float literal",
        Ast::Address(_) => "an address literal",
        Ast::Str(_) => "a string literal",
        Ast::AddressOf(_) => "an `@` address",
        Ast::Tuple(_) => "a tuple literal",
        Ast::Array(_) | Ast::Comprehension(_) => "an array literal",
        Ast::IfElse { .. } => "a conditional",
        Ast::Group(inner) => describe_context(inner),
        Ast::UnaryOp { operand, .. } => describe_context(operand),
        _ => "a literal",
    }
}

/// Whether `arg` contains a string literal where it takes its type from
/// context.
fn has_string_literal(arg: &ast::Expr) -> bool {
    use ast::ExprKind as Ast;
    match &arg.kind {
        Ast::Tuple(elems) | Ast::Array(elems) => elems.iter().any(has_string_literal),
        Ast::Comprehension(array) => has_string_literal(&array.value),
        Ast::IfElse {
            then_branch,
            else_branch,
            ..
        } => has_string_literal(then_branch) || has_string_literal(else_branch),
        Ast::Group(inner) => has_string_literal(inner),
        Ast::Str(_) => true,
        _ => false,
    }
}

/// Whether every string literal of `arg`, checked against `param`, gets
/// the type `str`.
fn literals_get_str(arg: &ast::Expr, param: &Type) -> bool {
    use ast::ExprKind as Ast;
    match &arg.kind {
        Ast::Tuple(elems) => match param.tuple_elems() {
            Some(params) => elems
                .iter()
                .zip(params)
                .all(|(elem, param)| literals_get_str(elem, param)),
            None => true,
        },
        Ast::Array(elems) => match param {
            Type::Array(elem_ty, _) => elems.iter().all(|elem| literals_get_str(elem, elem_ty)),
            _ => true,
        },
        Ast::Comprehension(array) => match param {
            Type::Array(elem_ty, _) => literals_get_str(&array.value, elem_ty),
            _ => true,
        },
        Ast::IfElse {
            then_branch,
            else_branch,
            ..
        } => literals_get_str(then_branch, param) && literals_get_str(else_branch, param),
        Ast::Group(inner) => literals_get_str(inner, param),
        Ast::Str(_) => param.is_str(),
        _ => true,
    }
}
