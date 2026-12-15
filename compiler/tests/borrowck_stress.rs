//! Time and memory of the borrow check on one long function.
//!
//! Ignored by default. Run one size at a time, in release, so the peak
//! memory reported is that size's own:
//!
//! ```text
//! cargo test --release --test borrowck_stress -- --ignored --nocapture views_300
//! cargo test --release --test borrowck_stress -- --ignored --nocapture views_600
//! ```
//!
//! `views_300` is a 2.4k-line function, `views_600` a 4.8k-line one: each
//! step declares three integers, a `Pair` of two `&mut`, and a view of one
//! `&`, then uses parts of both. Peak memory is the process's (`VmHWM`, so
//! Linux only). Measured on x86-64, analysis only:
//!
//! | version                           | views_300      | views_600      |
//! |-----------------------------------|----------------|----------------|
//! | 2b: every state of every point    | 1.55 s, 732 MB | 5.8 s, 2.9 GB  |
//! | 2c: sparse states, one at a time  | 0.50 s, 39 MB  | 1.9 s, 130 MB  |
//! | 2c: per-field loans, shared trees | 0.28 s, 41 MB  | 1.1 s, 134 MB  |
//! | 2c: results narrowed to parts     | 0.28 s, 40 MB  | 1.1 s, 133 MB  |

use std::time::Instant;

use xenonc::middle::mir::analysis::analyze_program;
use xenonc::middle::mir::build_mir;
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::{frontend::lexer::lex, frontend::parser::Parser};

const TARGET: TargetSpec = TargetSpec::new(64);

/// A function of about `7 * steps` lines that the borrow check accepts.
fn program(steps: usize) -> String {
    let mut lines = vec![
        "struct Pair { &mut i32 a; &mut i32 b; }".to_owned(),
        "struct V { &i32 r; i32 k; }".to_owned(),
        "#[entry]".to_owned(),
        "fn main() -> u8".to_owned(),
        "{".to_owned(),
    ];
    for i in 0..steps {
        lines.push(format!("    var i32 x{i} = {i};"));
        lines.push(format!("    var i32 y{i} = {i};"));
        lines.push(format!("    var i32 w{i} = {i};"));
    }
    for i in 0..steps {
        lines.push(format!("    var Pair p{i} = Pair(a = @x{i}, b = @y{i});"));
        lines.push(format!("    p{i}.a = 1;"));
        lines.push(format!("    let V v{i} = V(r = @w{i}, k = 2);"));
        lines.push(format!("    let i32 z{i} = v{i}.r + v{i}.k;"));
        lines.push(format!("    p{i}.b = z{i};"));
    }
    lines.push("    return 0;".to_owned());
    lines.push("}".to_owned());
    lines.join("\n")
}

/// The process's peak memory, in kB, where `/proc` has it.
fn peak_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn run(steps: usize) {
    let src = program(steps);
    let tokens = lex(&src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let thir = check_program(&ast, &TARGET).expect("type checking should succeed");
    let mut mir = build_mir(&thir).expect("MIR construction should succeed");
    let start = Instant::now();
    analyze_program(&mut mir, &TARGET).expect("the program is accepted");
    let elapsed = start.elapsed();
    eprintln!(
        "views_{steps}: {} lines, analysis {:.2} s, peak {} MB",
        src.lines().count(),
        elapsed.as_secs_f64(),
        peak_kb().map_or_else(|| "?".to_owned(), |kb| (kb / 1024).to_string()),
    );
}

#[test]
#[ignore = "slow: run on its own, in release, to measure"]
fn views_300() {
    run(300);
}

#[test]
#[ignore = "slow: run on its own, in release, to measure"]
fn views_600() {
    run(600);
}
