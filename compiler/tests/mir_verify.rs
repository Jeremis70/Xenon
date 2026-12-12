//! Tests for the MIR verifier: one valid body, then one test per invariant.

use num_bigint::BigInt;
use std::sync::Arc;
use xenonc::index::Idx;
use xenonc::middle::ids::DefId;
use xenonc::middle::mir::typing::TypingError;
use xenonc::middle::mir::*;
use xenonc::middle::target::TargetSpec;
use xenonc::source::Span;
use xenonc::types::{FieldDef, Mutability, StructDef, StructId, StructTable, StructTy, Type};

const SI: SourceInfo = SourceInfo::outermost(Span::ZERO);

#[test]
fn array_projections_and_aggregates_enforce_mir_types() {
    let array = Type::Array(Box::new(Type::Int(32)), 2);
    let errors = verify_with(
        TargetSpec::new(64),
        vec![array.clone(), Type::Bool],
        Type::Int(32),
        |b| {
            b.push_assign(
                START_BLOCK,
                SI,
                RETURN_PLACE.into(),
                Rvalue::Use(copy(Place::from(Local::new(1)).index(Local::new(2)))),
            );
            b.terminate(START_BLOCK, SI, TerminatorKind::Return);
        },
    );
    assert!(
        errors.iter().any(|error| matches!(
            error,
            VerifyErrorKind::Typing(TypingError::InvalidIndex(Type::Bool))
        )),
        "{errors:?}"
    );
    let errors = verify_with(TargetSpec::new(64), vec![array], Type::Int(32), |b| {
        b.push_assign(
            START_BLOCK,
            SI,
            RETURN_PLACE.into(),
            Rvalue::Use(copy(Place::from(Local::new(1)).constant_index(2))),
        );
        b.terminate(START_BLOCK, SI, TerminatorKind::Return);
    });
    assert!(
        errors.iter().any(|error| matches!(
            error,
            VerifyErrorKind::Typing(TypingError::InvalidField { index: 2, .. })
        )),
        "{errors:?}"
    );
    let errors = verify_stmts(|b| {
        let temp = b.new_temp(Type::Array(Box::new(Type::Bool), 2), Span::ZERO);
        b.push_assign(
            START_BLOCK,
            SI,
            temp.into(),
            Rvalue::Aggregate(
                AggregateKind::Array(Box::new(Type::Bool), 2),
                vec![Operand::constant(Constant::bool(true))],
            ),
        );
    });
    assert!(
        errors.iter().any(|error| matches!(
            error,
            VerifyErrorKind::Typing(TypingError::InvalidAggregate(Type::Array(..)))
        )),
        "{errors:?}"
    );
}

fn int(value: i64, ty: Type) -> Operand {
    Operand::constant(Constant::int(value, ty))
}

fn copy(place: impl Into<Place>) -> Operand {
    Operand::Copy(place.into())
}

fn ptr(ty: Type) -> Type {
    Type::Pointer(Box::new(ty), Mutability::Not)
}

/// Declares `callee(i32) -> bool` (as `fn0`) and a function `f` with the
/// given signature, builds `f`'s body with `build`, and returns the kinds of
/// verification errors found on `target`.
fn verify_with(
    target: TargetSpec,
    inputs: Vec<Type>,
    output: Type,
    build: impl FnOnce(&mut BodyBuilder),
) -> Vec<VerifyErrorKind> {
    verify_with_structs(StructTable::default(), target, inputs, output, build)
}

/// [`verify_with`], in a program that defines `structs`.
fn verify_with_structs(
    structs: StructTable,
    target: TargetSpec,
    inputs: Vec<Type>,
    output: Type,
    build: impl FnOnce(&mut BodyBuilder),
) -> Vec<VerifyErrorKind> {
    let mut program = MirProgram::new();
    program.set_structs(Arc::new(structs));
    program.declare(FnDecl {
        name: "callee".to_owned(),
        sig: FnSig {
            inputs: vec![Type::Int(32)],
            output: Type::Bool,
        },
        span: Span::ZERO,
    });
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: inputs.clone(),
            output: output.clone(),
        },
        span: Span::ZERO,
    });
    let args = inputs.into_iter().map(|ty| LocalDecl::temp(ty, Span::ZERO));
    let mut builder = BodyBuilder::new(def_id, Span::ZERO, output, args);
    build(&mut builder);
    let body = match builder.finish() {
        Ok(body) => body,
        Err(error) => panic!("test body is malformed: {error}"),
    };
    if let Err(error) = program.set_body(body) {
        panic!("test body could not be attached: {error}");
    }
    match verify_program(&program, &target) {
        Ok(()) => Vec::new(),
        Err(VerifyErrors(errors)) => errors.into_iter().map(|error| error.kind).collect(),
    }
}

