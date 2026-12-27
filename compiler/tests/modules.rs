//! Runs the multi-file programs in `tests/modules/`.
//!
//! Each folder there is one case: a small program of several files. Every
//! file of the folder whose first line starts with `// expect:` is an
//! entry file, built as its own program; its first comment lines say what
//! must happen:
//!
//! - `// expect: ok`: `xenonc check` succeeds.
//! - `// expect: run`: the program compiles, runs, prints the `// stdout:`
//!   lines and exits with `// exit: N` (0 by default).
//! - `// expect: error`: `xenonc check` fails, and its first error is the
//!   one `// error: <message> @ <file>:<line>` gives; `<file>` is relative
//!   to the case's folder.
//! - `// warning: <message> @ <file>:<line>`: one line per warning, all of
//!   them, in order, in `error` cases too. Without any, a case must not
//!   warn.
//! - `// args: <arguments>`: more arguments for `xenonc`. `{case}` is the
//!   case's folder.
//! - `// borrowck: places`: check only in the default borrow-check mode.
//!   Otherwise every case is checked in both modes, with the same result.
//! - `// symbol: <T|U> <name>` and `// no symbol: <name>`, in a `run` case:
//!   the object file defines (`T`) or uses (`U`) the symbol `name`, or has
//!   no symbol `name` at all, as `nm` lists them. Not checked on Windows.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn cases_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/modules")
}

#[derive(Debug, Default)]
struct Expectation {
    kind: String,
    error: Option<(String, String, usize)>,
    warnings: Vec<(String, String, usize)>,
    stdout: Vec<String>,
    exit: i32,
    args: Vec<String>,
    both_modes: bool,
    symbols: Vec<(String, String)>,
    absent: Vec<String>,
}

/// `<message> @ <file>:<line>`.
fn located(text: &str, entry: &Path) -> (String, String, usize) {
    let (message, location) = text
        .rsplit_once(" @ ")
        .unwrap_or_else(|| panic!("{}: `{text}` has no ` @ file:line`", entry.display()));
    let (file, line) = location
        .rsplit_once(':')
        .unwrap_or_else(|| panic!("{}: `{location}` is not `file:line`", entry.display()));
    let line = line
        .parse()
        .unwrap_or_else(|_| panic!("{}: bad line in `{location}`", entry.display()));
    (message.to_owned(), file.to_owned(), line)
}

fn expectation(entry: &Path, case: &Path) -> Option<Expectation> {
    let text = fs::read_to_string(entry).expect("read entry");
    if !text.starts_with("// expect:") {
        return None;
    }
    let mut expected = Expectation {
        both_modes: true,
        ..Expectation::default()
    };
    for line in text.lines().take_while(|line| line.starts_with("//")) {
        let Some((key, value)) = line.trim_start_matches("// ").split_once(':') else {
            continue;
        };
        // One optional space after the colon; the rest is the value.
        let value = value.strip_prefix(' ').unwrap_or(value);
        match key {
            "expect" => expected.kind = value.trim().to_owned(),
            "error" => expected.error = Some(located(value, entry)),
            "warning" => expected.warnings.push(located(value, entry)),
            "stdout" => expected.stdout.push(value.to_owned()),
            "exit" => expected.exit = value.trim().parse().expect("exit code"),
            "args" => expected.args.extend(
                value
                    .split_whitespace()
                    .map(|arg| arg.replace("{case}", &case.display().to_string())),
            ),
            "borrowck" => expected.both_modes = value.trim() != "places",
            "symbol" => {
                let (kind, name) = value.trim().split_once(' ').expect("`symbol: T name`");
                expected.symbols.push((kind.to_owned(), name.to_owned()));
            }
            "no symbol" => expected.absent.push(value.trim().to_owned()),
            _ => {}
        }
    }
    assert!(
        matches!(expected.kind.as_str(), "ok" | "run" | "error"),
        "{}: unknown `// expect: {}`",
        entry.display(),
        expected.kind
    );
    assert_eq!(
        expected.kind == "error",
        expected.error.is_some(),
        "{}: an `error` case has exactly one `// error:` line",
        entry.display()
    );
    Some(expected)
}

