//! Checking of struct construction and member access.
//!
//! Construction and member lookup each go through one function here
//! ([`FnCtxt::check_construct`] and [`GlobalCtxt::lookup_member`]), so that
//! whatever later changes what `Rect(..)` or `r.name` may mean changes it
//! in one place.

use crate::error::{SemanticError, SemanticResult, TypeError};
use crate::frontend::ast;
use crate::frontend::modules::Reach;
use crate::middle::ops::{CastKind, IndirectionKind};
use crate::middle::thir::{Expr, ExprKind};
use crate::source::Span;
use crate::types::{Mutability, StructId, StructTy, Type};

use super::expr::Access;
use super::items::Member;
use super::resolve::Decl;
use super::{FnCtxt, GlobalCtxt};

impl GlobalCtxt<'_> {
    /// The type of struct `id`.
    pub(super) fn struct_ty(&self, id: StructId) -> StructTy {
        match self.structs.table.ty(id) {
            Type::Struct(struct_ty) => struct_ty,
            _ => unreachable!("a struct id names a struct type"),
        }
    }
}

impl FnCtxt<'_, '_> {
    /// What `name`, used at `span`, denotes on a value of struct `id`, if
    /// anything. A member without `pub` is usable only in the struct's
    /// own file.
    pub(super) fn lookup_member(
        &self,
        id: StructId,
        name: &str,
        span: Span,
    ) -> SemanticResult<Option<Member>> {
        let globals = self.globals;
        let Some(entry) = globals
            .structs
            .members
            .get(id)
            .and_then(|members| members.get(name))
        else {
            return Ok(None);
        };
        // From another package, a member is reached only on a struct that
        // package exports.
        let owner = globals.resolver.path(globals.structs.modules[id]);
        if owner.package != globals.resolver.path(self.module).package
            && !globals.resolver.exports_struct(id)
        {
            return Err(SemanticError::StructNotExported {
                name: name.to_owned(),
                ty: globals.structs.table.ty(id).to_string(),
                package: owner.segments[0].clone(),
                span,
            });
        }
        let outside = globals.structs.modules[id] != self.module;
        if !entry.is_pub && outside {
            return Err(SemanticError::PrivateMember {
                name: name.to_owned(),
                ty: globals.structs.table.ty(id).to_string(),
                decl_span: entry.span,
                span,
            });
        }
        // Outside the struct's file, only the `pub` functions of a set.
        Ok(Some(match &entry.member {
            Member::Functions(set) if outside => Member::Functions(
                set.iter()
                    .copied()
                    .filter(|&def| globals.items[def].is_pub)
                    .collect(),
            ),
            member => member.clone(),
        }))
    }
}

impl FnCtxt<'_, '_> {
    /// Checks `Name(field = value, ..)`, which builds a struct from all of
    /// its fields, named in any order.
    ///
    /// The values are evaluated in the order they are written, whatever
    /// the order of the fields.
    pub(super) fn check_construct(
        &mut self,
        ty: StructTy,
        args: &[ast::NamedArg],
        span: Span,
    ) -> SemanticResult<Expr> {
        let globals = self.globals;
        let def = globals
            .structs
            .table
            .get(ty.id)
            .expect("a resolved struct type is defined");
        // Outside the struct's file, building it needs every field to be
        // visible: it would otherwise set a private one.
        for field in &def.fields {
            let named = args.iter().find(|arg| arg.name == field.name);
            self.lookup_member(ty.id, &field.name, named.map_or(span, |arg| arg.name_span))?;
        }
        let mut given: Vec<Option<Span>> = vec![None; def.fields.len()];
        let mut fields = Vec::with_capacity(args.len());
        for arg in args {
            let Some(index) = def.fields.iter().position(|field| field.name == arg.name) else {
                return Err(SemanticError::UnknownField {
                    name: arg.name.clone(),
                    ty: ty.name.to_string(),
                    span: arg.name_span,
                });
            };
            if let Some(first_span) = given[index].replace(arg.name_span) {
                return Err(SemanticError::DuplicateFieldInit {
                    name: arg.name.clone(),
                    first_span,
                    span: arg.name_span,
                });
            }
            let value = self.check_expr_has_type(&arg.value, &def.fields[index].ty)?;
            fields.push((index as u32, value));
        }
        if let Some(missing) = given.iter().position(Option::is_none) {
            return Err(SemanticError::MissingField {
                name: def.fields[missing].name.clone(),
                ty: ty.name.to_string(),
                span,
            });
        }
        Ok(Expr {
            kind: ExprKind::Struct { fields },
            ty: Type::Struct(ty),
            span,
        })
    }

