//! Collection of the program's struct definitions, before any function is
//! checked.
//!
//! Structs are collected in three steps, so that their declaration order
//! does not matter: every name gets a [`StructId`], then field types are
//! resolved against those names, then structs that would contain themselves
//! are rejected.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast;
use crate::index::IndexVec;
use crate::middle::ids::DefId;
use crate::source::Span;
use crate::types::{FieldDef, Mutability, StructDef, StructId, StructTable, Type};

/// What a name after `.` denotes on a struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Member {
    /// The stored field with this index, in declaration order.
    Field(u32),
    /// A function called on a value of the struct, which it receives as
    /// its first argument.
    Method { def: DefId, receiver: ReceiverKind },
    /// A function called on the struct itself, `Name.function(..)`.
    AssocFn(DefId),
    /// A value computed on every read by the function `getter`, which
    /// receives a reference to the struct.
    Property { getter: DefId },
}

/// How a method receives the value it is called on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiverKind {
    /// `self`: a copy of the value.
    Value,
    /// `&self` or `&mut self`: a reference to the value.
    Reference(Mutability),
}

/// The members of one struct by name, each with where it is declared.
/// Fields, methods, associated functions, and properties share this one
/// namespace.
pub(super) type Members<'a> = HashMap<&'a str, (Member, Span)>;

/// A function of the program: a free function, a member function of an
/// `impl`, or the getter of a property.
#[derive(Debug)]
pub(super) struct FnItem<'a> {
    /// The name as written: of the function, or of the property.
    pub(super) name: &'a str,
    /// How a member takes the value it is used on; a getter takes it by
    /// reference.
    pub(super) receiver: Option<ast::Receiver>,
    /// The parameters after the receiver.
    pub(super) params: &'a [ast::Binding],
    /// The results written after `->`. Empty for a getter, whose single
    /// result is `property_ty`.
    pub(super) returns: &'a [ast::Binding],
    /// The type of the property this is the getter of.
    pub(super) property_ty: Option<&'a ast::TypeExpr>,
    pub(super) body: &'a [ast::Stmt],
    pub(super) attributes: &'a [ast::Attribute],
    pub(super) is_extern: bool,
    pub(super) is_prelude: bool,
    pub(super) span: Span,
    /// The struct whose `impl` declares the function, if any.
    pub(super) owner: Option<StructId>,
    /// The diagnostic name of the function. A member is `Struct.name`,
    /// which cannot be called as a free function because names have no `.`.
    pub(super) symbol: String,
    /// The linker symbol assigned to this function.
    pub(super) link_name: String,
}

impl<'a> FnItem<'a> {
    /// The item of the function `function`, declared in the `impl` of
    /// `owner` if it has one.
    fn function(
        function: &'a ast::Function,
        owner: Option<StructId>,
        symbol: String,
        link_name: String,
    ) -> Self {
        Self {
            name: &function.name,
            receiver: function.receiver,
            params: &function.params,
            returns: &function.returns,
            property_ty: None,
            body: &function.body,
            attributes: &function.attributes,
            is_extern: function.is_extern,
            is_prelude: function.is_prelude,
            span: function.span,
            owner,
            symbol,
            link_name,
        }
    }
}

/// Every struct of a program.
#[derive(Debug, Default)]
pub(super) struct StructItems<'a> {
    pub(super) table: StructTable,
    pub(super) ids: HashMap<&'a str, StructId>,
    pub(super) members: IndexVec<StructId, Members<'a>>,
}

fn same_extern_signature(first: &ast::Function, second: &ast::Function) -> bool {
    let same_returns = if extern_returns_unit(first) && extern_returns_unit(second) {
        true
    } else {
        first.returns.len() == second.returns.len()
            && first
                .returns
                .iter()
                .zip(&second.returns)
                .all(|(first, second)| first.ty == second.ty)
    };
    first.params.len() == second.params.len()
        && first
            .params
            .iter()
            .zip(&second.params)
            .all(|(first, second)| first.ty == second.ty)
        && same_returns
}

fn extern_returns_unit(function: &ast::Function) -> bool {
    function.returns.is_empty()
        || matches!(function.returns.as_slice(), [result] if result.ty == Type::unit())
}

