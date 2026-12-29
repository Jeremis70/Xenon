//! Places and references: the automatic dereferencing of references, the
//! type-directed assignment rule, `@place`, and whether a place can be
//! changed.
//!
//! A place expression denotes exactly what it names: `r` is the reference
//! variable itself, not what it refers to. Reads dereference references as
//! far as their context needs ([`deref_to`]); field access, indexing, and
//! method calls dereference them all ([`deref_all`]).
//!
//! An assignment `lhs = rhs` writes at the one level of `lhs` whose type is
//! the type of `rhs`: level 0 is `lhs` itself, which reseats a reference
//! variable, and each deeper level is reached through one more reference,
//! which writes through it. The levels of a type all have different types,
//! so at most one matches.

use crate::error::{SemanticError, SemanticResult, WriteAccess, WriteRoot};
use crate::frontend::ast::{self, ExprKind as Ast};
use crate::middle::ids::BindingId;
use crate::middle::ops::{CastKind, IndirectionKind};
use crate::middle::thir::{BindingKind, Expr, ExprKind, Literal, RangeEnd};
use crate::source::Span;
use crate::types::Type;

use super::expr::{if_else, needs_context};
use super::{FnCtxt, SELF_NAME};

/// The types reached from `ty` by following references one at a time: `ty`
/// itself, then what it refers to, down to a type that is not a reference
/// or to a slice or `str`, whose elements are no value.
pub(super) fn levels(ty: &Type) -> Vec<Type> {
    let mut levels = vec![ty.clone()];
    while let Type::Reference(inner, _) = levels.last().expect("never empty")
        && !inner.is_unsized()
    {
        let inner = (**inner).clone();
        levels.push(inner);
    }
    levels
}

/// The `T` a `&T` expression refers to; any other expression unchanged.
fn deref_once(expr: Expr) -> Expr {
    match &expr.ty {
        Type::Reference(pointee, _) => Expr {
            ty: (**pointee).clone(),
            span: expr.span,
            kind: ExprKind::Deref(Box::new(expr)),
        },
        _ => expr,
    }
}

/// Follows `count` references from `expr`.
pub(super) fn deref_n(mut expr: Expr, count: usize) -> Expr {
    for _ in 0..count {
        expr = deref_once(expr);
    }
    expr
}

/// Follows every reference from `expr`, down to a value that is not a
/// reference, or to a slice. Pointers are never followed implicitly.
pub(super) fn deref_all(mut expr: Expr) -> Expr {
    while matches!(expr.ty, Type::Reference(..)) && !expr.ty.is_view() {
        expr = deref_once(expr);
    }
    expr
}

/// [`deref_all`], then into the elements of a slice: the base of an index
/// or a range.
pub(super) fn deref_to_elements(expr: Expr) -> Expr {
    let expr = deref_all(expr);
    if expr.ty.is_view() {
        deref_once(expr)
    } else {
        expr
    }
}

/// How many references to follow from a value of type `from` to pass it
/// where `to` is expected: until the type is `to` or converts to it. `None`
/// when it cannot be passed there.
fn passing_level(from: &Type, to: &Type) -> Option<usize> {
    levels(from)
        .iter()
        .position(|ty| ty == to || ty.coerces_to(to))
}

/// Whether a value of type `from` may be passed where `to` is expected.
pub(super) fn passes_as(from: &Type, to: &Type) -> bool {
    passing_level(from, to).is_some()
}

/// Follows references from `expr` until its type is `expected` or converts
/// to it implicitly (`&mut T` to `&T`). Without such a level, or without an
/// expectation, every reference is followed: a read gets the value.
pub(super) fn deref_to(expr: Expr, expected: Option<&Type>) -> Expr {
    if let Some(expected) = expected
        && let Some(level) = passing_level(&expr.ty, expected)
    {
        return deref_n(expr, level);
    }
    // No level fits an expected indirection: the mismatch is reported
    // against the type as written, not against its referent.
    if expected.is_some_and(|ty| matches!(ty, Type::Pointer(..) | Type::Reference(..))) {
        return expr;
    }
    deref_all(expr)
}