    /// Checks `base.name`: a stored field, a place if `base` is one, or a
    /// computed property, a value.
    ///
    /// Like tuple elements, members are not reached through a pointer:
    /// `p.width` on a `*Rect` is an error; write `(*p).width`.
    pub(super) fn check_member(
        &mut self,
        base: &ast::Expr,
        name: &str,
        access: Access,
        span: Span,
    ) -> SemanticResult<Expr> {
        let globals = self.globals;
        match self
            .path_target(base)
            .map_err(|err| suggest_item(err, name))?
        {
            // `geo.f` or `geo.Rect`: a declaration of a module, which is
            // not a value.
            Some(Decl::Module(path)) => {
                let ident = ast::Ident {
                    name: name.to_owned(),
                    span,
                };
                let reach = self.path_reach(base);
                let (decl, _, last) =
                    globals
                        .resolver
                        .resolve_in_module(self.module, &path, &reach, &[ident])?;
                self.mark_path(base, &decl, &last);
                let written = format!("{}.{name}", written_path(base));
                return Err(not_a_value(written, &decl, span));
            }
            Some(decl @ Decl::Fn(_)) => {
                return Err(not_a_value(written_path(base), &decl, base.span));
            }
            Some(Decl::Struct(_)) | None => {}
        }
        if let Some(struct_ty) = self.named_struct(base)? {
            // Only functions are reached through the name of a struct, and
            // a function is called.
            return Err(match self.lookup_member(struct_ty.id, name, span)? {
                Some(Member::Functions(_)) => not_called(name, &struct_ty, span),
                Some(Member::Property { .. }) => needs_receiver(name, &struct_ty, span),
                _ => no_such_member(name, &struct_ty.name, span),
            });
        }
        let base = self.check_base(base, access)?;
        if let Some(member) = self.view_member(base.clone(), name, access, span)? {
            return Ok(member);
        }
        let Type::Struct(struct_ty) = &base.ty else {
            return Err(member_of(&base, name, span));
        };
        match self.lookup_member(struct_ty.id, name, span)? {
            Some(Member::Field(index)) => {
                let ty = globals
                    .structs
                    .table
                    .field_ty(&base.ty, index)
                    .expect("a field member has a definition")
                    .clone();
                Ok(Expr {
                    kind: ExprKind::Field {
                        base: Box::new(base),
                        index,
                    },
                    ty,
                    span,
                })
            }
            // A read runs the getter on a reference to the value.
            Some(Member::Property { getter }) => match access {
                Access::Value => self.call(
                    getter,
                    name,
                    Some(reference_to(base, Mutability::Not)),
                    &[],
                    span,
                ),
                Access::Place => Err(SemanticError::PropertyNotAssignable {
                    name: name.to_owned(),
                    ty: struct_ty.name.to_string(),
                    span,
                }),
            },
            Some(Member::Functions(_)) => Err(not_called(name, struct_ty, span)),
            None => Err(no_such_member(name, &struct_ty.name, span)),
        }
    }

