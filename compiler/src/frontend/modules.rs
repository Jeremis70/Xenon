//! The modules of a program: every file reached from the entry file, parsed.
//!
//! One file is one module, and folders group modules. A module is named by
//! its path from the root of its package: `net.http` is `net/http.xe`. The
//! user's package is rooted at the folder of the entry file, and the entry
//! file is the root module itself, with an empty path. The standard library
//! is rooted at its own folder; its root module is `std` (`std.xe`), the
//! only file other packages see.

use std::collections::BTreeMap;
use std::fmt;

use crate::frontend::ast;
use crate::index::{IndexVec, newtype_index};
use crate::source::FileId;

newtype_index! {
    /// Identifies a module of a program.
    pub struct ModuleId = "mod{}";
}

/// The package a module belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Package {
    /// The program being built.
    App,
    /// The standard library.
    Std,
}

impl Package {
    /// The package's name in symbols: `xe.<name>.…`.
    pub fn symbol_name(self) -> &'static str {
        match self {
            Package::App => "app",
            Package::Std => "std",
        }
    }
}

/// A module's path from the root of its package. The user's root module
/// has no segments; every std module starts with `std`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModPath {
    pub package: Package,
    pub segments: Vec<String>,
}

impl ModPath {
    /// The root module of the user's package: the entry file.
    pub fn app_root() -> Self {
        Self {
            package: Package::App,
            segments: Vec::new(),
        }
    }

    /// The path an import names: `std…` is in the standard library, any
    /// other path in the user's package.
    pub fn from_import(segments: impl IntoIterator<Item = String>) -> Self {
        let segments: Vec<String> = segments.into_iter().collect();
        let package = if segments.first().map(String::as_str) == Some(crate::loader::STD) {
            Package::Std
        } else {
            Package::App
        };
        Self { package, segments }
    }

    /// The child module `name` of this one.
    pub fn child(&self, name: &str) -> Self {
        let mut segments = self.segments.clone();
        segments.push(name.to_owned());
        Self {
            package: self.package,
            segments,
        }
    }

    /// The module this one is in, if it is not a package root.
    pub fn parent(&self) -> Option<Self> {
        let (_, parent) = self.segments.split_last()?;
        Some(Self {
            package: self.package,
            segments: parent.to_vec(),
        })
    }

    /// Whether this is the root module of its package.
    pub fn is_package_root(&self) -> bool {
        match self.package {
            Package::App => self.segments.is_empty(),
            Package::Std => self.segments.len() == 1,
        }
    }

    /// The prefix of the symbols of the module's functions:
    /// `xe.app.net.http`, `xe.std.io`, or `xe.app` for the user's root.
    pub fn symbol_prefix(&self) -> String {
        let mut prefix = format!("xe.{}", self.package.symbol_name());
        // A std path starts with the package's own name.
        let skip = usize::from(self.package == Package::Std);
        for segment in self.segments.iter().skip(skip) {
            prefix.push('.');
            prefix.push_str(segment);
        }
        prefix
    }

    /// How diagnostics name a function `name` of this module: bare in the
    /// user's root, `net.http.name` elsewhere.
    pub fn qualify(&self, name: &str) -> String {
        if self.segments.is_empty() {
            name.to_owned()
        } else {
            format!("{self}.{name}")
        }
    }
}

impl ModPath {
    /// Whether this module is `other` or inside it.
    pub fn is_within(&self, other: &ModPath) -> bool {
        self.package == other.package && self.segments.starts_with(&other.segments)
    }
}

/// How far a name bound to a module reaches. `import net;` reaches every
/// module under `net/`; `import net.tcp;` binds `net` too, but through it
/// only `net.tcp` and the modules below it. Several imports of one name
/// combine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    All,
    Under(Vec<ModPath>),
}

impl Reach {
    /// Adds what another import of the same name reaches.
    pub fn combine(&mut self, other: Reach) {
        match (&mut *self, other) {
            (Reach::All, _) => {}
            (_, Reach::All) => *self = Reach::All,
            (Reach::Under(paths), Reach::Under(more)) => {
                for path in more {
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
            }
        }
    }

    /// Whether a path may go through the module `path`: it leads to, or is
    /// inside, an imported module.
    pub fn passes(&self, path: &ModPath) -> bool {
        match self {
            Reach::All => true,
            Reach::Under(paths) => paths
                .iter()
                .any(|reached| reached.is_within(path) || path.is_within(reached)),
        }
    }

    /// Whether the declarations of the module `path` are reachable: it is
    /// an imported module or inside one.
    pub fn reaches(&self, path: &ModPath) -> bool {
        match self {
            Reach::All => true,
            Reach::Under(paths) => paths.iter().any(|reached| path.is_within(reached)),
        }
    }
}

impl fmt::Display for ModPath {
    /// `net.http`; the user's root module, which has no name of its own, is
    /// shown as `the entry file`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.segments.is_empty() {
            return f.write_str("the entry file");
        }
        f.write_str(&self.segments.join("."))
    }
}

/// One module: its file, if it has one, parsed.
#[derive(Debug, Clone)]
pub struct Module {
    pub path: ModPath,
    /// `None` for a folder without a file of its own: a module with no
    /// declarations, whose children are the modules in the folder.
    pub file: Option<FileId>,
    pub program: ast::Program,
}

/// Every module of a program, in the order they were found: the entry
/// file first, then breadth-first through imports in source order. That
/// order, and so every id, does not depend on the file system.
#[derive(Debug, Clone)]
pub struct ModuleTree {
    pub modules: IndexVec<ModuleId, Module>,
    /// Every module by path. The entry file is also known by the name of
    /// its file, as another file imports it.
    pub by_path: BTreeMap<ModPath, ModuleId>,
    pub entry: ModuleId,
    /// Names used as `name.member` in the user's files, not imported there,
    /// that name a module of the user's package on disk: an undefined
    /// `name` suggests importing it.
    pub unimported: std::collections::BTreeSet<String>,
    /// Modules on disk that a path names beyond what its import reaches
    /// (`net.udp` with only `import net.tcp;`): not loaded, but known, so
    /// the error can say which import is missing.
    pub unreached: std::collections::BTreeSet<ModPath>,
    /// Modules a path may name whose file or folder is spelled with
    /// another case on disk, with the error to give if the name is not a
    /// declaration either.
    pub case_errors: BTreeMap<ModPath, String>,
    /// Modules of std behind its API file that a user file names: found
    /// on disk, never read.
    pub internal: std::collections::BTreeSet<ModPath>,
}

impl ModuleTree {
    /// A program made of one file that imports nothing.
    pub fn single(program: ast::Program) -> Self {
        let mut modules = IndexVec::new();
        let entry = modules.push(Module {
            path: ModPath::app_root(),
            file: None,
            program,
        });
        let mut by_path = BTreeMap::new();
        by_path.insert(ModPath::app_root(), entry);
        Self {
            modules,
            by_path,
            entry,
            unimported: Default::default(),
            unreached: Default::default(),
            case_errors: Default::default(),
            internal: Default::default(),
        }
    }

    /// The module at `path`, if the program has it.
    pub fn get(&self, path: &ModPath) -> Option<ModuleId> {
        self.by_path.get(path).copied()
    }
}