fn extern_signature(function: &ast::Function) -> String {
    let params = function
        .params
        .iter()
        .map(|param| param.ty.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let result = match function.returns.as_slice() {
        [] => "()".to_owned(),
        [result] => result.ty.to_string(),
        results => format!(
            "({})",
            results
                .iter()
                .map(|result| result.ty.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    format!("fn({params}) -> {result}")
}

impl<'a> StructItems<'a> {
    /// Collects the structs of `program`.
    pub(super) fn collect(program: &'a ast::Program) -> SemanticResult<Self> {
        let mut items = Self::default();
        for decl in &program.structs {
            items.declare(decl, program)?;
        }
        for (index, decl) in program.structs.iter().enumerate() {
            items.define_fields(StructId::from_u32(index as u32), decl)?;
        }
        for (index, decl) in program.structs.iter().enumerate() {
            items.check_not_recursive(StructId::from_u32(index as u32), decl)?;
        }
        Ok(items)
    }

    /// Gives `decl` its [`StructId`]; its fields come later.
    fn declare(&mut self, decl: &'a ast::StructDecl, program: &ast::Program) -> SemanticResult<()> {
        let name = decl.name.as_str();
        // Anything but "unknown" means the name spells a built-in type, or
        // a malformed one such as an integer that is too wide.
        if !matches!(
            name.parse::<Type>(),
            Err(crate::error::TypeError::Unknown(_))
        ) {
            return Err(SemanticError::BuiltinTypeName {
                name: decl.name.clone(),
                span: decl.name_span,
            });
        }
        let id = self.table.push(StructDef {
            name: name.into(),
            fields: Vec::new(),
            span: decl.span,
        });
        self.members.push(Members::new());
        match self.ids.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(id);
            }
            Entry::Occupied(entry) => {
                let first = &program.structs[entry.get().as_u32() as usize];
                return Err(SemanticError::DuplicateStruct {
                    name: decl.name.clone(),
                    first_span: first.name_span,
                    span: decl.name_span,
                });
            }
        }
        Ok(())
    }

    /// Resolves the fields of `decl`, whose every type name now has an id.
    fn define_fields(&mut self, id: StructId, decl: &'a ast::StructDecl) -> SemanticResult<()> {
        let mut fields = Vec::with_capacity(decl.fields.len());
        for (index, field) in decl.fields.iter().enumerate() {
            let ty = self.resolve(&field.ty)?;
            self.add_member(id, &field.name, field.span, Member::Field(index as u32))?;
            fields.push(FieldDef {
                name: field.name.clone(),
                ty,
                span: field.span,
            });
        }
        let def = self.table.get_mut(id).expect("the struct was declared");
        def.fields = fields;
        Ok(())
    }

    /// Adds `member`, declared at `span`, to the namespace of struct `id`
    /// under `name`.
    pub(super) fn add_member(
        &mut self,
        id: StructId,
        name: &'a str,
        span: Span,
        member: Member,
    ) -> SemanticResult<()> {
        match self.members[id].entry(name) {
            Entry::Vacant(entry) => {
                entry.insert((member, span));
                Ok(())
            }
            Entry::Occupied(entry) => Err(SemanticError::DuplicateMember {
                name: name.to_owned(),
                ty: self.table.ty(id).to_string(),
                first_span: entry.get().1,
                span,
            }),
        }
    }

    /// Lists every function of `program`, free functions first and then
    /// the members of each `impl` in source order, and adds the members to
    /// the namespace of their struct. A function's position is its
    /// [`DefId`].
    pub(super) fn collect_functions(
        &mut self,
        program: &'a ast::Program,
    ) -> SemanticResult<IndexVec<DefId, FnItem<'a>>> {
        let mut items = IndexVec::new();
        let mut externs: HashMap<&str, &ast::Function> = HashMap::new();
        let has_user_print = program
            .functions
            .iter()
            .any(|function| !function.is_prelude && function.name == "print")
            || program.structs.iter().any(|decl| decl.name == "print");
        for function in &program.functions {
            if function.is_prelude && has_user_print {
                continue;
            }
            if function.is_extern
                && let Some(first) = externs.get(function.name.as_str())
            {
                if !same_extern_signature(first, function) {
                    let (first_declaration, conflicting_declaration) =
                        if function.is_prelude && !first.is_prelude {
                            (function, *first)
                        } else {
                            (*first, function)
                        };
                    return Err(SemanticError::ConflictingExtern {
                        name: function.name.clone(),
                        first_signature: extern_signature(first_declaration),
                        signature: extern_signature(conflicting_declaration),
                        first_span: first_declaration.span,
                        span: conflicting_declaration.span,
                    });
                }
                continue;
            }
            if function.is_extern {
                externs.insert(function.name.as_str(), function);
            }
            let symbol = function.name.clone();
            // Overloads can add their parameter-type suffix at this boundary;
            // external symbols remain exactly as declared.
            let link_name = if function.is_extern {
                function.name.clone()
            } else if function.is_prelude {
                format!("xe.std.{}", function.name)
            } else {
                format!("xe.app.{}", function.name)
            };
            items.push(FnItem::function(function, None, symbol, link_name));
        }
        for block in &program.impls {
            let Some(&owner) = self.ids.get(block.target.as_str()) else {
                return Err(SemanticError::UnknownImplTarget {
                    name: block.target.clone(),
                    span: block.target_span,
                });
            };
            for member in &block.members {
                let function = match member {
                    ast::ImplMember::Function(function) => function,
                    ast::ImplMember::Property(property) => {
                        let getter = items.push(FnItem {
                            name: &property.name,
                            receiver: Some(ast::Receiver::Reference(
                                Mutability::Not,
                                property.name_span,
                            )),
                            params: &[],
                            returns: &[],
                            property_ty: Some(&property.ty),
                            body: &property.body,
                            attributes: &[],
                            is_extern: false,
                            is_prelude: false,
                            span: property.span,
                            owner: Some(owner),
                            // `.set` is left for the day properties can be
                            // assigned.
                            symbol: format!("{}.{}.get", block.target, property.name),
                            link_name: format!("xe.app.{}.{}.get", block.target, property.name),
                        });
                        let member = Member::Property { getter };
                        self.add_member(owner, &property.name, property.span, member)?;
                        continue;
                    }
                };
                let symbol = format!("{}.{}", block.target, function.name);
                let link_name = format!("xe.app.{}.{}", block.target, function.name);
                let def = items.push(FnItem::function(function, Some(owner), symbol, link_name));
                let member = match function.receiver {
                    Some(ast::Receiver::Value(_)) => Member::Method {
                        def,
                        receiver: ReceiverKind::Value,
                    },
                    Some(ast::Receiver::Reference(mutability, _)) => Member::Method {
                        def,
                        receiver: ReceiverKind::Reference(mutability),
                    },
                    None => Member::AssocFn(def),
                };
                self.add_member(owner, &function.name, function.span, member)?;
            }
        }
        Ok(items)
    }

    /// The type a method of struct `owner` gives its receiver.
    pub(super) fn receiver_ty(&self, owner: StructId, receiver: ast::Receiver) -> Type {
        let ty = self.table.ty(owner);
        match receiver {
            ast::Receiver::Value(_) => ty,
            ast::Receiver::Reference(mutability, _) => Type::Reference(Box::new(ty), mutability),
        }
    }

    /// Rejects a struct that contains itself by value, directly or through
    /// tuples and other structs: it would have no finite size. A pointer
    /// to itself is fine.
    fn check_not_recursive(&self, id: StructId, decl: &ast::StructDecl) -> SemanticResult<()> {
        let def = self.table.get(id).expect("the struct was declared");
        for (field, field_decl) in def.fields.iter().zip(&decl.fields) {
            if self.contains(&field.ty, id, &mut Vec::new()) {
                return Err(SemanticError::RecursiveStruct {
                    name: decl.name.clone(),
                    span: field_decl.span,
                });
            }
        }
        Ok(())
    }

    /// Whether a value of type `ty` stores a value of struct `target`.
    /// `visited` holds the structs already searched.
    fn contains(&self, ty: &Type, target: StructId, visited: &mut Vec<StructId>) -> bool {
        match ty {
            Type::Array(elem, _) => self.contains(elem, target, visited),
            Type::Tuple(elems) => elems
                .iter()
                .any(|elem| self.contains(elem, target, visited)),
            Type::Struct(struct_ty) if struct_ty.id == target => true,
            Type::Struct(struct_ty) if !visited.contains(&struct_ty.id) => {
                visited.push(struct_ty.id);
                self.table.get(struct_ty.id).is_some_and(|def| {
                    def.fields
                        .iter()
                        .any(|field| self.contains(&field.ty, target, visited))
                })
            }
            _ => false,
        }
    }

    /// Resolves a type written in the source to the type it names.
    pub(super) fn resolve(&self, ty: &ast::TypeExpr) -> SemanticResult<Type> {
        use ast::TypeExprKind as Kind;
        Ok(match &ty.kind {
            Kind::Primitive(ty) => ty.clone(),
            Kind::Pointer(inner, mutability) => {
                Type::Pointer(Box::new(self.resolve(inner)?), *mutability)
            }
            Kind::Reference(inner, mutability) => {
                Type::Reference(Box::new(self.resolve(inner)?), *mutability)
            }
            Kind::Array(elem, len) => Type::Array(Box::new(self.resolve(elem)?), *len),
            Kind::Tuple(elems) => Type::Tuple(
                elems
                    .iter()
                    .map(|elem| self.resolve(elem))
                    .collect::<Result<_, _>>()?,
            ),
            Kind::Path(segments) => {
                return Err(SemanticError::UnknownType {
                    name: segments.join("."),
                    span: ty.span,
                });
            }
            Kind::Named(name) => match self.ids.get(name.as_str()) {
                Some(id) => self.table.ty(*id),
                None => {
                    return Err(SemanticError::UnknownType {
                        name: name.clone(),
                        span: ty.span,
                    });
                }
            },
        })
    }
}