/// Builds `fn f() -> bool` whose start block runs `build` then returns.
fn verify_stmts(build: impl FnOnce(&mut BodyBuilder)) -> Vec<VerifyErrorKind> {
    verify_with(TargetSpec::new(64), vec![], Type::Bool, |b| {
        build(b);
        if !b.is_terminated(START_BLOCK) {
            b.terminate(START_BLOCK, SI, TerminatorKind::Return);
        }
    })
}

fn assign(b: &mut BodyBuilder, place: impl Into<Place>, rvalue: Rvalue) {
    b.push_assign(START_BLOCK, SI, place.into(), rvalue);
}

#[test]
fn well_formed_body_has_no_errors() {
    let errors = verify_with(
        TargetSpec::new(64),
        vec![Type::Int(32), ptr(Type::USize)],
        Type::Bool,
        |b| {
            let (x, p) = (Local::new(1), Local::new(2));
            let n = b.new_temp(Type::USize, Span::ZERO);
            let ok = b.new_temp(Type::Bool, Span::ZERO);
            let next = b.new_block();
            b.storage_live(START_BLOCK, SI, n);
            assign(b, n, Rvalue::Cast(CastKind::IntToInt, copy(x), Type::USize));
            assign(b, Place::from(p).deref(), Rvalue::Use(copy(n)));
            let shifted = b.new_temp(Type::Int(32), Span::ZERO);
            assign(
                b,
                shifted,
                Rvalue::BinaryOp(
                    BinOp::Shl,
                    Box::new((int(1, Type::Int(32)), int(3, Type::UInt(8)))),
                ),
            );
            assign(
                b,
                ok,
                Rvalue::BinaryOp(BinOp::Lt, Box::new((copy(x), int(-5, Type::Int(32))))),
            );
            b.terminate(
                START_BLOCK,
                SI,
                TerminatorKind::Call {
                    func: DefId::new(0),
                    args: vec![copy(x)],
                    destination: RETURN_PLACE.into(),
                    target: Some(next),
                },
            );
            b.storage_dead(next, SI, n);
            b.terminate(
                next,
                SI,
                TerminatorKind::SwitchInt {
                    discr: copy(x),
                    targets: SwitchTargets::new(
                        [(BigInt::from(-1), next), (BigInt::from(7), next)],
                        next,
                    ),
                },
            );
        },
    );
    assert_eq!(errors, vec![]);
}

#[test]
fn signature_mismatch() {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![Type::Int(8)],
            output: Type::Bool,
        },
        span: Span::ZERO,
    });
    let args = [Type::Int(16), Type::Bool].map(|ty| LocalDecl::temp(ty, Span::ZERO));
    let mut b = BodyBuilder::new(def_id, Span::ZERO, Type::Int(32), args);
    b.terminate(START_BLOCK, SI, TerminatorKind::Return);
    let set = b
        .finish()
        .map_err(|e| e.to_string())
        .and_then(|body| program.set_body(body).map_err(|e| e.to_string()));
    assert_eq!(set, Ok(()));

    let errors = match verify_program(&program, &TargetSpec::host()) {
        Err(VerifyErrors(errors)) => errors,
        Ok(()) => panic!("expected verification errors"),
    };
    let kinds: Vec<_> = errors.iter().map(|e| e.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            VerifyErrorKind::ReturnTypeMismatch {
                expected: Type::Bool,
                found: Type::Int(32),
            },
            VerifyErrorKind::ArgCountMismatch {
                expected: 1,
                found: 2,
            },
            VerifyErrorKind::ArgTypeMismatch {
                local: Local::new(1),
                expected: Type::Int(8),
                found: Type::Int(16),
            },
        ]
    );
    assert_eq!(errors[0].function, "f");
    assert_eq!(errors[0].site, verify::ErrorSite::Body);
}

