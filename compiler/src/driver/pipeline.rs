use std::path::{Path, PathBuf};

use crate::backend::contract::{self, ArtifactKind, OutputRequest};
use crate::backend::link::link_executable;
use crate::driver::config::{CheckEmitKind, CompileEmitKind, OptLevel, RelocationModel, StopAfter};
use crate::driver::diagnostics::Emitter;
use crate::driver::session::Session;
use crate::frontend::modules::ModuleTree;
use crate::loader::{
    ProgramError, STD_DIR_VAR, StdLocator, load_program, std_candidates, std_exports,
};
use crate::middle::mir::MirProgram;
use crate::middle::mir::analysis::{
    BorrowMode, OverflowMode, RuntimeCheckPolicy, analyze_program_with_mode, check_known_panics,
    normalize_runtime_checks,
};
use crate::middle::mir::build::build_mir;
use crate::middle::mir::pretty::mir_program_to_string;
use crate::middle::target::TargetSpec;
use crate::middle::typecheck::{check_modules, validate_entry_point};
use crate::source::SourceMap;

/// Why a command failed.
enum Failure {
    /// The error has already been reported.
    Reported,
    /// A failure of the compiler itself, still to be reported.
    Internal { code: &'static str, message: String },
}

fn internal(code: &'static str, message: impl Into<String>) -> Failure {
    Failure::Internal {
        code,
        message: message.into(),
    }
}

/// Reports `result` and turns it into a process exit code.
fn exit_code(session: &Session, result: Result<(), Failure>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(Failure::Reported) => 1,
        Err(Failure::Internal { code, message }) => {
            Emitter::without_source(session).internal_error(&message, code);
            1
        }
    }
}

pub fn compile(session: &Session) -> i32 {
    exit_code(session, run_compile(session))
}

pub fn check(session: &Session) -> i32 {
    exit_code(session, run_check(session))
}

fn run_compile(session: &Session) -> Result<(), Failure> {
    if session.verbose {
        println!("Stage: {:?}", session.stop_after);
        println!("Emit: {:?}", session.compile_emit);
    }
    let emits = |kind| session.compile_emit.contains(&kind);
    let wants_link = emits(CompileEmitKind::Link);
    let wants_object = emits(CompileEmitKind::Obj);
    let wants_ir = emits(CompileEmitKind::Ir);
    let wants_mir = emits(CompileEmitKind::Mir);
    let single_artifact = [wants_object, wants_ir, wants_mir]
        .into_iter()
        .filter(|&requested| requested)
        .count()
        == 1;

    if !matches!(session.stop_after, StopAfter::Mir | StopAfter::Link) {
        return Err(internal(
            "stage",
            "requested compile stage is not implemented",
        ));
    }
    if session.stop_after == StopAfter::Mir
        && session
            .compile_emit
            .iter()
            .any(|kind| *kind != CompileEmitKind::Mir)
    {
        return Err(internal(
            "stage",
            "compile outputs beyond MIR conflict with `--stage mir`",
        ));
    }
    if session.output.is_some() && !wants_link && !single_artifact {
        return Err(internal(
            "output",
            "`--output` with multiple non-link artifacts is not supported",
        ));
    }
    if session.compile_emit.iter().any(|kind| {
        !matches!(
            kind,
            CompileEmitKind::Link
                | CompileEmitKind::Obj
                | CompileEmitKind::Ir
                | CompileEmitKind::Mir
        )
    }) {
        return Err(internal(
            "output",
            "requested compile output kind is not implemented",
        ));
    }

    let target = target_spec(session)?;
    let mir = lower_to_runtime_mir(session, &target)?;

    // `--output` names the executable, or else the only requested artifact.
    let out_dir = session
        .out_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let artifact_path = |requested: bool, file_name: &str| match &session.output {
        Some(output) if requested && !wants_link && single_artifact => output.clone(),
        _ => out_dir.join(file_name),
    };
    let obj_path = artifact_path(wants_object, "out.o");
    let ll_path = artifact_path(wants_ir, "out.ll");
    let mir_path = artifact_path(wants_mir, "out.mir");
    let exe_path = session
        .output
        .clone()
        .unwrap_or_else(|| out_dir.join("out"));

    if wants_mir {
        std::fs::write(&mir_path, mir_program_to_string(&mir))
            .map_err(|error| internal("output", format!("failed to write MIR output: {error}")))?;
    }
    // The object file linked into the executable is in a folder of its own,
    // so builds running at once never link each other's; a requested one is
    // a copy of it. The folder is deleted when `link_dir` is dropped,
    // whether or not linking succeeds.
    let link_dir = wants_link
        .then(|| tempfile::Builder::new().prefix("xenonc-").tempdir())
        .transpose()
        .map_err(|error| internal("output", format!("no temporary folder: {error}")))?;
    let link_obj = link_dir
        .as_ref()
        .map_or_else(|| obj_path.clone(), |dir| dir.path().join("out.o"));

    let mut outputs = Vec::new();
    if wants_link || wants_object {
        outputs.push(OutputRequest {
            kind: ArtifactKind::Object,
            path: link_obj.clone(),
        });
    }
    if wants_ir {
        outputs.push(OutputRequest {
            kind: ArtifactKind::LlvmIr,
            path: ll_path.clone(),
        });
    }
    if !outputs.is_empty() {
        emit_native(session, &mir, &target, &outputs)?;
    }
    if wants_link && wants_object {
        publish(&link_obj, &obj_path).map_err(|error| {
            internal("output", format!("failed to write {obj_path:?}: {error}"))
        })?;
    }
    if wants_link {
        link_executable(&link_obj, &exe_path, relocation_model(session))
            .map_err(|error| internal("link", format!("link error: {error}")))?;
    }

    if !session.quiet {
        let written = [
            (wants_ir, &ll_path),
            (wants_object, &obj_path),
            (wants_mir, &mir_path),
            (wants_link, &exe_path),
        ];
        for (_, path) in written.iter().filter(|(requested, _)| *requested) {
            println!("Wrote: {path:?}");
        }
    }
    Ok(())
}