/// Converts `expr` implicitly to `expected`, `&mut T` to `&T` or `*mut T`
/// to `*T`, with a cast that keeps the bits. Returns `expr` unchanged if no
/// conversion applies.
pub(super) fn convert(expr: Expr, expected: &Type) -> Expr {
    if !expr.ty.coerces_to(expected) {
        return expr;
    }
    if expr.ty.unsizes_to(expected) {
        // `&[N]T` to `[]T`: a slice of the whole array.
        let span = expr.span;
        return Expr {
            ty: expected.clone(),
            span,
            kind: ExprKind::AddressOf {
                kind: IndirectionKind::Reference,
                place: Box::new(whole_range(deref_once(expr))),
                two_phase: false,
            },
        };
    }
    Expr {
        ty: expected.clone(),
        span: expr.span,
        kind: ExprKind::Cast {
            kind: CastKind::PtrToPtr,
            operand: Box::new(expr),
        },
    }
}

/// All the elements of `array`, an array place or elements: what a slice
/// of the whole array refers to. Its bounds are `u32` for an array, whose
/// length is one, and `usize` for elements of a runtime length.
pub(super) fn whole_range(array: Expr) -> Expr {
    let span = array.span;
    let elem = array.ty.elem_ty().cloned().expect("an array");
    let bound = match array.ty {
        Type::Array(..) => Type::UInt(32),
        _ => Type::USize,
    };
    Expr {
        ty: Type::Elements(Box::new(elem)),
        span,
        kind: ExprKind::Range {
            start: Box::new(Expr {
                kind: ExprKind::Literal(Literal::Int(0.into())),
                ty: bound,
                span,
            }),
            base: Box::new(array),
            end: RangeEnd::Length,
            end_first: false,
        },
    }
}

/// The levels at which `value` is assigned to a place whose references
/// lead through `chain`: the first type along the references of `value`
/// that is, or converts to, a type of `chain` picks both, as
/// `(value level, place level)`.
fn assignment_level(chain: &[Type], value: &Expr) -> SemanticResult<(usize, usize)> {
    let values = levels(&value.ty);
    for (value_level, value_ty) in values.iter().enumerate() {
        if let Some(level) = chain
            .iter()
            .position(|ty| ty == value_ty || value_ty.coerces_to(ty))
        {
            return Ok((value_level, level));
        }
    }
    Err(SemanticError::TypeMismatch {
        expected: chain.last().expect("never empty").to_string(),
        found: values.last().expect("never empty").to_string(),
        span: value.span,
    })
}

/// What makes a place read-only, as found by [`FnCtxt::blame`].
enum Blame<'e> {
    /// A binding that cannot be changed.
    Binding(BindingId),
    /// The place is reached through this read-only reference or pointer.
    ReadOnly(&'e Expr),
}

impl FnCtxt<'_, '_> {
    /// Builds `@place` for the destination type `expected`, which picks a
    /// pointer or a reference and whether it can be written through.
    pub(super) fn address_of(
        &self,
        place: Expr,
        expected: Option<&Type>,
        span: Span,
    ) -> SemanticResult<Expr> {
        let (kind, mutability) = match expected {
            Some(Type::Reference(_, mutability)) => (IndirectionKind::Reference, *mutability),
            Some(Type::Pointer(_, mutability)) => (IndirectionKind::Pointer, *mutability),
            _ => return Err(SemanticError::AddressOfWithoutType { span }),
        };
        // A slice refers to elements: those of an array, or a range. A
        // `str` refers to text: that of another `str`, or a range of it.
        let place = match expected.and_then(Type::as_slice) {
            Some((elem, _)) => {
                let elements = deref_to_elements(place.clone());
                match &elements.ty {
                    Type::Array(inner, _) if **inner == *elem => whole_range(elements),
                    Type::Elements(_) => elements,
                    // Text is no slice: its bytes are `.bytes()`.
                    Type::Text => {
                        return Err(SemanticError::TypeMismatch {
                            expected: expected.map(Type::to_string).unwrap_or_default(),
                            found: Type::str().to_string(),
                            span,
                        });
                    }
                    _ => place,
                }
            }
            None if expected.is_some_and(Type::is_str) => {
                let text = deref_to_elements(place.clone());
                if text.ty == Type::Text { text } else { place }
            }
            None => place,
        };
        // A slice refers to elements that run up one by one.
        if let ExprKind::Walk { range_span, .. } = place.kind {
            return Err(SemanticError::SliceNotAscending { span: range_span });
        }
        if mutability.is_mut() {
            self.check_writable(&place, WriteAccess::Borrow, false)?;
        }
        Ok(Expr {
            ty: kind.pointer_to(place.ty.clone(), mutability),
            kind: ExprKind::AddressOf {
                kind,
                place: Box::new(place),
                two_phase: false,
            },
            span,
        })
    }

