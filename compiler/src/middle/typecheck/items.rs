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
use crate::middle::layout::Layouts;

use super::resolve::{Decl, FnSet, NsEntry, Resolver};
use crate::source::Span;
use crate::types::{FieldDef, Mutability, StructDef, StructId, StructTable, Type};

/// What a name after `.` denotes on a struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Member {
    /// The stored field with this index, in declaration order.
    Field(u32),
    /// The functions of this name, sorted by [`DefId`]: methods, called on
    /// a value of the struct, which they receive as their first argument,
    /// and associated functions, called on the struct itself,
    /// `Name.function(..)`. They form one overload set.
    Functions(FnSet),
    /// A value computed on every read by the function `getter`, which
    /// receives a reference to the struct.
    Property { getter: DefId },
}

/// One member of a struct: what it is, where it is declared, and whether
/// it is usable outside the struct's file. A function set is usable there
/// if any of its members is; each function says for itself.
#[derive(Debug, Clone)]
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
    /// Whether it is usable outside its file.
    pub(super) is_pub: bool,
    pub(super) span: Span,
    /// The struct whose `impl` declares the function, if any.
    pub(super) owner: Option<StructId>,
    /// The module whose file declares the function: its names are those
    /// of that file.
    pub(super) module: ModuleId,
    /// The diagnostic name of the function. A member is `Struct.name`,
    /// which cannot be called as a free function because names have no `.`.
    pub(super) symbol: String,
    /// The linker symbol assigned to this function. A member of an
    /// overload set gets its parameter types appended once they are
    /// resolved.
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
            is_pub: function.is_pub,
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

/// An `extern fn` declared again for a C symbol that already has its
/// [`DefId`]: its types are compared with the first declaration's once
/// every file's names are known.
#[derive(Debug)]
pub(super) struct ExternRepeat<'a> {
    pub(super) module: ModuleId,
    pub(super) function: &'a ast::Function,
    pub(super) def: DefId,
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

    /// Rejects structs that are too large, and fields of such a type.
    pub(super) fn check_sizes(&self, layouts: &Layouts) -> SemanticResult<()> {
        for (id, decl) in self.decls.iter_enumerated() {
            let fields = &self.table.get(id).expect("the struct was declared").fields;
            for (field, written) in fields.iter().zip(&decl.fields) {
                super::size::check_written(layouts, &written.ty, &field.ty)?;
            }
            // A field that is itself too large is blamed on its struct.
            if fields.iter().all(|field| layouts.of(&field.ty).is_some()) {
                super::size::check_size(layouts, &self.table.ty(id), decl.name_span)?;
            }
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
            // Functions of one name overload each other; whether their
            // parameter types differ is checked once types are resolved.
            Entry::Occupied(mut entry)
                if matches!(
                    (&entry.get().member, &member),
                    (Member::Functions(_), Member::Functions(_))
                ) =>
            {
                let (Member::Functions(set), Member::Functions(more)) =
                    (&mut entry.get_mut().member, member)
                else {
                    unreachable!("both were just matched")
                };
                for def in more {
                    if let Err(at) = set.binary_search(&def) {
                        set.insert(at, def);
                    }
                }
                entry.get_mut().is_pub |= is_pub;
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
    /// one per module, share the [`DefId`] of the first. The others are
    /// returned, to check that they agree with it.
    pub(super) fn collect_free_functions(
        resolver: &mut Resolver<'a>,
    ) -> SemanticResult<(IndexVec<DefId, FnItem<'a>>, Vec<ExternRepeat<'a>>)> {
        let tree = resolver.tree;
        let mut items: IndexVec<DefId, FnItem<'a>> = IndexVec::new();
        let mut externs: HashMap<&str, DefId> = HashMap::new();
        let mut repeats = Vec::new();
        for (module, info) in tree.modules.iter_enumerated() {
            for function in &info.program.functions {
                if function.is_extern
                    && let Some(&def) = externs.get(function.name.as_str())
                {
                    repeats.push(ExternRepeat {
                        module,
                        function,
                        def,
                    });
                    // The same symbol in another module is a name there; in
                    // the same module it is declared twice, like any
                    // function.
                    resolver.declare_fn(
                        module,
                        &function.name,
                        def,
                        (function.is_pub, true),
                        function.span,
                    )?;
                    continue;
                }
                let symbol = info.path.qualify(&function.name);
                // A member of an overload set gets its parameter-type
                // suffix once types are resolved; external symbols remain
                // exactly as declared.
                let link_name = if function.is_extern {
                    function.name.clone()
                } else {
                    format!("{}.{}", info.path.symbol_prefix(), function.name)
                };
                let def = items.push(FnItem::function(function, None, module, symbol, link_name));
                if function.is_extern {
                    externs.insert(function.name.as_str(), def);
                }
                resolver.declare_fn(
                    module,
                    &function.name,
                    def,
                    (function.is_pub, function.is_extern),
                    function.span,
                )?;
            }
        }
        Ok((items, repeats))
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
                                is_pub: property.is_pub,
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
                    let member = Member::Functions(vec![def]);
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
            Type::Struct(_)
            | Type::Reference(..)
            | Type::Elements(_)
            | Type::Int(_)
            | Type::UInt(_)
            | Type::USize
            | Type::ISize
            | Type::Float16
            | Type::BFloat16
            | Type::Float32
            | Type::Float64
            | Type::Float128
            | Type::Bool
            | Type::Pointer(..)
            | Type::Text => false,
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
            Kind::Slice(elem, mutability) => Type::slice(resolve(elem)?, *mutability),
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
                if decl.is_none() {
                    resolver.check_imported(&segments[0], ty.span)?;
                }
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