/// Copies the file `from` to `to` in one step: builds running at once that
/// write the same file leave that of one of them, whole.
fn publish(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut partial = to.as_os_str().to_owned();
    partial.push(format!(".{}.tmp", std::process::id()));
    let result = std::fs::copy(from, &partial).and_then(|_| {
        // Windows refuses to replace a file another build is replacing.
        let mut tries = 0;
        loop {
            match std::fs::rename(&partial, to) {
                Err(error)
                    if cfg!(windows)
                        && error.kind() == std::io::ErrorKind::PermissionDenied
                        && tries < 50 =>
                {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => return result,
            }
        }
    });
    if result.is_err() {
        // The first error is the one to report.
        let _ = std::fs::remove_file(&partial);
    }
    result
}

fn run_check(session: &Session) -> Result<(), Failure> {
    if session.verbose {
        println!("Stage: {:?}", session.stop_after);
        println!("Emit: {:?}", session.check_emit);
    }
    if session.stop_after != StopAfter::Mir {
        return Err(internal(
            "stage",
            "only `check --stage mir` is currently implemented",
        ));
    }
    if session
        .check_emit
        .iter()
        .any(|kind| !matches!(kind, CheckEmitKind::Mir | CheckEmitKind::Metadata))
    {
        return Err(internal(
            "output",
            "requested check output kind is not implemented",
        ));
    }

    let target = target_spec(session)?;
    let mir = lower_to_runtime_mir(session, &target)?;
    if session.check_emit.contains(&CheckEmitKind::Mir) {
        print!("{}", mir_program_to_string(&mir));
    }
    Ok(())
}

/// The compilation target. Only the host is supported so far.
fn target_spec(session: &Session) -> Result<TargetSpec, Failure> {
    match session.target {
        Some(_) => Err(internal(
            "target",
            "custom compilation targets are not supported yet",
        )),
        None => Ok(TargetSpec::host()),
    }
}

/// Every module of the program, parsed, and the files they came from.
struct ParsedSource {
    tree: ModuleTree,
    sources: SourceMap,
    /// What std exports, for hints.
    std_exports: Vec<String>,
}

/// The places to look for std, from the session and the environment.
fn std_locator(session: &Session) -> StdLocator {
    let env = std::env::var_os(STD_DIR_VAR).map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    StdLocator::new(std_candidates(
        session.std_dir.as_deref(),
        env.as_deref(),
        exe.as_deref(),
    ))
}

/// Loads and parses the entry file and every module it imports.
fn parse_source(session: &Session) -> Result<ParsedSource, Failure> {
    let mut std = std_locator(session);
    let mut sources = SourceMap::default();
    let tree =
        load_program(&session.entry, &mut std, session.verbose, &mut sources).map_err(|error| {
            let emitter = Emitter::new(session, &sources);
            match error {
                ProgramError::Syntax(error) => error.emit(&emitter),
                ProgramError::Load { error, span } => emitter.load_error(&error, span),
            }
            Failure::Reported
        })?;

    Ok(ParsedSource {
        tree,
        sources,
        std_exports: std_exports(&mut std),
    })
}

/// The borrow check's mode from the `-Z` options: `-Z borrowck=whole`
/// keeps whole-value loans, as before per-field loans, so a program that
/// the precise check gets wrong can still be built without a revert.
fn borrow_mode(unstable: &[String]) -> Result<BorrowMode, Failure> {
    let mut mode = BorrowMode::default();
    for flag in unstable {
        let Some(value) = flag.strip_prefix("borrowck=") else {
            continue;
        };
        mode = match value {
            "places" => BorrowMode::Places,
            "whole" => BorrowMode::Whole,
            _ => {
                return Err(internal(
                    "usage",
                    format!("unknown borrow check mode `{value}`: expected `places` or `whole`"),
                ));
            }
        };
    }
    Ok(mode)
}

/// The overflow mode from the `-C` options: integer overflow traps unless
/// `-C overflow-checks=off` is given. The optimization level never matters.
fn overflow_mode(codegen: &[String]) -> Result<OverflowMode, Failure> {
    let mut mode = OverflowMode::Checked;
    for option in codegen {
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option.as_str(), None),
        };
        if name != "overflow-checks" {
            return Err(internal(
                "usage",
                format!("unknown codegen option `{name}`: expected `overflow-checks`"),
            ));
        }
        mode = match value {
            Some("on") => OverflowMode::Checked,
            Some("off") => OverflowMode::Wrapping,
            _ => {
                return Err(internal(
                    "usage",
                    format!("`-C {option}`: `overflow-checks` takes `on` or `off`"),
                ));
            }
        };
    }
    Ok(mode)
}

