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
use crate::frontend::modules::{ModPath, ModuleId};
use crate::index::IndexVec;
use crate::middle::ids::DefId;

use super::resolve::{Decl, NsEntry, Resolver};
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

/// One member of a struct: what it is, where it is declared, and whether
/// it is usable outside the struct's file.
#[derive(Debug, Clone, Copy)]
pub(super) struct MemberEntry {
    pub(super) member: Member,
    pub(super) span: Span,
    pub(super) is_pub: bool,
}

/// The members of one struct by name. Fields, methods, associated
/// functions, and properties share this one namespace.
pub(super) type Members<'a> = HashMap<&'a str, MemberEntry>;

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
    /// The module whose file declares the function: its names are those
    /// of that file.
    pub(super) module: ModuleId,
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
        module: ModuleId,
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
            module,
            symbol,
            link_name,
        }
    }
}

/// Every struct of a program.
#[derive(Debug, Default)]
pub(super) struct StructItems<'a> {
    pub(super) table: StructTable,
    pub(super) members: IndexVec<StructId, Members<'a>>,
    /// The module that declares each struct.
    pub(super) modules: IndexVec<StructId, ModuleId>,
    decls: IndexVec<StructId, &'a ast::StructDecl>,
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
    /// Gives every struct of every module its [`StructId`], in module
    /// order, and declares it in its module. Fields come later, once names
    /// can be resolved.
    pub(super) fn declare_all(&mut self, resolver: &mut Resolver<'a>) -> SemanticResult<()> {
        let tree = resolver.tree;
        for (module, info) in tree.modules.iter_enumerated() {
            for decl in &info.program.structs {
                self.declare(module, &info.path, decl, resolver)?;
            }
        }
        Ok(())
    }

    /// Gives `decl` its [`StructId`]; its fields come later.
    fn declare(
        &mut self,
        module: ModuleId,
        path: &ModPath,
        decl: &'a ast::StructDecl,
        resolver: &mut Resolver<'a>,
    ) -> SemanticResult<()> {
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
            name: path.qualify(name).into(),
            fields: Vec::new(),
            span: decl.span,
        });
        self.members.push(Members::new());
        self.modules.push(module);
        self.decls.push(decl);
        resolver.declare(module, name, Decl::Struct(id), decl.is_pub, decl.name_span)
    }

    /// Resolves the fields of every struct, in the scope of its file, then
    /// rejects structs that contain themselves.
    pub(super) fn define_all(&mut self, resolver: &Resolver<'a>) -> SemanticResult<()> {
        for id in self.decls.indices() {
            self.define_fields(id, resolver)?;
        }
        for id in self.decls.indices() {
            self.check_not_recursive(id, self.decls[id])?;
        }
        Ok(())
    }

    /// Resolves the fields of struct `id`, whose every type name now has an id.
    fn define_fields(&mut self, id: StructId, resolver: &Resolver<'a>) -> SemanticResult<()> {
        let decl = self.decls[id];
        let module = self.modules[id];
        let mut fields = Vec::with_capacity(decl.fields.len());
        for (index, field) in decl.fields.iter().enumerate() {
            let ty = self.resolve(resolver, module, &field.ty)?;
            let member = Member::Field(index as u32);
            self.add_member(id, &field.name, field.span, field.is_pub, member)?;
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
        is_pub: bool,
        member: Member,
    ) -> SemanticResult<()> {
        match self.members[id].entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(MemberEntry {
                    member,
                    span,
                    is_pub,
                });
                Ok(())
            }
            Entry::Occupied(entry) => Err(SemanticError::DuplicateMember {
                name: name.to_owned(),
                ty: self.table.ty(id).to_string(),
                first_span: entry.get().span,
                span,
            }),
        }
    }

    /// Lists the free functions of every module, in module order then
    /// source order, and declares them in their module. A function's
    /// position is its [`DefId`].
    ///
    /// Every `extern fn` of one name is one C symbol: its declarations,
    /// in any module, must agree, and share the [`DefId`] of the first.
    pub(super) fn collect_free_functions(
        resolver: &mut Resolver<'a>,
    ) -> SemanticResult<IndexVec<DefId, FnItem<'a>>> {
        let tree = resolver.tree;
        let mut items: IndexVec<DefId, FnItem<'a>> = IndexVec::new();
        let mut externs: HashMap<&str, (&ast::Function, DefId)> = HashMap::new();
        for (module, info) in tree.modules.iter_enumerated() {
            let program = &info.program;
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
                    && let Some(&(first, def)) = externs.get(function.name.as_str())
                {
                    if !same_extern_signature(first, function) {
                        let (first_declaration, conflicting_declaration) =
                            if function.is_prelude && !first.is_prelude {
                                (function, first)
                            } else {
                                (first, function)
                            };
                        return Err(SemanticError::ConflictingExtern {
                            name: function.name.clone(),
                            first_signature: extern_signature(first_declaration),
                            signature: extern_signature(conflicting_declaration),
                            first_span: first_declaration.span,
                            span: conflicting_declaration.span,
                        });
                    }
                    // The same symbol declared again in its module adds
                    // nothing; in another module it is a name there.
                    if items[def].module != module && !function.is_prelude {
                        resolver.declare(
                            module,
                            &function.name,
                            Decl::Fn(def),
                            function.is_pub,
                            function.span,
                        )?;
                    }
                    continue;
                }
                let symbol = info.path.qualify(&function.name);
                // Overloads can add their parameter-type suffix at this
                // boundary; external symbols remain exactly as declared.
                let link_name = if function.is_extern {
                    function.name.clone()
                } else if function.is_prelude {
                    format!("xe.std.{}", function.name)
                } else {
                    format!("{}.{}", info.path.symbol_prefix(), function.name)
                };
                let def = items.push(FnItem::function(function, None, module, symbol, link_name));
                if function.is_extern {
                    externs.insert(function.name.as_str(), (function, def));
                }
                // Prelude implementation items are not names of the
                // program: they are found only from prelude bodies.
                if function.is_prelude && function.name != "print" {
                    continue;
                }
                resolver.declare(
                    module,
                    &function.name,
                    Decl::Fn(def),
                    function.is_pub,
                    function.span,
                )?;
            }
        }
        Ok(items)
    }

    /// Adds the members of every `impl` to `items`, in module order then
    /// source order, and to the namespace of their struct. An `impl` must
    /// be in the module that declares its struct.
    pub(super) fn collect_members(
        &mut self,
        resolver: &Resolver<'a>,
        items: &mut IndexVec<DefId, FnItem<'a>>,
    ) -> SemanticResult<()> {
        let tree = resolver.tree;
        for (module, info) in tree.modules.iter_enumerated() {
            for block in &info.program.impls {
                let owner = match resolver.namespaces[module].get(&block.target) {
                    Some(NsEntry {
                        decl: Decl::Struct(owner),
                        ..
                    }) => *owner,
                    _ => {
                        let imported = resolver.lookup(module, &block.target, block.target_span)?;
                        return Err(match imported {
                            Some(Decl::Struct(_)) => SemanticError::ImplOutsideModule {
                                name: block.target.clone(),
                                span: block.target_span,
                            },
                            _ => SemanticError::UnknownImplTarget {
                                name: block.target.clone(),
                                span: block.target_span,
                            },
                        });
                    }
                };
                let prefix = format!("{}.{}", info.path.symbol_prefix(), block.target);
                let qualified = info.path.qualify(&block.target);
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
                                module,
                                // `.set` is left for the day properties can
                                // be assigned.
                                symbol: format!("{qualified}.{}.get", property.name),
                                link_name: format!("{prefix}.{}.get", property.name),
                            });
                            let member = Member::Property { getter };
                            self.add_member(
                                owner,
                                &property.name,
                                property.span,
                                property.is_pub,
                                member,
                            )?;
                            continue;
                        }
                    };
                    let symbol = format!("{qualified}.{}", function.name);
                    let link_name = format!("{prefix}.{}", function.name);
                    let def = items.push(FnItem::function(
                        function,
                        Some(owner),
                        module,
                        symbol,
                        link_name,
                    ));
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
                    self.add_member(
                        owner,
                        &function.name,
                        function.span,
                        function.is_pub,
                        member,
                    )?;
                }
            }
        }
        Ok(())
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

    /// Resolves a type written in a file of `module` to the type it names.
    pub(super) fn resolve(
        &self,
        resolver: &Resolver<'_>,
        module: ModuleId,
        ty: &ast::TypeExpr,
    ) -> SemanticResult<Type> {
        use ast::TypeExprKind as Kind;
        let resolve = |inner: &ast::TypeExpr| self.resolve(resolver, module, inner);
        Ok(match &ty.kind {
            Kind::Primitive(ty) => ty.clone(),
            Kind::Pointer(inner, mutability) => {
                Type::Pointer(Box::new(resolve(inner)?), *mutability)
            }
            Kind::Reference(inner, mutability) => {
                Type::Reference(Box::new(resolve(inner)?), *mutability)
            }
            Kind::Array(elem, len) => Type::Array(Box::new(resolve(elem)?), *len),
            Kind::Tuple(elems) => Type::Tuple(elems.iter().map(resolve).collect::<Result<_, _>>()?),
            Kind::Named(name) => {
                let decl = resolver.lookup(module, name, ty.span)?;
                self.named_type(resolver, name, decl, ty.span)?
            }
            Kind::Path(segments) => {
                let idents: Vec<ast::Ident> = segments
                    .iter()
                    .map(|name| ast::Ident {
                        name: name.clone(),
                        span: ty.span,
                    })
                    .collect();
                let decl = resolver.resolve_path(module, &idents)?;
                self.named_type(resolver, &segments.join("."), decl, ty.span)?
            }
        })
    }

    /// The type `decl`, found for the name `name`, denotes.
    fn named_type(
        &self,
        resolver: &Resolver<'_>,
        name: &str,
        decl: Option<Decl>,
        span: Span,
    ) -> SemanticResult<Type> {
        match decl {
            Some(Decl::Struct(id)) => Ok(self.table.ty(id)),
            Some(Decl::Module(_)) => Err(SemanticError::ModuleNotValue {
                name: name.to_owned(),
                what: "a type",
                span,
            }),
            Some(other) => Err(SemanticError::NotAType {
                name: name.to_owned(),
                what: other.describe(),
                span,
            }),
            None if resolver.std_exports(name) => Err(SemanticError::NotDefinedInStd {
                name: name.to_owned(),
                span,
            }),
            None => Err(SemanticError::UnknownType {
                name: name.to_owned(),
                span,
            }),
        }
    }
}
