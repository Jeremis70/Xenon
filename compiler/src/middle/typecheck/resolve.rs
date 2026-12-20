//! Names across modules.
//!
//! Every module has a *namespace*: what it declares (functions, structs,
//! `extern fn`s) and its loaded child modules. Every file has a *scope*:
//! its own declarations and what its imports bind. A name used in a body is
//! looked up in the scope of its file, never anywhere else.
//!
//! What a file may import from a module is that module's *interface*: from
//! the same package, its `pub` declarations and its child modules; from
//! another package, only the `export` lines of the package's API file. A
//! `*` import brings the declarations of that same interface, at the lowest
//! priority: a local declaration or an explicit import of the same name
//! wins silently, and two `*` imports offering different items under one
//! name are an error only where the name is used.
//!
//! Each name in a scope records how it got there ([`NameSource`]), for the
//! trait-method priority of a later step.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{SemanticError, SemanticResult, Warning};
use crate::frontend::ast::{self, ImportKind};
use crate::frontend::modules::{ModPath, ModuleId, ModuleTree, Package, Reach};
use crate::index::IndexVec;
use crate::middle::ids::DefId;
use crate::source::Span;
use crate::types::StructId;

/// The functions one name denotes in a namespace, sorted by [`DefId`]:
/// an *overload set*. Most have one member.
pub(super) type FnSet = Vec<DefId>;

/// What a name denotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Decl {
    Fn(FnSet),
    Struct(StructId),
    /// A module, by the path it was named through.
    Module(ModPath),
}

impl Decl {
    /// What the name denotes, for messages: `a function`, ...
    pub(super) fn describe(&self) -> &'static str {
        match self {
            Decl::Fn(_) => "a function",
            Decl::Struct(_) => "a struct",
            Decl::Module(_) => "a module",
        }
    }
}

/// One name of a module's namespace.
#[derive(Debug, Clone)]
pub(super) struct NsEntry {
    pub(super) decl: Decl,
    pub(super) is_pub: bool,
    /// Where it is declared; `None` for a child module.
    pub(super) span: Option<Span>,
}

/// How a name got into a file's scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NameSource {
    /// Declared in the file.
    Local,
    /// Imported by name, or a module bound by `import`.
    Explicit,
    /// Brought by a `*` import.
    Glob,
}

/// One name of a file's scope, other than those of `*` imports.
#[derive(Debug, Clone)]
struct ScopeEntry {
    decl: Decl,
    source: NameSource,
    /// Where the name is bound: its declaration or its import.
    span: Span,
    /// The imports that bind it, each with how far it reaches. A use of
    /// the name uses them all, but a path through a module uses only
    /// those that reach where the path goes.
    uses: Vec<(usize, Reach)>,
    /// For a module, how far paths through the name reach: all of `uses`
    /// together.
    reach: Reach,
}

/// One import that can be unused, and whether it was used.
#[derive(Debug)]
struct ImportUse {
    /// The import as the warning names it.
    what: String,
    span: Span,
    used: Cell<bool>,
}

/// A `*` import of a file.
#[derive(Debug)]
struct Glob {
    path: ModPath,
    module: ModuleId,
    use_index: usize,
}

/// The names a file can use.
#[derive(Debug, Default)]
pub(super) struct FileScope {
    names: BTreeMap<String, ScopeEntry>,
    globs: Vec<Glob>,
    uses: Vec<ImportUse>,
}

/// A name an API file exports.
#[derive(Debug, Clone)]
struct ApiEntry {
    decl: Decl,
}

/// Names across all the modules of a program.
#[derive(Debug)]
pub(super) struct Resolver<'a> {
    pub(super) tree: &'a ModuleTree,
    pub(super) namespaces: IndexVec<ModuleId, BTreeMap<String, NsEntry>>,
    /// The exports of each API file.
    apis: BTreeMap<ModuleId, BTreeMap<String, ApiEntry>>,
    scopes: IndexVec<ModuleId, FileScope>,
    /// What std exports, to suggest an import for an undefined name, even
    /// when the program does not import std.
    std_exports: &'a [String],
    /// The functions declared `pub`, by the module declaring them: a set's
    /// members are visible one by one. A repeated `extern fn` is one
    /// function declared in several modules, each with its own `pub`.
    pub_fns: BTreeSet<(ModuleId, DefId)>,
    /// The `extern fn`s: two of one name cannot share a module.
    extern_fns: BTreeSet<DefId>,
    /// While set, looking a name up marks no import as used: an overload
    /// candidate is tried without committing anything.
    quiet: Cell<bool>,
}

