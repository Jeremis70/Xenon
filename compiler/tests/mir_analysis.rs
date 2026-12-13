//! Tests for MIR reachability, flow checking, liveness, and runtime checks.

use std::collections::BTreeSet;

use xenonc::index::Idx;
use xenonc::middle::ids::DefId;
use xenonc::middle::mir::analysis::{
    AnalysisErrorKind, OverflowMode, RuntimeCheckPolicy, analyze_liveness, analyze_program,
    normalize_runtime_checks, reachable_blocks,
};
use xenonc::middle::mir::pretty::mir_program_to_string;
use xenonc::middle::mir::{
    AssertKind, BasicBlock, BodyBuilder, Constant, FnDecl, FnSig, IndirectionKind, Local,
    LocalDecl, MirPhase, MirProgram, Operand, Rvalue, SourceInfo, SwitchTargets, TerminatorKind,
    VerifyErrorKind, build_mir, verify_program,
};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::source::Span;
use xenonc::types::{Mutability, Type};
use xenonc::{frontend::lexer::lex, frontend::parser::Parser};

const TARGET: TargetSpec = TargetSpec::new(64);
const SI: SourceInfo = SourceInfo::outermost(Span::ZERO);

fn built(src: &str) -> MirProgram {
    let tokens = lex(src).expect("lexing should succeed");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("parsing should succeed");
    let thir = check_program(&ast, &TARGET).expect("type checking should succeed");
    build_mir(&thir).expect("MIR construction should succeed")
}

fn checked(src: &str) -> MirProgram {
    let mut program = built(src);
    analyze_program(&mut program, &TARGET).expect("flow analysis should succeed");
    program
}

fn wrapping() -> RuntimeCheckPolicy {
    RuntimeCheckPolicy {
        overflow: OverflowMode::Wrapping,
    }
}

fn checked_overflow() -> RuntimeCheckPolicy {
    RuntimeCheckPolicy {
        overflow: OverflowMode::Checked,
    }
}

fn error(src: &str) -> AnalysisErrorKind {
    let mut program = built(src);
    let errors = analyze_program(&mut program, &TARGET).expect_err("expected flow error");
    errors
        .0
        .into_iter()
        .next()
        .expect("expected at least one analysis error")
        .kind
}

#[test]
fn named_result_must_be_assigned_on_every_path() {
    assert!(matches!(
        error("fn f(bool c)->i32 r { if c { r = 1; } return r; }"),
        AnalysisErrorKind::UnassignedNamedResult { ref name, .. } if name == "r"
    ));
}

#[test]
fn named_result_read_before_assignment_is_an_error() {
    assert!(matches!(
        error("fn f()->i32 r { r += 2; return r; }"),
        AnalysisErrorKind::UnassignedNamedResult { ref name, .. } if name == "r"
    ));
}

#[test]
fn reference_named_results_must_be_assigned_before_use() {
    checked("fn f(bool c, &i32 a, &i32 b) -> &i32 r { if c { r = a; } else { r = b; } return; }");
    for src in [
        "fn f(bool c, &i32 a) -> &i32 r { if c { r = a; } return; }",
        // Writing through it reads the reference.
        "fn f() -> &mut i32 r { r = 5; return; }",
        "fn f() -> &i32 r { let i32 v = r; return; }",
    ] {
        assert_eq!(
            error(src).to_string(),
            "named result `r` is not assigned on every path to this point",
            "{src}"
        );
    }
}

#[test]
fn named_result_assigned_on_every_path_is_accepted() {
    checked("fn f(bool c)->i32 r { if c { r = 1; } else { r = 2; } return r; }");
}

#[test]
fn unassigned_named_result_is_fine_when_not_returned() {
    checked("fn f()->i32 r { return 5; }");
}

#[test]
fn reachable_fallthrough_is_a_missing_return() {
    assert!(matches!(
        error("fn f()->i32 { let i32 x = 0; }"),
        AnalysisErrorKind::MissingReturn
    ));
}

#[test]
fn constant_switches_prune_impossible_control_flow_edges() {
    let mut program = built("fn f()->i32 { if true { return 1; } }");
    analyze_program(&mut program, &TARGET)
        .expect("the false edge of the constant condition is unreachable");
    assert_eq!(
        program.body(DefId::new(0)).expect("body").phase(),
        MirPhase::Checked
    );
}