    /// Checks `place = value`, where `place` denotes exactly what the
    /// target names, and returns the place written and the value stored.
    ///
    /// A value that takes its type from context picks its level first: an
    /// address `@x` the level whose pointee is the type of `x`, anything
    /// else (a literal) the value at the end of the references.
    pub(super) fn check_assignment(
        &mut self,
        place: Expr,
        value: &ast::Expr,
    ) -> SemanticResult<(Expr, Expr)> {
        if let Ast::IfElse {
            condition,
            then_branch,
            else_branch,
        } = &value.kind
            && !needs_context(value)
        {
            return self.assign_conditional(place, condition, then_branch, else_branch, value.span);
        }
        if !needs_context(value) {
            let value = self.check_expr_raw(value, None)?;
            return self.resolve_assignment(place, value);
        }
        let chain = levels(&place.ty);
        let value_level = chain.len() - 1;
        if let Ast::IfElse { .. } = &value.kind {
            let level = self.context_level(&chain, value)?;
            let value = self.check_expr_has_type(value, &chain[level])?;
            return self.finish_assignment(place, level, value);
        }
        if let Ast::AddressOf(operand) = &value.kind {
            let target = self.check_addressed_place(operand)?;
            let level = address_level(&chain, &target.ty);
            let value = self.address_of(target, Some(&chain[level]), value.span)?;
            let value = self.coerce(value, &chain[level])?;
            return self.finish_assignment(place, level, value);
        }
        let value = self.check_expr_has_type(value, &chain[value_level])?;
        self.finish_assignment(place, value_level, value)
    }

    /// Applies the type-directed rule to `place = value` for an already
    /// checked `value`: the first type along the references of `value`
    /// that is, or converts to, a type along the references of `place`
    /// picks both levels.
    pub(super) fn resolve_assignment(
        &self,
        place: Expr,
        value: Expr,
    ) -> SemanticResult<(Expr, Expr)> {
        let chain = levels(&place.ty);
        let (value_level, level) = assignment_level(&chain, &value)?;
        let value = self.coerce(deref_n(value, value_level), &chain[level])?;
        self.finish_assignment(place, level, value)
    }

    /// Checks `place = then_branch if condition else else_branch`, where
    /// at least one branch has a type of its own: that branch picks the
    /// levels, as a plain value does, and the other is read to match.
    fn assign_conditional(
        &mut self,
        place: Expr,
        condition: &ast::Expr,
        then_branch: &ast::Expr,
        else_branch: &ast::Expr,
        span: Span,
    ) -> SemanticResult<(Expr, Expr)> {
        let condition = self.check_condition(condition)?;
        let chain = levels(&place.ty);
        let then_first = !needs_context(then_branch);
        let (probe, other) = if then_first {
            (then_branch, else_branch)
        } else {
            (else_branch, then_branch)
        };
        let probe = self.check_expr_raw(probe, None)?;
        let (value_level, level) = assignment_level(&chain, &probe)?;
        let expected = &chain[level];
        let probe = self.coerce(deref_n(probe, value_level), expected)?;
        let other = if needs_context(other) {
            self.check_expr(other, Some(expected))?
        } else {
            deref_to(self.check_expr_raw(other, None)?, Some(expected))
        };
        let other = self.coerce(other, expected)?;
        let (then_expr, else_expr) = if then_first {
            (probe, other)
        } else {
            (other, probe)
        };
        let value = if_else(condition, then_expr, else_expr, span)?;
        self.finish_assignment(place, level, value)
    }

    /// The level of `chain` a value that takes its type from context is
    /// assigned at: for `@x`, the level whose pointee is the type of `x`;
    /// for a conditional, the level of its first branch; otherwise the
    /// value at the end of the references.
    fn context_level(&mut self, chain: &[Type], value: &ast::Expr) -> SemanticResult<usize> {
        let value_level = chain.len() - 1;
        Ok(match &value.kind {
            Ast::AddressOf(operand) => {
                address_level(chain, &self.check_addressed_place(operand)?.ty)
            }
            Ast::IfElse { then_branch, .. } => self.context_level(chain, then_branch)?,
            _ => value_level,
        })
    }