/// Runs the frontend and the MIR pipeline up to Runtime MIR, reporting any
/// error.
fn lower_to_runtime_mir(session: &Session, target: &TargetSpec) -> Result<MirProgram, Failure> {
    let overflow = overflow_mode(&session.codegen_opt)?;
    let parsed = parse_source(session)?;
    let emitter = Emitter::new(session, &parsed.sources);

    let checked = check_modules(&parsed.tree, &parsed.std_exports, target).map_err(|error| {
        emitter.semantic_error(&error);
        Failure::Reported
    })?;
    // `--quiet` hides warnings, but not those that fail the build, which
    // are errors.
    for warning in &checked.warnings {
        let message = warning.message.clone();
        if session.warnings_as_errors {
            emitter.warning_as_error(warning.code, message, warning.span);
        } else if !session.quiet {
            emitter.warning(warning.code, message, warning.span);
        }
    }
    if session.warnings_as_errors && !checked.warnings.is_empty() {
        return Err(Failure::Reported);
    }
    let thir = checked.program;
    validate_entry_point(&thir).map_err(|error| {
        emitter.semantic_error(&error);
        Failure::Reported
    })?;
    let mut mir = build_mir(&thir)
        .map_err(|error| internal("compiler", format!("MIR lowering failed: {error}")))?;
    let mode = borrow_mode(&session.unstable)?;
    analyze_program_with_mode(&mut mir, target, mode).map_err(|errors| {
        emitter.analysis_errors(&errors);
        Failure::Reported
    })?;
    let panics = check_known_panics(&mir, target)
        .map_err(|error| internal("compiler", format!("known-panic check failed: {error}")))?;
    if !panics.is_empty() {
        emitter.known_panics(&panics);
        return Err(Failure::Reported);
    }

    normalize_runtime_checks(&mut mir, target, RuntimeCheckPolicy { overflow }).map_err(
        |error| {
            internal(
                "compiler",
                format!("MIR runtime normalization failed: {error}"),
            )
        },
    )?;
    Ok(mir)
}

/// The relocation model `--relocation-model` selects, `pic` by default.
fn relocation_model(session: &Session) -> contract::RelocationModel {
    match session.relocation_model {
        None | Some(RelocationModel::Pic) => contract::RelocationModel::Pic,
        Some(RelocationModel::Static) => contract::RelocationModel::Static,
        Some(RelocationModel::Pie) => contract::RelocationModel::Pie,
        Some(RelocationModel::DynamicNoPic) => contract::RelocationModel::DynamicNoPic,
    }
}

#[cfg(feature = "llvm-backend")]
fn emit_native(
    session: &Session,
    mir: &MirProgram,
    target: &TargetSpec,
    outputs: &[OutputRequest],
) -> Result<(), Failure> {
    use crate::backend::contract::{Backend, CodegenOptions};
    use crate::backend::llvm::LlvmBackend;

    let optimization = match session.opt_level {
        None | Some(OptLevel::O0) => 0,
        Some(OptLevel::O1) => 1,
        Some(OptLevel::O2) => 2,
        Some(OptLevel::O3 | OptLevel::Os | OptLevel::Oz) => 3,
    };
    let backend = LlvmBackend;
    backend
        .emit(
            mir,
            target,
            CodegenOptions {
                optimization,
                relocation_model: relocation_model(session),
            },
            outputs,
        )
        .map_err(|error| {
            internal(
                "backend",
                format!("{} backend error: {error}", backend.name()),
            )
        })?;
    Ok(())
}

#[cfg(not(feature = "llvm-backend"))]
fn emit_native(
    _session: &Session,
    _mir: &MirProgram,
    _target: &TargetSpec,
    _outputs: &[OutputRequest],
) -> Result<(), Failure> {
    Err(internal(
        "backend",
        "native code generation is unavailable: build xenonc with the `llvm-backend` feature",
    ))
}