#[test]
fn assign_type_mismatch() {
    let errors = verify_stmts(|b| {
        assign(b, RETURN_PLACE, Rvalue::Use(int(1, Type::Int(32))));
    });
    assert_eq!(
        errors,
        vec![VerifyErrorKind::AssignTypeMismatch {
            place: Type::Bool,
            rvalue: Type::Int(32),
        }]
    );
}

#[test]
fn unknown_local_is_reported_once() {
    let errors = verify_stmts(|b| {
        assign(b, RETURN_PLACE, Rvalue::Use(copy(Local::new(9))));
    });
    assert_eq!(errors, vec![VerifyErrorKind::UnknownLocal(Local::new(9))]);
}

#[test]
fn deref_of_non_pointer() {
    let errors = verify_stmts(|b| {
        let place = Place::from(RETURN_PLACE).deref();
        assign(b, place, Rvalue::Use(int(1, Type::Int(32))));
    });
    assert_eq!(
        errors,
        vec![VerifyErrorKind::Typing(TypingError::DerefOfNonPointer(
            Type::Bool
        ))]
    );
}

#[test]
fn ill_typed_rvalues() {
    let errors = verify_stmts(|b| {
        let t = b.new_temp(Type::Int(32), Span::ZERO);
        let operands = Box::new((int(1, Type::Int(32)), int(1, Type::Int(64))));
        assign(b, t, Rvalue::BinaryOp(BinOp::Add, operands));
        let operands = Box::new((copy(t), copy(t)));
        assign(b, RETURN_PLACE, Rvalue::Overflows(BinOp::Div, operands));
        assign(b, t, Rvalue::UnaryOp(UnOp::Neg, copy(RETURN_PLACE)));
        assign(
            b,
            t,
            Rvalue::Cast(CastKind::FloatToInt, copy(t), Type::Int(32)),
        );
    });
    assert_eq!(
        errors,
        vec![
            VerifyErrorKind::Typing(TypingError::OperandMismatch {
                op: BinOp::Add,
                lhs: Type::Int(32),
                rhs: Type::Int(64),
            }),
            VerifyErrorKind::Typing(TypingError::UncheckableOverflowOp(BinOp::Div)),
            VerifyErrorKind::Typing(TypingError::InvalidUnaryOperand {
                op: UnOp::Neg,
                ty: Type::Bool,
            }),
            VerifyErrorKind::Typing(TypingError::InvalidCast {
                kind: CastKind::FloatToInt,
                from: Type::Int(32),
                to: Type::Int(32),
            }),
        ]
    );
}

#[test]
fn storage_markers_on_return_place_and_arguments() {
    let errors = verify_with(TargetSpec::new(64), vec![Type::Bool], Type::Bool, |b| {
        b.storage_live(START_BLOCK, SI, RETURN_PLACE);
        b.storage_dead(START_BLOCK, SI, Local::new(1));
        b.terminate(START_BLOCK, SI, TerminatorKind::Return);
    });
    assert_eq!(
        errors,
        vec![
            VerifyErrorKind::StorageMarkerOnFixedLocal(RETURN_PLACE),
            VerifyErrorKind::StorageMarkerOnFixedLocal(Local::new(1)),
        ]
    );
}

#[test]
fn jump_to_unknown_block() {
    let errors = verify_stmts(|b| b.goto(START_BLOCK, SI, BasicBlock::new(7)));
    assert_eq!(
        errors,
        vec![VerifyErrorKind::UnknownBlock(BasicBlock::new(7))]
    );
}