#[test]
fn unreachable_fallthrough_does_not_require_a_return() {
    let mut program = built("fn f()->i32 { return 1; }");
    let def_id = DefId::new(0);
    let body = program.body_mut(def_id).expect("function body");
    let unreachable = body
        .basic_blocks_mut()
        .push(xenonc::middle::mir::BasicBlockData {
            statements: Vec::new(),
            terminator: xenonc::middle::mir::Terminator {
                source_info: SI,
                kind: TerminatorKind::EndOfBody,
            },
        });
    assert!(!reachable_blocks(body).contains(&unreachable));
    analyze_program(&mut program, &TARGET).expect("unreachable fallthrough is harmless");
    assert_eq!(
        program.body(def_id).expect("body").phase(),
        MirPhase::Checked
    );
    assert!(matches!(
        program.body(def_id).expect("body").basic_blocks()[unreachable]
            .terminator
            .kind,
        TerminatorKind::Unreachable
    ));
}

#[test]
fn infinite_loop_is_diverging_not_fallthrough() {
    let mut program = built("fn f()->i32 { loop { } }");
    analyze_program(&mut program, &TARGET).expect("infinite loop diverges");
    assert_eq!(
        program.body(DefId::new(0)).expect("body").phase(),
        MirPhase::Checked
    );
}

#[test]
fn a_return_must_initialize_its_return_place() {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![],
            output: Type::Int(32),
        },
        span: Span::ZERO,
    });
    let builder = BodyBuilder::new(def_id, Span::ZERO, Type::Int(32), []);
    let mut builder = builder;
    builder.terminate(BasicBlock::new(0), SI, TerminatorKind::Return);
    program
        .set_body(builder.finish().expect("well-formed body"))
        .expect("declared function");
    assert!(matches!(
        analyze_program(&mut program, &TARGET)
            .expect_err("return is not initialized")
            .0[0]
            .kind,
        AnalysisErrorKind::UninitializedReturn
    ));
}

#[test]
fn uninitialized_local_read_is_rejected() {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![],
            output: Type::Int(32),
        },
        span: Span::ZERO,
    });
    let mut builder = BodyBuilder::new(def_id, Span::ZERO, Type::Int(32), []);
    let local = builder.new_local(LocalDecl::named(Type::Int(32), "x", SI));
    builder.storage_live(BasicBlock::new(0), SI, local);
    builder.push_assign(
        BasicBlock::new(0),
        SI,
        Local::new(0).into(),
        Rvalue::Use(Operand::Copy(local.into())),
    );
    builder.terminate(BasicBlock::new(0), SI, TerminatorKind::Return);
    program
        .set_body(builder.finish().expect("well-formed body"))
        .expect("declared function");
    let errors = analyze_program(&mut program, &TARGET).expect_err("x was never initialized");
    assert!(matches!(
        errors.0[0].kind,
        AnalysisErrorKind::UninitializedLocal { ref name, .. } if name == "x"
    ));
}

#[test]
fn initialization_at_a_join_must_hold_on_every_edge() {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![Type::Bool],
            output: Type::Int(32),
        },
        span: Span::ZERO,
    });
    let arg = Local::new(1);
    let mut builder = BodyBuilder::new(
        def_id,
        Span::ZERO,
        Type::Int(32),
        [LocalDecl::named(Type::Bool, "c", SI)],
    );
    let value = builder.new_local(LocalDecl::named(Type::Int(32), "x", SI));
    let then_block = builder.new_block();
    let else_block = builder.new_block();
    let join = builder.new_block();
    builder.storage_live(BasicBlock::new(0), SI, value);
    builder.terminate(
        BasicBlock::new(0),
        SI,
        TerminatorKind::SwitchInt {
            discr: Operand::Copy(arg.into()),
            targets: SwitchTargets::bool(then_block, else_block),
        },
    );
    builder.push_assign(
        then_block,
        SI,
        value.into(),
        Rvalue::Use(Operand::constant(Constant::int(1, Type::Int(32)))),
    );
    builder.goto(then_block, SI, join);
    builder.goto(else_block, SI, join);
    builder.push_assign(
        join,
        SI,
        Local::new(0).into(),
        Rvalue::Use(Operand::Copy(value.into())),
    );
    builder.terminate(join, SI, TerminatorKind::Return);
    program
        .set_body(builder.finish().expect("well-formed body"))
        .expect("declared function");
    assert!(matches!(
        analyze_program(&mut program, &TARGET)
            .expect_err("x is not initialized on the else edge")
            .0[0]
            .kind,
        AnalysisErrorKind::UninitializedLocal { .. }
    ));
}

#[test]
fn call_destination_is_initialized_only_on_normal_return() {
    let program = checked(
        "fn callee()->i32 { return 4; } fn caller()->i32 { let i32 x = callee(); return x; }",
    );
    let caller = program.body(DefId::new(1)).expect("caller body");
    assert!(caller.basic_blocks().iter().any(|block| {
        matches!(
            block.terminator.kind,
            TerminatorKind::Call {
                target: Some(_),
                ..
            }
        )
    }));
}

