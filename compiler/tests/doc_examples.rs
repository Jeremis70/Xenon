//! Runs `xenonc check` on every ```` ```xe ```` block in `docs/`.
//!
//! The info string after `xe` says what a block must do:
//!
//! - nothing: the block compiles. Each line holding `// error: <message>`
//!   is an error case: without any of those lines the block compiles, and
//!   with exactly one of them added back it fails with `<message>` as its
//!   first error, pointing at that line. The ``in `function`: `` a flow
//!   error starts with is not part of `<message>`. Lines after an error line must not
//!   depend on it unless they are error lines themselves.
//! - `fails`: the whole block is the error case. It holds one
//!   `// error: <message>` line, and fails with that message there.
//! - `planned`: the block uses a feature that is not implemented yet. It
//!   must still fail, and its first error must point at a line marked
//!   `// planned`; drop the tag once the feature lands.
//! - `sketch`: the shape of a construct, with `...` for its parts. Not
//!   checked.
//!
//! A block made only of statements is checked inside an `#[entry]`
//! function. In a block with items, the statements between them are moved
//! into that function; a block with items and no statements gets an empty
//! entry point if it has none. Imports count as items, so they stay
//! first. Lines starting with `//# ` are setup, such as a hidden
//! `//# from std import print;`: they are ordinary comments on the page,
//! and the test compiles them without the prefix.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

const ITEM_STARTS: [&str; 10] = [
    "fn ", "struct ", "impl ", "#[", "extern ", "trait ", "enum ", "import ", "pub ", "export ",
];

/// Whether `code` starts an item: `from` is also a name, so only
/// `from <module> import` is one.
fn starts_item(code: &str) -> bool {
    let code = code.trim_start();
    let mut words = code.split_whitespace();
    ITEM_STARTS.iter().any(|start| code.starts_with(start))
        || (words.next() == Some("from") && words.nth(1) == Some("import"))
}
const ENTRY: &str = "doc_example_main";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Checked,
    Fails,
    Planned,
    Sketch,
}

/// One line of a block: the code to compile and its line in the page.
#[derive(Clone)]
struct Line {
    code: String,
    doc_line: usize,
    error: Option<String>,
    planned: bool,
}

struct Block {
    file: PathBuf,
    line: usize,
    kind: Kind,
    lines: Vec<Line>,
}

/// A program built from some of a block's lines, with the page line of
/// each of its lines.
struct Program {
    source: String,
    doc_lines: Vec<Option<usize>>,
}

/// The first error `xenonc check` reports, with the page line it points at.
#[derive(Debug)]
struct Failure {
    message: String,
    doc_line: Option<usize>,
}

/// `file` as the problems name it: `docs/...`.
fn shown(file: &Path) -> String {
    match file.strip_prefix(docs_dir()) {
        Ok(relative) => format!("docs/{}", relative.display()),
        Err(_) => file.display().to_string(),
    }
}

fn docs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs")
}

fn markdown_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("docs directory is readable")
        .map(|entry| entry.expect("docs entry is readable").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            markdown_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            files.push(path);
        }
    }
}

/// The `xe` blocks of `file`.
fn blocks(file: &Path) -> Result<Vec<Block>, String> {
    let text = fs::read_to_string(file).expect("doc is readable");
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        let indent = lines[i].len() - trimmed.len();
        let Some(info) = trimmed.strip_prefix("```xe") else {
            i += 1;
            continue;
        };
        let fence_line = i + 1;
        let kind = match info.trim() {
            "" => Kind::Checked,
            "fails" => Kind::Fails,
            "planned" => Kind::Planned,
            "sketch" => Kind::Sketch,
            other => {
                return Err(format!(
                    "{}:{fence_line}: unknown block tag `{other}`",
                    shown(file)
                ));
            }
        };
        let mut body = Vec::new();
        i += 1;
        while i < lines.len() && !closes_fence(lines[i]) {
            let raw = lines[i];
            let raw = raw
                .get(indent..)
                .filter(|_| raw[..indent].trim().is_empty())
                .unwrap_or(raw.trim_start());
            body.push(parse_line(raw, i + 1));
            i += 1;
        }
        if i == lines.len() {
            return Err(format!("{}:{fence_line}: unclosed block", shown(file)));
        }
        blocks.push(Block {
            file: file.to_owned(),
            line: fence_line,
            kind,
            lines: body,
        });
        i += 1;
    }
    Ok(blocks)
}