#[test]
fn invalid_switches() {
    let switch = |discr: Operand, values: Vec<i64>| {
        verify_stmts(move |b| {
            let targets = values.into_iter().map(|v| (BigInt::from(v), START_BLOCK));
            b.terminate(
                START_BLOCK,
                SI,
                TerminatorKind::SwitchInt {
                    discr,
                    targets: SwitchTargets::new(targets, START_BLOCK),
                },
            );
        })
    };

    let float = Operand::constant(Constant::float(1.0, Type::Float32));
    assert_eq!(
        switch(float, vec![]),
        vec![VerifyErrorKind::InvalidSwitchDiscr(Type::Float32)]
    );
    assert_eq!(
        switch(int(0, Type::UInt(8)), vec![256, 3, 3]),
        vec![
            VerifyErrorKind::SwitchValueOutOfRange {
                value: BigInt::from(256),
                ty: Type::UInt(8),
            },
            VerifyErrorKind::DuplicateSwitchValue(BigInt::from(3)),
        ]
    );
    assert_eq!(
        switch(Operand::constant(Constant::bool(true)), vec![2]),
        vec![VerifyErrorKind::SwitchValueOutOfRange {
            value: BigInt::from(2),
            ty: Type::Bool,
        }]
    );
}

#[test]
fn assert_condition_must_be_bool() {
    let errors = verify_stmts(|b| {
        let next = b.new_block();
        b.terminate(
            START_BLOCK,
            SI,
            TerminatorKind::Assert {
                cond: int(1, Type::Int(32)),
                expected: true,
                kind: AssertKind::DivisionByZero,
                target: next,
            },
        );
        b.terminate(next, SI, TerminatorKind::Return);
    });
    assert_eq!(
        errors,
        vec![VerifyErrorKind::NonBoolAssertCond(Type::Int(32))]
    );
}

#[test]
fn calls_must_match_callee_signature() {
    let call = |func: DefId, args: Vec<Operand>, destination: Place| {
        verify_stmts(move |b| {
            b.terminate(
                START_BLOCK,
                SI,
                TerminatorKind::Call {
                    func,
                    args,
                    destination,
                    target: None,
                },
            );
        })
    };
    let callee = DefId::new(0);

    assert_eq!(
        call(DefId::new(9), vec![], RETURN_PLACE.into()),
        vec![VerifyErrorKind::UnknownCallee(DefId::new(9))]
    );
    assert_eq!(
        call(callee, vec![], RETURN_PLACE.into()),
        vec![VerifyErrorKind::CallArgCountMismatch {
            callee: "callee".to_owned(),
            expected: 1,
            found: 0,
        }]
    );
    assert_eq!(
        call(callee, vec![int(1, Type::Int(8))], RETURN_PLACE.into()),
        vec![VerifyErrorKind::CallArgTypeMismatch {
            callee: "callee".to_owned(),
            index: 0,
            expected: Type::Int(32),
            found: Type::Int(8),
        }]
    );

    let errors = verify_stmts(|b| {
        let dest = b.new_temp(Type::Int(32), Span::ZERO);
        b.terminate(
            START_BLOCK,
            SI,
            TerminatorKind::Call {
                func: callee,
                args: vec![int(1, Type::Int(32))],
                destination: dest.into(),
                target: None,
            },
        );
    });
    assert_eq!(
        errors,
        vec![VerifyErrorKind::CallDestinationMismatch {
            callee: "callee".to_owned(),
            expected: Type::Bool,
            found: Type::Int(32),
        }]
    );
}

#[test]
fn constants_must_fit_their_type() {
    let check = |target: TargetSpec, constant: Constant| {
        verify_with(target, vec![], Type::Bool, move |b| {
            let t = b.new_temp(constant.ty.clone(), Span::ZERO);
            b.push_assign(
                START_BLOCK,
                SI,
                t.into(),
                Rvalue::Use(Operand::constant(constant)),
            );
            b.terminate(START_BLOCK, SI, TerminatorKind::Return);
        })
    };
    let wide = TargetSpec::new(64);
    let narrow = TargetSpec::new(16);

    assert_eq!(
        check(wide, Constant::int(256, Type::UInt(8))),
        vec![VerifyErrorKind::ConstantOutOfRange {
            value: BigInt::from(256),
            ty: Type::UInt(8),
        }]
    );
    assert_eq!(
        check(wide, Constant::int(-129, Type::Int(8))),
        vec![VerifyErrorKind::ConstantOutOfRange {
            value: BigInt::from(-129),
            ty: Type::Int(8),
        }]
    );
    // `usize` and addresses depend on the target pointer width.
    assert_eq!(check(wide, Constant::int(70_000, Type::USize)), vec![]);
    assert_eq!(
        check(narrow, Constant::int(70_000, Type::USize)),
        vec![VerifyErrorKind::ConstantOutOfRange {
            value: BigInt::from(70_000),
            ty: Type::USize,
        }]
    );
    let ptr_ty = ptr(Type::UInt(8));
    assert_eq!(
        check(wide, Constant::address(0x1_0000, ptr_ty.clone())),
        vec![]
    );
    assert_eq!(
        check(narrow, Constant::address(0x1_0000, ptr_ty.clone())),
        vec![VerifyErrorKind::ConstantOutOfRange {
            value: BigInt::from(0x1_0000),
            ty: ptr_ty,
        }]
    );
    assert_eq!(
        check(wide, Constant::int(1, Type::Float32)),
        vec![VerifyErrorKind::ConstantKindMismatch(Type::Float32)]
    );
    assert_eq!(
        check(
            wide,
            Constant {
                ty: Type::Int(8),
                value: ConstValue::Bool(true),
            }
        ),
        vec![VerifyErrorKind::ConstantKindMismatch(Type::Int(8))]
    );
}