#[test]
fn liveness_reaches_a_fixed_point_through_a_loop() {
    let program = built("fn f(i32 n)->i32 { var i32 x = n; while x > 0 { x--; } return x; }");
    let body = program.body(DefId::new(0)).expect("body");
    let liveness = analyze_liveness(body);
    let header = BasicBlock::new(1);
    let x = Local::new(2);
    assert!(liveness.is_live_in(header, x));
    assert!(liveness.is_live_out(header, x));
}

#[test]
fn liveness_tracks_places_and_address_takes() {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![],
            output: Type::Int(32),
        },
        span: Span::ZERO,
    });
    let mut builder = BodyBuilder::new(def_id, Span::ZERO, Type::Int(32), []);
    let local = builder.new_local(LocalDecl::named(Type::Int(32), "x", SI));
    let pointer = builder.new_temp(
        Type::Pointer(Box::new(Type::Int(32)), Mutability::Not),
        Span::ZERO,
    );
    builder.storage_live(BasicBlock::new(0), SI, local);
    builder.push_assign(
        BasicBlock::new(0),
        SI,
        pointer.into(),
        Rvalue::AddressOf(IndirectionKind::Pointer, Mutability::Not, local.into()),
    );
    builder.push_assign(
        BasicBlock::new(0),
        SI,
        Local::new(0).into(),
        Rvalue::Use(Operand::constant(Constant::int(0, Type::Int(32)))),
    );
    builder.terminate(BasicBlock::new(0), SI, TerminatorKind::Return);
    program
        .set_body(builder.finish().expect("well-formed body"))
        .expect("declared function");
    let body = program.body(DefId::new(0)).expect("body");
    let liveness = analyze_liveness(body);
    let entry = BasicBlock::new(0);
    assert!(liveness.is_live_in(entry, local));
}