/// A diagnostic as `(type, message, file, line)`.
type Diagnostic = (String, String, String, usize);

/// Paths as the cases spell them: `/` between folders, no leading `./`.
fn normalize(text: &str) -> String {
    text.replace('\\', "/")
        .replace("`./", "`")
        .replace(" ./", " ")
}

fn diagnostics(stderr: &str) -> Vec<Diagnostic> {
    stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|json| {
            let file = normalize(json["span"]["file"].as_str().unwrap_or(""));
            (
                json["type"].as_str().unwrap_or("").to_owned(),
                normalize(json["message"].as_str().unwrap_or("")),
                file.strip_prefix("./").unwrap_or(&file).to_owned(),
                json["span"]["line"].as_u64().unwrap_or(0) as usize,
            )
        })
        .collect()
}

/// `xenonc`, run in the case's folder: the entry file is named relative
/// to it, so messages show paths relative to the case.
fn xenonc(case: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xenonc"));
    command.current_dir(case);
    // This checkout's std, whatever the environment names; a case's own
    // `--std-dir` still wins.
    command.env(
        "XENON_STD_DIR",
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../library"),
    );
    command
}

/// The entry file as given to `xenonc`: relative to its case.
fn relative(entry: &Path, case: &Path) -> PathBuf {
    entry
        .strip_prefix(case)
        .expect("an entry is in its case")
        .to_path_buf()
}

/// Whether `found` is the message `expected`: equal, or starting with it
/// when `expected` ends with `...`.
fn same_message(expected: &str, found: &str) -> bool {
    match expected.strip_suffix("...") {
        Some(prefix) => found.starts_with(prefix),
        None => expected == found,
    }
}

/// Checks `entry` in one borrow-check mode; returns the problems found.
fn check(entry: &Path, case: &Path, expected: &Expectation, mode: &str) -> Vec<String> {
    let output = xenonc(case)
        .args(["check", "--error-format", "json", "-Z"])
        .arg(format!("borrowck={mode}"))
        .args(&expected.args)
        .arg(relative(entry, case))
        .output()
        .expect("run xenonc");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let found = diagnostics(&stderr);
    let mut problems = Vec::new();
    let mut fail = |message: String| problems.push(format!("[{mode}] {message}"));

    let errors: Vec<&Diagnostic> = found.iter().filter(|d| d.0 == "error").collect();
    let warnings: Vec<(String, String, usize)> = found
        .iter()
        .filter(|d| d.0 == "warning")
        .map(|d| (d.1.clone(), d.2.clone(), d.3))
        .collect();
    match &expected.error {
        None if !output.status.success() => {
            fail(format!("expected success, got:\n{stderr}"));
        }
        None => {}
        Some((message, file, line)) => match errors.first() {
            _ if output.status.success() => fail(format!("expected the error `{message}`")),
            Some((_, found_message, found_file, found_line)) => {
                if !same_message(message, found_message) || (found_file, found_line) != (file, line)
                {
                    fail(format!(
                        "expected `{message} @ {file}:{line}`, \
                         got `{found_message} @ {found_file}:{found_line}`"
                    ));
                }
            }
            None => fail(format!("expected the error `{message}`, got:\n{stderr}")),
        },
    }
    let same_warnings = warnings.len() == expected.warnings.len()
        && warnings
            .iter()
            .zip(&expected.warnings)
            .all(|(found, wanted)| {
                same_message(&wanted.0, &found.0) && (&found.1, found.2) == (&wanted.1, wanted.2)
            });
    if !same_warnings {
        fail(format!(
            "expected warnings {:?}, got {warnings:?}",
            expected.warnings
        ));
    }
    problems
}