    /// The built-in members of arrays, slices and `str`: `length`, and the
    /// `pointer` of a slice or `str`. Neither can be assigned.
    fn view_member(
        &self,
        base: Expr,
        name: &str,
        access: Access,
        span: Span,
    ) -> SemanticResult<Option<Expr>> {
        let (kind, ty) = match (&base.ty, name) {
            (Type::Array(_, len), "length") => {
                if access == Access::Place {
                    return Err(SemanticError::PropertyNotAssignable {
                        name: name.to_owned(),
                        ty: base.ty.to_string(),
                        span,
                    });
                }
                // A constant, unless the base must still be evaluated: a
                // call, or an index with its bounds check. Then the length
                // is read from a view of it.
                if plain_path(&base) {
                    let Some(pointer) = pointer_followed(&base) else {
                        return Ok(Some(self.int_literal((*len).into(), Type::USize, span)?));
                    };
                    return Ok(Some(Expr {
                        kind: ExprKind::ArrayLength {
                            pointer: Box::new(pointer.clone()),
                            length: (*len).into(),
                        },
                        ty: Type::USize,
                        span,
                    }));
                }
                let elem = base.ty.elem_ty().cloned().expect("an array");
                let view = Type::slice(elem, Mutability::Not);
                let view = self.address_of(base, Some(&view), span)?;
                return Ok(Some(Expr {
                    kind: ExprKind::Cast {
                        kind: CastKind::SliceLength,
                        operand: Box::new(view),
                    },
                    ty: Type::USize,
                    span,
                }));
            }
            (ty, "length") if ty.is_view() => (CastKind::SliceLength, Type::USize),
            (ty, "pointer") if let Some((elem, mutability)) = ty.as_slice() => (
                CastKind::SlicePointer,
                Type::Pointer(Box::new(elem.clone()), mutability),
            ),
            (ty, "pointer") if ty.is_str() => (
                CastKind::SlicePointer,
                Type::Pointer(Box::new(Type::UInt(8)), Mutability::Not),
            ),
            _ => return Ok(None),
        };
        if access == Access::Place {
            return Err(SemanticError::PropertyNotAssignable {
                name: name.to_owned(),
                ty: base.ty.to_string(),
                span,
            });
        }
        Ok(Some(Expr {
            kind: ExprKind::Cast {
                kind,
                operand: Box::new(base),
            },
            ty,
            span,
        }))
    }

    /// Checks `receiver.name(args)`: a method called on a value, or an
    /// associated function called on the name of its struct.
    ///
    /// A method is an ordinary function whose first argument is the value
    /// it is called on, or a reference to it for a `&self` method.
    pub(super) fn check_method_call(
        &mut self,
        call: &ast::MethodCall,
        span: Span,
    ) -> SemanticResult<Expr> {
        let ast::MethodCall {
            receiver,
            name,
            name_span,
            args,
            named,
        } = call;
        let name = name.as_str();
        match self
            .path_target(receiver)
            .map_err(|err| suggest_item(err, name))?
        {
            // `geo.f(..)`, `geo.Rect()`, `geo.Rect(width = 1)`: a
            // declaration of a module, called.
            Some(Decl::Module(path)) => {
                let ident = ast::Ident {
                    name: name.to_owned(),
                    span: *name_span,
                };
                let reach = self.path_reach(receiver);
                let (decl, _, last) = self.globals.resolver.resolve_in_module(
                    self.module,
                    &path,
                    &reach,
                    &[ident],
                )?;
                self.mark_path(receiver, &decl, &last);
                if named.is_empty() {
                    return self.call_decl(Some(decl), name, args, span);
                }
                return match decl {
                    Decl::Struct(id) => {
                        let ty = self.globals.struct_ty(id);
                        self.check_construct(ty, named, span)
                    }
                    Decl::Fn(_) => Err(SemanticError::NamedArgsOnFunction {
                        name: name.to_owned(),
                        span,
                    }),
                    Decl::Module(_) => Err(SemanticError::ModuleNotValue {
                        name: name.to_owned(),
                        what: "a struct",
                        span,
                    }),
                };
            }
            Some(decl @ Decl::Fn(_)) => {
                return Err(not_a_value(written_path(receiver), &decl, receiver.span));
            }
            Some(Decl::Struct(_)) | None => {}
        }
        if let Some(first) = named.first() {
            return Err(SemanticError::NamedArgsOnMethod {
                span: first.name_span,
            });
        }
        if let Some(struct_ty) = self.named_struct(receiver)? {
            return match self.lookup_member(struct_ty.id, name, span)? {
                Some(Member::Functions(set)) => {
                    let associated = self.with_receiver(&set, false);
                    if associated.is_empty() {
                        return Err(needs_receiver(name, &struct_ty, span));
                    }
                    let resolved = self.resolve_overload(&associated, name, false, args, span)?;
                    self.call_resolved(resolved, name, None, args, span)
                }
                Some(Member::Property { .. }) => Err(needs_receiver(name, &struct_ty, span)),
                _ => Err(no_such_member(name, &struct_ty.name, span)),
            };
        }
        // `u8.checked(x)`, unless a variable has that name.
        if let ast::ExprKind::Ident(ty) = &receiver.kind
            && self.scopes.lookup(ty).is_none()
        {
            match ty.parse::<Type>() {
                Ok(ty) => return self.check_type_call(ty, name, *name_span, args, span),
                Err(TypeError::Unknown(_)) => {}
                Err(error) => {
                    return Err(SemanticError::InvalidTypeName {
                        message: error.to_string(),
                        span: receiver.span,
                    });
                }
            }
        }
        let receiver = self.check_base(receiver, Access::Value)?;
        // `s.bytes()`: the bytes of a `str`, as a `[]u8` to the same data.
        if receiver.ty.is_str() && name == "bytes" {
            if !args.is_empty() {
                return Err(SemanticError::ArgumentCountMismatch {
                    name: name.to_owned(),
                    expected: 0,
                    got: args.len(),
                    span,
                });
            }
            return Ok(Expr {
                kind: ExprKind::Cast {
                    kind: CastKind::PtrToPtr,
                    operand: Box::new(receiver),
                },
                ty: Type::slice(Type::UInt(8), Mutability::Not),
                span,
            });
        }
        let Type::Struct(struct_ty) = &receiver.ty else {
            return Err(member_of(&receiver, name, span));
        };
        match self.lookup_member(struct_ty.id, name, span)? {
            Some(Member::Functions(set)) if !self.with_receiver(&set, true).is_empty() => {
                let methods = self.with_receiver(&set, true);
                let resolved = self.resolve_overload(&methods, name, true, args, span)?;
                let receiver = match self.globals.items[resolved.callee].receiver {
                    Some(ast::Receiver::Reference(mutability, _)) => {
                        if mutability.is_mut() {
                            self.check_mut_receiver(&receiver, name)?;
                        }
                        reference_to(receiver, mutability)
                    }
                    _ => receiver,
                };
                self.call_resolved(resolved, name, Some(receiver), args, span)
            }
            Some(Member::Property { .. }) => Err(SemanticError::PropertyCalled {
                name: name.to_owned(),
                ty: struct_ty.name.to_string(),
                span,
            }),
            Some(Member::Field(_) | Member::Functions(_)) => Err(SemanticError::NotAMethod {
                name: name.to_owned(),
                ty: struct_ty.name.to_string(),
                span,
            }),
            None => Err(no_such_member(name, &struct_ty.name, span)),
        }
    }

