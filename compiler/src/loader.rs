//! Finding the files of a program on disk.
//!
//! A program has two roots: the folder of its entry file (the user's
//! package) and the standard library's folder. An import path is always a
//! folder path from one of them: `import net.http` names `net/http.xe`, and
//! a folder may have its own code in a file beside it (`net.xe` next to
//! `net/`). Nothing here lists a folder to decide what to load, so what a
//! program contains never depends on the order a file system lists files in.
//!
//! Names must match the file system exactly, even where it ignores case:
//! each part of a path is compared byte for byte with what the folder
//! holds.

use std::fmt;
use std::path::{Path, PathBuf};

/// The extension of a Xenon source file.
pub const EXTENSION: &str = "xe";

/// The name of the standard library's root: its API file is `std.xe`.
pub const STD: &str = "std";

/// The environment variable naming the standard library's folder.
pub const STD_DIR_VAR: &str = "XENON_STD_DIR";

/// Why a file could not be found or loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// No file or folder for the module; `tried` is the file looked for.
    Missing { module: String, tried: PathBuf },
    /// The module exists, but a part of its path is spelled with another
    /// case on disk.
    WrongCase {
        module: String,
        written: String,
        found: String,
        path: PathBuf,
    },
    /// `<name>.xe` exists but is not a file.
    NotAFile { path: PathBuf },
    /// The user's package holds a file or folder named like a root.
    RootClash {
        root: &'static str,
        user_path: PathBuf,
        root_path: PathBuf,
    },
    /// A module path without any name.
    EmptyPath,
    /// No standard library in any of the places searched.
    StdNotFound { tried: Vec<(PathBuf, &'static str)> },
    /// A file could not be read.
    Io { path: PathBuf, message: String },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Missing { module, tried } => {
                write!(
                    f,
                    "no module `{module}`: `{}` does not exist",
                    tried.display()
                )
            }
            LoadError::WrongCase {
                module,
                written,
                found,
                path,
            } => write!(
                f,
                "no module `{module}`: `{written}` is spelled `{found}` on disk \
                 (`{}`); the case of a path must match exactly",
                path.display()
            ),
            LoadError::NotAFile { path } => write!(f, "`{}` is not a file", path.display()),
            LoadError::EmptyPath => write!(f, "a module path needs at least one name"),
            LoadError::RootClash {
                root,
                user_path,
                root_path,
            } => write!(
                f,
                "`{}` would shadow the `{root}` root (`{}`); rename it",
                user_path.display(),
                root_path.display()
            ),
            LoadError::StdNotFound { tried } => {
                write!(f, "the standard library was not found; searched:")?;
                for (path, source) in tried {
                    write!(f, "\n  {} ({source})", path.display())?;
                }
                write!(
                    f,
                    "\nexpected a folder holding `std.xe`; pass `--std-dir` or set `{STD_DIR_VAR}`"
                )
            }
            LoadError::Io { path, message } => {
                write!(f, "couldn't read `{}`: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for LoadError {}

/// What a folder holds under one name.
enum Entry {
    Exact,
    /// Only a name that differs in case, as found.
    OtherCase(String),
    Missing,
}

/// Looks for `name` in `dir`, comparing names exactly.
fn entry(dir: &Path, name: &str) -> Entry {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Entry::Missing;
    };
    let mut other_case = None;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name == name {
            return Entry::Exact;
        }
        // Several other spellings: report the smallest, so the message
        // does not depend on the listing order.
        if file_name.eq_ignore_ascii_case(name)
            && other_case
                .as_deref()
                .is_none_or(|found: &str| file_name < found)
        {
            other_case = Some(file_name.to_owned());
        }
    }
    other_case.map_or(Entry::Missing, Entry::OtherCase)
}

/// Where a module's code and its child modules are.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleLocation {
    /// `<name>.xe`, if it exists.
    pub file: Option<PathBuf>,
    /// The folder `<name>/` holding child modules, if it exists.
    pub folder: Option<PathBuf>,
}

/// Finds the module `segments` below `root`: the folders of all but the
/// last segment, then the last one's file and folder. At least one of the
/// two must exist.
pub fn locate_module(root: &Path, segments: &[&str]) -> Result<ModuleLocation, LoadError> {
    let Some((last, parents)) = segments.split_last() else {
        return Err(LoadError::EmptyPath);
    };
    let module = segments.join(".");
    let mut tried = root.to_path_buf();
    for parent in parents {
        tried.push(parent);
    }
    tried.push(format!("{last}.{EXTENSION}"));
    let missing = || LoadError::Missing {
        module: module.clone(),
        tried: tried.clone(),
    };

    let mut dir = root.to_path_buf();
    for parent in parents {
        match entry(&dir, parent) {
            Entry::Exact if dir.join(parent).is_dir() => dir.push(parent),
            Entry::Exact | Entry::Missing => return Err(missing()),
            Entry::OtherCase(found) => {
                return Err(LoadError::WrongCase {
                    module,
                    written: (*parent).to_owned(),
                    found: found.clone(),
                    path: dir.join(found),
                });
            }
        }
    }

    let file_name = format!("{last}.{EXTENSION}");
    // An exact folder is the module even beside a file spelled with
    // another case (`Net.xe` next to `net/`): that file is another name.
    let exact_folder = matches!(entry(&dir, last), Entry::Exact) && dir.join(last).is_dir();
    let file = match entry(&dir, &file_name) {
        Entry::Exact if dir.join(&file_name).is_file() => Some(dir.join(&file_name)),
        Entry::Exact => {
            return Err(LoadError::NotAFile {
                path: dir.join(&file_name),
            });
        }
        Entry::OtherCase(_) if exact_folder => None,
        Entry::OtherCase(found) => {
            return Err(LoadError::WrongCase {
                module,
                written: file_name,
                found: found.clone(),
                path: dir.join(found),
            });
        }
        Entry::Missing => None,
    };
    let folder = match entry(&dir, last) {
        Entry::Exact if dir.join(last).is_dir() => Some(dir.join(last)),
        Entry::OtherCase(found) if file.is_none() && dir.join(&found).is_dir() => {
            return Err(LoadError::WrongCase {
                module,
                written: (*last).to_owned(),
                found: found.clone(),
                path: dir.join(found),
            });
        }
        _ => None,
    };
    if file.is_none() && folder.is_none() {
        return Err(missing());
    }
    Ok(ModuleLocation { file, folder })
}

/// Rejects a file or folder in the user's package root that is named like
/// another root (`std.xe` or `std/`), which an import could not tell apart.
pub fn check_root_clash(user_root: &Path, std_root: &Path) -> Result<(), LoadError> {
    for name in [format!("{STD}.{EXTENSION}"), STD.to_owned()] {
        if let Entry::Exact = entry(user_root, &name) {
            return Err(LoadError::RootClash {
                root: STD,
                user_path: user_root.join(name),
                root_path: std_root.join(format!("{STD}.{EXTENSION}")),
            });
        }
    }
    Ok(())
}

/// The places to look for the standard library, in order.
///
/// An explicit `--std-dir` or `XENON_STD_DIR` is the only place searched:
/// a wrong value is an error, not a reason to use another library.
pub fn std_candidates(
    flag: Option<&Path>,
    env: Option<&Path>,
    exe: Option<&Path>,
) -> Vec<(PathBuf, &'static str)> {
    if let Some(flag) = flag {
        return vec![(flag.to_path_buf(), "--std-dir")];
    }
    if let Some(env) = env {
        return vec![(env.to_path_buf(), STD_DIR_VAR)];
    }
    let mut candidates = Vec::new();
    if let Some(dir) = exe.and_then(Path::parent) {
        candidates.push((dir.join("../lib/xenon"), "next to the compiler"));
    }
    // A compiler run from its source tree (`cargo run`, tests) uses the
    // tree's library.
    candidates.push((
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../library"),
        "the compiler's source tree",
    ));
    candidates
}

/// The first of `candidates` that holds `std.xe`.
pub fn find_std(candidates: Vec<(PathBuf, &'static str)>) -> Result<PathBuf, LoadError> {
    candidates
        .iter()
        .find(|(dir, _)| dir.join(format!("{STD}.{EXTENSION}")).is_file())
        .map(|(dir, _)| dir.clone())
        .ok_or(LoadError::StdNotFound { tried: candidates })
}

// ---------------------------------------------------------------------------
// Loading a whole program.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::Diagnosed;
use crate::frontend::ast::{ImportKind, Program};
use crate::frontend::lexer::lex_at;
use crate::frontend::modules::{ModPath, Module, ModuleId, ModuleTree, Package, Reach};
use crate::frontend::parser::Parser;
use crate::frontend::tokens::{Token, TokenKind};
use crate::index::IndexVec;
use crate::source::{SourceMap, Span};

/// Why a program could not be loaded.
#[derive(Debug)]
pub enum ProgramError {
    /// A file is missing or unreadable, at the import that needs it if
    /// there is one.
    Load {
        error: LoadError,
        span: Option<Span>,
    },
    /// A file does not lex or parse.
    Syntax(Diagnosed),
}

/// Where the standard library is, found on first use.
pub struct StdLocator {
    candidates: Vec<(PathBuf, &'static str)>,
    found: Option<Result<PathBuf, LoadError>>,
}

impl StdLocator {
    pub fn new(candidates: Vec<(PathBuf, &'static str)>) -> Self {
        Self {
            candidates,
            found: None,
        }
    }

    /// The folder holding `std.xe`.
    pub fn dir(&mut self) -> Result<&Path, LoadError> {
        let candidates = &self.candidates;
        match self
            .found
            .get_or_insert_with(|| find_std(candidates.clone()))
        {
            Ok(dir) => Ok(dir),
            Err(error) => Err(error.clone()),
        }
    }
}

// TODO(platform-stopgap): the only platform-dependent file choice of std,
// until `#[cfg]` or comptime exists (step 7). Delete this function, and the
// `platform_*.xe` files it picks, then. Not available to user code.
/// The file name a std module is read from, when it differs by platform:
/// `std.io.platform` is `std/io/platform_posix.xe` or
/// `std/io/platform_windows.xe`. Its module path stays `std.io.platform`.
fn platform_file(path: &ModPath) -> Option<&'static str> {
    if path.package != Package::Std || path.segments != ["std", "io", "platform"] {
        return None;
    }
    Some(if cfg!(windows) {
        "platform_windows"
    } else {
        "platform_posix"
    })
}

/// Whether `name` can be written in an import: a Xenon identifier.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

struct Loader<'a> {
    user_root: PathBuf,
    std: &'a mut StdLocator,
    sources: SourceMap,
    modules: IndexVec<ModuleId, Module>,
    by_path: BTreeMap<ModPath, ModuleId>,
    /// The tokens of each loaded file, until its paths are scanned.
    tokens: BTreeMap<ModuleId, Vec<Token>>,
    queue: VecDeque<ModuleId>,
    verbose: bool,
    /// Names written as `name.member` without an import that are modules
    /// of the user's package, and every name already looked up.
    unimported: BTreeSet<String>,
    looked_up: BTreeSet<String>,
    /// Modules on disk named beyond what their import reaches.
    unreached: BTreeSet<ModPath>,
    /// Why a module a path may name was not found, when its name is
    /// spelled with another case on disk.
    case_errors: BTreeMap<ModPath, String>,
    /// std modules behind its API file that a user file names.
    internal: BTreeSet<ModPath>,
    /// Modules known only as the parent of a loaded module, with the file
    /// to read once a path reaches them.
    unread: BTreeMap<ModuleId, Option<PathBuf>>,
}

/// Loads the entry file and every module it reaches through imports, in a
/// deterministic order, with every file in one source map.
///
/// Every file read goes into `sources`, also on failure, so an error can
/// be shown in its file.
pub fn load_program(
    entry: &Path,
    std: &mut StdLocator,
    verbose: bool,
    sources: &mut SourceMap,
) -> Result<ModuleTree, ProgramError> {
    let user_root = match entry.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut loader = Loader {
        user_root,
        std,
        sources: std::mem::take(sources),
        modules: IndexVec::new(),
        by_path: BTreeMap::new(),
        tokens: BTreeMap::new(),
        queue: VecDeque::new(),
        verbose,
        unimported: BTreeSet::new(),
        looked_up: BTreeSet::new(),
        unreached: BTreeSet::new(),
        case_errors: BTreeMap::new(),
        internal: BTreeSet::new(),
        unread: BTreeMap::new(),
    };
    let tree = loader.load(entry);
    *sources = loader.sources;
    tree
}

impl Loader<'_> {
    fn load(&mut self, entry: &Path) -> Result<ModuleTree, ProgramError> {
        let root = self.add_module(ModPath::app_root(), Some(entry.to_path_buf()))?;
        // Another file imports the entry file by its name: the same module.
        if let Some(stem) = entry.file_stem().and_then(|stem| stem.to_str())
            && is_identifier(stem)
            && stem != STD
        {
            self.by_path
                .insert(ModPath::from_import([stem.to_owned()]), root);
        }
        self.check_root_clash()?;
        while let Some(id) = self.queue.pop_front() {
            self.load_imports_of(id)?;
        }
        Ok(ModuleTree {
            modules: std::mem::take(&mut self.modules),
            by_path: std::mem::take(&mut self.by_path),
            entry: root,
            unimported: std::mem::take(&mut self.unimported),
            unreached: std::mem::take(&mut self.unreached),
            case_errors: std::mem::take(&mut self.case_errors),
            internal: std::mem::take(&mut self.internal),
        })
    }

    /// Rejects a `std.xe` or `std/` in the user's root, which would shadow
    /// the standard library.
    fn check_root_clash(&mut self) -> Result<(), ProgramError> {
        let std_file = match self.std.dir() {
            Ok(dir) => dir.join(format!("{STD}.{EXTENSION}")),
            Err(_) => PathBuf::from(format!("<std>/{STD}.{EXTENSION}")),
        };
        let std_root = std_file.parent().unwrap_or(Path::new("")).to_path_buf();
        check_root_clash(&self.user_root, &std_root)
            .map_err(|error| ProgramError::Load { error, span: None })
    }

    /// Reads, lexes and parses `file` as the module `path`, or adds a
    /// module without code for a folder.
    fn add_module(
        &mut self,
        path: ModPath,
        file: Option<PathBuf>,
    ) -> Result<ModuleId, ProgramError> {
        let (file, program, tokens) = self.read(file)?;
        let id = self.modules.push(Module {
            path: path.clone(),
            file,
            program,
        });
        self.by_path.insert(path, id);
        self.tokens.insert(id, tokens);
        self.queue.push_back(id);
        Ok(id)
    }

    /// Adds the module `path` without reading its file: it is only the
    /// parent of a module a path reaches. Its children go in its
    /// namespace, where they clash with what the parent's struct members
    /// would make.
    fn add_unread(&mut self, path: ModPath, file: Option<PathBuf>) -> ModuleId {
        let id = self.modules.push(Module {
            path: path.clone(),
            file: None,
            program: Program::default(),
        });
        self.by_path.insert(path, id);
        self.unread.insert(id, file);
        id
    }

    /// Reads the module `id` if it was added unread: a path reaches it.
    fn read_unread(&mut self, id: ModuleId) -> Result<(), ProgramError> {
        let Some(file) = self.unread.remove(&id) else {
            return Ok(());
        };
        let (file, program, tokens) = self.read(file)?;
        let module = &mut self.modules[id];
        module.file = file;
        module.program = program;
        self.tokens.insert(id, tokens);
        self.queue.push_back(id);
        Ok(())
    }

    /// Adds every module around `path` that is not loaded yet, unread.
    fn add_parents(&mut self, path: &ModPath, span: Span) -> Result<(), ProgramError> {
        let Some(parent) = path
            .parent()
            .filter(|parent| parent.package == Package::App || !parent.segments.is_empty())
        else {
            return Ok(());
        };
        if self.by_path.contains_key(&parent) {
            return Ok(());
        }
        let location = self.locate(&parent).map_err(|error| ProgramError::Load {
            error,
            span: Some(span),
        })?;
        self.add_parents(&parent, span)?;
        self.add_unread(parent, location.file);
        Ok(())
    }

    /// Reads, lexes and parses `file`, if there is one.
    fn read(
        &mut self,
        file: Option<PathBuf>,
    ) -> Result<(Option<crate::source::FileId>, Program, Vec<Token>), ProgramError> {
        Ok(match file {
            Some(file) => {
                if self.verbose {
                    println!("Compiling source file: {file:?}");
                }
                let text = std::fs::read_to_string(&file).map_err(|error| ProgramError::Load {
                    error: LoadError::Io {
                        path: file.clone(),
                        message: if error.kind() == std::io::ErrorKind::InvalidData {
                            "it is not valid UTF-8, and Xenon source files are UTF-8 text"
                                .to_owned()
                        } else {
                            error.to_string()
                        },
                    },
                    span: None,
                })?;
                if text.starts_with('\u{FEFF}') {
                    return Err(ProgramError::Load {
                        error: LoadError::Io {
                            path: file.clone(),
                            message: "it starts with a byte order mark (BOM); save it as UTF-8 \
                                      without one"
                                .to_owned(),
                        },
                        span: None,
                    });
                }
                // Shown as `util.xe`, like the entry file, not `./util.xe`.
                let shown = file
                    .strip_prefix(".")
                    .map_or(file.clone(), Path::to_path_buf);
                let id = self.sources.add(shown, text);
                let source = self.sources.file(id);
                let tokens = lex_at(&source.text, source.base)
                    .map_err(|error| ProgramError::Syntax(Diagnosed::Lex(error)))?;
                let program = Parser::with_base(&tokens, source.base)
                    .parse_program()
                    .map_err(|error| ProgramError::Syntax(Diagnosed::Parse(error)))?;
                (Some(id), program, tokens)
            }
            None => (None, Program::default(), Vec::new()),
        })
    }

    /// Where the module `path` is on disk.
    fn locate(&mut self, path: &ModPath) -> Result<ModuleLocation, LoadError> {
        let root = match path.package {
            Package::App => self.user_root.clone(),
            Package::Std => self.std.dir()?.to_path_buf(),
        };
        let mut segments: Vec<&str> = path.segments.iter().map(String::as_str).collect();
        if let Some(file) = platform_file(path) {
            *segments.last_mut().expect("a std path has segments") = file;
        }
        locate_module(&root, &segments)
    }

    /// Loads the module `path` if it is not loaded yet, and the modules
    /// around it unread: every loaded module is in its parent's
    /// namespace, where a clash with a declaration is found, however it
    /// was imported.
    fn require(&mut self, path: &ModPath, span: Span) -> Result<ModuleId, ProgramError> {
        if let Some(&id) = self.by_path.get(path) {
            self.read_unread(id)?;
            return Ok(id);
        }
        let location = self.locate(path).map_err(|error| ProgramError::Load {
            error,
            span: Some(span),
        })?;
        self.add_parents(path, span)?;
        self.add_module(path.clone(), location.file)
    }

    /// Loads the module `path` if it exists, and says whether it does: a
    /// name after a module may also be one of its declarations.
    /// Records `name` if it is a module of the user's package, for the hint
    /// of an undefined name. Nothing is loaded.
    fn note_unimported(&mut self, name: &str) {
        if name == STD || !self.looked_up.insert(name.to_owned()) {
            return;
        }
        if locate_module(&self.user_root, &[name]).is_ok() {
            self.unimported.insert(name.to_owned());
        }
    }

    fn try_require(&mut self, path: &ModPath) -> Result<bool, ProgramError> {
        if let Some(&id) = self.by_path.get(path) {
            self.read_unread(id)?;
            return Ok(true);
        }
        match self.locate(path) {
            Ok(location) => {
                let span = Span::new(0, 0);
                self.add_parents(path, span)?;
                self.add_module(path.clone(), location.file)?;
                Ok(true)
            }
            // The name may still be a declaration; if it is not, the
            // misspelled file is the better error.
            Err(error @ LoadError::WrongCase { .. }) => {
                self.case_errors.insert(path.clone(), error.to_string());
                Ok(false)
            }
            Err(_) => Ok(false),
        }
    }

    /// Loads the child `name` of the module `parent` if it exists, and
    /// returns its path. Through the entry file's other name (`main` for
    /// `main.xe`), a child is also one of the root module's: `main.util`
    /// is `main/util.xe` or else `util.xe`.
    fn try_child(&mut self, parent: &ModPath, name: &str) -> Result<Option<ModPath>, ProgramError> {
        let child = parent.child(name);
        if self.try_require(&child)? {
            return Ok(Some(child));
        }
        let real = match self.by_path.get(parent) {
            Some(&id) if self.modules[id].path != *parent => self.modules[id].path.child(name),
            _ => return Ok(None),
        };
        Ok(self.try_require(&real)?.then_some(real))
    }

    /// Loads every module the module `id` names: those its imports name,
    /// and those reached through a path such as `net.tcp.Socket` written
    /// after an imported module.
    fn load_imports_of(&mut self, id: ModuleId) -> Result<(), ProgramError> {
        let imports = self.modules[id].program.imports.clone();
        // A file of the user's package sees only std's API file: the
        // modules behind it are refused by name resolution, never read for
        // it.
        let from_app = self.modules[id].path.package == Package::App;
        let hidden =
            |path: &ModPath| from_app && path.package == Package::Std && !path.is_package_root();
        // The names this file binds to modules: the module each names, and
        // how far it reaches.
        let mut roots: BTreeMap<String, (ModPath, Reach)> = BTreeMap::new();
        let mut bind = |name: String, path: ModPath, reach: Reach| {
            roots
                .entry(name)
                .and_modify(|(_, known)| known.combine(reach.clone()))
                .or_insert((path, reach));
        };
        for import in &imports {
            let segments: Vec<String> = import
                .path
                .segments
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let path = ModPath::from_import(segments.clone());
            match &import.kind {
                ImportKind::Module { alias: None } => {
                    // `import net.tcp;` binds `net`: every prefix must exist,
                    // and only `net.tcp` is read.
                    for (len, segment) in import.path.segments.iter().enumerate() {
                        let prefix = ModPath::from_import(segments[..=len].to_vec());
                        if hidden(&prefix) {
                            break;
                        }
                        let span = import.path.span.to(segment.span);
                        if len + 1 == segments.len() {
                            self.require(&prefix, span)?;
                        } else if !self.by_path.contains_key(&prefix) {
                            let location =
                                self.locate(&prefix).map_err(|error| ProgramError::Load {
                                    error,
                                    span: Some(span),
                                })?;
                            self.add_unread(prefix, location.file);
                        }
                    }
                    let reach = if segments.len() == 1 {
                        Reach::All
                    } else {
                        Reach::Under(vec![path.clone()])
                    };
                    bind(
                        segments[0].clone(),
                        ModPath::from_import([segments[0].clone()]),
                        reach,
                    );
                }
                _ if hidden(&path) => {}
                ImportKind::Module { alias: Some(alias) } => {
                    self.require(&path, import.path.span)?;
                    bind(alias.name.clone(), path, Reach::All);
                }
                ImportKind::Names(names) => {
                    self.require(&path, import.path.span)?;
                    for name in names {
                        let child = path.child(&name.name.name);
                        // `from std import secret;` names std's API, never
                        // its internal file.
                        if hidden(&child) {
                            continue;
                        }
                        if let Some(child) = self.try_child(&path, &name.name.name)? {
                            bind(name.local().name.clone(), child, Reach::All);
                        }
                    }
                }
                ImportKind::Glob(_) => {
                    self.require(&path, import.path.span)?;
                }
            }
        }
        // Only std's API file may export, and only from std: any other
        // `export` line is an error of name resolution, and what it names
        // is not read.
        let api_file = {
            let path = &self.modules[id].path;
            path.package == Package::Std && path.is_package_root()
        };
        for export in self.modules[id].program.exports.clone() {
            let segments = export.from.segments.iter().map(|s| s.name.clone());
            let from = ModPath::from_import(segments);
            if api_file && from.package == Package::Std {
                self.require(&from, export.from.span)?;
            }
        }
        let tokens = self.tokens.remove(&id).unwrap_or_default();
        // The paths of the file's own imports and exports are not uses of
        // the names they bind.
        let program = &self.modules[id].program;
        let directives: Vec<Span> = (program.imports.iter().map(|import| import.span))
            .chain(program.exports.iter().map(|export| export.span))
            .collect();
        let chains: Vec<Vec<String>> = module_chains(&tokens)
            .into_iter()
            .filter(|(start, _)| {
                !directives
                    .iter()
                    .any(|span| span.start <= *start && *start < span.end)
            })
            .map(|(_, chain)| chain)
            .collect();
        for chain in chains {
            let (root, rest) = chain.split_first().expect("a chain has a root");
            let Some((path, reach)) = roots.get(root) else {
                // `net.udp` without importing `net`: if `net` is a module
                // of the package, an undefined `net` suggests importing it.
                if self.modules[id].path.package == Package::App {
                    self.note_unimported(root);
                }
                continue;
            };
            let mut path = path.clone();
            for segment in rest {
                let child = path.child(segment);
                if hidden(&child) {
                    // Refused by name resolution as internal, unread.
                    if self.locate(&child).is_ok() {
                        self.internal.insert(child);
                    }
                    break;
                }
                // Beyond what the import reaches, the path is an error
                // later; its file is not loaded.
                if !reach.passes(&child) {
                    if self.locate(&child).is_ok() {
                        self.unreached.insert(child);
                    }
                    break;
                }
                // `net.tcp` on the way to `net.tcp.deep`, which the
                // import reaches: known from the import, not read.
                if !reach.reaches(&child) && self.by_path.contains_key(&child) {
                    path = child;
                    continue;
                }
                let Some(child) = self.try_child(&path, segment)? else {
                    break;
                };
                path = child;
            }
        }
        Ok(())
    }
}

/// Every chain of names `root.a.b` in `tokens` that is not itself after a
/// `.`, with where it starts.
fn module_chains(tokens: &[Token]) -> Vec<(usize, Vec<String>)> {
    let name = |token: &Token| token.ident_value().ok().map(str::to_owned);
    let mut chains = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let after_period = index > 0 && tokens[index - 1].kind == TokenKind::Period;
        if token.kind != TokenKind::Ident || after_period {
            continue;
        }
        let Some(root) = name(token) else {
            continue;
        };
        let mut chain = vec![root];
        let mut next = index + 1;
        while tokens
            .get(next)
            .is_some_and(|t| t.kind == TokenKind::Period)
            && let Some(segment) = tokens
                .get(next + 1)
                .filter(|t| t.kind == TokenKind::Ident)
                .and_then(name)
        {
            chain.push(segment);
            next += 2;
        }
        if chain.len() > 1 {
            chains.push((token.span.start, chain));
        }
    }
    chains
}

/// The names std's API file exports, read without loading std: they
/// suggest an import for a name the program does not define. Empty if std
/// cannot be found or read.
pub fn std_exports(std: &mut StdLocator) -> Vec<String> {
    let Ok(dir) = std.dir() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join(format!("{STD}.{EXTENSION}"))) else {
        return Vec::new();
    };
    let Ok(tokens) = crate::frontend::lexer::lex(&text) else {
        return Vec::new();
    };
    let Ok(program) = Parser::new(&tokens).parse_program() else {
        return Vec::new();
    };
    program
        .exports
        .iter()
        .map(|export| export.public().name.clone())
        .collect()
}