/// Whether `line` closes a fence: three or more backticks and nothing else.
fn closes_fence(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 3 && line.chars().all(|c| c == '`')
}

fn parse_line(raw: &str, doc_line: usize) -> Line {
    if let Some(setup) = raw
        .strip_prefix("//# ")
        .or(raw.strip_prefix("//#").filter(|r| r.is_empty()))
    {
        return Line {
            code: setup.to_owned(),
            doc_line,
            error: None,
            planned: false,
        };
    }
    let error = raw
        .split_once("// error: ")
        .map(|(_, message)| message.trim().to_owned());
    let planned = raw
        .split_once("// planned")
        .is_some_and(|(_, rest)| rest.is_empty() || rest.starts_with(':') || rest.starts_with(' '));
    Line {
        code: raw.to_owned(),
        doc_line,
        error,
        planned,
    }
}

/// The change in brace depth over `code`, outside comments and strings.
fn brace_delta(code: &str) -> i32 {
    let mut delta = 0;
    let mut in_string = false;
    let mut chars = code.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => in_string = !in_string,
            '\\' if in_string => {
                chars.next();
            }
            '/' if !in_string && chars.peek() == Some(&'/') => break,
            '{' if !in_string => delta += 1,
            '}' if !in_string => delta -= 1,
            _ => {}
        }
    }
    delta
}

/// Builds a program from `lines`: items stay at the top level, and the
/// statements around them go into an entry function.
fn program(lines: &[&Line]) -> Program {
    let mut items: Vec<(String, Option<usize>)> = Vec::new();
    let mut stmts: Vec<(String, Option<usize>)> = Vec::new();
    let mut depth = 0;
    let mut in_item = false;
    for line in lines {
        let code = &line.code;
        let starts_item = depth == 0 && starts_item(code);
        if starts_item {
            in_item = true;
        }
        let entry = (code.clone(), Some(line.doc_line));
        let code_only = code.split("//").next().unwrap_or("").trim();
        if in_item {
            items.push(entry);
            depth += brace_delta(code);
            // An attribute line, or an item that has not reached its end.
            let attribute = code_only.starts_with("#[") && code_only.ends_with(']');
            if depth == 0 && !attribute && (code_only.ends_with('}') || code_only.ends_with(';')) {
                in_item = false;
            }
        } else if depth == 0 && code_only.is_empty() {
            items.push(entry);
        } else {
            stmts.push(entry);
            depth += brace_delta(code);
        }
    }
    let has_entry = items.iter().any(|(code, _)| {
        code.split("//")
            .next()
            .unwrap_or("")
            .trim()
            .starts_with("#[entry]")
    });
    let mut all = items;
    if !stmts.is_empty() {
        all.push(("#[entry]".to_owned(), None));
        all.push((format!("fn {ENTRY}() {{"), None));
        all.extend(stmts);
        all.push(("}".to_owned(), None));
    } else if !has_entry {
        all.push((format!("#[entry] fn {ENTRY}() {{}}"), None));
    }
    let mut source = String::new();
    let mut doc_lines = Vec::new();
    for (code, doc_line) in all {
        source.push_str(&code);
        source.push('\n');
        doc_lines.push(doc_line);
    }
    Program { source, doc_lines }
}

/// The examples the borrow check accepts and its old whole-value mode
/// (`-Z borrowck=whole`) rejects: a line unique to each, and why accepting
/// it is sound. Any other example the two modes disagree on fails.
const NEWLY_ACCEPTED: &[(&str, &str)] = &[
    (
        "y = 5;   // fine: `p.b`, which borrows `y`, is not used again",
        "`p.b` carries the loan on `y` and is never read again",
    ),
    (
        "v.r = @y;   // `v` no longer borrows `x`",
        "after `v.r = @y`, no part of `v` holds `@x`",
    ),
    (
        "b.items = other;   // fine: `c` only points into `b.count`",
        "`count_ref` can only return `@self.count`, disjoint from `b.items`",
    ),
    (
        "let str b = l.word();   // fine: `a` points into the text, not into `l`",
        "`word` returns a copy of `l.src`: `a` borrows the text, a literal",
    ),
];