impl<'a> Resolver<'a> {
    pub(super) fn new(tree: &'a ModuleTree, std_exports: &'a [String]) -> Self {
        Self {
            tree,
            namespaces: tree.modules.indices().map(|_| BTreeMap::new()).collect(),
            apis: BTreeMap::new(),
            scopes: IndexVec::new(),
            std_exports,
            pub_fns: BTreeSet::new(),
            extern_fns: BTreeSet::new(),
            quiet: Cell::new(false),
        }
    }

    /// Runs `f` with import marking off, restoring the previous state.
    pub(super) fn quietly<T>(&self, f: impl FnOnce() -> T) -> T {
        let before = self.quiet.replace(true);
        let result = f();
        self.quiet.set(before);
        result
    }

    /// Marks the import `index` of `scope` as used, unless quiet.
    fn mark(&self, scope: &FileScope, index: usize) {
        if !self.quiet.get() {
            scope.uses[index].used.set(true);
        }
    }

    /// Declares the function `def` under `name` in the namespace of
    /// `module`. Functions of one name form an overload set; whether their
    /// parameter types differ is checked once types are resolved. Two
    /// `extern fn`s of one name cannot share a module.
    pub(super) fn declare_fn(
        &mut self,
        module: ModuleId,
        name: &str,
        def: DefId,
        (is_pub, is_extern): (bool, bool),
        span: Span,
    ) -> SemanticResult<()> {
        if is_pub {
            self.pub_fns.insert((module, def));
        }
        if is_extern {
            self.extern_fns.insert(def);
        }
        let Some(first) = self.namespaces[module].get(name) else {
            return self.declare(module, name, Decl::Fn(vec![def]), is_pub, span);
        };
        let first_span = first.span.unwrap_or(span);
        match &first.decl {
            Decl::Fn(set)
                if !(is_extern && set.iter().any(|other| self.extern_fns.contains(other))) =>
            {
                let entry = self.namespaces[module]
                    .get_mut(name)
                    .expect("the entry was just found");
                let Decl::Fn(set) = &mut entry.decl else {
                    unreachable!("the entry was just matched")
                };
                if let Err(at) = set.binary_search(&def) {
                    set.insert(at, def);
                }
                entry.is_pub |= is_pub;
                Ok(())
            }
            Decl::Fn(_) => Err(SemanticError::DuplicateFunction {
                name: name.to_owned(),
                first_span,
                span,
            }),
            _ => self.declare(module, name, Decl::Fn(vec![def]), is_pub, span),
        }
    }

    /// The members of `decl`, declared in `module`, that a file of another
    /// module can see: of a function set, only the `pub` ones. `None` if
    /// none is.
    fn visible(&self, module: ModuleId, decl: &Decl) -> Option<Decl> {
        match decl {
            Decl::Fn(set) => {
                let set: FnSet = set
                    .iter()
                    .copied()
                    .filter(|&def| self.pub_fns.contains(&(module, def)))
                    .collect();
                (!set.is_empty()).then_some(Decl::Fn(set))
            }
            decl => Some(decl.clone()),
        }
    }

