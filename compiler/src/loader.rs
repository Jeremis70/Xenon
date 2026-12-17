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
    let (last, parents) = segments.split_last().expect("a module path has a segment");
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
    let file = match entry(&dir, &file_name) {
        Entry::Exact if dir.join(&file_name).is_file() => Some(dir.join(&file_name)),
        Entry::Exact => {
            return Err(LoadError::NotAFile {
                path: dir.join(&file_name),
            });
        }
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