#[test]
fn wrapping_integer_operations_have_no_overflow_assert() {
    let mut program = checked("fn f(i32 a, i32 b)->i32 { return a + b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(!dump.contains("Overflow(Add)"), "{dump}");
    assert_eq!(
        program.body(DefId::new(0)).expect("body").phase(),
        MirPhase::Runtime
    );
}

#[test]
fn checked_add_has_explicit_overflow_guard() {
    let mut program = checked("fn f(i32 a, i32 b)->i32 { return a + b; }");
    normalize_runtime_checks(&mut program, &TARGET, checked_overflow())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(dump.contains("OverflowsAdd"), "{dump}");
    assert!(dump.contains("assert(!copy"), "{dump}");
}

#[test]
fn checked_negation_has_explicit_overflow_guard() {
    let mut program = checked("fn f(i32 a)->i32 { return -a; }");
    normalize_runtime_checks(&mut program, &TARGET, checked_overflow())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(dump.contains("OverflowsSub(const 0_i32"), "{dump}");
    assert!(dump.contains("attempt to subtract with overflow"), "{dump}");
}

#[test]
fn signed_division_checks_zero_and_minimum_overflow() {
    let mut program = checked("fn f(i32 a, i32 b)->i32 { return a / b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(dump.contains("attempt to divide by zero"), "{dump}");
    assert!(dump.contains("attempt to divide with overflow"), "{dump}");
    assert!(dump.contains("Div(copy"), "{dump}");
}

#[test]
fn unsigned_remainder_checks_zero_without_signed_overflow() {
    let mut program = checked("fn f(u32 a, u32 b)->u32 { return a % b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(
        dump.contains("attempt to calculate the remainder"),
        "{dump}"
    );
    assert!(!dump.contains("attempt to divide with overflow"), "{dump}");
}

#[test]
fn signed_remainder_checks_minimum_overflow() {
    let mut program = checked("fn f(i32 a, i32 b)->i32 { return a % b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(
        dump.contains("attempt to calculate remainder with overflow"),
        "{dump}"
    );
}

#[test]
fn shifts_check_negative_and_too_large_amounts_in_a_wide_type() {
    let mut program = checked("fn f(i32 a, i2 b)->i32 { return a << b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(dump.contains("attempt to shift out of range"), "{dump}");
    assert!(dump.contains("as u6 (IntToInt)"), "{dump}");
}

#[test]
fn float_division_does_not_get_integer_guards() {
    let mut program = checked("fn f(f32 a, f32 b)->f32 { return a / b; }");
    normalize_runtime_checks(&mut program, &TARGET, checked_overflow())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(!dump.contains("DivisionByZero"), "{dump}");
    assert!(!dump.contains("SignedDivisionOverflow"), "{dump}");
}

#[test]
fn runtime_assertions_split_blocks_and_verify() {
    let mut program = checked("fn f(i32 a, i32 b)->i32 { return a / b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization verifies");
    let body = program.body(DefId::new(0)).expect("body");
    assert!(body.basic_blocks().len() >= 3);
    assert!(body.basic_blocks().iter().any(|block| {
        matches!(
            block.terminator.kind,
            TerminatorKind::Assert {
                kind: AssertKind::DivisionByZero,
                ..
            }
        )
    }));
}

#[test]
fn failed_runtime_normalization_leaves_program_unchanged() {
    let mut program = checked("fn f(i32 value, usize amount)->i32 { return value << amount; }");
    let before = mir_program_to_string(&program);
    let error = normalize_runtime_checks(&mut program, &TargetSpec::new(0), wrapping())
        .expect_err("zero-width target cannot lower usize shift counts");
    assert!(error.to_string().contains("pointer width"));
    assert_eq!(mir_program_to_string(&program), before);
    assert!(
        program
            .bodies()
            .all(|body| body.phase() == MirPhase::Checked)
    );
}

#[test]
fn analysis_reports_are_atomic_across_functions() {
    let mut program = built("fn good()->i32 { return 1; } fn bad()->i32 { }");
    assert!(analyze_program(&mut program, &TARGET).is_err());
    assert!(program.bodies().all(|body| body.phase() == MirPhase::Built));
}

#[test]
fn live_sets_are_deterministic() {
    let program = built("fn f(i32 a)->i32 { return a; }");
    let liveness = analyze_liveness(program.body(DefId::new(0)).expect("body"));
    let expected: BTreeSet<_> = [Local::new(1)].into_iter().collect();
    assert_eq!(liveness.live_in[BasicBlock::new(0)], expected);
}

#[test]
fn zero_sized_division_always_traps() {
    let mut program = checked("fn f(i0 a, i0 b)->i0 { return a / b; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(dump.contains("= const true;"), "{dump}");
    assert!(dump.contains("attempt to divide by zero"), "{dump}");
    assert!(!dump.contains("attempt to divide with overflow"), "{dump}");
    assert!(!dump.contains("Div("), "{dump}");
}

#[test]
fn zero_sized_computation_is_replaced_by_its_result() {
    let mut program = checked(
        "fn f(u0 a, u0 b, i32 c)->bool { let u0 s = a + b; let i32 t = c << a; return a <= b; }",
    );
    normalize_runtime_checks(&mut program, &TARGET, checked_overflow())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    for operation in ["Add(", "Overflows", "Shl(", "Le(", " as "] {
        assert!(!dump.contains(operation), "{operation} remains in:\n{dump}");
    }
    assert!(dump.contains("_0 = const true;"), "{dump}");
}

#[test]
fn runtime_mir_rejects_zero_sized_computation() {
    let mut program = checked("fn f(u0 a, u0 b)->u0 { return a + b; }");
    program
        .advance_phase(MirPhase::Runtime)
        .expect("phase should advance");
    let errors = verify_program(&program, &TARGET).expect_err("verification should fail");
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.kind == VerifyErrorKind::ZeroSizedComputation),
        "{errors}"
    );
}

/// `fn f() -> i32` whose body stores `const 1` into `t.0` of an
/// uninitialized tuple `t`, then returns `t.1`.
fn element_store_program() -> (MirProgram, Local) {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![],
            output: Type::Int(32),
        },
        span: Span::ZERO,
    });
    let mut builder = BodyBuilder::new(def_id, Span::ZERO, Type::Int(32), []);
    let pair = Type::Tuple(vec![Type::Int(32), Type::Int(32)]);
    let t = builder.new_local(LocalDecl::named(pair, "t", SI));
    let start = BasicBlock::new(0);
    builder.storage_live(start, SI, t);
    builder.push_assign(
        start,
        SI,
        xenonc::middle::mir::Place::from(t).field(0),
        Rvalue::Use(Operand::constant(Constant::int(1, Type::Int(32)))),
    );
    builder.push_assign(
        start,
        SI,
        Local::new(0).into(),
        Rvalue::Use(Operand::Copy(xenonc::middle::mir::Place::from(t).field(1))),
    );
    builder.terminate(start, SI, TerminatorKind::Return);
    program
        .set_body(builder.finish().expect("well-formed body"))
        .expect("declared function");
    (program, t)
}

#[test]
fn element_store_does_not_initialize_a_tuple() {
    let (mut program, _) = element_store_program();
    let errors = analyze_program(&mut program, &TARGET).expect_err("t has no value");
    assert!(matches!(
        errors.0[0].kind,
        AnalysisErrorKind::UninitializedLocal { ref name, .. } if name == "t"
    ));
}

