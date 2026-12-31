//! LLVM backend integration tests. Backend entry points are supplied with MIR,
//! not source programs or AST nodes.

use std::path::Path;

use xenonc::backend::contract::{
    ArtifactKind, Backend, CodegenOptions, OutputRequest, RelocationModel,
};
use xenonc::backend::llvm::LlvmBackend;
use xenonc::backend::prepare::prepare_program;
use xenonc::frontend::lexer::lex;
use xenonc::frontend::parser::Parser;
use xenonc::middle::mir::FnMetadata;
use xenonc::middle::mir::analysis::{
    OverflowMode, RuntimeCheckPolicy, analyze_program, normalize_runtime_checks,
};
use xenonc::middle::mir::build::build_mir;
use xenonc::middle::mir::{
    BodyBuilder, FnDecl, FnSig, MirPhase, MirProgram, START_BLOCK, SourceInfo, TerminatorKind,
};
use xenonc::middle::target::TargetSpec;
use xenonc::middle::typecheck::check_program;
use xenonc::source::Span;
use xenonc::types::Type;

fn build_mir_for_source(source: &str) -> MirProgram {
    let tokens = lex(source).expect("source should lex");
    let mut parser = Parser::new(&tokens);
    let ast = parser.parse_program().expect("source should parse");
    let target = TargetSpec::host();
    let thir = check_program(&ast, &target).expect("source should type-check");
    let mut mir = build_mir(&thir).expect("THIR should lower");
    analyze_program(&mut mir, &target).expect("MIR flow analysis should pass");
    normalize_runtime_checks(
        &mut mir,
        &target,
        RuntimeCheckPolicy {
            overflow: OverflowMode::Checked,
        },
    )
    .expect("runtime checks should normalize");
    mir
}

fn emit_ir(program: &MirProgram, path: &Path) -> String {
    LlvmBackend
        .emit(
            program,
            &TargetSpec::host(),
            CodegenOptions {
                optimization: 0,
                relocation_model: RelocationModel::Pic,
            },
            &[OutputRequest {
                kind: ArtifactKind::LlvmIr,
                path: path.to_path_buf(),
            }],
        )
        .expect("MIR should emit successfully");
    std::fs::read_to_string(path).expect("LLVM IR should be written")
}

#[test]
fn llvm_backend_emits_runtime_mir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("backend.ll");
    let mir = build_mir_for_source(
        "#[entry]\nfn main() -> u8 { var u8 value = 20; value = value + 22; return value; }\n",
    );

    let llvm_ir = emit_ir(&mir, &path);

    assert!(llvm_ir.contains("define i32 @main"), "{llvm_ir}");
    assert!(llvm_ir.contains("llvm.trap"), "{llvm_ir}");
}

#[test]
fn llvm_arrays_use_array_types_and_checked_geps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mir = build_mir_for_source(
        "fn get([3]u8 a, i32 i)->u8 { return a[i]; }
         #[entry] fn main()->u8 { let [3]u8 a = [1, 2, 3]; return get(a, 1); }",
    );
    let ir = emit_ir(&mir, &dir.path().join("arrays.ll"));
    assert!(ir.contains("[3 x i8]"), "{ir}");
    assert!(ir.contains("getelementptr inbounds [3 x i8]"), "{ir}");
    assert!(ir.contains("icmp slt") && ir.contains("icmp sge"), "{ir}");
    assert!(ir.contains("llvm.trap"), "{ir}");
}

#[test]
fn llvm_array_geps_preserve_large_unsigned_indices() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mir = build_mir_for_source(
        "fn address(&[2147483649]u8 a, u32 i)->*u8 { return @a[i]; }
         #[entry] fn main() {}",
    );
    let ir = emit_ir(&mir, &dir.path().join("large-index.ll"));
    let gep = ir
        .lines()
        .find(|line| line.contains("getelementptr inbounds [2147483649 x i8]"))
        .expect("array element GEP");
    let width = TargetSpec::host().pointer_width();
    assert!(gep.contains(&format!(", i{width} ")), "{gep}");
    if width > 32 {
        assert!(
            ir.contains("zext i32") && ir.contains(&format!("to i{width}")),
            "{ir}"
        );
    }
}

#[test]
fn llvm_array_equality_does_not_expand_maximum_length() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mir = build_mir_for_source(
        "fn equal(&[4294967295]u8 a, &[4294967295]u8 b)->bool { return a == b; }
         #[entry] fn main() {}",
    );
    let ir = emit_ir(&mir, &dir.path().join("large-array.ll"));
    assert!(
        ir.len() < 16000,
        "large arrays must lower to a bounded loop, not unrolled comparisons"
    );
    assert!(ir.contains("icmp ult i32"), "{ir}");
}

#[test]
fn llvm_optimization_promotes_stack_slots_and_folds_constants() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("optimized.ll");
    let mir = build_mir_for_source(
        "#[entry] fn main()->u8 { var u8 value = 40; value = value + 2; return value; }",
    );
    let unoptimized = emit_ir(&mir, &path);
    assert!(unoptimized.contains("alloca"), "{unoptimized}");

    for optimization in [1, 2, 3, u8::MAX] {
        LlvmBackend
            .emit(
                &mir,
                &TargetSpec::host(),
                CodegenOptions {
                    optimization,
                    relocation_model: RelocationModel::Pic,
                },
                &[OutputRequest {
                    kind: ArtifactKind::LlvmIr,
                    path: path.clone(),
                }],
            )
            .expect("optimization should succeed, including levels capped at O3");
        let optimized = std::fs::read_to_string(&path).expect("read optimized IR");
        assert!(
            optimized.contains("ret i32 42"),
            "O{optimization}: {optimized}"
        );
        assert!(
            !optimized.contains("alloca"),
            "O{optimization}: {optimized}"
        );
    }
}