/// Runs `xenonc check` on `program`: `Ok` if it compiles, otherwise its
/// first error. Also runs it with the old whole-value borrow check, which
/// must reject whatever the precise one rejects, and accept the same
/// programs but those of [`NEWLY_ACCEPTED`].
fn check(program: &Program, dir: &Path, name: &str) -> Result<(), Failure> {
    let path = dir.join(name);
    fs::write(&path, &program.source).expect("temporary source is writable");
    let run = |extra: &[&str]| {
        Command::cargo_bin("xenonc")
            .expect("cargo_bin xenonc")
            // This checkout's std, whatever the environment names.
            .env(
                "XENON_STD_DIR",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../library"),
            )
            .args(["check", "--error-format", "json", "--color", "never"])
            .args(extra)
            .arg(&path)
            .output()
            .expect("xenonc runs")
    };
    let output = run(&[]);
    let old = run(&["-Z", "borrowck=whole"]);
    let newly = NEWLY_ACCEPTED
        .iter()
        .any(|(line, _)| program.source.contains(line));
    match (output.status.success(), old.status.success()) {
        (false, true) => panic!(
            "rejected by the borrow check, accepted by its old mode:\n{}",
            program.source
        ),
        (true, false) if !newly => panic!(
            "accepted by the borrow check, rejected by its old mode, and not in \
             `NEWLY_ACCEPTED`:\n{}",
            program.source
        ),
        _ => {}
    }
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Warnings may come first; the failure is the first error.
    let first = stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|diagnostic| diagnostic["type"] == "error");
    let Some(first) = first else {
        return Err(Failure {
            message: format!("no JSON diagnostic in: {stderr}"),
            doc_line: None,
        });
    };
    let message = first["message"].as_str().unwrap_or_default();
    // Flow errors name the function first; pages leave it out.
    let message = message
        .strip_prefix("in `")
        .and_then(|rest| rest.split_once("`: "))
        .map_or(message, |(_, message)| message)
        .to_owned();
    // A span in another file, such as std's, is not on the page.
    let in_block = first["span"]["file"]
        .as_str()
        .is_none_or(|file| Path::new(file).file_name() == Some(name.as_ref()));
    let doc_line = first["span"]["start"]
        .as_u64()
        .filter(|_| in_block)
        .and_then(|start| {
            let start = usize::try_from(start).ok()?;
            let line = program.source.get(..start)?.matches('\n').count();
            program.doc_lines.get(line).copied().flatten()
        });
    Err(Failure { message, doc_line })
}

/// The problems with `block`, as messages naming its page line.
fn check_block(block: &Block, dir: &Path, problems: &mut Vec<String>) {
    let file = shown(&block.file);
    let mut report =
        |line: usize, problem: String| problems.push(format!("{file}:{line}: {problem}"));
    let name = format!("block_{}.xe", block.line);
    let errors: Vec<&Line> = block.lines.iter().filter(|l| l.error.is_some()).collect();
    let planned: Vec<usize> = block
        .lines
        .iter()
        .filter(|l| l.planned)
        .map(|l| l.doc_line)
        .collect();
    match block.kind {
        Kind::Sketch => {}
        Kind::Checked => {
            if !planned.is_empty() {
                report(
                    block.line,
                    "`// planned` line in a block not tagged `planned`".into(),
                );
            }
            let base: Vec<&Line> = block.lines.iter().filter(|l| l.error.is_none()).collect();
            if let Err(failure) = check(&program(&base), dir, &name) {
                let line = failure.doc_line.unwrap_or(block.line);
                report(
                    line,
                    format!("without its error lines, fails: {}", failure.message),
                );
            }
            for error in errors {
                let lines: Vec<&Line> = block
                    .lines
                    .iter()
                    .filter(|l| l.error.is_none() || std::ptr::eq(*l, error))
                    .collect();
                expect_failure(&program(&lines), error, dir, &name, &mut report);
            }
        }
        Kind::Fails => {
            if errors.len() != 1 {
                report(
                    block.line,
                    format!(
                        "a `fails` block needs one `// error:` line, found {}",
                        errors.len()
                    ),
                );
                return;
            }
            let lines: Vec<&Line> = block.lines.iter().collect();
            expect_failure(&program(&lines), errors[0], dir, &name, &mut report);
        }
        Kind::Planned => {
            if planned.is_empty() {
                report(
                    block.line,
                    "a `planned` block needs a `// planned` line".into(),
                );
                return;
            }
            if !errors.is_empty() {
                report(block.line, "`// error:` line in a `planned` block".into());
            }
            let lines: Vec<&Line> = block.lines.iter().collect();
            match check(&program(&lines), dir, &name) {
                Ok(()) => report(block.line, "compiles: drop the `planned` tag".into()),
                Err(failure) if failure.doc_line.is_some_and(|line| planned.contains(&line)) => {}
                Err(failure) => report(
                    failure.doc_line.unwrap_or(block.line),
                    format!(
                        "fails here, not at a `// planned` line: {}",
                        failure.message
                    ),
                ),
            }
        }
    }
}