/// Builds and runs `entry`; returns the problems found.
fn run(entry: &Path, case: &Path, expected: &Expectation) -> Vec<String> {
    let out = tempfile::tempdir().expect("tempdir");
    let output = xenonc(case)
        .arg("compile")
        .args(&expected.args)
        .arg(relative(entry, case))
        .args(["--emit", "link,obj", "--out-dir"])
        .arg(out.path())
        .output()
        .expect("run xenonc");
    if !output.status.success() {
        return vec![format!(
            "compile failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )];
    }
    let exe = ["out", "out.exe"]
        .map(|name| out.path().join(name))
        .into_iter()
        .find(|path| path.is_file())
        .expect("the executable was written");
    let ran = Command::new(&exe).output().expect("run the program");
    let stdout = String::from_utf8_lossy(&ran.stdout);
    let wanted: String = expected
        .stdout
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    let mut problems = Vec::new();
    if stdout != wanted {
        problems.push(format!("expected stdout {wanted:?}, got {stdout:?}"));
    }
    if ran.status.code() != Some(expected.exit) {
        problems.push(format!(
            "expected exit code {}, got {:?}",
            expected.exit,
            ran.status.code()
        ));
    }
    if !cfg!(windows) && !(expected.symbols.is_empty() && expected.absent.is_empty()) {
        problems.extend(check_symbols(&out.path().join("out.o"), expected));
    }
    problems
}

/// Checks the `// symbol:` lines against what `nm` lists in `object`.
fn check_symbols(object: &Path, expected: &Expectation) -> Vec<String> {
    let listed = Command::new("nm").arg(object).output().expect("run nm");
    let listed = String::from_utf8_lossy(&listed.stdout);
    // `(kind, name)` of every symbol; macOS prefixes names with `_`.
    let symbols: Vec<(&str, &str)> = listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().rev();
            let name = fields.next()?;
            Some((fields.next()?, name.strip_prefix('_').unwrap_or(name)))
        })
        .collect();
    let mut problems = Vec::new();
    for (kind, name) in &expected.symbols {
        if !symbols.contains(&(kind.as_str(), name.as_str())) {
            problems.push(format!("no symbol `{kind} {name}` in:\n{listed}"));
        }
    }
    for name in &expected.absent {
        if symbols.iter().any(|(_, listed)| listed == name) {
            problems.push(format!("unexpected symbol `{name}` in:\n{listed}"));
        }
    }
    problems
}

/// The entry files of every case, by case folder, both sorted.
fn entries() -> Vec<(PathBuf, PathBuf, Expectation)> {
    let mut cases: Vec<PathBuf> = fs::read_dir(cases_dir())
        .expect("tests/modules exists")
        .map(|entry| entry.expect("read case").path())
        .filter(|path| path.is_dir())
        .collect();
    cases.sort();
    let mut entries = Vec::new();
    for case in cases {
        let mut files: Vec<PathBuf> = fs::read_dir(&case)
            .expect("read case")
            .map(|entry| entry.expect("read file").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "xe"))
            .collect();
        files.sort();
        let before = entries.len();
        for file in files {
            if let Some(expected) = expectation(&file, &case) {
                entries.push((case.clone(), file, expected));
            }
        }
        assert!(
            entries.len() > before,
            "{}: no entry file (`// expect:` on its first line)",
            case.display()
        );
    }
    entries
}

#[test]
fn module_cases() {
    let mut failures = Vec::new();
    let entries = entries();
    for (case, entry, expected) in &entries {
        let mut problems = check(entry, case, expected, "places");
        if expected.both_modes {
            problems.extend(check(entry, case, expected, "whole"));
        }
        if expected.kind == "run" && problems.is_empty() && cfg!(feature = "llvm-backend") {
            problems.extend(run(entry, case, expected));
        }
        let name = entry.strip_prefix(cases_dir()).unwrap_or(entry).display();
        failures.extend(
            problems
                .into_iter()
                .map(|problem| format!("{name}: {problem}")),
        );
    }
    assert!(
        failures.is_empty(),
        "{} of {} module cases failed:\n{}",
        failures.len(),
        entries.len(),
        failures.join("\n")
    );
}