#[test]
fn llvm_backend_rejects_built_mir() {
    let source = "#[entry]\nfn main() {}\n";
    let tokens = lex(source).expect("source should lex");
    let mut parser = Parser::new(&tokens);
    let ast = parser.parse_program().expect("source should parse");
    let thir = check_program(&ast, &TargetSpec::host()).expect("source should type-check");
    let mir = build_mir(&thir).expect("THIR should lower");

    let result = LlvmBackend.emit(
        &mir,
        &TargetSpec::host(),
        CodegenOptions {
            optimization: 0,
            relocation_model: RelocationModel::Pic,
        },
        &[],
    );

    assert!(result.is_err(), "backend must require Runtime MIR");
}

#[test]
fn narrow_integer_and_bool_extern_abi_extensions_follow_the_target() {
    let ir = ir_for(
        "extern fn c_u8(u8 value) -> u8;
         extern fn c_i8(i8 value) -> i8;
         extern fn c_bool(bool value) -> bool;
         fn relay(u8 u, i8 i, bool b) -> u8 {
             let u8 unsigned = c_u8(u);
             let i8 signed = c_i8(i);
             let bool flag = c_bool(b);
             if flag { return unsigned; }
             return u8.checked(signed);
         }",
    );

    let c_abi_has_extensions = cfg!(any(
        all(target_arch = "x86_64", not(target_os = "windows")),
        all(target_arch = "aarch64", target_vendor = "apple"),
        all(target_arch = "riscv32", not(target_os = "windows")),
        all(target_arch = "riscv64", not(target_os = "windows")),
    ));
    for (declaration, has_extension) in [
        ("declare zeroext i8 @c_u8(i8 zeroext)", c_abi_has_extensions),
        ("declare signext i8 @c_i8(i8 signext)", c_abi_has_extensions),
        (
            "declare zeroext i1 @c_bool(i1 zeroext)",
            c_abi_has_extensions,
        ),
        ("call zeroext i8 @c_u8(i8 zeroext", c_abi_has_extensions),
        ("call signext i8 @c_i8(i8 signext", c_abi_has_extensions),
        ("call zeroext i1 @c_bool(i1 zeroext", c_abi_has_extensions),
    ] {
        assert_eq!(
            ir.contains(declaration),
            has_extension,
            "{declaration}\n{ir}"
        );
    }
}

#[test]
fn extern_unit_results_use_c_void_in_llvm_ir() {
    let ir = ir_for("extern fn c_void(); fn caller() { c_void(); }");
    assert!(ir.contains("declare void @c_void()"), "{ir}");
    assert!(ir.contains("call void @c_void()"), "{ir}");
    assert!(!ir.contains("declare {} @c_void()"), "{ir}");
}

#[test]
fn rv64_i32_extern_abi_uses_sign_extension_when_required() {
    let ir = ir_for(
        "extern fn c_i32(i32 value) -> i32;
         extern fn c_u32(u32 value) -> u32;
         fn caller(i32 i, u32 u) {
             c_i32(i);
             c_u32(u);
         }",
    );
    let rv64_requires_sign_extension =
        cfg!(all(target_arch = "riscv64", not(target_os = "windows")));
    for symbol in ["c_i32", "c_u32"] {
        for signature in [
            format!("declare signext i32 @{symbol}(i32 signext)"),
            format!("call signext i32 @{symbol}(i32 signext"),
        ] {
            assert_eq!(
                ir.contains(&signature),
                rv64_requires_sign_extension,
                "{signature}\n{ir}"
            );
        }
    }
}

#[test]
fn custom_entry_and_user_main_get_a_verified_mir_wrapper() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("entry.ll");
    let mir = build_mir_for_source(
        "#[entry]\nfn start() -> u8 { return 9; }\nfn main() -> i32 { return 0; }\n",
    );

    let llvm_ir = emit_ir(&mir, &path);

    assert!(llvm_ir.contains("define i32 @main()"), "{llvm_ir}");
    assert!(
        llvm_ir.contains("define zeroext i8 @xe.app.start()"),
        "{llvm_ir}"
    );
    assert!(llvm_ir.contains("define i32 @xe.app.main()"), "{llvm_ir}");
    assert!(
        llvm_ir.contains("call zeroext i8 @xe.app.start()"),
        "{llvm_ir}"
    );
}

/// Compiles `source` (without an entry point) to LLVM IR text.
fn ir_for(source: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    emit_ir(&build_mir_for_source(source), &dir.path().join("out.ll"))
}

#[test]
fn manually_declared_main_does_not_collide_with_generated_wrapper() {
    let mut mir = MirProgram::new();
    let span = Span::new(0, 0);
    let entry = mir.declare(FnDecl {
        name: "main".to_owned(),
        sig: FnSig {
            inputs: Vec::new(),
            output: Type::unit(),
        },
        span,
    });
    let mut builder = BodyBuilder::new(entry, span, Type::unit(), []);
    builder.terminate(
        START_BLOCK,
        SourceInfo::outermost(span),
        TerminatorKind::Return,
    );
    let mut body = builder.finish().expect("valid entry body");
    body.advance_phase(MirPhase::Runtime)
        .expect("entry body advances to Runtime MIR");
    mir.set_body(body).expect("entry body belongs to MIR");
    mir.set_entry(entry);

    let dir = tempfile::tempdir().expect("tempdir");
    let llvm_ir = emit_ir(&mir, &dir.path().join("manual-main.ll"));

    assert!(llvm_ir.contains("define i32 @main()"), "{llvm_ir}");
    assert!(llvm_ir.contains("define {} @_xe.main()"), "{llvm_ir}");
}