    pub(super) fn path(&self, module: ModuleId) -> &'a ModPath {
        &self.tree.modules[module].path
    }

    /// The module `path` names. The loader loaded every module a path in
    /// the program can name.
    fn module_at(&self, path: &ModPath) -> Option<ModuleId> {
        self.tree.get(path)
    }

    /// Whether two declarations are the same item, reached through any
    /// path.
    fn same(&self, a: &Decl, b: &Decl) -> bool {
        match (a, b) {
            (Decl::Module(a), Decl::Module(b)) => {
                a == b || (self.module_at(a).is_some() && self.module_at(a) == self.module_at(b))
            }
            _ => a == b,
        }
    }

    /// Declares `name` in the namespace of `module`. A name means one thing
    /// in a module: a second declaration of it is an error.
    pub(super) fn declare(
        &mut self,
        module: ModuleId,
        name: &str,
        decl: Decl,
        is_pub: bool,
        span: Span,
    ) -> SemanticResult<()> {
        check_not_root(name, span)?;
        if let Some(first) = self.namespaces[module].get(name) {
            let first_span = first.span.unwrap_or(span);
            return Err(match (&first.decl, &decl) {
                (Decl::Fn(_), Decl::Fn(_)) => SemanticError::DuplicateFunction {
                    name: name.to_owned(),
                    first_span,
                    span,
                },
                (Decl::Struct(_), Decl::Struct(_)) => SemanticError::DuplicateStruct {
                    name: name.to_owned(),
                    first_span,
                    span,
                },
                _ => {
                    let (first_span, span) = if first_span.start < span.start {
                        (first_span, span)
                    } else {
                        (span, first_span)
                    };
                    SemanticError::NameConflict {
                        name: name.to_owned(),
                        first_span,
                        span,
                    }
                }
            });
        }
        self.namespaces[module].insert(
            name.to_owned(),
            NsEntry {
                decl,
                is_pub,
                span: Some(span),
            },
        );
        Ok(())
    }

    /// Adds every loaded module to the namespace of the module it is in.
    /// A module and a declaration of the module around it cannot share a
    /// name.
    pub(super) fn add_children(&mut self) -> SemanticResult<()> {
        for (path, &child) in &self.tree.by_path {
            // The entry file is also known by its file name; it is the
            // root, not a child of it.
            if self.tree.modules[child].path != *path {
                continue;
            }
            let Some(parent) = path.parent().and_then(|parent| self.module_at(&parent)) else {
                continue;
            };
            let name = path.segments.last().expect("a child has a name");
            // `http.xe` and `net/http.xe` beside the entry file `net.xe`:
            // both are `http` in the entry file.
            if let Some(NsEntry {
                decl: Decl::Module(first),
                ..
            }) = self.namespaces[parent].get(name)
            {
                return Err(SemanticError::ModuleClash {
                    name: name.clone(),
                    first: first.to_string(),
                    second: path.to_string(),
                    alias: self.entry_alias(),
                    span: self.import_span(path),
                });
            }
            if let Some(item) = self.namespaces[parent].get(name) {
                return Err(SemanticError::ModuleItemClash {
                    name: name.clone(),
                    what: item.decl.describe(),
                    module: path.to_string(),
                    span: item.span.expect("a declaration has a span"),
                });
            }
            self.namespaces[parent].insert(
                name.clone(),
                NsEntry {
                    decl: Decl::Module(path.clone()),
                    is_pub: true,
                    span: None,
                },
            );
        }
        Ok(())
    }

    /// The name the entry file is also known by, its file name.
    fn entry_alias(&self) -> String {
        self.tree
            .by_path
            .iter()
            .find(|&(path, &id)| id == self.tree.entry && self.tree.modules[id].path != *path)
            .map_or_else(String::new, |(path, _)| path.to_string())
    }

    /// The first import, in module order, that names the module `path`.
    fn import_span(&self, path: &ModPath) -> Option<Span> {
        self.tree.modules.iter().find_map(|module| {
            module.program.imports.iter().find_map(|import| {
                let named =
                    ModPath::from_import(import.path.segments.iter().map(|s| s.name.clone()));
                (named == *path).then_some(import.path.span)
            })
        })
    }

    /// Checks every `export` line and records what each API file exports.
    /// Only a package's root file is an API file, and only std has one
    /// that other packages read.
    pub(super) fn build_apis(&mut self) -> SemanticResult<()> {
        for (module, info) in self.tree.modules.iter_enumerated() {
            let exports = &info.program.exports;
            let Some(first) = exports.first() else {
                continue;
            };
            if info.path.package != Package::Std || !info.path.is_package_root() {
                return Err(SemanticError::ExportOutsideApiFile { span: first.span });
            }
            let mut api: BTreeMap<String, ApiEntry> = BTreeMap::new();
            for export in exports {
                let path =
                    ModPath::from_import(export.from.segments.iter().map(|s| s.name.clone()));
                if path.package != info.path.package {
                    return Err(SemanticError::ExportFromOtherPackage {
                        module: path.to_string(),
                        span: export.from.span,
                    });
                }
                let source = self
                    .module_at(&path)
                    .expect("the loader loaded every export");
                let entry = self.namespaces[source]
                    .get(&export.name.name)
                    .ok_or_else(|| SemanticError::NoSuchItem {
                        module: path.to_string(),
                        name: export.name.name.clone(),
                        span: export.name.span,
                    })?;
                if let Decl::Module(_) = entry.decl {
                    return Err(SemanticError::ExportOfModule {
                        name: export.name.name.clone(),
                        span: export.name.span,
                    });
                }
                let Some(decl) = entry
                    .is_pub
                    .then(|| self.visible(source, &entry.decl))
                    .flatten()
                else {
                    return Err(SemanticError::ExportNotPub {
                        name: export.name.name.clone(),
                        module: path.to_string(),
                        decl_span: entry.span.unwrap_or(export.name.span),
                        span: export.name.span,
                    });
                };
                let public = export.public();
                check_not_root(&public.name, public.span)?;
                // `export print as io from std.io;` would make `std.io`
                // name both a module and a function.
                if let Some(NsEntry {
                    decl: Decl::Module(child),
                    ..
                }) = self.namespaces[module].get(&public.name)
                {
                    return Err(SemanticError::ModuleItemClash {
                        name: public.name.clone(),
                        what: entry.decl.describe(),
                        module: child.to_string(),
                        span: public.span,
                    });
                }
                if let Some(first) = api.get(&public.name)
                    && !self.same(&first.decl, &decl)
                {
                    return Err(SemanticError::DuplicateExport {
                        name: public.name.clone(),
                        span: public.span,
                    });
                }
                api.insert(public.name.clone(), ApiEntry { decl });
            }
            self.apis.insert(module, api);
        }
        Ok(())
    }

    /// What a file of `caller` gets when it imports `name` from `path`.
    fn importable(
        &self,
        caller: ModuleId,
        path: &ModPath,
        name: &ast::Ident,
    ) -> SemanticResult<Decl> {
        let target = self
            .module_at(path)
            .expect("the loader loaded every imported module");
        let caller_package = self.path(caller).package;
        if caller_package != path.package {
            return self
                .check_visible_module(caller, path, Some(&name.name), name.span)
                .and_then(|()| {
                    self.apis
                        .get(&target)
                        .and_then(|api| api.get(&name.name))
                        .map(|entry| entry.decl.clone())
                        .ok_or_else(|| SemanticError::NotExported {
                            package: path.to_string(),
                            name: name.name.clone(),
                            span: name.span,
                        })
                });
        }
        let Some(entry) = self.namespaces[target].get(&name.name) else {
            // `net.tcp` with only `net/Tcp.xe` on disk.
            if let Some(message) = self.tree.case_errors.get(&path.child(&name.name)) {
                return Err(SemanticError::ModuleCase {
                    message: message.clone(),
                    span: name.span,
                });
            }
            return Err(SemanticError::NoSuchItem {
                module: self.path(target).to_string(),
                name: name.name.clone(),
                span: name.span,
            });
        };
        if target == caller {
            return Ok(entry.decl.clone());
        }
        match entry
            .is_pub
            .then(|| self.visible(target, &entry.decl))
            .flatten()
        {
            Some(decl) => Ok(decl),
            None => Err(SemanticError::PrivateItem {
                name: name.name.clone(),
                what: entry.decl.describe(),
                module: self.path(target).to_string(),
                decl_span: entry.span.unwrap_or(name.span),
                span: name.span,
            }),
        }
    }

    /// Rejects the module `path` if `caller` is in another package and
    /// `path` is not that package's API file. `item`, when known, is the
    /// name to suggest importing from the root instead.
    fn check_visible_module(
        &self,
        caller: ModuleId,
        path: &ModPath,
        item: Option<&str>,
        span: Span,
    ) -> SemanticResult<()> {
        if self.path(caller).package == path.package || path.is_package_root() {
            return Ok(());
        }
        let root = path.segments[0].clone();
        Err(SemanticError::InternalModule {
            module: path.to_string(),
            package: root,
            item: item.map(str::to_owned),
            span,
        })
    }

    /// Builds the scope of every file from its declarations and imports.
    pub(super) fn build_scopes(&mut self) -> SemanticResult<()> {
        let scopes = self
            .tree
            .modules
            .indices()
            .map(|module| self.build_scope(module))
            .collect::<SemanticResult<IndexVec<_, _>>>()?;
        self.scopes = scopes;
        Ok(())
    }

    fn build_scope(&self, module: ModuleId) -> SemanticResult<FileScope> {
        let mut scope = FileScope::default();
        for (name, entry) in &self.namespaces[module] {
            if let (Some(span), false) = (entry.span, matches!(entry.decl, Decl::Module(_))) {
                scope.names.insert(
                    name.clone(),
                    ScopeEntry {
                        decl: entry.decl.clone(),
                        source: NameSource::Local,
                        span,
                        uses: Vec::new(),
                        reach: Reach::All,
                    },
                );
            }
        }
        for import in &self.tree.modules[module].program.imports {
            let segments: Vec<String> = import
                .path
                .segments
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let path = ModPath::from_import(segments.clone());
            // A module behind another package's API file is refused before
            // anything else: the loader did not read it.
            let item = match &import.kind {
                ImportKind::Names(names) => names.first().map(|name| name.name.name.as_str()),
                _ => None,
            };
            self.check_visible_module(module, &path, item, import.path.span)?;
            let target = self
                .module_at(&path)
                .expect("the loader loaded every import");
            if target == module {
                return Err(SemanticError::SelfImport {
                    module: import.path.dotted(),
                    span: import.path.span,
                });
            }
            match &import.kind {
                ImportKind::Module { alias } => {
                    self.check_visible_module(module, &path, None, import.path.span)?;
                    // `import net.tcp;` binds `net`, reaching `net.tcp`.
                    let (name, bound, reach) = match alias {
                        Some(alias) => (alias.clone(), path.clone(), Reach::All),
                        None if segments.len() > 1 => (
                            import.path.segments[0].clone(),
                            ModPath::from_import([segments[0].clone()]),
                            Reach::Under(vec![path.clone()]),
                        ),
                        None => (import.path.segments[0].clone(), path.clone(), Reach::All),
                    };
                    let use_index =
                        scope.add_use(format!("`{}`", import.path.dotted()), import.span);
                    self.bind(&mut scope, &name, Decl::Module(bound), reach, use_index)?;
                }
                ImportKind::Names(names) => {
                    let first = names.first().map(|name| name.name.name.as_str());
                    self.check_visible_module(module, &path, first, import.path.span)?;
                    for name in names {
                        let decl = self.importable(module, &path, &name.name)?;
                        let local = name.local();
                        let use_index = scope.add_use(format!("`{}`", local.name), local.span);
                        self.bind(&mut scope, local, decl, Reach::All, use_index)?;
                    }
                }
                ImportKind::Glob(star) => {
                    self.check_visible_module(module, &path, None, import.path.span)?;
                    let use_index = scope.add_use(
                        format!("`{}.*`", import.path.dotted()),
                        import.span.to(*star),
                    );
                    scope.globs.push(Glob {
                        path,
                        module: target,
                        use_index,
                    });
                }
            }
        }
        Ok(scope)
    }

    /// Binds `name` to `decl` in `scope` through the import `use_index`.
    fn bind(
        &self,
        scope: &mut FileScope,
        name: &ast::Ident,
        decl: Decl,
        reach: Reach,
        use_index: usize,
    ) -> SemanticResult<()> {
        // `import std;` binds the root itself; nothing else may take its
        // name.
        let the_root = matches!(&decl, Decl::Module(path) if path.package == Package::Std
            && path.is_package_root());
        if !the_root {
            check_not_root(&name.name, name.span)?;
        }
        match scope.names.get_mut(&name.name) {
            None => {
                scope.names.insert(
                    name.name.clone(),
                    ScopeEntry {
                        decl,
                        source: NameSource::Explicit,
                        span: name.span,
                        uses: vec![(use_index, reach.clone())],
                        reach,
                    },
                );
                Ok(())
            }
            Some(entry) if entry.source == NameSource::Local => {
                Err(SemanticError::ImportShadowsDeclaration {
                    name: name.name.clone(),
                    first_span: entry.span,
                    span: name.span,
                })
            }
            // The same item through two paths is not a clash.
            Some(entry) if self.same(&entry.decl, &decl) => {
                entry.uses.push((use_index, reach.clone()));
                entry.reach.combine(reach);
                Ok(())
            }
            Some(entry) => Err(SemanticError::ImportClash {
                name: name.name.clone(),
                first_span: entry.span,
                span: name.span,
            }),
        }
    }

    /// What `name`, used at `span` in a file of `module`, denotes, if
    /// anything. Marks the imports it comes through as used.
    pub(super) fn lookup(
        &self,
        module: ModuleId,
        name: &str,
        span: Span,
    ) -> SemanticResult<Option<Decl>> {
        Ok(self
            .lookup_with_source(module, name, span)?
            .map(|(decl, _)| decl))
    }

    /// [`Self::lookup`], with how the name got into the file's scope.
    pub(super) fn lookup_with_source(
        &self,
        module: ModuleId,
        name: &str,
        span: Span,
    ) -> SemanticResult<Option<(Decl, NameSource)>> {
        let scope = &self.scopes[module];
        if let Some(entry) = scope.names.get(name) {
            // Several imports of one module (`import net.tcp;` and
            // `import net.http;`): the path the name starts decides which
            // are used, in [`Self::mark_path`].
            let deferred = matches!(entry.decl, Decl::Module(_)) && entry.uses.len() > 1;
            if !deferred {
                for (index, _) in &entry.uses {
                    self.mark(scope, *index);
                }
            }
            return Ok(Some((entry.decl.clone(), entry.source)));
        }
        let mut found: Vec<(Decl, &Glob)> = Vec::new();
        for glob in &scope.globs {
            let Some(decl) = self.glob_item(module, glob, name) else {
                continue;
            };
            if !found.iter().any(|(other, _)| self.same(other, &decl)) {
                found.push((decl, glob));
            }
        }
        // Import order never decides, not even the order of a message.
        found.sort_by(|(_, a), (_, b)| a.path.cmp(&b.path));
        match found.as_slice() {
            [] => Ok(None),
            [(decl, _)] => {
                for glob in &scope.globs {
                    if self.glob_item(module, glob, name).is_some() {
                        self.mark(scope, glob.use_index);
                    }
                }
                Ok(Some((decl.clone(), NameSource::Glob)))
            }
            [(_, first), (_, second), ..] => Err(SemanticError::AmbiguousGlob {
                name: name.to_owned(),
                first: first.path.to_string(),
                second: second.path.to_string(),
                span,
            }),
        }
    }

    /// The item `name` that the `*` import `glob` of a file of `caller`
    /// brings, if any: a declaration of the interface, never a module.
    fn glob_item(&self, caller: ModuleId, glob: &Glob, name: &str) -> Option<Decl> {
        let decl = if self.path(caller).package == glob.path.package {
            let entry = self.namespaces[glob.module].get(name)?;
            entry
                .is_pub
                .then(|| self.visible(glob.module, &entry.decl))??
        } else {
            self.apis.get(&glob.module)?.get(name)?.decl.clone()
        };
        (!matches!(decl, Decl::Module(_))).then_some(decl)
    }

    /// The name `module` binds to a module, if `name` is one: a variable
    /// cannot take it.
    /// Rejects the undefined `name` with a hint when it is a module of the
    /// package that the file did not import: `net.udp.u()` without
    /// `import net;`.
    pub(super) fn check_imported(&self, name: &str, span: Span) -> SemanticResult<()> {
        if self.tree.unimported.contains(name) {
            return Err(SemanticError::ModuleNotImported {
                name: name.to_owned(),
                span,
            });
        }
        Ok(())
    }

    /// Marks as used the imports of the module `name`, in a file of
    /// `module`, that reach `decl`, found in the module `last` by a path
    /// starting with `name`.
    pub(super) fn mark_path(&self, module: ModuleId, name: &str, decl: &Decl, last: &ModPath) {
        let scope = &self.scopes[module];
        let Some(entry) = scope.names.get(name) else {
            return;
        };
        let reaches = |reach: &Reach| match decl {
            Decl::Module(path) => reach.passes(path),
            _ => reach.reaches(last),
        };
        let any = entry.uses.iter().any(|(_, reach)| reaches(reach));
        for (index, reach) in &entry.uses {
            if !any || reaches(reach) {
                self.mark(scope, *index);
            }
        }
    }

    /// How far paths through `name`, in a file of `module`, reach.
    pub(super) fn reach(&self, module: ModuleId, name: &str) -> Reach {
        self.scopes[module]
            .names
            .get(name)
            .map_or(Reach::All, |entry| entry.reach.clone())
    }

    pub(super) fn module_binding(&self, module: ModuleId, name: &str) -> Option<Span> {
        match self.scopes[module].names.get(name) {
            Some(ScopeEntry {
                decl: Decl::Module(_),
                span,
                ..
            }) => Some(*span),
            _ => None,
        }
    }

    /// Resolves the rest of a path after the module `path`, used in a file
    /// of `caller`: each segment is a child module or, last, a
    /// declaration. Returns what the path denotes, how many segments it
    /// used, and the last module it went through.
    pub(super) fn resolve_in_module(
        &self,
        caller: ModuleId,
        path: &ModPath,
        reach: &Reach,
        segments: &[ast::Ident],
    ) -> SemanticResult<(Decl, usize, ModPath)> {
        let mut path = path.clone();
        for (index, segment) in segments.iter().enumerate() {
            // `std.io.print` from another package: `std.io` exists but is
            // not part of std's API.
            if let Some(child) = self.internal_child(caller, &path, &segment.name) {
                return Err(SemanticError::InternalModule {
                    module: child.to_string(),
                    package: child.segments[0].clone(),
                    item: segments[index + 1..].last().map(|item| item.name.clone()),
                    span: segment.span,
                });
            }
            let child = path.child(&segment.name);
            if self.tree.unreached.contains(&child) && !reach.passes(&child) {
                return Err(SemanticError::NotImported {
                    path: child.to_string(),
                    import: child.to_string(),
                    span: segment.span,
                });
            }
            // `net.secret` with only `import net.tcp;`: out of reach, so
            // whether `secret` is `pub`, or declared at all in a file not
            // read, does not matter yet.
            let declared = self
                .module_at(&path)
                .and_then(|target| self.namespaces[target].get(&segment.name));
            if !declared.is_some_and(|entry| matches!(entry.decl, Decl::Module(_)))
                && !reach.reaches(&path)
            {
                return Err(SemanticError::NotImported {
                    path: format!("{path}.{}", segment.name),
                    import: path.to_string(),
                    span: segment.span,
                });
            }
            match self.importable(caller, &path, segment)? {
                Decl::Module(child) => {
                    self.check_visible_module(caller, &child, None, segment.span)?;
                    if !reach.passes(&child) {
                        return Err(SemanticError::NotImported {
                            path: child.to_string(),
                            import: child.to_string(),
                            span: segment.span,
                        });
                    }
                    path = child;
                }
                // `net.version` with only `import net.tcp;`.
                _ if !reach.reaches(&path) => {
                    return Err(SemanticError::NotImported {
                        path: format!("{path}.{}", segment.name),
                        import: path.to_string(),
                        span: segment.span,
                    });
                }
                decl => return Ok((decl, index + 1, path)),
            }
        }
        Ok((Decl::Module(path.clone()), segments.len(), path))
    }

    /// The child module `name` of `path`, when `path` is in another
    /// package than `caller` and does not export `name`: a module internal
    /// to that package.
    fn internal_child(&self, caller: ModuleId, path: &ModPath, name: &str) -> Option<ModPath> {
        if self.path(caller).package == path.package {
            return None;
        }
        let target = self.module_at(path)?;
        if self
            .apis
            .get(&target)
            .is_some_and(|api| api.contains_key(name))
        {
            return None;
        }
        // Found on disk for this path, and not read.
        let child = path.child(name);
        if self.tree.internal.contains(&child) {
            return Some(child);
        }
        match &self.namespaces[target].get(name)?.decl {
            Decl::Module(child) => Some(child.clone()),
            _ => None,
        }
    }

    /// What a path `a.b.c` written in a file of `module` starts with: the
    /// declaration its longest prefix of modules and a last name denote,
    /// and how many segments that is. `None` if its first name is not
    /// defined.
    pub(super) fn resolve_path_prefix(
        &self,
        module: ModuleId,
        segments: &[ast::Ident],
    ) -> SemanticResult<Option<(Decl, usize)>> {
        let (first, rest) = segments.split_first().expect("a path has a segment");
        match self.lookup(module, &first.name, first.span)? {
            None => Ok(None),
            Some(Decl::Module(path)) => {
                let reach = self.reach(module, &first.name);
                let (decl, used, last) = self.resolve_in_module(module, &path, &reach, rest)?;
                // A path to a module is used by what is named after it.
                if !matches!(decl, Decl::Module(_)) {
                    self.mark_path(module, &first.name, &decl, &last);
                }
                Ok(Some((decl, used + 1)))
            }
            Some(decl) => Ok(Some((decl, 1))),
        }
    }

    /// What the whole path `a.b.c` written in a file of `module` denotes.
    pub(super) fn resolve_path(
        &self,
        module: ModuleId,
        segments: &[ast::Ident],
    ) -> SemanticResult<Option<Decl>> {
        match self.resolve_path_prefix(module, segments)? {
            None => Ok(None),
            Some((decl, used)) if used == segments.len() => Ok(Some(decl)),
            Some((_, used)) => Err(SemanticError::NoSuchItem {
                module: segments[..used]
                    .iter()
                    .map(|segment| segment.name.as_str())
                    .collect::<Vec<_>>()
                    .join("."),
                name: segments[used].name.clone(),
                span: segments[used].span,
            }),
        }
    }

    /// The functions another package sees: those an API file exports, and
    /// the `pub` members of the structs it exports.
    pub(super) fn exported_functions(
        &self,
        structs: &super::items::StructItems<'_>,
        items: &IndexVec<DefId, super::items::FnItem<'_>>,
    ) -> std::collections::BTreeSet<DefId> {
        let mut exported = std::collections::BTreeSet::new();
        for entry in self.apis.values().flat_map(BTreeMap::values) {
            match &entry.decl {
                Decl::Fn(set) => exported.extend(set),
                &Decl::Struct(id) => {
                    for (def, item) in items.iter_enumerated() {
                        let public = structs.members[id]
                            .get(item.name)
                            .is_some_and(|member| member.is_pub)
                            && item.is_pub;
                        if item.owner == Some(id) && public {
                            exported.insert(def);
                        }
                    }
                }
                Decl::Module(_) => {}
            }
        }
        exported
    }

    /// Whether an API file exports the struct `id`.
    pub(super) fn exports_struct(&self, id: StructId) -> bool {
        self.apis
            .values()
            .flat_map(BTreeMap::values)
            .any(|entry| entry.decl == Decl::Struct(id))
    }

    /// Whether std exports `name`, for the hint of an undefined name.
    pub(super) fn std_exports(&self, name: &str) -> bool {
        self.std_exports.iter().any(|export| export == name)
    }

    /// A warning for every import that nothing used, file by file.
    pub(super) fn unused_imports(&self) -> Vec<Warning> {
        self.scopes
            .iter()
            .flat_map(|scope| &scope.uses)
            .filter(|import| !import.used.get())
            .map(|import| Warning {
                code: "unused-import",
                message: format!("unused import {}", import.what),
                span: import.span,
            })
            .collect()
    }
}

impl FileScope {
    fn add_use(&mut self, what: String, span: Span) -> usize {
        self.uses.push(ImportUse {
            what,
            span,
            used: Cell::new(false),
        });
        self.uses.len() - 1
    }
}

/// Rejects `name` if it is the name of a root: `std` always means the
/// standard library, so no declaration, import or variable may take it.
pub(super) fn check_not_root(name: &str, span: Span) -> SemanticResult<()> {
    if name == crate::loader::STD {
        return Err(SemanticError::RootName {
            name: name.to_owned(),
            span,
        });
    }
    Ok(())
}