#[test]
fn end_of_body_is_only_valid_while_built() {
    let mut program = MirProgram::new();
    let def_id = program.declare(FnDecl {
        name: "f".to_owned(),
        sig: FnSig {
            inputs: vec![],
            output: Type::Bool,
        },
        span: Span::ZERO,
    });
    let mut b = BodyBuilder::new(def_id, Span::ZERO, Type::Bool, []);
    b.terminate(START_BLOCK, SI, TerminatorKind::EndOfBody);
    let attached = b
        .finish()
        .map_err(|e| e.to_string())
        .and_then(|body| program.set_body(body).map_err(|e| e.to_string()));
    assert_eq!(attached, Ok(()));
    let target = TargetSpec::host();
    assert_eq!(verify_program(&program, &target), Ok(()));

    let body = program.body_mut(def_id);
    let advanced = body.map(|body| body.advance_phase(MirPhase::Checked));
    assert_eq!(advanced, Some(Ok(())));
    let errors = match verify_program(&program, &target) {
        Err(VerifyErrors(errors)) => errors,
        Ok(()) => panic!("expected verification errors"),
    };
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].kind,
        VerifyErrorKind::InvalidInPhase {
            terminator: "end_of_body",
            phase: MirPhase::Checked,
        }
    );
    assert_eq!(
        errors[0].to_string(),
        "invalid MIR in `f` at bb0[0]: `end_of_body` is not allowed in phase `checked`"
    );
}

#[test]
fn invalid_scopes() {
    let errors = verify_stmts(|b| {
        let scope = b.new_scope(OUTERMOST_SOURCE_SCOPE, Span::ZERO);
        let bad = SourceInfo {
            span: Span::ZERO,
            scope: SourceScope::from_u32(scope.as_u32() + 5),
        };
        b.push_assign(
            START_BLOCK,
            bad,
            RETURN_PLACE.into(),
            Rvalue::Use(copy(RETURN_PLACE)),
        );
    });
    assert_eq!(
        errors,
        vec![VerifyErrorKind::UnknownScope(SourceScope::new(6))]
    );
}

fn pair() -> Type {
    Type::Tuple(vec![Type::Int(32), Type::Bool])
}

#[test]
fn well_formed_tuple_operations_have_no_errors() {
    let errors = verify_stmts(|b| {
        let t = b.new_local(LocalDecl::temp(pair(), Span::ZERO));
        assign(
            b,
            t,
            Rvalue::Aggregate(
                AggregateKind::Tuple,
                vec![
                    int(1, Type::Int(32)),
                    Operand::constant(Constant::bool(true)),
                ],
            ),
        );
        assign(
            b,
            Place::from(t).field(0),
            Rvalue::Use(int(2, Type::Int(32))),
        );
        assign(b, RETURN_PLACE, Rvalue::Use(copy(Place::from(t).field(1))));
        let z = b.new_local(LocalDecl::temp(pair(), Span::ZERO));
        assign(
            b,
            z,
            Rvalue::Use(Operand::constant(
                Constant::zero(&pair(), &StructTable::default()).expect("zero"),
            )),
        );
    });
    assert_eq!(errors, vec![]);
}