    /// The functions of `set` that take a receiver (methods), or that do
    /// not (associated functions).
    fn with_receiver(
        &self,
        set: &[crate::middle::ids::DefId],
        receiver: bool,
    ) -> Vec<crate::middle::ids::DefId> {
        set.iter()
            .copied()
            .filter(|&def| self.globals.items[def].receiver.is_some() == receiver)
            .collect()
    }

    /// The struct `expr` names, if it is the name of a struct and not of
    /// a variable: a variable hides a struct of the same name.
    fn named_struct(&self, expr: &ast::Expr) -> SemanticResult<Option<StructTy>> {
        match self.path_target(expr)? {
            Some(Decl::Struct(id)) => Ok(Some(self.globals.struct_ty(id))),
            _ => Ok(None),
        }
    }

    /// How far the module path `expr` reaches, from the import of its
    /// first name.
    fn path_reach(&self, expr: &ast::Expr) -> Reach {
        let segments = expr.path_segments().expect("a path of names");
        self.globals.resolver.reach(self.module, &segments[0].name)
    }

    /// Marks the imports used by the module path `expr` to name `decl`,
    /// found in the module `last`.
    fn mark_path(&self, expr: &ast::Expr, decl: &Decl, last: &crate::frontend::modules::ModPath) {
        let segments = expr.path_segments().expect("a path of names");
        self.globals
            .resolver
            .mark_path(self.module, &segments[0].name, decl, last);
    }