#[test]
fn element_store_is_a_use_for_liveness() {
    let (program, t) = element_store_program();
    let body = program.body(DefId::new(0)).expect("body");
    // The store keeps the other element, so `t` is live into the block.
    assert!(analyze_liveness(body).is_live_in(BasicBlock::new(0), t));
}

#[test]
fn tuple_programs_pass_flow_analysis() {
    checked(
        "fn g()->(i32, bool) { return 1, true; }\n\
         fn f()->i32 { var i32 a, bool b = g(); var (i32, bool) t = g(); \
         t.0 = a; a, t.1 = t.0, b; return a if t == (1, true) else 0; }",
    );
}

/// Comparing `()` values reads no element, so the operands are read whole:
/// an unassigned `()` result must still be reported.
#[test]
fn comparing_an_unassigned_unit_result_is_an_error() {
    for src in [
        "fn f()->() r { let bool same = r == (); return (); }",
        "fn f()->((), ()) r { let bool same = r == ((), ()); return ((), ()); }",
    ] {
        assert!(
            matches!(
                error(src),
                AnalysisErrorKind::UnassignedNamedResult { ref name, .. } if name == "r"
            ),
            "{src}"
        );
    }
    checked("fn f()->() r { r = (); let bool same = r == (); return; }");
}

/// A pattern of only `_` still reads the variable it destructures, once.
#[test]
fn discarding_every_element_of_an_unassigned_result_is_an_error() {
    for src in [
        "fn f()->(i32, i32) r { let _, _ = r; return 1, 2; }",
        "fn f()->((i32, i32), i32) r { let (_, _), _ = r; return (1, 2), 3; }",
    ] {
        let mut program = built(src);
        let errors = analyze_program(&mut program, &TARGET).expect_err(src).0;
        assert_eq!(errors.len(), 1, "{src}: {errors:?}");
        assert!(
            matches!(
                errors[0].kind,
                AnalysisErrorKind::UnassignedNamedResult { ref name, .. } if name == "r"
            ),
            "{src}"
        );
    }
    checked("fn f()->(i32, i32) r { r = (1, 2); let _, _ = r; return; }");
}