#[test]
fn manually_declared_extern_main_is_rejected_with_generated_wrapper() {
    let mut mir = MirProgram::new();
    let span = Span::new(0, 0);
    let entry = mir.declare(FnDecl {
        name: "start".to_owned(),
        sig: FnSig {
            inputs: Vec::new(),
            output: Type::unit(),
        },
        span,
    });
    let mut builder = BodyBuilder::new(entry, span, Type::unit(), []);
    builder.terminate(
        START_BLOCK,
        SourceInfo::outermost(span),
        TerminatorKind::Return,
    );
    let mut body = builder.finish().expect("valid entry body");
    body.advance_phase(MirPhase::Runtime)
        .expect("entry body advances to Runtime MIR");
    mir.set_body(body).expect("entry body belongs to MIR");
    mir.set_entry(entry);
    mir.declare_with_metadata(
        FnDecl {
            name: "main".to_owned(),
            sig: FnSig {
                inputs: Vec::new(),
                output: Type::Int(32),
            },
            span,
        },
        FnMetadata::external(),
    );

    let error = prepare_program(&mir).expect_err("extern main must not shadow the wrapper");
    assert!(
        error.to_string().contains("`main` conflicts with"),
        "{error}"
    );
}

#[test]
fn integer_operations_follow_signedness() {
    let unsigned = ir_for(
        "fn f(u32 a, u32 b)->bool { return a < b; }\n\
         fn g(u32 a, u32 b)->u32 { return a / b; }\n\
         fn h(u32 a, u32 b)->u32 { return a >> b; }\n",
    );
    assert!(unsigned.contains("icmp ult"), "{unsigned}");
    assert!(unsigned.contains("udiv"), "{unsigned}");
    assert!(unsigned.contains("lshr"), "{unsigned}");

    let signed = ir_for(
        "fn f(i32 a, i32 b)->bool { return a < b; }\n\
         fn g(i32 a, i32 b)->i32 { return a / b; }\n\
         fn h(i32 a, i32 b)->i32 { return a >> b; }\n",
    );
    assert!(signed.contains("icmp slt"), "{signed}");
    assert!(signed.contains("sdiv"), "{signed}");
    assert!(signed.contains("ashr"), "{signed}");
}

#[test]
fn float_and_pointer_comparisons_lower_to_compares() {
    let ir = ir_for(
        "fn f(f64 a, f64 b)->bool { return a <= b; }\n\
         fn g(*i32 a, *i32 b)->bool { return a == b; }\n",
    );
    assert!(ir.contains("fcmp ole double"), "{ir}");
    assert!(ir.contains("ptrtoint"), "{ir}");
    assert!(ir.contains("icmp eq"), "{ir}");
}

#[test]
fn float_not_equal_is_true_for_nan() {
    let ir = ir_for("fn f(f64 a, f64 b)->bool { return a != b; }");
    assert!(ir.contains("fcmp une double"), "{ir}");
}

#[test]
fn shift_amount_extends_by_its_own_signedness() {
    let ir = ir_for(
        "fn f(u16 x, u4 n)->u16 { return x << n; }\n\
         fn g(u16 x, i4 n)->u16 { return x << n; }\n",
    );
    assert!(ir.contains("zext i4 %"), "{ir}");
    assert!(ir.contains("to i16"), "{ir}");
    assert!(ir.contains("sext i4 %"), "{ir}");
}

#[test]
fn pointer_sized_integers_use_the_target_width() {
    let ir = ir_for("fn f(usize a, isize b)->usize { return a; }");
    let width = TargetSpec::host().pointer_width();
    assert!(
        ir.contains(&format!(
            "define i{width} @xe.app.f(i{width} %0, i{width} %1)"
        )),
        "{ir}"
    );
}

#[test]
fn zero_sized_integers_are_empty_structs() {
    let ir = ir_for(
        "fn id(u0 a)->u0 { return a; }\n\
         fn add(i0 a, i0 b)->i0 { return a + b; }\n",
    );
    assert!(ir.contains("define {} @xe.app.id({} %0)"), "{ir}");
    assert!(ir.contains("define {} @xe.app.add({} %0, {} %1)"), "{ir}");
    assert!(!ir.contains("i0"), "{ir}");
}

#[test]
fn tuples_lower_to_llvm_structs() {
    let ir = ir_for(
        "fn divmod(i32 n, i32 d)->i32 q, i32 r { q = n / d; r = n % d; return; }\n\
         fn swap(i32 a0, i32 b0)->i32, i32 { var i32 a, b = a0, b0; a, b = b, a; return a, b; }\n\
         fn unit() {}\n",
    );
    assert!(
        ir.contains("define { i32, i32 } @xe.app.divmod(i32 %0, i32 %1)"),
        "{ir}"
    );
    assert!(
        ir.contains("define { i32, i32 } @xe.app.swap(i32 %0, i32 %1)"),
        "{ir}"
    );
    assert!(ir.contains("define {} @xe.app.unit()"), "{ir}");
    assert!(ir.contains("insertvalue { i32, i32 }"), "{ir}");
}

#[test]
fn tuple_elements_are_addressed_with_struct_geps() {
    let ir =
        ir_for("fn f((i32, bool) t0)->bool { var (i32, bool) t = t0; t.0 = 3; return t.1; }\n");
    assert!(ir.contains("getelementptr inbounds"), "{ir}");
    assert!(ir.contains("{ i32, i1 }"), "{ir}");
}

#[test]
fn zero_sized_tuples_keep_their_elements() {
    // `(i0, i0)` has no bits, but its elements must stay addressable.
    let ir = ir_for("fn f((i0, i0) t)->i0 { return t.1; }\n");
    assert!(ir.contains("{ {}, {} }"), "{ir}");
}

#[test]
fn pointer_casts_copy_the_bits() {
    let ir = ir_for(
        "fn to_int(*u8 p)->usize { return p as usize; } \
         fn to_ptr(usize n)->*u8 { return n as *u8; }",
    );
    assert!(ir.contains("ptrtoint ptr"), "{ir}");
    assert!(ir.contains("inttoptr i"), "{ir}");
    assert!(
        !ir.contains("assert.fail"),
        "pointer casts need no check:\n{ir}"
    );
}