    /// What a path `a.b.c` names, when it is a whole path of declarations
    /// and modules: `Rect`, `geo`, `geo.Rect`. `None` if it starts with a
    /// variable, names nothing, or goes on past a declaration (`r.width`,
    /// `Rect.unit`), which a member access handles.
    pub(super) fn path_target(&self, expr: &ast::Expr) -> SemanticResult<Option<Decl>> {
        let Some(segments) = expr.path_segments() else {
            return Ok(None);
        };
        if self.scopes.lookup(&segments[0].name).is_some() {
            return Ok(None);
        }
        match self
            .globals
            .resolver
            .resolve_path_prefix(self.module, &segments)?
        {
            Some((decl, used)) if used == segments.len() => Ok(Some(decl)),
            _ => Ok(None),
        }
    }
}

/// A `&T` or `&mut T` to `value`, for a `&self` or `&mut self` method or a
/// getter. A `&mut` is two-phase: see [`ExprKind::AddressOf`].
///
/// `value` need not be a place: MIR construction gives a value a temporary
/// to refer to.
fn reference_to(value: Expr, mutability: Mutability) -> Expr {
    Expr {
        ty: IndirectionKind::Reference.pointer_to(value.ty.clone(), mutability),
        span: value.span,
        kind: ExprKind::AddressOf {
            kind: IndirectionKind::Reference,
            place: Box::new(value),
            two_phase: mutability.is_mut(),
        },
    }
}

/// Names `item` in an error about an internal module, for `std.io.print`
/// where the path `std.io` is resolved before `print` is known.
fn suggest_item(err: SemanticError, item: &str) -> SemanticError {
    match err {
        SemanticError::InternalModule {
            module,
            package,
            item: None,
            span,
        } => SemanticError::InternalModule {
            module,
            package,
            item: Some(item.to_owned()),
            span,
        },
        other => other,
    }
}

/// A path as written, `geo.Rect`.
fn written_path(expr: &ast::Expr) -> String {
    expr.path_segments()
        .map(|segments| {
            segments
                .iter()
                .map(|segment| segment.name.as_str())
                .collect::<Vec<_>>()
                .join(".")
        })
        .unwrap_or_default()
}

/// The error for the declaration `decl`, written `written`, used as a
/// value.
pub(super) fn not_a_value(written: String, decl: &Decl, span: Span) -> SemanticError {
    match decl {
        Decl::Module(_) => SemanticError::ModuleNotValue {
            name: written,
            what: "a value",
            span,
        },
        other => SemanticError::NotAValue {
            name: written,
            what: other.describe(),
            span,
        },
    }
}

/// The error for a method or property used on the name of its struct.
fn needs_receiver(name: &str, ty: &StructTy, span: Span) -> SemanticError {
    SemanticError::MethodNeedsReceiver {
        name: name.to_owned(),
        ty: ty.name.to_string(),
        span,
    }
}

/// The error for `.name` on `base`, which has no members: a range of
/// elements or of text is pointed at a slice, anything else is named.
fn member_of(base: &Expr, name: &str, span: Span) -> SemanticError {
    match &base.ty {
        Type::Elements(elem) => SemanticError::RangeMember {
            name: name.to_owned(),
            slice: Type::slice((**elem).clone(), Mutability::Not).to_string(),
            span: base.span,
        },
        Type::Text => SemanticError::TextRangeAsValue { span: base.span },
        ty => no_such_member(name, &ty.to_string(), span),
    }
}

/// The error for `.name` on something of type `found` that has no such
/// member.
fn no_such_member(name: &str, found: &str, span: Span) -> SemanticError {
    SemanticError::NoSuchMember {
        name: name.to_owned(),
        found: found.to_owned(),
        span,
    }
}

/// The error for a method or associated function named without a call.
fn not_called(name: &str, ty: &StructTy, span: Span) -> SemanticError {
    SemanticError::MethodNotCalled {
        name: name.to_owned(),
        ty: ty.name.to_string(),
        span,
    }
}

/// The last pointer or reference the plain path `expr` goes through.
fn pointer_followed(expr: &Expr) -> Option<&Expr> {
    match &expr.kind {
        ExprKind::Deref(pointer) => Some(pointer),
        ExprKind::Field { base, .. } => pointer_followed(base),
        _ => None,
    }
}

/// Whether `expr` is a variable, or fields of it and dereferences: a path
/// whose evaluation has no effect and no check.
fn plain_path(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Binding(_) => true,
        ExprKind::Field { base, .. } | ExprKind::Deref(base) => plain_path(base),
        _ => false,
    }
}