/// Whether `from as to` gets a lossy-cast guard on `target`, whatever the
/// overflow mode.
fn cast_is_guarded(from: &str, to: &str, target: &TargetSpec) -> bool {
    let mut program = checked(&format!("fn f({from} a)->{to} {{ return a as {to}; }}"));
    normalize_runtime_checks(&mut program, target, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    let guarded = dump.contains("CastLoses(");
    assert_eq!(
        guarded,
        dump.contains(AssertKind::LossyCast.description()),
        "{dump}"
    );
    guarded
}

#[test]
fn casts_that_may_lose_information_are_guarded() {
    for (from, to) in [
        ("i32", "u8"),
        ("u8", "i8"),
        ("i8", "u64"),
        ("isize", "i32"),
        ("i32", "u0"),
        ("i32", "f32"),
        ("u64", "f64"),
        ("u16", "f16"),
        ("f32", "i64"),
        ("f64", "f32"),
        ("f16", "bf16"),
        ("bf16", "f16"),
    ] {
        assert!(cast_is_guarded(from, to, &TARGET), "{from} as {to}");
    }
}

#[test]
fn lossless_casts_have_no_guard() {
    for (from, to) in [
        ("u8", "i32"),
        ("i8", "i64"),
        ("u32", "usize"),
        ("u63", "isize"),
        ("u0", "i8"),
        ("i32", "f64"),
        ("u24", "f32"),
        ("i25", "f32"),
        ("u8", "f16"),
        ("f16", "f32"),
        ("bf16", "f64"),
        ("f64", "f128"),
        ("*u8", "*u64"),
        ("*u8", "usize"),
        ("usize", "*u8"),
    ] {
        assert!(!cast_is_guarded(from, to, &TARGET), "{from} as {to}");
    }
}

/// Losslessness uses the actual width of `usize` and `isize`.
#[test]
fn pointer_sized_casts_depend_on_the_target() {
    let narrow = TargetSpec::new(16);
    assert!(cast_is_guarded("u32", "usize", &narrow));
    assert!(!cast_is_guarded("u32", "usize", &TARGET));
    assert!(!cast_is_guarded("usize", "u32", &narrow));
    assert!(cast_is_guarded("usize", "u32", &TARGET));
}

// ── Structs ───────────────────────────────────────────────────────────────────

const POINT: &str = "struct Point { i32 x; i32 y; }\n";

#[test]
fn named_struct_result_needs_whole_assignment() {
    // Writing one field keeps the other, which must already hold a value.
    let kind = error(&format!(
        "{POINT}fn f() -> Point p {{ p.x = 1; p.y = 2; return; }}"
    ));
    assert!(kind.to_string().contains("`p`"), "{kind:?}");
    checked(&format!(
        "{POINT}fn f() -> Point p {{ p = Point(x = 1, y = 2); p.x = 3; return; }}"
    ));
}

const COUNTER: &str = "struct Counter { i32 n; }\n\
    impl Counter { fn bump(&mut self) { self.n += 1; } fn get(self) -> i32 { return self.n; } }\n";

#[test]
fn reference_receiver_on_uninitialized_local_is_an_error() {
    // `c.bump()` passes `@c`: the method reads what it is given.
    let kind = error(&format!(
        "{COUNTER}fn f() -> Counter c {{ c.bump(); c = Counter(n = 0); return; }}"
    ));
    // `c` is assigned before the `return`, so only the call can be at fault.
    assert!(kind.to_string().contains("`c`"), "{kind:?}");
    let kind = error(&format!(
        "{COUNTER}fn take(&i32 r) {{}}\nfn f() -> i32 x {{ take(@x); x = 1; return; }}"
    ));
    assert!(kind.to_string().contains("`x`"), "{kind:?}");
    checked(&format!(
        "{COUNTER}fn f() -> Counter c {{ c = Counter(n = 0); c.bump(); return; }}"
    ));
}

#[test]
fn pointer_to_uninitialized_local_still_allowed() {
    // A `*T` is how a function fills in a variable of its caller.
    checked(
        "fn init(*mut i32 p) { *p = 1; }\n\
         fn f() -> i32 x { init(@x); x = 2; return; }",
    );
}

#[test]
fn property_must_return_on_every_path() {
    let kind =
        error("struct A { i32 x; }\nimpl A { i32 big { if self.x > 9 { return self.x; } } }");
    assert!(matches!(kind, AnalysisErrorKind::MissingReturn), "{kind:?}");
    // A property reads through `&self`, so its value must be initialized.
    let kind = error(
        "struct A { i32 x; }\nimpl A { i32 twice { return self.x * 2; } }\n\
         fn f() -> A a { let i32 t = a.twice; a = A(x = t); return; }",
    );
    assert!(kind.to_string().contains("`a`"), "{kind:?}");
}

#[test]
fn power_expands_into_guarded_multiplications() {
    let mut program = checked("fn f(i32 b, u8 e)->i32 { return b ** e; }");
    normalize_runtime_checks(&mut program, &TARGET, checked_overflow())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(!dump.contains("Pow("), "{dump}");
    assert!(dump.contains("OverflowsMul"), "{dump}");
    assert!(
        dump.contains("attempt to compute power with overflow"),
        "{dump}"
    );
    // A `u8` exponent is shifted as is; narrower ones are widened first.
    assert!(dump.contains("Shr("), "{dump}");
}

#[test]
fn wrapping_power_has_no_overflow_assert() {
    let mut program = checked("fn f(i32 b, u1 e)->i32 { return b ** e; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(!dump.contains("Pow("), "{dump}");
    assert!(!dump.contains("Overflows"), "{dump}");
}

#[test]
fn zero_sized_power_normalizes() {
    let mut program = checked("fn f(u0 b, u32 e)->u0 { return b ** e; }");
    normalize_runtime_checks(&mut program, &TARGET, checked_overflow())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(!dump.contains("Pow("), "{dump}");
}

/// `i1` cannot hold `1`, the usual starting value of a power.
#[test]
fn narrow_powers_normalize_in_both_modes() {
    for src in [
        "fn f(i1 b, u32 e)->i1 { return b ** e; }",
        "fn f(u0 b, u32 e)->u0 { return b ** e; }",
        "fn f(i0 b, u1 e)->i0 { return b ** e; }",
    ] {
        for policy in [checked_overflow(), wrapping()] {
            let mut program = checked(src);
            normalize_runtime_checks(&mut program, &TARGET, policy)
                .unwrap_or_else(|error| panic!("{src}: {error}"));
        }
    }
}

/// In wrapping mode, `0 ** 0` in `u0` is `1` truncated to `0`, not a trap.
#[test]
fn wrapping_zero_sized_power_does_not_trap() {
    let mut program = checked("fn f(u0 b, u32 e)->u0 { return b ** e; }");
    normalize_runtime_checks(&mut program, &TARGET, wrapping())
        .expect("runtime normalization should work");
    let dump = mir_program_to_string(&program);
    assert!(!dump.contains("assert("), "{dump}");
}

// ── Deferred declarations ─────────────────────────────────────────────────────

const ASSIGNED_TWICE: &str = "`x` is `let` and may already have a value here; declare it with `var` to assign it more than once";

#[test]
fn deferred_let_is_assigned_exactly_once() {
    for src in [
        "fn f()->i32 { let i32 x; x = 1; return x; }",
        "fn f(bool c)->i32 { let i32 x; if c { x = 1; } else { x = 2; } return x; }",
        "fn g()->i32 { return 1; } fn f()->i32 { let i32 x; x = g(); return x; }",
        // Each target of a parallel assignment counts once.
        "fn f()->i32 { let i32 x, y; x, y = 1, 2; return x + y; }",
        // A declaration inside a loop is a new variable each time.
        "fn f()->i32 { var i32 s = 0; while s < 3 { let i32 x; x = 1; s += x; } return s; }",
        // A `var` may be assigned again.
        "fn f()->i32 { var i32 x; x = 1; x = 2; return x; }",
    ] {
        checked(src);
    }
}

#[test]
fn deferred_let_assigned_twice_is_an_error() {
    for src in [
        "fn f()->i32 { let i32 x; x = 1; x = 2; return x; }",
        "fn f(bool c)->i32 { let i32 x; if c { x = 1; } x = 2; return x; }",
        "fn f()->i32 { var i32 s = 0; let i32 x; while s < 3 { x = 1; s += 1; } return s; }",
        "fn g()->i32 { return 1; } fn f()->i32 { let i32 x; x = 1; x = g(); return x; }",
        "fn f()->i32 { let i32 x, y; x = 1; x, y = 2, 3; return x + y; }",
    ] {
        assert_eq!(error(src).to_string(), ASSIGNED_TWICE, "{src}");
    }
}

#[test]
fn deferred_let_must_be_assigned_before_use() {
    assert_eq!(
        error("fn f(bool c)->i32 { let i32 x; if c { x = 1; } return x; }").to_string(),
        "local `x` may be used before it is initialized"
    );
    assert_eq!(
        error("fn f()->i32 { var i32 x; return x; }").to_string(),
        "local `x` may be used before it is initialized"
    );
}

// ── Escape check ──────────────────────────────────────────────────────────────

const VIEWS: &str = "struct P { i32 x; }\n\
    impl P {\n\
        fn unit() -> P { return P(x = 1); }\n\
        fn get(&self) -> &i32 { return @self.x; }\n\
    }\n\
    struct V { &i32 r; }\n\
    struct W { V v; }\n\
    struct C { &i32 cur; }\n";

#[test]
fn references_into_parameters_may_be_returned() {
    for src in [
        "fn id(&i32 r) -> &i32 { return r; }",
        "fn first(&[2]i32 a) -> &i32 { return @a[1]; }",
        "fn fx(&P p) -> &i32 { return @p.x; }",
        "fn fx(&mut P p) -> &i32 { return @p.x; }",
        // A view passed by value carries references from the caller.
        "fn pass(V v) -> &i32 { return v.r; }",
        "fn wrap(&i32 r) -> W { return W(v = V(r = r)); }",
        // A view may be passed down.
        "fn read(V v) -> i32 { return v.r; }\n\
         fn f() -> i32 { let i32 x = 1; return read(V(r = @x)); }",
        "fn f() -> i32 { let i32 x = 1; let V v = V(r = @x); return v.r; }",
        // Stores through a parameter of references that come from parameters.
        "fn set(&mut C c, &i32 r) { c.cur = r; }",
        // Raw pointers are not tracked.
        "fn f() -> *i32 { let i32 x = 1; return @x; }",
        // Named results holding references into parameters.
        "fn pick(bool c, &i32 a, &i32 b) -> &i32 r { r = a; if c { r = b; } return; }",
        "fn wrap(&i32 a) -> V v, i32 n { v = V(r = a); n = 1; return; }",
        // A call may store references that come from parameters.
        "fn set(&mut C c, &i32 r) { c.cur = r; }\n\
         fn f(&mut C c, &i32 p) { set(c, p); }",
        // A value without references carries none of its base's.
        "fn pick(i32 n, &i32 p) -> &i32 { return p; }\n\
         fn f(&i32 p) -> &i32 { let i32 x = 1; let &i32 r = @x; return pick(r, p); }",
        "struct S { &i32 r; i32 n; }\n\
         fn f(&i32 p) -> S { let i32 x = 1; let S s = S(r = @x, n = 2); return S(r = p, n = s.n); }",
        // What a view parameter holds is read through the loop's reference
        // to it, not taken from where that reference points.
        "fn f(([1]&i32,) t) -> &i32 { for &i32 x in t.0 { return x; } return t.0[0]; }",
    ] {
        checked(&format!("{VIEWS}{src}"));
    }
}

#[test]
fn references_to_function_storage_may_not_be_returned() {
    let local = "cannot return a reference to `x`: it is a local variable and ends with the \
                 function; return its value instead";
    for (src, message) in [
        ("fn f() -> &i32 { let i32 x = 1; return @x; }", local),
        (
            "fn f() -> &i32 { let i32 x = 1; let &i32 r = @x; return r; }",
            local,
        ),
        (
            "fn id(&i32 r) -> &i32 { return r; }\n\
             fn f() -> &i32 { let i32 x = 1; return id(@x); }",
            local,
        ),
        ("fn f() -> V { let i32 x = 1; return V(r = @x); }", local),
        (
            "fn f() -> W { let i32 x = 1; return W(v = V(r = @x)); }",
            local,
        ),
        (
            "fn f() -> (&i32, i32) { let i32 x = 1; return (@x, 2); }",
            local,
        ),
        ("fn f() -> [1]&i32 { let i32 x = 1; return [@x]; }", local),
        (
            "fn f(&i32 r) -> [2]&i32 { var [2]&i32 a = [r, r]; let i32 x = 1; \
             a[0, 1] = @x; return a; }",
            local,
        ),
        (
            "fn set(&mut C c, &i32 r) { c.cur = r; }\n\
             fn f(&i32 p) -> C { let i32 x = 1; var C c = C(cur = p); set(@c, @x); return c; }",
            local,
        ),
        // A store through a local reference reaches the local it points to.
        (
            "fn f(&i32 p) -> C { let i32 x = 2; var C s = C(cur = p); \
             let &mut C r = @s; r.cur = @x; return s; }",
            local,
        ),
        (
            "fn f(i32 p) -> &i32 { return @p; }",
            "cannot return a reference to parameter `p`: it is passed by value and ends \
             with the function; take the parameter by reference",
        ),
        (
            "impl P { fn own(self) -> &i32 { return @self.x; } }",
            "cannot return a reference to parameter `self`: it is passed by value and ends \
             with the function; take the parameter by reference",
        ),
        (
            "fn f() -> &i32 { return P.unit().get(); }",
            "cannot return a reference to a temporary value: it ends with the function",
        ),
        // Through a named result, by a bare `return;` or by value.
        ("fn f() -> &i32 r { let i32 x = 1; r = @x; return; }", local),
        (
            "fn f() -> &i32 r { let i32 x = 1; r = @x; return r; }",
            local,
        ),
        (
            "fn f(i32 p) -> V v { v = V(r = @p); return; }",
            "cannot return a reference to parameter `p`: it is passed by value and ends \
             with the function; take the parameter by reference",
        ),
    ] {
        assert_eq!(
            error(&format!("{VIEWS}{src}")).to_string(),
            message,
            "{src}"
        );
    }
}

#[test]
fn references_to_function_storage_may_not_be_stored_through_parameters() {
    for (src, message) in [
        (
            "fn f(&mut C c) { let i32 x = 1; c.cur = @x; }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        (
            "fn f(&mut C c) { let &mut C d = c; let i32 x = 1; d.cur = @x; }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        (
            "fn f(&mut C c, i32 p) { c.cur = @p; }",
            "cannot store a reference to parameter `p` through parameter `c`: `p` is passed \
             by value and ends with the function; take the parameter by reference",
        ),
        // A callee may store one argument through another.
        (
            "fn set(&mut C c, &i32 r) { c.cur = r; }\n\
             fn f(&mut C c) { let i32 x = 1; set(c, @x); }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        // Every level of references is followed to the memory written.
        (
            "fn f(&mut C c) { let i32 x = 1; var &mut C r = c; let &mut &mut C rr = @r; \
             rr.cur = @x; }",
            "cannot store a reference to `x` through parameter `c`: `x` is a local variable \
             and ends with the function",
        ),
        // Assigning several elements at once is tracked like one at a time.
        (
            "fn f(&mut [2]&i32 a) { let i32 x = 1; a[0, 1] = @x; }",
            "cannot store a reference to `x` through parameter `a`: `x` is a local variable \
             and ends with the function",
        ),
        (
            "fn f(&mut C c) { c.cur = P.unit().get(); }",
            "cannot store a reference to a temporary value through parameter `c`: it ends \
             with the function",
        ),
    ] {
        assert_eq!(
            error(&format!("{VIEWS}{src}")).to_string(),
            message,
            "{src}"
        );
    }
}