#[test]
fn field_of_non_tuple_or_out_of_range() {
    let errors = verify_stmts(|b| {
        assign(
            b,
            Place::from(RETURN_PLACE).field(0),
            Rvalue::Use(Operand::constant(Constant::bool(true))),
        );
        let t = b.new_local(LocalDecl::temp(pair(), Span::ZERO));
        assign(b, RETURN_PLACE, Rvalue::Use(copy(Place::from(t).field(2))));
    });
    assert_eq!(
        errors,
        vec![
            VerifyErrorKind::Typing(TypingError::InvalidField {
                ty: Type::Bool,
                index: 0
            }),
            VerifyErrorKind::Typing(TypingError::InvalidField {
                ty: pair(),
                index: 2
            }),
        ]
    );
}

#[test]
fn aggregate_must_match_its_destination() {
    let errors = verify_stmts(|b| {
        let t = b.new_local(LocalDecl::temp(pair(), Span::ZERO));
        assign(
            b,
            t,
            Rvalue::Aggregate(AggregateKind::Tuple, vec![int(1, Type::Int(32))]),
        );
    });
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn tuples_have_no_mir_comparison() {
    let errors = verify_stmts(|b| {
        let t = b.new_local(LocalDecl::temp(pair(), Span::ZERO));
        assign(b, RETURN_PLACE, Rvalue::binary(BinOp::Eq, copy(t), copy(t)));
    });
    assert!(
        matches!(
            errors.as_slice(),
            [VerifyErrorKind::Typing(
                TypingError::InvalidBinaryOperand { .. }
            )]
        ),
        "{errors:?}"
    );
}

#[test]
fn malformed_tuple_constant() {
    let errors = verify_stmts(|b| {
        let t = b.new_local(LocalDecl::temp(pair(), Span::ZERO));
        let constant = Constant {
            ty: pair(),
            value: ConstValue::Tuple(vec![ConstValue::Bool(true)]),
        };
        assign(b, t, Rvalue::Use(Operand::constant(constant)));
    });
    assert_eq!(errors, vec![VerifyErrorKind::ConstantKindMismatch(pair())]);
}

#[test]
fn cast_checks_produce_bool_and_pointer_casts_go_through_usize() {
    let errors = verify_stmts(|b| {
        let p = b.new_temp(ptr(Type::UInt(8)), Span::ZERO);
        let n = b.new_temp(Type::USize, Span::ZERO);
        let byte = b.new_temp(Type::UInt(8), Span::ZERO);
        assign(b, n, Rvalue::Cast(CastKind::PtrToInt, copy(p), Type::USize));
        assign(
            b,
            p,
            Rvalue::Cast(CastKind::IntToPtr, copy(n), ptr(Type::UInt(8))),
        );
        assign(
            b,
            RETURN_PLACE,
            Rvalue::CastLoses(CastKind::IntToInt, copy(n), Type::UInt(8)),
        );
        // Pointers only convert to and from `usize`.
        assign(
            b,
            byte,
            Rvalue::Cast(CastKind::PtrToInt, copy(p), Type::UInt(8)),
        );
        assign(
            b,
            p,
            Rvalue::Cast(CastKind::IntToPtr, copy(byte), ptr(Type::UInt(8))),
        );
        // A cast check is a `bool`, and checks a valid cast.
        assign(
            b,
            byte,
            Rvalue::CastLoses(CastKind::IntToInt, copy(n), Type::UInt(8)),
        );
        assign(
            b,
            RETURN_PLACE,
            Rvalue::CastLoses(CastKind::FloatToInt, copy(n), Type::UInt(8)),
        );
    });
    assert_eq!(
        errors,
        vec![
            VerifyErrorKind::Typing(TypingError::InvalidCast {
                kind: CastKind::PtrToInt,
                from: ptr(Type::UInt(8)),
                to: Type::UInt(8),
            }),
            VerifyErrorKind::Typing(TypingError::InvalidCast {
                kind: CastKind::IntToPtr,
                from: Type::UInt(8),
                to: ptr(Type::UInt(8)),
            }),
            VerifyErrorKind::AssignTypeMismatch {
                place: Type::UInt(8),
                rvalue: Type::Bool,
            },
            VerifyErrorKind::Typing(TypingError::InvalidCast {
                kind: CastKind::FloatToInt,
                from: Type::USize,
                to: Type::UInt(8),
            }),
        ]
    );
}

// ── Structs ───────────────────────────────────────────────────────────────────

/// A table defining `struct Rect { i32 width; bool tall; }`, and its type.
fn rect() -> (StructTable, Type) {
    let mut structs = StructTable::default();
    let field = |name: &str, ty| FieldDef {
        name: name.to_owned(),
        ty,
        span: Span::ZERO,
    };
    let id = structs.push(StructDef {
        name: "Rect".into(),
        fields: vec![field("width", Type::Int(32)), field("tall", Type::Bool)],
        span: Span::ZERO,
    });
    let ty = structs.ty(id);
    (structs, ty)
}

/// Builds `fn f() -> bool` in a program defining `Rect`; `build` gets the
/// type of `Rect`.
fn verify_rect_stmts(build: impl FnOnce(&mut BodyBuilder, Type)) -> Vec<VerifyErrorKind> {
    let (structs, ty) = rect();
    verify_with_structs(structs, TargetSpec::new(64), vec![], Type::Bool, |b| {
        build(b, ty);
        b.terminate(START_BLOCK, SI, TerminatorKind::Return);
    })
}

fn rect_aggregate(ty: &Type, operands: Vec<Operand>) -> Rvalue {
    let Type::Struct(struct_ty) = ty else {
        panic!("`{ty}` is not a struct");
    };
    Rvalue::Aggregate(AggregateKind::Struct(struct_ty.clone()), operands)
}

#[test]
fn well_formed_struct_operations_have_no_errors() {
    let errors = verify_rect_stmts(|b, rect| {
        let r = b.new_local(LocalDecl::temp(rect.clone(), Span::ZERO));
        let fields = vec![
            int(1, Type::Int(32)),
            Operand::constant(Constant::bool(true)),
        ];
        assign(b, r, rect_aggregate(&rect, fields));
        assign(
            b,
            Place::from(r).field(0),
            Rvalue::Use(int(2, Type::Int(32))),
        );
        assign(b, RETURN_PLACE, Rvalue::Use(copy(Place::from(r).field(1))));
    });
    assert_eq!(errors, vec![]);
}

#[test]
fn struct_field_out_of_range() {
    let errors = verify_rect_stmts(|b, rect| {
        let r = b.new_local(LocalDecl::temp(rect.clone(), Span::ZERO));
        assign(b, RETURN_PLACE, Rvalue::Use(copy(Place::from(r).field(2))));
    });
    let (_, ty) = rect();
    assert_eq!(
        errors,
        vec![VerifyErrorKind::Typing(TypingError::InvalidField {
            ty,
            index: 2
        })]
    );
}

#[test]
fn struct_aggregate_must_match_its_definition() {
    let (_, ty) = rect();
    let mismatch = VerifyErrorKind::Typing(TypingError::InvalidAggregate(ty));
    // Too few fields.
    let errors = verify_rect_stmts(|b, rect| {
        let r = b.new_local(LocalDecl::temp(rect.clone(), Span::ZERO));
        assign(b, r, rect_aggregate(&rect, vec![int(1, Type::Int(32))]));
    });
    assert_eq!(errors, vec![mismatch.clone()]);
    // Fields in the wrong order.
    let errors = verify_rect_stmts(|b, rect| {
        let r = b.new_local(LocalDecl::temp(rect.clone(), Span::ZERO));
        let fields = vec![
            Operand::constant(Constant::bool(true)),
            int(1, Type::Int(32)),
        ];
        assign(b, r, rect_aggregate(&rect, fields));
    });
    assert_eq!(errors, vec![mismatch]);
}

#[test]
fn unknown_struct_id() {
    // The program defines no struct, so `Rect`'s id names nothing.
    let (_, ty) = rect();
    let errors = verify_stmts(|b| {
        b.new_local(LocalDecl::temp(ty.clone(), Span::ZERO));
    });
    assert_eq!(
        errors,
        vec![VerifyErrorKind::UnknownStruct(StructId::from_u32(0))]
    );
    let Type::Struct(StructTy { id, .. }) = ty else {
        panic!("expected a struct type");
    };
    assert_eq!(id, StructId::from_u32(0));
}