#[test]
fn f16_and_bf16_convert_through_f32() {
    let ir = ir_for("fn f(f16 x)->bf16 { return x as bf16; }");
    assert!(ir.contains("fpext half"), "{ir}");
    assert!(ir.contains("fptrunc float"), "{ir}");
    assert!(ir.contains("to bfloat"), "{ir}");
}

/// Integer bounds beyond a float's range round to infinities, so the range
/// check must exclude `-inf` itself before the round trip, whose `fptosi`
/// would otherwise be poison.
#[test]
fn cast_checks_exclude_negative_infinity() {
    for source in [
        "fn f(f32 x)->i256 { return x as i256; }",
        "fn f(f16 x)->i32 { return x as i32; }",
        "fn f(i32 n)->f16 { return n as f16; }",
    ] {
        let ir = ir_for(source);
        assert!(
            ir.contains("%cast.above_neg_inf = fcmp ogt"),
            "{source}:\n{ir}"
        );
        assert!(ir.contains("%cast.in_range = and i1"), "{source}:\n{ir}");
    }
}

/// The relocation model reaches LLVM: PIC and PIE code record their level
/// in the module, as clang does.
#[test]
fn relocation_model_sets_module_pic_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mir = build_mir_for_source("#[entry]\nfn main() {}\n");
    let ir_with = |relocation_model| {
        let path = dir.path().join("flags.ll");
        LlvmBackend
            .emit(
                &mir,
                &TargetSpec::host(),
                CodegenOptions {
                    optimization: 0,
                    relocation_model,
                },
                &[OutputRequest {
                    kind: ArtifactKind::LlvmIr,
                    path: path.clone(),
                }],
            )
            .expect("MIR should emit successfully");
        std::fs::read_to_string(&path).expect("LLVM IR should be written")
    };
    let pic = ir_with(RelocationModel::Pic);
    assert!(pic.contains(r#"!"PIC Level", i32 2"#), "{pic}");
    assert!(!pic.contains("PIE Level"), "{pic}");
    let pie = ir_with(RelocationModel::Pie);
    assert!(pie.contains(r#"!"PIC Level", i32 2"#), "{pie}");
    assert!(pie.contains(r#"!"PIE Level", i32 2"#), "{pie}");
    for model in [RelocationModel::Static, RelocationModel::DynamicNoPic] {
        let ir = ir_with(model);
        assert!(!ir.contains("PIC Level"), "{model:?}: {ir}");
    }
}

/// The compiler links the LLVM major version CI installs. `llvm-sys` does not
/// enforce it when LLVM is linked dynamically, and LLVM 22 aborts on
/// float/integer casts wider than 128 bits on non-x86 targets, so a
/// mismatched toolchain must fail here rather than in user programs.
#[test]
fn linked_llvm_is_version_23() {
    let (major, minor, patch) = inkwell::support::get_llvm_version();
    assert_eq!(
        major, 23,
        "xenonc is built for LLVM 23 but linked LLVM {major}.{minor}.{patch}"
    );
}

/// Hand-built MIR: `fn width(Rect r) -> f64 { return r.width; }`, with
/// `struct Rect { f64 width; f64 height; }` and an unused empty struct.
#[test]
fn structs_lower_to_named_llvm_types() {
    use std::sync::Arc;
    use xenonc::middle::mir::{
        BodyBuilder, FnDecl, FnSig, LocalDecl, Operand, Place, RETURN_PLACE, Rvalue, START_BLOCK,
        SourceInfo, TerminatorKind,
    };
    use xenonc::source::Span;
    use xenonc::types::{FieldDef, StructDef, StructTable, Type};

    let mut structs = StructTable::default();
    let field = |name: &str| FieldDef {
        name: name.to_owned(),
        ty: Type::Float64,
        span: Span::ZERO,
    };
    let rect = structs.push(StructDef {
        name: "Rect".into(),
        fields: vec![field("width"), field("height")],
        span: Span::ZERO,
    });
    structs.push(StructDef {
        name: "Empty".into(),
        fields: vec![],
        span: Span::ZERO,
    });
    let rect = structs.ty(rect);

    let mut program = MirProgram::new();
    program.set_structs(Arc::new(structs));
    let def_id = program.declare(FnDecl {
        name: "width".to_owned(),
        sig: FnSig {
            inputs: vec![rect.clone()],
            output: Type::Float64,
        },
        span: Span::ZERO,
    });
    let info = SourceInfo::outermost(Span::ZERO);
    let args = [LocalDecl::temp(rect, Span::ZERO)];
    let mut builder = BodyBuilder::new(def_id, Span::ZERO, Type::Float64, args);
    let param = xenonc::middle::mir::Local::from_u32(1);
    builder.push_assign(
        START_BLOCK,
        info,
        RETURN_PLACE.into(),
        Rvalue::Use(Operand::Copy(Place::from(param).field(0))),
    );
    builder.terminate(START_BLOCK, info, TerminatorKind::Return);
    program
        .set_body(builder.finish().expect("body should build"))
        .expect("body should attach");
    let target = TargetSpec::host();
    analyze_program(&mut program, &target).expect("MIR flow analysis should pass");
    let policy = RuntimeCheckPolicy {
        overflow: OverflowMode::Checked,
    };
    normalize_runtime_checks(&mut program, &target, policy).expect("should normalize");

    let dir = tempfile::tempdir().expect("tempdir");
    let ir = emit_ir(&program, &dir.path().join("out.ll"));
    assert!(ir.contains("%Rect = type { double, double }"), "{ir}");
    assert!(ir.contains("define double @width(%Rect %0)"), "{ir}");
    assert!(ir.contains("getelementptr inbounds"), "{ir}");
}

#[test]
fn struct_field_access_uses_struct_gep() {
    let ir = ir_for(
        "struct Rect { f64 width; f64 height; }\n\
         struct Node { i32 value; *Node next; }\n\
         fn area(Rect r) -> f64 { return r.width * r.height; }\n\
         fn make(f64 w) -> Rect { return Rect(height = 1.0, width = w); }\n\
         fn next(Node n) -> *Node { return n.next; }\n",
    );
    assert!(ir.contains("%Rect = type { double, double }"), "{ir}");
    assert!(ir.contains("%Node = type { i32, ptr }"), "{ir}");
    assert!(ir.contains("define double @xe.app.area(%Rect %0)"), "{ir}");
    assert!(ir.contains("define %Rect @xe.app.make(double %0)"), "{ir}");
    assert!(
        ir.contains("getelementptr inbounds nuw %Rect")
            || ir.contains("getelementptr inbounds %Rect"),
        "{ir}"
    );
    assert!(ir.contains("insertvalue %Rect"), "{ir}");
}

#[test]
fn methods_have_qualified_symbols() {
    let ir = ir_for(
        "struct Rect { f64 width; }\n\
         impl Rect {\n\
             fn scale(&mut self, f64 k) { self.width *= k; }\n\
             fn width_of(self) -> f64 { return self.width; }\n\
             fn unit() -> Rect { return Rect(width = 1.0); }\n\
         }\n\
         fn scale(f64 k) -> f64 { return k; }\n\
         fn f(Rect r0) -> f64 { var Rect r = r0; r.scale(scale(2.0)); return Rect.unit().width_of(); }\n",
    );
    assert!(
        ir.contains("define {} @xe.app.Rect.scale(ptr %0, double %1)"),
        "{ir}"
    );
    assert!(
        ir.contains("define double @xe.app.Rect.width_of(%Rect %0)"),
        "{ir}"
    );
    assert!(ir.contains("define %Rect @xe.app.Rect.unit()"), "{ir}");
    assert!(
        ir.contains("define double @xe.app.scale(double %0)"),
        "{ir}"
    );
}

#[test]
fn getters_have_get_suffix_symbol() {
    let ir = ir_for(
        "struct Rect { f64 width; f64 height; }\n\
         impl Rect { f64 area { return self.width * self.height; } }\n\
         fn f(Rect r) -> f64 { return r.area; }\n",
    );
    assert!(
        ir.contains("define double @xe.app.Rect.area.get(ptr %0)"),
        "{ir}"
    );
    assert!(ir.contains("call double @xe.app.Rect.area.get(ptr"), "{ir}");
    // A property takes no room in the struct.
    assert!(ir.contains("%Rect = type { double, double }"), "{ir}");
}

/// `struct S0 {}` and `struct Sn { S(n-1) a; S(n-1) b; }` up to `depth`.
fn doubling_empty_structs(depth: usize) -> String {
    let mut source = String::from("struct S0 {}\n");
    for level in 1..=depth {
        let inner = level - 1;
        source.push_str(&format!("struct S{level} {{ S{inner} a; S{inner} b; }}\n"));
    }
    source
}

#[test]
fn zero_sized_struct_trees_compile_without_being_expanded() {
    // `S60` has no data, but its fields written out are a tree of 2^60
    // leaves: nothing may walk it leaf by leaf.
    let source = format!(
        "{}\
         fn same(S60 a, S60 b) -> bool {{ return a == b; }}\n\
         fn different(S60 a, S60 b) -> bool {{ return a != b; }}\n\
         fn copy(S60 value) -> S60 {{ let S60 other = value; return other; }}\n",
        doubling_empty_structs(60)
    );
    let ir = ir_for(&source);
    // A struct without data is the empty LLVM struct, whatever its fields:
    // LLVM would otherwise walk them one by one.
    assert!(
        ir.contains("define zeroext i1 @xe.app.same({} %0, {} %1)"),
        "{ir}"
    );
    assert!(!ir.contains("%S60"), "{ir}");
    // Two values without data are equal, whatever their fields.
    assert!(ir.contains("store i1 true, ptr %_0"), "{ir}");
}

/// The optimized LLVM IR of `source` (without an entry point), compiled as
/// `-O 3` does: overflow traps and LLVM runs its full pipeline.
fn optimized_ir(source: &str) -> String {
    let tokens = lex(source).expect("source should lex");
    let ast = Parser::new(&tokens)
        .parse_program()
        .expect("source should parse");
    let target = TargetSpec::host();
    let thir = check_program(&ast, &target).expect("source should type-check");
    let mut mir = build_mir(&thir).expect("THIR should lower");
    analyze_program(&mut mir, &target).expect("MIR flow analysis should pass");
    let policy = RuntimeCheckPolicy {
        overflow: OverflowMode::Checked,
    };
    normalize_runtime_checks(&mut mir, &target, policy).expect("runtime checks should normalize");

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("out.ll");
    let options = CodegenOptions {
        optimization: 3,
        relocation_model: RelocationModel::Pic,
    };
    let request = OutputRequest {
        kind: ArtifactKind::LlvmIr,
        path: path.clone(),
    };
    LlvmBackend
        .emit(&mir, &target, options, &[request])
        .expect("MIR should emit successfully");
    std::fs::read_to_string(path).expect("LLVM IR should be written")
}

/// The body of the function `name` in `ir`, from its `define` line to its
/// closing brace, with the name replaced by `f`, its blocks in the order
/// branches reach them from the entry, and every value and block renamed in
/// order of appearance: LLVM numbers the names it invents across the whole
/// module, and places blocks as it made them, so equal code can differ in
/// both.
fn function_body(ir: &str, name: &str) -> String {
    let marker = if ir.contains(&format!("@xe.app.{name}(")) {
        format!("@xe.app.{name}(")
    } else {
        format!("@{name}(")
    };
    let start = ir
        .lines()
        .position(|line| line.starts_with("define") && line.contains(&marker))
        .unwrap_or_else(|| panic!("`{name}` not found in:\n{ir}"));
    let body: Vec<&str> = ir
        .lines()
        .skip(start)
        .take_while(|line| *line != "}")
        .collect();
    // A block is defined as `name:`, maybe followed by a `; preds = ..`
    // comment, and referred to as `%name`. Spelling definitions like
    // references renames both alike, so a branch still leads to the same
    // block after renaming.
    let mut blocks: Vec<(String, Vec<&str>)> = Vec::new();
    for line in &body[1..] {
        match line.split_once(':') {
            Some((label, rest))
                if !label.is_empty()
                    && !label.starts_with(' ')
                    && (rest.trim().is_empty() || rest.trim_start().starts_with("; preds")) =>
            {
                blocks.push((format!("%{label}"), Vec::new()));
            }
            _ if line.trim().is_empty() => {}
            _ => blocks.last_mut().expect("a labelled entry").1.push(line),
        }
    }
    let mut ordered = vec![body[0].to_owned()];
    let mut pending = vec![blocks[0].0.clone()];
    while let Some(label) = pending.pop() {
        // Each block once, the first target of a branch before the others.
        let Some(at) = blocks.iter().position(|(name, _)| *name == label) else {
            continue;
        };
        let (_, lines) = blocks.remove(at);
        ordered.push(format!("{label}:"));
        ordered.extend(lines.iter().map(|line| (*line).to_owned()));
        let targets = lines.iter().flat_map(|line| line.split("label ").skip(1));
        let targets: Vec<String> = targets
            .map(|target| {
                let end = target.find([',', ' ', ']']).unwrap_or(target.len());
                target[..end].to_owned()
            })
            .collect();
        pending.extend(targets.into_iter().rev());
    }
    assert!(blocks.is_empty(), "blocks no branch reaches: {blocks:?}");
    let body = ordered.join("\n").replace(&marker, "@f(");

    let mut names: Vec<&str> = Vec::new();
    let mut renamed = String::with_capacity(body.len());
    let mut rest = body.as_str();
    while let Some(at) = rest.find('%') {
        renamed.push_str(&rest[..at]);
        let name = &rest[at + 1..];
        let len = name
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
            .unwrap_or(name.len());
        let name = &name[..len];
        let index = names
            .iter()
            .position(|known| *known == name)
            .unwrap_or_else(|| {
                names.push(name);
                names.len() - 1
            });
        renamed.push_str(&format!("%v{index}"));
        rest = &rest[at + 1 + len..];
    }
    renamed.push_str(rest);
    // Loop metadata is numbered across the module too.
    renamed
        .lines()
        .map(|line| line.split(", !llvm.loop").next().unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `for` and `repeat` cost nothing: optimized, each loop is the same code as
/// the `while` loop one would write by hand.
#[test]
fn for_loops_are_zero_cost() {
    for (name, with_for, by_hand) in [
        (
            "exclusive range",
            "var u32 s = 0; for i in 0 until n { s += i * i; } return s;",
            "var u32 s = 0; var u32 i = 0; while i < n { s += i * i; i += 1; } return s;",
        ),
        (
            "repeat",
            "var u32 s = 1; repeat n { s = s * 3 + 1; } return s;",
            "var u32 s = 1; var u32 i = 0; while i < n { s = s * 3 + 1; i += 1; } return s;",
        ),
        (
            "descending range",
            "var u32 s = 0; for i in n until 0 by -1 { s = s * 3 + i; } return s;",
            "var u32 s = 0; var u32 i = n; while i > 0 { s = s * 3 + i; i -= 1; } return s;",
        ),
    ] {
        let source =
            format!("fn a(u32 n) -> u32 {{ {with_for} }}\nfn b(u32 n) -> u32 {{ {by_hand} }}\n");
        let ir = optimized_ir(&source);
        assert_eq!(
            function_body(&ir, "a"),
            function_body(&ir, "b"),
            "{name}:\n{ir}"
        );
    }
}

/// Walking an array in place costs the same as indexing it by hand.
#[test]
fn for_over_array_is_zero_cost() {
    let ir = optimized_ir(
        "fn a(&[64]u32 v) -> u32 { var u32 s = 0; for x in v { s += x; } return s; }\n\
         fn b(&[64]u32 v) -> u32 {\n\
             var u32 s = 0; var usize i = 0;\n\
             while i < 64 { s += v[i]; i += 1; }\n\
             return s;\n\
         }\n",
    );
    assert_eq!(function_body(&ir, "a"), function_body(&ir, "b"), "{ir}");
}

/// Comparing bodies must keep track of which block a branch goes to.
#[test]
fn function_body_tells_branch_targets_apart() {
    let ir = "define i32 @a(i1 %c) {
entry:
  br i1 %c, label %one, label %zero

one:                                              ; preds = %entry
  ret i32 1

zero:                                             ; preds = %entry
  ret i32 0
}

define i32 @b(i1 %c) {
entry:
  br i1 %c, label %zero, label %one

one:                                              ; preds = %entry
  ret i32 1

zero:                                             ; preds = %entry
  ret i32 0
}
";
    assert_ne!(function_body(ir, "a"), function_body(ir, "b"));
    // Where a block is written does not matter.
    let (before, zero) = ir.split_once("zero:").expect("two blocks");
    let (zero, after) = zero.split_once("}\n").expect("the end of `a`");
    let (head, one) = before.split_once("one:").expect("two blocks");
    let moved = format!("{head}zero:{zero}\none:{one}}}\n{after}");
    assert_ne!(moved, ir);
    assert_eq!(function_body(ir, "a"), function_body(&moved, "a"));
}

/// A `usize` counter costs nothing over a hand-written one, which hands out
/// its value and advances before the body runs, as `with` does.
#[test]
fn with_counter_is_zero_cost() {
    let ir = optimized_ir(
        "fn a(u64 b, u64 n) -> usize { var usize s = 0; for u64 v in b until n with i { s = s * 31 + i; } return s; }\n\
         fn b(u64 b, u64 n) -> usize {\n\
             var usize s = 0; var usize i = 0; var u64 v = b;\n\
             while v < n { let usize k = i; i += 1; s = s * 31 + k; v += 1; }\n\
             return s;\n\
         }\n",
    );
    assert_eq!(function_body(&ir, "a"), function_body(&ir, "b"), "{ir}");
}

/// A `usize` counter over an array costs nothing over a hand-written index.
/// The sum wraps: LLVM drops the check of `i * x` only when `i` is the
/// index itself.
#[test]
fn with_counter_over_array_is_zero_cost() {
    let ir = optimized_ir(
        "fn a(&[64]u32 v) -> usize { var usize s = 0; for x in v with i { s +%= i *% x as usize; } return s; }\n\
         fn b(&[64]u32 v) -> usize {\n\
             var usize s = 0; var usize i = 0;\n\
             while i < 64 { s +%= i *% v[i] as usize; i += 1; }\n\
             return s;\n\
         }\n",
    );
    assert_eq!(function_body(&ir, "a"), function_body(&ir, "b"), "{ir}");
}

/// A `while` clause costs what a hand-written `break` does.
#[test]
fn for_while_is_zero_cost() {
    let ir = optimized_ir(
        "fn a(&[64]u32 v) -> u32 { var u32 s = 0; for x in v while x != 0 { s += x; } return s; }\n\
         fn b(&[64]u32 v) -> u32 {\n\
             var u32 s = 0; var usize i = 0;\n\
             while i < 64 { let u32 x = v[i]; break if x == 0; s += x; i += 1; }\n\
             return s;\n\
         }\n",
    );
    assert_eq!(function_body(&ir, "a"), function_body(&ir, "b"), "{ir}");
}

/// The IR of the function `name` in `ir`.
fn function_ir<'a>(ir: &'a str, name: &str) -> &'a str {
    let start = ir
        .find(&format!("@xe.app.{name}("))
        .unwrap_or_else(|| panic!("no function `{name}` in\n{ir}"));
    // The first line that closes a body, whatever the line endings: the
    // IR file has `\r\n` on Windows.
    let mut end = start;
    for line in ir[start..].split_inclusive('\n') {
        if line.trim_end() == "}" {
            break;
        }
        end += line.len();
    }
    &ir[start..end]
}

#[test]
fn contiguous_range_copies_use_memory_intrinsics() {
    let ir = ir_for(
        "fn disjoint([]mut i32 s, []i32 t) { s[0 to last] = t; }\n\
         fn apart() { var [8]i32 a = [0 repeat 8]; a[0 until 4] = a[4 to last]; }\n\
         fn down() { var [8]i32 a = [0 repeat 8]; let [8]i32 b = a; \
                     a[last to 4] = b[3 to 0]; }\n\
         fn shift([]mut i32 s, usize k) { s[0 until s.length - k] = s[k until s.length]; }\n\
         fn reverse([]mut i32 s, []i32 t) { s[0 to last] = t[last to 0]; }\n\
         fn stride([]mut i32 s, []i32 t) { s[0 until 2] = t[0 until 4 by 2]; }\n\
         fn refs([]mut &i32 s, []&i32 t) { s[0 to last] = t; }\n\
         fn slots([2]&mut [4]i32 r, usize i, usize j) { r[i][0 until 3] = r[j][1 until 4]; }\n\
         fn within([2]&mut [4]i32 r) { r[1 until 2][0][1 until 4] = r[1][0 until 3]; }",
    );
    // Contiguous, in the same order: one block over another, `memcpy`
    // when they cannot overlap, `memmove` when they may.
    for (name, intrinsic) in [
        ("disjoint", "@llvm.memcpy"),
        ("apart", "@llvm.memcpy"),
        ("down", "@llvm.memcpy"),
        ("shift", "@llvm.memmove"),
        // `r[i]` and `r[j]` are one slot when `i` equals `j`.
        ("slots", "@llvm.memmove"),
        // `r[1 until 2][0]` is `r[1]`.
        ("within", "@llvm.memmove"),
    ] {
        let body = function_ir(&ir, name);
        assert!(
            body.contains(&format!("call void {intrinsic}")),
            "{name}:\n{body}"
        );
        assert!(body.contains("ptr align 4"), "{name}:\n{body}");
        assert!(
            !body.contains("@llvm.memcpy") || intrinsic == "@llvm.memcpy",
            "{name}:\n{body}"
        );
    }
    // A whole slice's length is a `usize`, never narrowed to 32 bits.
    let body = function_ir(&ir, "disjoint");
    assert!(!body.contains(" to i32"), "disjoint:\n{body}");
    // Reversed or strided copies, and references the borrow check follows
    // one by one, stay element loops.
    for name in ["reverse", "stride", "refs"] {
        let body = function_ir(&ir, name);
        assert!(!body.contains("@llvm.mem"), "{name}:\n{body}");
    }
}

/// A constant repeated is written at once, without optimizations: by
/// `memset` when its bytes are all the same, else from static data.
#[test]
fn repeated_constants_are_written_at_once() {
    let ir = ir_for(
        "struct P { u8 a; i32 b; }\n\
         fn zeros() { let [4096]u8 a = [0 repeat 4096]; }\n\
         fn ones() { let [64]u8 a = [255 repeat 64]; }\n\
         fn minus() { let [64]i64 a = [-1 repeat 64]; }\n\
         fn nested() { let [8][8]i32 a = [[0 repeat 8] repeat 8]; }\n\
         fn structs() { let [8]P a = [P(a = 0, b = 0) repeat 8]; }\n\
         fn floats() { let [8]f64 a = [0.0 repeat 8]; }\n\
         fn falses() { let [8]bool a = [false repeat 8]; }\n\
         fn unused() { let [8]u8 a = [7 for usize n in 0 until 8]; }\n\
         fn field() { let (u8, [64]u8) a = (1, [0 repeat 64]); }\n\
         fn assigned(&mut [64]u8 p) { p = [0 repeat 64]; }\n\
         fn sevens() { let [64]i32 a = [7 repeat 64]; }\n\
         fn negative_zero() { let [8]f64 a = [-0.0 repeat 8]; }\n\
         fn pairs() { let [8]P a = [P(b = 2, a = 1) repeat 8]; }\n\
         fn texts() { let [8]str a = [\"ab\" repeat 8]; }\n\
         fn big() { let [100000]i32 a = [7 repeat 100000]; }\n\
         fn none() { let [0]u8 a = [0 repeat 0]; }",
    );
    for (name, calls) in [
        ("zeros", "@llvm.memset"),
        ("ones", "@llvm.memset"),
        ("minus", "@llvm.memset"),
        ("nested", "@llvm.memset"),
        ("structs", "@llvm.memset"),
        ("floats", "@llvm.memset"),
        ("falses", "@llvm.memset"),
        ("unused", "@llvm.memset"),
        ("field", "@llvm.memset"),
        ("assigned", "@llvm.memset"),
        ("sevens", "@llvm.memcpy"),
        ("negative_zero", "@llvm.memcpy"),
        ("pairs", "@llvm.memcpy"),
        ("texts", "@llvm.memcpy"),
    ] {
        let body = function_ir(&ir, name);
        assert_eq!(body.matches("call void @llvm.mem").count(), 1, "{body}");
        assert!(body.contains(&format!("call void {calls}")), "{body}");
        assert!(!body.contains("br i1"), "a loop in {name}:\n{body}");
        assert!(!body.contains(" x i8] zeroinitializer"), "{name}:\n{body}");
    }
    // Static data would make the program as large as the array.
    let big = function_ir(&ir, "big");
    assert!(big.contains("br i1") && !big.contains("@llvm.mem"), "{big}");
    assert!(!function_ir(&ir, "none").contains("@llvm.mem"));
}

/// A hash or a sum with `+%` and `*%` has no check that keeps LLVM from
/// working on several elements at once, and a loop's own counter none
/// either: only the program's plain `+` is checked.
#[test]
fn wrapping_reductions_vectorize() {
    let ir = optimized_ir(
        "fn sum([]u32 s) -> u32 { var u32 h = 0; for u32 x in s { h +%= x; } return h; }\n\
         fn product([]u32 s) -> u32 { var u32 h = 1; for u32 x in s { h = h *% x; } return h; }\n\
         fn counted([]u32 s) -> u32 { var u32 h = 0; \
             for usize i in 0 until s.length { h ^= s[i]; } return h; }\n\
         fn checked([]u32 s) -> u32 { var u32 h = 0; for u32 x in s { h += x; } return h; }",
    );
    for name in ["sum", "product", "counted"] {
        let body = function_ir(&ir, name);
        assert!(body.contains(" x i32>"), "{name}:\n{body}");
        assert!(!body.contains("@llvm.trap"), "{name}:\n{body}");
    }
    let body = function_ir(&ir, "checked");
    assert_eq!(body.matches("@llvm.trap").count(), 1, "{body}");
}

/// A large repeated array inside a repeated value is written in place too,
/// never as one value, which takes LLVM minutes.
#[test]
fn a_large_array_in_a_repeated_value_is_filled() {
    let ir = ir_for(
        "struct S { i32 n; [40000]i32 a; }\n\
         fn f() { let [2]([40000]i32, i32) a = [([2 repeat 40000], 9) repeat 2]; }\n\
         fn g() { let [2]S a = [S(a = [2 repeat 40000], n = 1) repeat 2]; }\n\
         fn h() { let [2][2][40000]i32 a = [[[2 repeat 40000], [3 repeat 40000]] repeat 2]; }",
    );
    for name in ["f", "g", "h"] {
        let body = function_ir(&ir, name);
        assert!(
            !body.contains("store { ") && !body.contains("store ["),
            "{body}"
        );
        assert!(body.contains("store i32 2"), "{body}");
    }
}

/// `+`, `-` and `*` are checked by LLVM's intrinsics, which give the result
/// too: nothing is computed twice, at any width.
#[test]
fn overflow_intrinsics_give_the_result() {
    for (ty, expr, intrinsic, plain) in [
        ("u64", "a * b", "llvm.umul.with.overflow.i64", " mul "),
        ("i64", "a * b", "llvm.smul.with.overflow.i64", " mul "),
        ("i32", "a + b", "llvm.sadd.with.overflow.i32", " add "),
        ("i10", "a - b", "llvm.ssub.with.overflow.i10", " sub "),
        ("i32", "-a", "llvm.ssub.with.overflow.i32", " sub "),
        ("u64", "a + b", "llvm.uadd.with.overflow.i64", " add "),
        ("u10", "a - b", "llvm.usub.with.overflow.i10", " sub "),
        (
            "u8388607",
            "a + b",
            "llvm.uadd.with.overflow.i8388607",
            " add ",
        ),
        (
            "u8388607",
            "a - b",
            "llvm.usub.with.overflow.i8388607",
            " sub ",
        ),
        (
            "u8388608",
            "a + b",
            "llvm.uadd.with.overflow.i8388608",
            " add ",
        ),
        (
            "u8388608",
            "a - b",
            "llvm.usub.with.overflow.i8388608",
            " sub ",
        ),
        (
            "i8388608",
            "a + b",
            "llvm.sadd.with.overflow.i8388608",
            " add ",
        ),
        (
            "i8388608",
            "a - b",
            "llvm.ssub.with.overflow.i8388608",
            " sub ",
        ),
    ] {
        let ir = ir_for(&format!(
            "fn f({ty} a, {ty} b) -> {ty} {{ return {expr}; }}"
        ));
        let body = function_ir(&ir, "f");
        assert!(body.contains(intrinsic), "{ty} {expr}: {body}");
        assert!(!body.contains(plain), "{ty} {expr}: {body}");
    }
}