fn expect_failure(
    program: &Program,
    error: &Line,
    dir: &Path,
    name: &str,
    report: &mut impl FnMut(usize, String),
) {
    let expected = error.error.as_deref().expect("an error line");
    match check(program, dir, name) {
        Ok(()) => report(
            error.doc_line,
            format!("compiles, but should fail with: {expected}"),
        ),
        Err(failure) => {
            if failure.message != expected {
                report(
                    error.doc_line,
                    format!("fails with: {}\n    expected: {expected}", failure.message),
                );
            } else if failure.doc_line != Some(error.doc_line) {
                report(
                    error.doc_line,
                    match failure.doc_line {
                        Some(line) => {
                            format!("fails with the expected message, but at line {line}")
                        }
                        None => "fails with the expected message, outside the block".to_owned(),
                    },
                );
            }
        }
    }
}

#[test]
fn doc_examples_check() {
    let mut files = Vec::new();
    markdown_files(&docs_dir(), &mut files);
    let dir = tempfile::tempdir().expect("temporary directory");
    let mut problems = Vec::new();
    let mut count = 0;
    for file in &files {
        match blocks(file) {
            Ok(blocks) => {
                for block in &blocks {
                    count += 1;
                    check_block(block, dir.path(), &mut problems);
                }
            }
            Err(problem) => problems.push(problem),
        }
    }
    assert!(
        count > 0,
        "no `xe` blocks found in {}",
        docs_dir().display()
    );
    assert!(
        problems.is_empty(),
        "{} problem(s):\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// The harness reads blocks the way Markdown does and keeps their items at
/// the top level, whatever their layout.
#[test]
fn doc_harness_handles_layout_variants() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let doc = dir.path().join("layout.md");
    let text = "\
```xe
#[entry] fn main() {}  // an entry on one line
````

```xe
    fn helper() -> u8 { return 1; }
let u8 x = helper();
```

```xe
//# from std import print;
print(1);
```

```xe
from std import
    print,
;
fn twice() { print(2); }
twice();
```
";
    fs::write(&doc, text).expect("doc is writable");
    let blocks = blocks(&doc).expect("a longer closing fence closes the block");
    assert_eq!(blocks.len(), 4);
    let mut problems = Vec::new();
    for block in &blocks {
        check_block(block, dir.path(), &mut problems);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// `from` is a name too: only `from <module> import` starts an item. And
/// the error a block expects is the first error, not a warning before it.
#[test]
fn doc_harness_reads_from_and_skips_warnings() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let doc = dir.path().join("from.md");
    let text = "\
```xe
var i32 from = 1;
from = 2;
```

```xe fails
from std import print;
let u8 x;
let u8 y = x;  // error: local `x` may be used before it is initialized
```
";
    fs::write(&doc, text).expect("doc is writable");
    let blocks = blocks(&doc).expect("blocks");
    let mut problems = Vec::new();
    for block in &blocks {
        check_block(block, dir.path(), &mut problems);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