    /// Follows `level` references from `place` and checks that the place
    /// reached can be assigned.
    fn finish_assignment(
        &self,
        place: Expr,
        level: usize,
        value: Expr,
    ) -> SemanticResult<(Expr, Expr)> {
        let place = deref_n(place, level);
        self.check_writable(&place, WriteAccess::Assign, true)?;
        Ok((place, value))
    }

    /// Checks the target of a compound assignment, `++`, or `--`, which
    /// changes the value at the end of the references.
    pub(super) fn check_update_target(&mut self, target: &ast::Expr) -> SemanticResult<Expr> {
        let place = deref_all(self.check_place(target)?);
        self.check_writable(&place, WriteAccess::Assign, false)?;
        Ok(place)
    }

    /// Checks that `place` can be changed `access`'s way.
    ///
    /// A variable can be changed if it is a `var` or a named result. A
    /// field or element can be changed if what holds it can. What a
    /// reference or pointer leads to can be changed if it is a `&mut T` or
    /// a `*mut T`, and for a reference, if the path the reference was read
    /// from crosses only `&mut` references too. `initializing` accepts the
    /// assignment of a deferred `let` as a whole: MIR analysis checks that
    /// it happens once.
    pub(super) fn check_writable(
        &self,
        place: &Expr,
        access: WriteAccess,
        initializing: bool,
    ) -> SemanticResult<()> {
        let Some(blame) = self.blame(place, initializing) else {
            return Ok(());
        };
        let root = match blame {
            Blame::Binding(id) => {
                let binding = &self.bindings[id];
                let name = binding.name.clone().unwrap_or_else(|| "_".to_owned());
                match binding.kind {
                    BindingKind::LoopName if self.element_copies.contains(&id) => {
                        WriteRoot::ElementCopy {
                            name,
                            elem: binding.ty.clone(),
                        }
                    }
                    BindingKind::Param => WriteRoot::Param { name },
                    BindingKind::LoopName => WriteRoot::LoopVariable { name },
                    BindingKind::Local | BindingKind::NamedReturn => WriteRoot::Let { name },
                }
            }
            Blame::ReadOnly(pointer) if self.is_self_reference(pointer) => {
                WriteRoot::SelfReference {
                    place: self.place_text(place),
                    method: self.globals.items[self.def_id].name.to_owned(),
                }
            }
            Blame::ReadOnly(pointer) => WriteRoot::ReadOnly {
                what: self.describe(pointer),
                ty: pointer.ty.clone(),
            },
        };
        Err(SemanticError::NotWritable {
            root,
            access,
            span: place.span,
        })
    }

    /// The `MutSelf` check of a `&mut self` method's receiver: it must be a
    /// place that can be changed, not a temporary.
    pub(super) fn check_mut_receiver(&self, receiver: &Expr, method: &str) -> SemanticResult<()> {
        let access = WriteAccess::MutSelf {
            method: method.to_owned(),
        };
        if !receiver.is_place() {
            return Err(SemanticError::NotWritable {
                root: WriteRoot::Temporary,
                access,
                span: receiver.span,
            });
        }
        self.check_writable(receiver, access, false)
    }