/// Copies the files of the case `name` into `to`, in sorted or reversed
/// order, so the two copies differ in creation order and times.
fn copy_case(name: &str, to: &Path, reversed: bool) {
    fn files(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read case") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                files(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let from = cases_dir().join(name);
    let mut found = Vec::new();
    files(&from, &mut found);
    found.sort();
    if reversed {
        found.reverse();
    }
    for file in found {
        let target = to.join(file.strip_prefix(&from).expect("in the case"));
        fs::create_dir_all(target.parent().expect("a parent")).expect("mkdir");
        fs::copy(&file, &target).expect("copy");
        // Spread the modification times apart.
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// What a build of `entry` in `dir` writes: the IR, the object file and
/// the diagnostics of `check`.
#[cfg(feature = "llvm-backend")]
fn build_outputs(dir: &Path, entry: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    fs::create_dir_all(dir.join("build")).expect("create the output folder");
    let compiled = xenonc(dir)
        .args(["compile", entry, "--emit", "obj,ir", "--out-dir", "build"])
        .output()
        .expect("run xenonc");
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let checked = xenonc(dir)
        .args(["check", "--error-format", "json", entry])
        .output()
        .expect("run xenonc");
    let read = |name: &str| fs::read(dir.join("build").join(name)).expect("read output");
    (read("out.ll"), read("out.o"), checked.stderr)
}

#[cfg(feature = "llvm-backend")]
#[test]
fn builds_do_not_depend_on_file_order_or_times() {
    for (case, entry) in [
        ("same_name_two_modules", "main.xe"),
        ("cycle_three", "main.xe"),
    ] {
        let first = tempfile::tempdir().expect("tempdir");
        let second = tempfile::tempdir().expect("tempdir");
        copy_case(case, first.path(), false);
        copy_case(case, second.path(), true);
        let (ir, object, diagnostics) = build_outputs(first.path(), entry);
        let again = build_outputs(second.path(), entry);
        assert!(ir == again.0, "{case}: the IR differs");
        assert!(object == again.1, "{case}: the object file differs");
        assert_eq!(
            String::from_utf8_lossy(&diagnostics),
            String::from_utf8_lossy(&again.2),
            "{case}: the diagnostics differ"
        );
    }
}

#[test]
fn warnings_do_not_depend_on_file_order() {
    let first = tempfile::tempdir().expect("tempdir");
    let second = tempfile::tempdir().expect("tempdir");
    copy_case("unused_import", first.path(), false);
    copy_case("unused_import", second.path(), true);
    let check = |dir: &Path| {
        xenonc(dir)
            .args(["check", "--error-format", "json", "main.xe"])
            .output()
            .expect("run xenonc")
            .stderr
    };
    let warnings = check(first.path());
    assert!(!warnings.is_empty());
    assert_eq!(warnings, check(second.path()));
}

#[test]
fn human_diagnostics_name_files_plainly() {
    let human = |case: &str| {
        let output = xenonc(&cases_dir().join(case))
            .args(["check", "--color", "never", "main.xe"])
            .output()
            .expect("run xenonc");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let error = human("error_in_imported_file");
    assert!(error.contains("util.xe:2"), "{error}");
    assert!(!error.contains("./util.xe"), "{error}");
    // Each label shows its own file's line and column, also after text
    // that takes more bytes than characters.
    let conflict = human("extern_conflict_utf8");
    assert!(conflict.contains("─[ b.xe:2:8 ]"), "{conflict}");
    assert!(conflict.contains("─[ a.xe:2:8 ]"), "{conflict}");
    let warning = human("unused_import");
    assert!(warning.contains("Warning: unused import"), "{warning}");
    assert!(!warning.contains("warning: warning"), "{warning}");
}

/// An extern declared twice in one file is a duplicate, and the error
/// points at both declarations.
#[test]
fn a_repeated_extern_in_one_file_names_both_lines() {
    let output = xenonc(&cases_dir().join("extern_repeated_in_module"))
        .args(["check", "--error-format", "json", "main.xe"])
        .output()
        .expect("run xenonc");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let error: serde_json::Value = stderr
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .unwrap_or_else(|| panic!("no diagnostic in {stderr}"));
    let labels: Vec<(String, u64, String)> = error["labels"]
        .as_array()
        .expect("labels")
        .iter()
        .map(|label| {
            (
                normalize(label["span"]["file"].as_str().unwrap_or("")),
                label["span"]["line"].as_u64().unwrap_or(0),
                label["message"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        labels,
        [
            ("c.xe".to_owned(), 3, "declared again here".to_owned()),
            ("c.xe".to_owned(), 2, "first declared here".to_owned()),
        ],
        "{stderr}"
    );
}
