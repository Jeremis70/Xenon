use std::fs;
use std::path::{Path, PathBuf};

use xenonc::loader::{
    LoadError, ModuleLocation, check_root_clash, find_std, locate_module, std_candidates,
};

fn touch(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create folders");
    }
    fs::write(path, "").expect("write file");
}

#[test]
fn a_module_is_its_file_and_its_folder() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    touch(&root.join("parser.xe"));
    touch(&root.join("net.xe"));
    touch(&root.join("net/http.xe"));
    touch(&root.join("only_folder/inner.xe"));

    assert_eq!(
        locate_module(root, &["parser"]),
        Ok(ModuleLocation {
            file: Some(root.join("parser.xe")),
            folder: None,
        })
    );
    // `net.xe` beside `net/`.
    assert_eq!(
        locate_module(root, &["net"]),
        Ok(ModuleLocation {
            file: Some(root.join("net.xe")),
            folder: Some(root.join("net")),
        })
    );
    assert_eq!(
        locate_module(root, &["net", "http"]),
        Ok(ModuleLocation {
            file: Some(root.join("net").join("http.xe")),
            folder: None,
        })
    );
    // A folder without a file of its own is a module with no code.
    assert_eq!(
        locate_module(root, &["only_folder"]),
        Ok(ModuleLocation {
            file: None,
            folder: Some(root.join("only_folder")),
        })
    );
}

#[test]
fn a_missing_module_names_the_file_tried() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let error = locate_module(root, &["net", "tcp"]).expect_err("missing");
    let tried: PathBuf = root.join("net").join("tcp.xe");
    assert_eq!(
        error,
        LoadError::Missing {
            module: "net.tcp".to_owned(),
            tried: tried.clone(),
        }
    );
    assert!(error.to_string().contains(&tried.display().to_string()));
}

#[test]
fn the_case_of_a_path_must_match_exactly() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    touch(&root.join("Parser.xe"));
    touch(&root.join("Net/http.xe"));

    let error = locate_module(root, &["parser"]).expect_err("wrong case");
    assert!(
        matches!(&error, LoadError::WrongCase { found, .. } if found == "Parser.xe"),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("spelled `Parser.xe` on disk"),
        "{error}"
    );
    let error = locate_module(root, &["net", "http"]).expect_err("wrong folder case");
    assert!(
        matches!(&error, LoadError::WrongCase { found, .. } if found == "Net"),
        "{error:?}"
    );
}

#[test]
fn an_exact_name_wins_over_other_spellings() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    touch(&root.join("Parser.xe"));
    touch(&root.join("parser.xe"));
    // On a file system that ignores case, both names are one file.
    let names = fs::read_dir(root).expect("read root").count();
    if names == 2 {
        assert_eq!(
            locate_module(root, &["parser"]).map(|location| location.file),
            Ok(Some(root.join("parser.xe")))
        );
    }
}

#[test]
fn a_folder_named_like_a_source_file_is_not_a_module_file() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    fs::create_dir_all(root.join("odd.xe")).expect("create folder");
    assert_eq!(
        locate_module(root, &["odd"]),
        Err(LoadError::NotAFile {
            path: root.join("odd.xe"),
        })
    );
}

#[test]
fn a_user_file_named_like_a_root_is_an_error() {
    let std_root = tempfile::tempdir().expect("std tempdir");
    for name in ["std.xe", "std/io.xe"] {
        let root = tempfile::tempdir().expect("tempdir");
        touch(&root.path().join(name));
        let error = check_root_clash(root.path(), std_root.path()).expect_err("clash");
        let message = error.to_string();
        assert!(message.contains("would shadow the `std` root"), "{message}");
        assert!(
            message.contains(&std_root.path().join("std.xe").display().to_string()),
            "{message}"
        );
    }
    let root = tempfile::tempdir().expect("tempdir");
    touch(&root.path().join("stdio.xe"));
    assert_eq!(check_root_clash(root.path(), std_root.path()), Ok(()));
}

#[test]
fn std_is_searched_in_order_and_explicit_choices_are_final() {
    let flag = Path::new("/flag");
    let env = Path::new("/env");
    let exe = Path::new("/opt/xenon/bin/xenonc");
    assert_eq!(
        std_candidates(Some(flag), Some(env), Some(exe)),
        vec![(flag.to_path_buf(), "--std-dir")]
    );
    assert_eq!(
        std_candidates(None, Some(env), Some(exe)),
        vec![(env.to_path_buf(), "XENON_STD_DIR")]
    );
    let defaults = std_candidates(None, None, Some(exe));
    assert_eq!(defaults[0].0, Path::new("/opt/xenon/bin/../lib/xenon"));
    assert!(defaults[1].0.ends_with("compiler/../library"));

    let missing = tempfile::tempdir().expect("tempdir");
    let error = find_std(std_candidates(Some(missing.path()), None, None)).expect_err("missing");
    let message = error.to_string();
    assert!(
        message.contains("standard library was not found"),
        "{message}"
    );
    assert!(
        message.contains(&missing.path().display().to_string()),
        "{message}"
    );
    assert!(message.contains("--std-dir"), "{message}");

    let present = tempfile::tempdir().expect("tempdir");
    touch(&present.path().join("std.xe"));
    assert_eq!(
        find_std(std_candidates(None, Some(present.path()), None)),
        Ok(present.path().to_path_buf())
    );
}

#[test]
fn an_empty_module_path_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(locate_module(dir.path(), &[]), Err(LoadError::EmptyPath));
}

#[test]
fn an_exact_folder_wins_over_a_file_spelled_otherwise() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(&dir.path().join("Net.xe"));
    fs::create_dir(dir.path().join("net")).expect("mkdir");
    let location = locate_module(dir.path(), &["net"]).expect("the folder is the module");
    assert_eq!(location.file, None);
    assert_eq!(location.folder, Some(dir.path().join("net")));
}