    fn blame<'e>(&self, place: &'e Expr, initializing: bool) -> Option<Blame<'e>> {
        match &place.kind {
            ExprKind::Binding(binding) => {
                let binding_data = &self.bindings[*binding];
                let writable =
                    binding_data.mutability.is_mut() || (initializing && binding_data.deferred);
                (!writable).then_some(Blame::Binding(*binding))
            }
            ExprKind::Field { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Range { base, .. }
            | ExprKind::Walk { hull: base, .. } => self.blame(base, false),
            ExprKind::Deref(pointer) => self.blame_deref(pointer),
            _ => None,
        }
    }

    /// What blocks writing through `pointer`: its own type, and for a
    /// reference, any read-only reference on the path it was read from.
    fn blame_deref<'e>(&self, pointer: &'e Expr) -> Option<Blame<'e>> {
        match &pointer.ty {
            Type::Pointer(_, mutability) => {
                (!mutability.is_mut()).then_some(Blame::ReadOnly(pointer))
            }
            Type::Reference(_, mutability) if !mutability.is_mut() => {
                Some(Blame::ReadOnly(pointer))
            }
            _ => self.blame_reached(pointer),
        }
    }

    /// The read-only references crossed to read the reference `expr`.
    fn blame_reached<'e>(&self, expr: &'e Expr) -> Option<Blame<'e>> {
        match &expr.kind {
            ExprKind::Field { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Range { base, .. }
            | ExprKind::Walk { hull: base, .. } => self.blame_reached(base),
            ExprKind::Deref(pointer) => self.blame_deref(pointer),
            _ => None,
        }
    }

    /// Whether `pointer` is the `self` of a `&self` method.
    fn is_self_reference(&self, pointer: &Expr) -> bool {
        match &pointer.kind {
            ExprKind::Binding(binding) => {
                let binding = &self.bindings[*binding];
                binding.kind == BindingKind::Param
                    && binding.name.as_deref() == Some(SELF_NAME)
                    && matches!(binding.ty, Type::Reference(..))
            }
            _ => false,
        }
    }

    /// Names a reference or pointer for a diagnostic: `` `p` `` or
    /// `` `c.current` `` when it is a variable or a part of one.
    fn describe(&self, pointer: &Expr) -> String {
        if pointer.is_place() {
            format!("`{}`", self.place_text(pointer))
        } else {
            "it".to_owned()
        }
    }

    /// Writes a place the way the source would: references are followed
    /// silently, pointers with `*`.
    pub(super) fn place_text(&self, place: &Expr) -> String {
        match &place.kind {
            ExprKind::Binding(binding) => self.bindings[*binding]
                .name
                .clone()
                .unwrap_or_else(|| "_".to_owned()),
            ExprKind::Field { base, index } => {
                let name = match &base.ty {
                    Type::Struct(struct_ty) => self
                        .globals
                        .structs
                        .table
                        .get(struct_ty.id)
                        .and_then(|def| def.fields.get(*index as usize))
                        .map_or_else(|| index.to_string(), |field| field.name.clone()),
                    _ => index.to_string(),
                };
                format!("{}.{name}", self.place_text(base))
            }
            ExprKind::Index { base, index } => {
                format!("{}[{}]", self.place_text(base), index_text(index))
            }
            ExprKind::Range {
                base, start, end, ..
            } => {
                let end = match end {
                    RangeEnd::Exclusive(end) => format!("until {}", index_text(end)),
                    RangeEnd::Inclusive(end) => format!("to {}", index_text(end)),
                    RangeEnd::Length => "to last".to_owned(),
                };
                format!("{}[{} {end}]", self.place_text(base), index_text(start))
            }
            ExprKind::Walk { hull, .. } => self.place_text(hull),
            ExprKind::Deref(pointer) => match pointer.ty {
                Type::Reference(..) => self.place_text(pointer),
                _ => format!("*{}", self.place_text(pointer)),
            },
            _ => "..".to_owned(),
        }
    }
}

/// An index as the source wrote it when it is a constant, else `..`.
fn index_text(index: &Expr) -> String {
    match &index.kind {
        ExprKind::Cast {
            kind: CastKind::IntToInt,
            operand,
        } => index_text(operand),
        ExprKind::LastIndex { .. } => "last".to_owned(),
        _ => index
            .as_int()
            .map_or_else(|| "..".to_owned(), ToString::to_string),
    }
}

/// The level of `chain` that `@x`, with `x` of type `target`, is assigned
/// at: a level referring to `x`, or a view of its elements (`r = @a` for a
/// `&mut []i32 r` and a `[4]i32 a` stores a slice of `a` into `*r`); else
/// the first if it is a reference, the value at the end otherwise.
fn address_level(chain: &[Type], target: &Type) -> usize {
    let views = |ty: &Type| match ty.as_slice() {
        Some((elem, _)) => matches!(target,
            Type::Array(inner, _) | Type::Elements(inner) if **inner == *elem),
        None => ty.is_str() && *target == Type::Text,
    };
    chain
        .iter()
        .position(|ty| ty.pointee() == Some(target))
        .or_else(|| chain.iter().position(views))
        .unwrap_or(if chain[0].is_indirect() {
            0
        } else {
            chain.len() - 1
        })
}
