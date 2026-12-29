//! LLVM implementation of the backend contract. This module only consumes MIR.

use std::collections::HashMap;
use std::num::NonZero;
use std::sync::Arc;

use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::basic_block::BasicBlock as LlvmBlock;
use inkwell::builder::{Builder, BuilderError};
use inkwell::context::Context;
use inkwell::intrinsics::Intrinsic;
use inkwell::module::{FlagBehavior, Module};
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine,
};
use inkwell::types::{
    BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FloatType, IntType, StructType,
};
use inkwell::values::{
    AggregateValueEnum, BasicMetadataValueEnum, BasicValueEnum, FloatValue, FunctionValue,
    IntValue, PointerValue,
};
use inkwell::{AddressSpace, FloatPredicate, IntPredicate, OptimizationLevel};
use num_bigint::{BigInt, Sign};

use crate::backend::contract::{
    Artifact, ArtifactKind, Backend, BackendError, CodegenOptions, OutputRequest, RelocationModel,
};
use crate::backend::prepare::{Symbols, prepare_program};
use crate::index::Idx;
use crate::middle::ids::DefId;
use crate::middle::mir::typing;
use crate::middle::mir::verify::verify_program;
use crate::middle::mir::{
    BasicBlock, BinOp, Body, CastKind, ConstValue, Constant, CopyElements, FnSig, Local, MirPhase,
    MirProgram, Operand, Place, ProjectionElem, RETURN_PLACE, Rvalue, StatementKind, SwitchTargets,
    TerminatorKind, UnOp,
};
use crate::middle::target::TargetSpec;
use crate::types::{MAX_INT_WIDTH, StructId, StructTable, Type};

/// Native LLVM backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct LlvmBackend;

impl Backend for LlvmBackend {
    fn name(&self) -> &'static str {
        "llvm"
    }

    fn emit(
        &self,
        program: &MirProgram,
        target: &TargetSpec,
        options: CodegenOptions,
        outputs: &[OutputRequest],
    ) -> Result<Vec<Artifact>, BackendError> {
        if let Some(body) = program
            .bodies()
            .find(|body| body.phase() != MirPhase::Runtime)
        {
            return Err(BackendError::InvalidMir(format!(
                "`{}` is in phase `{}`; LLVM requires Runtime MIR",
                program.fn_name(body.def_id()),
                body.phase()
            )));
        }
        let prepared = prepare_program(program)?;
        verify_program(&prepared, target)
            .map_err(|errors| BackendError::InvalidMir(errors.to_string()))?;

        let initialization = |error: String| BackendError::Initialization(error);
        Target::initialize_native(&InitializationConfig::default()).map_err(initialization)?;
        let triple = TargetMachine::get_default_triple();
        let llvm_target =
            Target::from_triple(&triple).map_err(|error| initialization(error.to_string()))?;
        let machine = llvm_target
            .create_target_machine(
                &triple,
                &TargetMachine::get_host_cpu_name().to_string(),
                &TargetMachine::get_host_cpu_features().to_string(),
                optimization_level(options.optimization),
                reloc_mode(options.relocation_model),
                CodeModel::Default,
            )
            .ok_or_else(|| initialization("could not create host target machine".to_owned()))?;
        let pointer_width = machine.get_target_data().get_pointer_byte_size(None) * 8;
        if pointer_width != target.pointer_width() {
            return Err(BackendError::TargetMismatch(format!(
                "MIR target has {}-bit pointers, LLVM host target has {pointer_width}-bit pointers",
                target.pointer_width()
            )));
        }

        let context = Context::create();
        let module = context.create_module("xenon");
        module.set_triple(&triple);
        module.set_data_layout(&machine.get_target_data().get_data_layout());
        set_pic_flags(&context, &module, options.relocation_model);
        let mut generator = MirCodegen::new(&context, module, target, &prepared)?;
        for body in prepared.bodies() {
            generator.compile_body(body)?;
        }
        let module = generator.module;
        module
            .verify()
            .map_err(|error| BackendError::InvalidMir(error.to_string()))?;
        if options.optimization > 0 {
            let pipeline = format!("default<O{}>", options.optimization.min(3));
            module
                .run_passes(&pipeline, &machine, PassBuilderOptions::create())
                .map_err(|error| invalid_mir(format!("LLVM optimization failed: {error}")))?;
        }

        outputs
            .iter()
            .map(|output| {
                match output.kind {
                    ArtifactKind::LlvmIr => module.print_to_file(&output.path),
                    ArtifactKind::Object => {
                        machine.write_to_file(&module, FileType::Object, &output.path)
                    }
                }
                .map_err(|error| BackendError::Output(error.to_string()))?;
                Ok(Artifact {
                    kind: output.kind,
                    path: output.path.clone(),
                })
            })
            .collect()
    }
}

/// The largest array, in bytes, copied from static data when it holds one
/// value repeated.
const MAX_STATIC_FILL: u64 = 64 * 1024;

/// The LLVM relocation mode of `model`. PIE code is PIC code; the module
/// flags set by [`set_pic_flags`] tell LLVM it is for an executable.
fn reloc_mode(model: RelocationModel) -> RelocMode {
    match model {
        RelocationModel::Static => RelocMode::Static,
        RelocationModel::Pic | RelocationModel::Pie => RelocMode::PIC,
        RelocationModel::DynamicNoPic => RelocMode::DynamicNoPic,
    }
}

/// Records position independence in the module, as clang does: `PIC Level`
/// for PIC and PIE code, and `PIE Level` for PIE code, which lets LLVM
/// access the module's own symbols directly.
///
/// clang merges these flags with `Min`/`Max`, which inkwell does not expose.
/// Xenon emits a single module, so the merge behavior never applies; `Error`
/// keeps any future mismatch loud.
fn set_pic_flags<'ctx>(context: &'ctx Context, module: &Module<'ctx>, model: RelocationModel) {
    let level = context.i32_type().const_int(2, false);
    if matches!(model, RelocationModel::Pic | RelocationModel::Pie) {
        module.add_basic_value_flag("PIC Level", FlagBehavior::Error, level);
    }
    if model == RelocationModel::Pie {
        module.add_basic_value_flag("PIE Level", FlagBehavior::Error, level);
    }
}

fn optimization_level(level: u8) -> OptimizationLevel {
    match level {
        0 => OptimizationLevel::None,
        1 => OptimizationLevel::Less,
        2 => OptimizationLevel::Default,
        _ => OptimizationLevel::Aggressive,
    }
}

/// Translates the MIR bodies of one program into an LLVM module.
///
/// Every local lives in a stack slot; LLVM's `mem2reg` promotes them.
struct MirCodegen<'ctx, 'a> {
    context: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    target: &'a TargetSpec,
    functions: HashMap<DefId, FunctionValue<'ctx>>,
    function_abi: HashMap<DefId, FunctionAbi>,
    /// The struct definitions of the program being compiled.
    structs: Arc<StructTable>,
    /// The named LLVM type of every struct.
    struct_types: HashMap<StructId, StructType<'ctx>>,
    /// The stack slots of the body being compiled.
    local_slots: HashMap<Local, PointerValue<'ctx>>,
    /// The global holding each distinct byte string of the program.
    byte_strings: std::cell::RefCell<HashMap<Arc<[u8]>, PointerValue<'ctx>>>,
    /// The operation the last `Overflows` computed along with its check.
    computed: std::cell::Cell<Option<Computed<'ctx>>>,
}

/// An operation an overflow intrinsic gave the wrapped result of. The
/// operation itself comes after the check, and takes that result rather
/// than computing it again.
#[derive(Debug, Clone)]
struct Computed<'ctx> {
    op: BinOp,
    operands: (Operand, Operand),
    result: IntValue<'ctx>,
}

impl Computed<'_> {
    /// Whether `rvalue` is the operation.
    fn is(&self, rvalue: &Rvalue) -> bool {
        match rvalue {
            Rvalue::BinaryOp(op, operands) => *op == self.op && **operands == self.operands,
            Rvalue::UnaryOp(UnOp::Neg, operand) => {
                let (zero, negated) = &self.operands;
                self.op == BinOp::Sub
                    && negated == operand
                    && matches!(zero, Operand::Constant(zero)
                        if zero.value == ConstValue::Int(BigInt::ZERO))
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum IntExtension {
    Sign,
    Zero,
}

#[derive(Debug, Clone, Copy)]
enum CAbi {
    NoNarrowExtensions,
    NarrowExtensions,
    RiscV64,
}

const HOST_C_ABI: CAbi = if cfg!(all(target_arch = "riscv64", not(target_os = "windows"))) {
    CAbi::RiscV64
} else if cfg!(any(
    all(target_arch = "x86_64", not(target_os = "windows")),
    all(target_arch = "aarch64", target_vendor = "apple"),
    all(target_arch = "riscv32", not(target_os = "windows")),
)) {
    CAbi::NarrowExtensions
} else {
    CAbi::NoNarrowExtensions
};

impl IntExtension {
    fn attribute(self) -> u32 {
        Attribute::get_named_enum_kind_id(match self {
            Self::Sign => "signext",
            Self::Zero => "zeroext",
        })
    }
}

#[derive(Debug)]
struct FunctionAbi {
    params: Vec<Option<IntExtension>>,
    result: Option<IntExtension>,
}

impl FunctionAbi {
    fn from_signature(signature: &FnSig, is_extern: bool) -> Self {
        Self::with_c_abi(signature, is_extern, HOST_C_ABI)
    }

    fn with_c_abi(signature: &FnSig, is_extern: bool, c_abi: CAbi) -> Self {
        Self {
            params: signature
                .inputs
                .iter()
                .map(|ty| {
                    if is_extern {
                        c_abi.extension(ty)
                    } else {
                        int_extension(ty)
                    }
                })
                .collect(),
            result: if is_extern {
                c_abi.extension(&signature.output)
            } else {
                int_extension(&signature.output)
            },
        }
    }
}

impl CAbi {
    fn extension(self, ty: &Type) -> Option<IntExtension> {
        match self {
            Self::NoNarrowExtensions => None,
            Self::NarrowExtensions => int_extension(ty),
            Self::RiscV64 if matches!(ty, Type::Int(32) | Type::UInt(32)) => {
                Some(IntExtension::Sign)
            }
            Self::RiscV64 => int_extension(ty),
        }
    }
}

fn int_extension(ty: &Type) -> Option<IntExtension> {
    match ty {
        Type::Bool => Some(IntExtension::Zero),
        Type::Int(width) if (1..32).contains(width) => Some(IntExtension::Sign),
        Type::UInt(width) if (1..32).contains(width) => Some(IntExtension::Zero),
        _ => None,
    }
}

impl<'ctx, 'a> MirCodegen<'ctx, 'a> {
    fn new(
        context: &'ctx Context,
        module: Module<'ctx>,
        target: &'a TargetSpec,
        program: &MirProgram,
    ) -> Result<Self, BackendError> {
        let mut this = Self {
            context,
            module,
            builder: context.create_builder(),
            target,
            functions: HashMap::new(),
            function_abi: HashMap::new(),
            structs: program.structs().clone(),
            struct_types: HashMap::new(),
            local_slots: HashMap::new(),
            byte_strings: std::cell::RefCell::default(),
            computed: std::cell::Cell::default(),
        };
        this.declare_structs()?;
        this.declare_functions(program)?;
        Ok(this)
    }

    /// Declares a named LLVM type for every struct, then gives each its
    /// fields: a field may refer to a struct declared after its own.
    ///
    /// A struct without data is the empty LLVM struct instead, like every
    /// other zero-sized value. Its fields may form an enormous tree, which
    /// LLVM would walk leaf by leaf to pass or copy a value.
    fn declare_structs(&mut self) -> Result<(), BackendError> {
        let structs = self.structs.clone();
        let empty = self.context.struct_type(&[], false);
        for (id, def) in structs.iter_enumerated() {
            let ty = if structs.ty(id).is_zero_sized(&structs) {
                empty
            } else {
                self.context.opaque_struct_type(&def.name)
            };
            self.struct_types.insert(id, ty);
        }
        for (id, def) in structs.iter_enumerated() {
            if self.struct_types[&id] == empty {
                continue;
            }
            let fields = def
                .fields
                .iter()
                .map(|field| self.llvm_type(&field.ty))
                .collect::<Result<Vec<_>, _>>()?;
            self.struct_types[&id].set_body(&fields, false);
        }
        Ok(())
    }

    fn declare_functions(&mut self, program: &MirProgram) -> Result<(), BackendError> {
        let symbols = Symbols::for_program(program);
        for (id, declaration) in program.decls().iter_enumerated() {
            let is_extern = program
                .metadata(id)
                .is_some_and(|metadata| metadata.is_extern);
            let params = declaration
                .sig
                .inputs
                .iter()
                .map(|ty| self.llvm_type(ty).map(BasicMetadataTypeEnum::from))
                .collect::<Result<Vec<_>, _>>()?;
            let function_type = if is_extern && declaration.sig.output.is_unit() {
                self.context.void_type().fn_type(&params, false)
            } else {
                self.llvm_type(&declaration.sig.output)?
                    .fn_type(&params, false)
            };
            let name = symbols
                .name(id)
                .ok_or_else(|| invalid_mir(format!("missing symbol for function {id}")))?;
            // TODO: mark `&T` parameters `readonly` and `&mut T` parameters
            // `noalias`. Neither is sound yet: a `&T` can be turned into a
            // `*mut T` through pointer casts and written, and nothing stops
            // two live `&mut T` from aliasing. They become sound once
            // "writing through a pointer derived from a `&T` is undefined
            // behavior" is adopted together with `unsafe`, and the borrow
            // check rules out aliasing `&mut T`.
            let function = self.module.add_function(name, function_type, None);
            let abi = FunctionAbi::from_signature(&declaration.sig, is_extern);
            for (index, extension) in abi.params.iter().enumerate() {
                if let Some(extension) = extension {
                    function.add_attribute(
                        AttributeLoc::Param(index as u32),
                        self.context.create_enum_attribute(extension.attribute(), 0),
                    );
                }
            }
            if let Some(extension) = abi.result {
                function.add_attribute(
                    AttributeLoc::Return,
                    self.context.create_enum_attribute(extension.attribute(), 0),
                );
            }
            self.functions.insert(id, function);
            self.function_abi.insert(id, abi);
        }
        Ok(())
    }

    fn compile_body(&mut self, body: &Body) -> Result<(), BackendError> {
        let function = self.function(body.def_id())?;
        let blocks: Vec<LlvmBlock<'ctx>> = body
            .basic_blocks()
            .iter()
            .map(|_| self.context.append_basic_block(function, "bb"))
            .collect();
        let entry = *blocks
            .first()
            .ok_or_else(|| invalid_mir("function has no entry block".to_owned()))?;

        self.builder.position_at_end(entry);
        self.local_slots.clear();
        for (local, decl) in body.local_decls().iter_enumerated() {
            let slot = self
                .builder
                .build_alloca(self.llvm_type(&decl.ty)?, &local.to_string())
                .map_err(llvm_error("alloca local"))?;
            self.local_slots.insert(local, slot);
        }
        for (parameter, local) in function.get_param_iter().zip(body.args_iter()) {
            self.builder
                .build_store(self.local_slots[&local], parameter)
                .map_err(llvm_error("store parameter"))?;
        }

        // What the check that leads to a block computed. The operands are
        // still the same at its first statement, and only there.
        let mut checked: HashMap<BasicBlock, Computed<'ctx>> = HashMap::new();
        for (block, data) in body.basic_blocks().iter_enumerated() {
            self.builder.position_at_end(blocks[block.index()]);
            let mut computed = checked.remove(&block);
            for statement in &data.statements {
                self.computed.take();
                let computed = computed.take();
                match &statement.kind {
                    StatementKind::Assign(assign) => {
                        let (place, rvalue) = &**assign;
                        match rvalue {
                            // The elements are written after.
                            Rvalue::Unfilled(_) => continue,
                            Rvalue::Use(Operand::Constant(constant))
                                if matches!(constant.value, ConstValue::Repeat(_)) =>
                            {
                                let destination = self.place_ptr(place, body)?;
                                self.fill(destination, constant)?;
                                continue;
                            }
                            _ => {}
                        }
                        let value = match computed {
                            Some(computed) if computed.is(rvalue) => computed.result.into(),
                            _ => self.rvalue(rvalue, body)?,
                        };
                        let destination = self.place_ptr(place, body)?;
                        self.builder
                            .build_store(destination, value)
                            .map_err(llvm_error("store assignment"))?;
                    }
                    StatementKind::CopyElements(copy) => self.copy_elements(copy, body)?,
                    // Every local has a slot for the whole function.
                    StatementKind::StorageLive(_)
                    | StatementKind::StorageDead(_)
                    | StatementKind::Nop => {}
                }
            }
            if let (Some(computed), TerminatorKind::Assert { target, .. }) =
                (self.computed.take(), &data.terminator.kind)
                && body.basic_blocks().predecessors()[*target].len() == 1
            {
                checked.insert(*target, computed);
            }
            self.terminator(&data.terminator.kind, body, &blocks)?;
        }
        Ok(())
    }

    fn terminator(
        &mut self,
        terminator: &TerminatorKind,
        body: &Body,
        blocks: &[LlvmBlock<'ctx>],
    ) -> Result<(), BackendError> {
        let block = |target: &BasicBlock| blocks[target.index()];
        match terminator {
            TerminatorKind::Goto { target } => {
                self.builder
                    .build_unconditional_branch(block(target))
                    .map_err(llvm_error("branch"))?;
            }
            TerminatorKind::SwitchInt { discr, targets } => {
                let value = self.operand(discr, body)?.into_int_value();
                self.switch(value, targets, blocks)?;
            }
            TerminatorKind::Call {
                func,
                args,
                destination,
                target,
            } => {
                let callee = self.function(*func)?;
                let values = args
                    .iter()
                    .map(|arg| self.operand(arg, body).map(BasicMetadataValueEnum::from))
                    .collect::<Result<Vec<_>, _>>()?;
                let call = self
                    .builder
                    .build_call(callee, &values, "call")
                    .map_err(llvm_error("call"))?;
                let abi = self
                    .function_abi
                    .get(func)
                    .ok_or_else(|| invalid_mir(format!("missing ABI for function {func}")))?;
                for (index, extension) in abi.params.iter().enumerate() {
                    if let Some(extension) = extension {
                        call.add_attribute(
                            AttributeLoc::Param(index as u32),
                            self.context.create_enum_attribute(extension.attribute(), 0),
                        );
                    }
                }
                if let Some(extension) = abi.result {
                    call.add_attribute(
                        AttributeLoc::Return,
                        self.context.create_enum_attribute(extension.attribute(), 0),
                    );
                }
                if let Some(value) = call.try_as_basic_value().basic() {
                    let place = self.place_ptr(destination, body)?;
                    self.builder
                        .build_store(place, value)
                        .map_err(llvm_error("store call result"))?;
                }
                match target {
                    Some(target) => self.builder.build_unconditional_branch(block(target)),
                    None => self.builder.build_unreachable(),
                }
                .map_err(llvm_error("call continuation"))?;
            }
            TerminatorKind::Assert {
                cond,
                expected,
                kind: _,
                target,
            } => {
                let condition = self.operand(cond, body)?.into_int_value();
                let condition = if *expected {
                    condition
                } else {
                    self.builder
                        .build_not(condition, "assert.not")
                        .map_err(llvm_error("assert condition"))?
                };
                let function = self.function(body.def_id())?;
                let trap = self.context.append_basic_block(function, "assert.fail");
                self.builder
                    .build_conditional_branch(condition, block(target), trap)
                    .map_err(llvm_error("assert branch"))?;
                self.builder.position_at_end(trap);
                self.build_trap()?;
            }
            TerminatorKind::Return => {
                let return_type = self.llvm_type(body.return_ty())?;
                let value = self
                    .builder
                    .build_load(return_type, self.local_slots[&RETURN_PLACE], "return")
                    .map_err(llvm_error("load return value"))?;
                self.builder
                    .build_return(Some(&value))
                    .map_err(llvm_error("return"))?;
            }
            TerminatorKind::Unreachable => {
                self.builder
                    .build_unreachable()
                    .map_err(llvm_error("unreachable"))?;
            }
            TerminatorKind::EndOfBody => {
                return Err(invalid_mir(
                    "Runtime MIR contains end-of-body terminator".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Aborts the program: calls `llvm.trap` and ends the block.
    fn build_trap(&self) -> Result<(), BackendError> {
        let trap = self.module.get_function("llvm.trap").unwrap_or_else(|| {
            let ty = self.context.void_type().fn_type(&[], false);
            self.module.add_function("llvm.trap", ty, None)
        });
        self.builder
            .build_call(trap, &[], "")
            .map_err(llvm_error("trap call"))?;
        self.builder
            .build_unreachable()
            .map_err(llvm_error("trap unreachable"))?;
        Ok(())
    }

    fn switch(
        &self,
        discr: IntValue<'ctx>,
        targets: &SwitchTargets,
        blocks: &[LlvmBlock<'ctx>],
    ) -> Result<(), BackendError> {
        let cases: Vec<_> = targets
            .iter()
            .map(|(value, target)| {
                (
                    bigint_constant(discr.get_type(), value),
                    blocks[target.index()],
                )
            })
            .collect();
        self.builder
            .build_switch(discr, blocks[targets.otherwise().index()], &cases)
            .map_err(llvm_error("switch"))?;
        Ok(())
    }

    fn rvalue(&self, rvalue: &Rvalue, body: &Body) -> Result<BasicValueEnum<'ctx>, BackendError> {
        match rvalue {
            Rvalue::Use(operand) => self.operand(operand, body),
            Rvalue::UnaryOp(op, operand) => {
                let value = self.operand(operand, body)?;
                let ty = operand_type(operand, body, &self.structs)?;
                self.unary(*op, value, &ty)
            }
            Rvalue::BinaryOp(op, operands) => {
                let (lhs, rhs) = &**operands;
                let ty = operand_type(lhs, body, &self.structs)?;
                let rhs_ty = operand_type(rhs, body, &self.structs)?;
                self.binary(
                    *op,
                    self.operand(lhs, body)?,
                    self.operand(rhs, body)?,
                    &ty,
                    &rhs_ty,
                )
            }
            Rvalue::Overflows(op, operands) => {
                let (lhs, rhs) = &**operands;
                let ty = operand_type(lhs, body, &self.structs)?;
                let lhs = self.operand(lhs, body)?.into_int_value();
                let rhs = self.operand(rhs, body)?.into_int_value();
                let (result, overflows) = self.overflows(*op, lhs, rhs, &ty)?;
                self.computed.set(result.map(|result| Computed {
                    op: *op,
                    operands: (**operands).clone(),
                    result,
                }));
                Ok(overflows.into())
            }
            Rvalue::Cast(kind, operand, target) => {
                let value = self.operand(operand, body)?;
                self.cast(
                    *kind,
                    value,
                    &*operand_type(operand, body, &self.structs)?,
                    target,
                )
            }
            Rvalue::CastLoses(kind, operand, target) => {
                let value = self.operand(operand, body)?;
                self.cast_loses(
                    *kind,
                    value,
                    &*operand_type(operand, body, &self.structs)?,
                    target,
                )
                .map(Into::into)
            }
            Rvalue::AddressOf(_, _, place) => match self.place_address(place, body)? {
                (pointer, None) => Ok(pointer.into()),
                // A slice: the first element and the length.
                (pointer, Some(len)) => self.tuple(
                    &Type::slice(Type::Bool, crate::types::Mutability::Not),
                    vec![pointer.into(), len.into()],
                ),
            },
            Rvalue::Unfilled(ty) => Err(invalid_mir(format!("`{ty}` has no value to compute"))),
            Rvalue::Aggregate(_, operands) => {
                let ty = typing::rvalue_ty(rvalue, body, &self.structs)
                    .map_err(|error| invalid_mir(error.to_string()))?;
                let elems = operands
                    .iter()
                    .map(|operand| self.operand(operand, body))
                    .collect::<Result<Vec<_>, _>>()?;
                self.tuple(&ty, elems)
            }
        }
    }

    /// Builds a value of the tuple, struct, or array type `ty` from its elements.
    fn tuple(
        &self,
        ty: &Type,
        elems: Vec<BasicValueEnum<'ctx>>,
    ) -> Result<BasicValueEnum<'ctx>, BackendError> {
        if matches!(ty, Type::Array(..)) {
            let array_ty = self.llvm_type(ty)?.into_array_type();
            if ty.is_zero_sized(&self.structs) {
                return Ok(array_ty.const_zero().into());
            }
            let mut value: AggregateValueEnum<'ctx> = array_ty.get_poison().into();
            for (index, elem) in elems.into_iter().enumerate() {
                value = self
                    .builder
                    .build_insert_value(value, elem, index as u32, "array")
                    .map_err(llvm_error("insert array element"))?;
            }
            return Ok(value.into_array_value().into());
        }
        let struct_ty = self.llvm_type(ty)?.into_struct_type();
        // A struct without data has no room for its elements, which have
        // no data either.
        if struct_ty.count_fields() == 0 {
            return Ok(struct_ty.const_zero().into());
        }
        let mut value: AggregateValueEnum<'ctx> = struct_ty.get_poison().into();
        for (index, elem) in elems.into_iter().enumerate() {
            value = self
                .builder
                .build_insert_value(value, elem, index as u32, "tuple")
                .map_err(llvm_error("insert tuple element"))?;
        }
        Ok(value.into_struct_value().into())
    }

    fn unary(
        &self,
        op: UnOp,
        value: BasicValueEnum<'ctx>,
        ty: &Type,
    ) -> Result<BasicValueEnum<'ctx>, BackendError> {
        let value = match (op, value) {
            (UnOp::Neg, BasicValueEnum::IntValue(value)) => {
                self.builder.build_int_neg(value, "neg").map(Into::into)
            }
            (UnOp::Neg, BasicValueEnum::FloatValue(value)) => {
                self.builder.build_float_neg(value, "fneg").map(Into::into)
            }
            (UnOp::Not, BasicValueEnum::IntValue(value)) if ty.is_bool() => {
                let zero = value.get_type().const_zero();
                self.builder
                    .build_int_compare(IntPredicate::EQ, value, zero, "not")
                    .map(Into::into)
            }
            (UnOp::Not, BasicValueEnum::IntValue(value)) => {
                self.builder.build_not(value, "bitnot").map(Into::into)
            }
            _ => return Err(unsupported(format!("unary operation {op:?} on `{ty}`"))),
        };
        value.map_err(llvm_error("unary operation"))
    }

    /// Lowers a binary operation whose left operand has MIR type `ty` and
    /// right operand `rhs_ty`; they differ only for shifts.
    fn binary(
        &self,
        op: BinOp,
        lhs: BasicValueEnum<'ctx>,
        rhs: BasicValueEnum<'ctx>,
        ty: &Type,
        rhs_ty: &Type,
    ) -> Result<BasicValueEnum<'ctx>, BackendError> {
        let unsupported_op = || unsupported(format!("operator {op:?} on `{ty}`"));
        let builder = &self.builder;
        let value = match (lhs, rhs) {
            (BasicValueEnum::FloatValue(lhs), BasicValueEnum::FloatValue(rhs)) => match op {
                BinOp::Add => builder.build_float_add(lhs, rhs, "fadd").map(Into::into),
                BinOp::Sub => builder.build_float_sub(lhs, rhs, "fsub").map(Into::into),
                BinOp::Mul => builder.build_float_mul(lhs, rhs, "fmul").map(Into::into),
                BinOp::Div => builder.build_float_div(lhs, rhs, "fdiv").map(Into::into),
                BinOp::Rem => builder.build_float_rem(lhs, rhs, "frem").map(Into::into),
                _ => {
                    let predicate = float_predicate(op).ok_or_else(unsupported_op)?;
                    builder
                        .build_float_compare(predicate, lhs, rhs, "fcmp")
                        .map(Into::into)
                }
            },
            // Pointers only compare for equality, as addresses.
            (BasicValueEnum::PointerValue(lhs), BasicValueEnum::PointerValue(rhs)) => {
                let predicate = match op {
                    BinOp::Eq => IntPredicate::EQ,
                    BinOp::Ne => IntPredicate::NE,
                    _ => return Err(unsupported_op()),
                };
                let int_type = self.int_type(self.target.pointer_width())?;
                let lhs = builder
                    .build_ptr_to_int(lhs, int_type, "ptr.lhs")
                    .map_err(llvm_error("pointer comparison cast"))?;
                let rhs = builder
                    .build_ptr_to_int(rhs, int_type, "ptr.rhs")
                    .map_err(llvm_error("pointer comparison cast"))?;
                builder
                    .build_int_compare(predicate, lhs, rhs, "ptr.cmp")
                    .map(Into::into)
            }
            (BasicValueEnum::IntValue(lhs), BasicValueEnum::IntValue(rhs)) => {
                let signed = ty.is_signed_integer();
                // MIR allows a shift amount of any integer type, extended by
                // its own signedness.
                let rhs = if op.is_shift() && lhs.get_type() != rhs.get_type() {
                    builder
                        .build_int_cast_sign_flag(
                            rhs,
                            lhs.get_type(),
                            rhs_ty.is_signed_integer(),
                            "shift.amount",
                        )
                        .map_err(llvm_error("shift amount conversion"))?
                } else {
                    rhs
                };
                match op {
                    BinOp::Add | BinOp::AddWrapping => builder.build_int_add(lhs, rhs, "add"),
                    BinOp::Sub | BinOp::SubWrapping => builder.build_int_sub(lhs, rhs, "sub"),
                    BinOp::Mul | BinOp::MulWrapping => builder.build_int_mul(lhs, rhs, "mul"),
                    BinOp::Div if signed => builder.build_int_signed_div(lhs, rhs, "sdiv"),
                    BinOp::Div => builder.build_int_unsigned_div(lhs, rhs, "udiv"),
                    BinOp::Rem if signed => builder.build_int_signed_rem(lhs, rhs, "srem"),
                    BinOp::Rem => builder.build_int_unsigned_rem(lhs, rhs, "urem"),
                    BinOp::BitAnd => builder.build_and(lhs, rhs, "and"),
                    BinOp::BitOr => builder.build_or(lhs, rhs, "or"),
                    BinOp::BitXor => builder.build_xor(lhs, rhs, "xor"),
                    BinOp::Shl => builder.build_left_shift(lhs, rhs, "shl"),
                    BinOp::Shr => builder.build_right_shift(lhs, rhs, signed, "shr"),
                    // Runtime-check normalization expands `Pow` into a loop.
                    BinOp::Pow => return Err(unsupported_op()),
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let predicate = int_predicate(op, signed).ok_or_else(unsupported_op)?;
                        builder.build_int_compare(predicate, lhs, rhs, "cmp")
                    }
                }
                .map(Into::into)
            }
            _ => return Err(unsupported_op()),
        };
        value.map_err(llvm_error("binary operation"))
    }

    /// Whether `op` overflows the integer type `ty`, and its wrapped result
    /// if that was computed on the way.
    ///
    /// LLVM's `with.overflow` intrinsics do both, for `*` and signed `+`
    /// and `-`. Unsigned `+` and `-` are redone at twice the width instead:
    /// with the intrinsics, a sieve ran 30% slower on LLVM 18. (LLVM 23 no
    /// longer shows it: see the roadmap.)
    fn overflows(
        &self,
        op: BinOp,
        lhs: IntValue<'ctx>,
        rhs: IntValue<'ctx>,
        ty: &Type,
    ) -> Result<(Option<IntValue<'ctx>>, IntValue<'ctx>), BackendError> {
        let signed = ty.is_signed_integer();
        let name = match (op, signed) {
            (BinOp::Add, true) => "llvm.sadd.with.overflow",
            (BinOp::Sub, true) => "llvm.ssub.with.overflow",
            (BinOp::Mul, true) => "llvm.smul.with.overflow",
            (BinOp::Mul, false) => "llvm.umul.with.overflow",
            (BinOp::Add | BinOp::Sub, false) => {
                return Ok((None, self.unsigned_overflows(op, lhs, rhs)?));
            }
            _ => return Err(invalid_mir(format!("overflow check for {op:?}"))),
        };
        let intrinsic = Intrinsic::find(name)
            .and_then(|intrinsic| intrinsic.get_declaration(&self.module, &[lhs.get_type().into()]))
            .ok_or_else(|| unsupported(format!("no `{name}`")))?;
        let both = self
            .builder
            .build_call(intrinsic, &[lhs.into(), rhs.into()], "checked")
            .map_err(llvm_error("checked operation"))?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| invalid_mir(format!("`{name}` without a result")))?
            .into_struct_value();
        let part = |index, name| {
            self.builder
                .build_extract_value(both, index, name)
                .map(BasicValueEnum::into_int_value)
                .map_err(llvm_error("checked result"))
        };
        Ok((Some(part(0, "result")?), part(1, "overflow")?))
    }

    /// Whether the unsigned `lhs + rhs` or `lhs - rhs` overflows: the
    /// operation is redone at twice the width and compared with the
    /// narrowed result. Without an integer that wide, the wrapped sum is
    /// compared with an operand.
    fn unsigned_overflows(
        &self,
        op: BinOp,
        lhs: IntValue<'ctx>,
        rhs: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>, BackendError> {
        let builder = &self.builder;
        let compute = |lhs, rhs| {
            if op == BinOp::Add {
                builder.build_int_add(lhs, rhs, "overflow.add")
            } else {
                builder.build_int_sub(lhs, rhs, "overflow.sub")
            }
            .map_err(llvm_error("overflow operation"))
        };
        let compare = |predicate, lhs, rhs| {
            builder
                .build_int_compare(predicate, lhs, rhs, "overflow")
                .map_err(llvm_error("overflow comparison"))
        };
        let width = lhs.get_type().get_bit_width();
        if width > MAX_INT_WIDTH / 2 {
            return match op {
                BinOp::Add => compare(IntPredicate::ULT, compute(lhs, rhs)?, lhs),
                _ => compare(IntPredicate::ULT, lhs, rhs),
            };
        }
        let wide_type = self.int_type(width * 2)?;
        let extend = |value| {
            builder
                .build_int_z_extend(value, wide_type, "overflow.extend")
                .map_err(llvm_error("overflow operand extension"))
        };
        let wide_result = compute(extend(lhs)?, extend(rhs)?)?;
        let narrowed = builder
            .build_int_truncate(wide_result, lhs.get_type(), "overflow.narrow")
            .map_err(llvm_error("overflow truncation"))?;
        compare(IntPredicate::NE, wide_result, extend(narrowed)?)
    }

    /// The raw conversion of `value` from `source` to `target`; the
    /// runtime guard has already ruled out values it would change.
    fn cast(
        &self,
        kind: CastKind,
        value: BasicValueEnum<'ctx>,
        source: &Type,
        target: &Type,
    ) -> Result<BasicValueEnum<'ctx>, BackendError> {
        let target_type = self.llvm_type(target)?;
        let builder = &self.builder;
        let value = match kind {
            CastKind::IntToInt | CastKind::Truncate | CastKind::BoolToInt => {
                let value = value.into_int_value();
                let (from, to) = (
                    value.get_type().get_bit_width(),
                    target_type.into_int_type().get_bit_width(),
                );
                let target_type = target_type.into_int_type();
                if from == to {
                    return Ok(value.into());
                } else if from > to {
                    builder.build_int_truncate(value, target_type, "trunc")
                } else if source.is_signed_integer() {
                    builder.build_int_s_extend(value, target_type, "sext")
                } else {
                    builder.build_int_z_extend(value, target_type, "zext")
                }
                .map(Into::into)
            }
            CastKind::IntToFloat => {
                let value = value.into_int_value();
                return Ok(self
                    .int_to_float(value, source, target_type.into_float_type())?
                    .into());
            }
            CastKind::FloatToInt => {
                let value = value.into_float_value();
                return Ok(self
                    .float_to_int(value, target, target_type.into_int_type())?
                    .into());
            }
            CastKind::FloatToFloat => {
                let value = value.into_float_value();
                return Ok(self.convert_float(value, source, target)?.into());
            }
            CastKind::PtrToPtr => return Ok(value),
            CastKind::PtrToInt => builder
                .build_ptr_to_int(
                    value.into_pointer_value(),
                    target_type.into_int_type(),
                    "ptrtoint",
                )
                .map(Into::into),
            CastKind::IntToPtr => builder
                .build_int_to_ptr(
                    value.into_int_value(),
                    target_type.into_pointer_type(),
                    "inttoptr",
                )
                .map(Into::into),
            CastKind::SliceLength => {
                builder.build_extract_value(value.into_struct_value(), 1, "slice.length")
            }
            CastKind::SlicePointer => {
                builder.build_extract_value(value.into_struct_value(), 0, "slice.pointer")
            }
        };
        value.map_err(llvm_error("cast"))
    }

    /// Whether the cast of `value` from `source` to `target` would not
    /// represent it exactly. Never poison, whatever `value` holds: raw
    /// conversions that may be poison for out-of-range values are only
    /// selected when the value is in range.
    fn cast_loses(
        &self,
        kind: CastKind,
        value: BasicValueEnum<'ctx>,
        source: &Type,
        target: &Type,
    ) -> Result<IntValue<'ctx>, BackendError> {
        let builder = &self.builder;
        let bool_type = self.context.bool_type();
        let error = || llvm_error("cast check");
        match kind {
            CastKind::Truncate
            | CastKind::BoolToInt
            | CastKind::PtrToPtr
            | CastKind::PtrToInt
            | CastKind::IntToPtr
            | CastKind::SliceLength
            | CastKind::SlicePointer => Ok(bool_type.const_zero()),
            // Compare in a signed type one bit wider than both, which holds
            // every value of either.
            CastKind::IntToInt => {
                let value = value.into_int_value();
                let (min, max) = self.int_bounds(target)?;
                let width = value
                    .get_type()
                    .get_bit_width()
                    .max(self.int_width(target)?)
                    + 1;
                let wide_type = self.int_type(width)?;
                let wide = if source.is_signed_integer() {
                    builder.build_int_s_extend(value, wide_type, "cast.wide")
                } else {
                    builder.build_int_z_extend(value, wide_type, "cast.wide")
                }
                .map_err(error())?;
                let below = builder
                    .build_int_compare(
                        IntPredicate::SLT,
                        wide,
                        bigint_constant(wide_type, &min),
                        "cast.below",
                    )
                    .map_err(error())?;
                let above = builder
                    .build_int_compare(
                        IntPredicate::SGT,
                        wide,
                        bigint_constant(wide_type, &max),
                        "cast.above",
                    )
                    .map_err(error())?;
                builder
                    .build_or(below, above, "cast.loses")
                    .map_err(error())
            }
            // Lossy unless `min <= x < max + 1`, `x > -inf`, and `x` is
            // integral; NaN fails the ordered comparisons. `min` rounds to
            // `-inf` when the integer range exceeds the float's, so `x >= min`
            // alone would admit `-inf`.
            CastKind::FloatToInt => {
                let value = value.into_float_value();
                let float_type = value.get_type();
                let width = self.int_width(target)?;
                if width == 0 {
                    return builder
                        .build_float_compare(
                            FloatPredicate::UNE,
                            value,
                            float_type.const_zero(),
                            "cast.loses",
                        )
                        .map_err(error());
                }
                let (min, max) = self.int_bounds(target)?;
                let low = self.float_constant(float_type, &min)?;
                let high = self.float_constant(float_type, &(max + 1))?;
                let above_low = builder
                    .build_float_compare(FloatPredicate::OGE, value, low, "cast.above_low")
                    .map_err(error())?;
                let below_high = builder
                    .build_float_compare(FloatPredicate::OLT, value, high, "cast.below_high")
                    .map_err(error())?;
                let in_range = builder
                    .build_and(above_low, below_high, "cast.bounded")
                    .map_err(error())?;
                let in_range = builder
                    .build_and(in_range, self.above_neg_inf(value)?, "cast.in_range")
                    .map_err(error())?;
                let truncated = self.float_to_int(value, target, self.int_type(width)?)?;
                let back = self.int_to_float(truncated, target, float_type)?;
                let fractional = builder
                    .build_float_compare(FloatPredicate::UNE, back, value, "cast.fractional")
                    .map_err(error())?;
                self.select_loss(in_range, fractional)
            }
            // Lossy unless the rounded float is finite and below `max + 1`
            // (so it converts back without poison) and converts back to
            // `value`. A negative value can round to `-inf`.
            CastKind::IntToFloat => {
                let value = value.into_int_value();
                let float_type = self.llvm_type(target)?.into_float_type();
                let converted = self.int_to_float(value, source, float_type)?;
                let (_, max) = self.int_bounds(source)?;
                let high = self.float_constant(float_type, &(max + 1))?;
                let below_high = builder
                    .build_float_compare(FloatPredicate::OLT, converted, high, "cast.below_high")
                    .map_err(error())?;
                let in_range = builder
                    .build_and(below_high, self.above_neg_inf(converted)?, "cast.in_range")
                    .map_err(error())?;
                let back = self.float_to_int(converted, source, value.get_type())?;
                let rounded = builder
                    .build_int_compare(IntPredicate::NE, back, value, "cast.rounded")
                    .map_err(error())?;
                self.select_loss(in_range, rounded)
            }
            // Lossy if converting back changes a number; NaN stays NaN.
            CastKind::FloatToFloat => {
                let value = value.into_float_value();
                let converted = self.convert_float(value, source, target)?;
                let back = self.convert_float(converted, target, source)?;
                let changed = builder
                    .build_float_compare(FloatPredicate::UNE, back, value, "cast.changed")
                    .map_err(error())?;
                let is_number = builder
                    .build_float_compare(FloatPredicate::ORD, value, value, "cast.is_number")
                    .map_err(error())?;
                builder
                    .build_and(changed, is_number, "cast.loses")
                    .map_err(error())
            }
        }
    }

    /// `value > -inf`: false for `-inf` and NaN.
    fn above_neg_inf(&self, value: FloatValue<'ctx>) -> Result<IntValue<'ctx>, BackendError> {
        let neg_inf = value.get_type().const_float(f64::NEG_INFINITY);
        self.builder
            .build_float_compare(FloatPredicate::OGT, value, neg_inf, "cast.above_neg_inf")
            .map_err(llvm_error("cast check"))
    }

    /// `in_range ? loses : true`. A `select` ignores the arm it does not
    /// pick, so `loses` may be poison when `in_range` is false.
    fn select_loss(
        &self,
        in_range: IntValue<'ctx>,
        loses: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>, BackendError> {
        let always = self.context.bool_type().const_all_ones();
        self.builder
            .build_select(in_range, loses, always, "cast.loses")
            .map(BasicValueEnum::into_int_value)
            .map_err(llvm_error("cast check"))
    }

    /// Converts an integer of type `source` to a float, rounding to nearest.
    fn int_to_float(
        &self,
        value: IntValue<'ctx>,
        source: &Type,
        float_type: FloatType<'ctx>,
    ) -> Result<FloatValue<'ctx>, BackendError> {
        if source.is_signed_integer() {
            self.builder
                .build_signed_int_to_float(value, float_type, "sitofp")
        } else {
            self.builder
                .build_unsigned_int_to_float(value, float_type, "uitofp")
        }
        .map_err(llvm_error("int to float conversion"))
    }

    /// Converts a float to an integer of type `target`, rounding toward
    /// zero; poison if the result does not fit.
    fn float_to_int(
        &self,
        value: FloatValue<'ctx>,
        target: &Type,
        int_type: IntType<'ctx>,
    ) -> Result<IntValue<'ctx>, BackendError> {
        if target.is_signed_integer() {
            self.builder
                .build_float_to_signed_int(value, int_type, "fptosi")
        } else {
            self.builder
                .build_float_to_unsigned_int(value, int_type, "fptoui")
        }
        .map_err(llvm_error("float to int conversion"))
    }

    /// Converts a float between float types, rounding to nearest. LLVM only
    /// extends to wider and truncates to narrower types, so `f16` and
    /// `bf16` convert through `f32`.
    fn convert_float(
        &self,
        value: FloatValue<'ctx>,
        source: &Type,
        target: &Type,
    ) -> Result<FloatValue<'ctx>, BackendError> {
        if source == target {
            return Ok(value);
        }
        let target_type = self.llvm_type(target)?.into_float_type();
        let width = |ty: &Type| {
            ty.float_width()
                .ok_or_else(|| invalid_mir(format!("float conversion of `{ty}`")))
        };
        let builder = &self.builder;
        match width(source)?.cmp(&width(target)?) {
            std::cmp::Ordering::Less => builder.build_float_ext(value, target_type, "fpext"),
            std::cmp::Ordering::Greater => builder.build_float_trunc(value, target_type, "fptrunc"),
            std::cmp::Ordering::Equal => {
                let wide = builder
                    .build_float_ext(value, self.context.f32_type(), "fpext")
                    .map_err(llvm_error("float conversion"))?;
                builder.build_float_trunc(wide, target_type, "fptrunc")
            }
        }
        .map_err(llvm_error("float conversion"))
    }

    /// The float nearest to the integer `value`, infinite beyond the
    /// range of `float_type`. Exact for the powers of two and zero that
    /// bound cast checks.
    fn float_constant(
        &self,
        float_type: FloatType<'ctx>,
        value: &BigInt,
    ) -> Result<FloatValue<'ctx>, BackendError> {
        // The largest `f128` is below 2^16384.
        if value.bits() > 16385 {
            let infinity = if value.sign() == Sign::Minus {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
            return Ok(float_type.const_float(infinity));
        }
        let int_type = self.int_type(value.bits() as u32 + 1)?;
        self.builder
            .build_signed_int_to_float(bigint_constant(int_type, value), float_type, "bound")
            .map_err(llvm_error("float bound"))
    }

    /// The bit width of the integer type `ty` on the target.
    fn int_width(&self, ty: &Type) -> Result<u32, BackendError> {
        self.target
            .int_width(ty)
            .ok_or_else(|| invalid_mir(format!("`{ty}` is not an integer type")))
    }

    /// The inclusive range of the integer type `ty` on the target.
    fn int_bounds(&self, ty: &Type) -> Result<(BigInt, BigInt), BackendError> {
        self.target
            .int_bounds(ty)
            .ok_or_else(|| invalid_mir(format!("`{ty}` is not an integer type")))
    }

    fn operand(
        &self,
        operand: &Operand,
        body: &Body,
    ) -> Result<BasicValueEnum<'ctx>, BackendError> {
        match operand {
            Operand::Copy(place) => {
                let ty = typing::place_ty(place, body, &self.structs)
                    .map_err(|error| invalid_mir(error.to_string()))?;
                self.builder
                    .build_load(self.llvm_type(&ty)?, self.place_ptr(place, body)?, "load")
                    .map_err(llvm_error("load operand"))
            }
            Operand::Constant(constant) => self.constant(constant),
        }
    }

    fn constant(&self, constant: &Constant) -> Result<BasicValueEnum<'ctx>, BackendError> {
        let ty = self.llvm_type(&constant.ty)?;
        Ok(match &constant.value {
            ConstValue::Bool(value) => ty
                .into_int_type()
                .const_int(u64::from(*value), false)
                .into(),
            ConstValue::Int(_) if constant.ty.is_zero_sized(&self.structs) => ty.const_zero(),
            ConstValue::Int(value) => bigint_constant(ty.into_int_type(), value).into(),
            ConstValue::Float(value) => ty.into_float_type().const_float(*value).into(),
            ConstValue::Address(value) => {
                let address = bigint_constant(self.int_type(self.target.pointer_width())?, value);
                self.builder
                    .build_int_to_ptr(address, ty.into_pointer_type(), "address")
                    .map_err(llvm_error("address constant conversion"))?
                    .into()
            }
            ConstValue::ZeroSized | ConstValue::ArrayZero => ty.const_zero(),
            // However many elements without data it repeats.
            ConstValue::Repeat(_) if constant.ty.is_zero_sized(&self.structs) => ty.const_zero(),
            ConstValue::Repeat(_) => {
                let (elem, len) = repeated(constant)?;
                self.repeated_constant(&elem, len)?
            }
            ConstValue::Bytes(bytes) => {
                let length = self
                    .int_type(self.target.pointer_width())?
                    .const_int(bytes.len() as u64, false);
                self.slice_type()
                    .const_named_struct(&[self.byte_string(bytes).into(), length.into()])
                    .into()
            }
            ConstValue::Tuple(_) => {
                let elems = constant
                    .elems(&self.structs)
                    .ok_or_else(|| invalid_mir(format!("malformed tuple constant `{constant}`")))?
                    .iter()
                    .map(|elem| self.constant(elem))
                    .collect::<Result<Vec<_>, _>>()?;
                return self.tuple(&constant.ty, elems);
            }
        })
    }

    /// The address of a private, read-only global holding `bytes`, one per
    /// distinct byte string.
    fn byte_string(&self, bytes: &Arc<[u8]>) -> PointerValue<'ctx> {
        let mut strings = self.byte_strings.borrow_mut();
        if let Some(&pointer) = strings.get(bytes) {
            return pointer;
        }
        let value = self.context.const_string(bytes, false);
        let global = self.module.add_global(value.get_type(), None, "str");
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(inkwell::module::Linkage::Private);
        global.set_unnamed_addr(true);
        global.set_alignment(1);
        let pointer = global.as_pointer_value();
        strings.insert(bytes.clone(), pointer);
        pointer
    }

    /// The constant array of `len` times `elem`.
    fn repeated_constant(
        &self,
        elem: &Constant,
        len: u32,
    ) -> Result<BasicValueEnum<'ctx>, BackendError> {
        let value = self.constant(elem)?;
        let ty = value.get_type();
        let len = len as usize;
        Ok(match value {
            BasicValueEnum::ArrayValue(value) if value.is_null() => {
                ty.array_type(len as u32).const_zero()
            }
            BasicValueEnum::ArrayValue(value) => {
                ty.into_array_type().const_array(&vec![value; len])
            }
            BasicValueEnum::IntValue(value) if value.is_null() => {
                ty.array_type(len as u32).const_zero()
            }
            BasicValueEnum::IntValue(value) => ty.into_int_type().const_array(&vec![value; len]),
            BasicValueEnum::FloatValue(value) => {
                ty.into_float_type().const_array(&vec![value; len])
            }
            BasicValueEnum::PointerValue(value) => {
                ty.into_pointer_type().const_array(&vec![value; len])
            }
            BasicValueEnum::StructValue(value) => {
                ty.into_struct_type().const_array(&vec![value; len])
            }
            BasicValueEnum::VectorValue(_) | BasicValueEnum::ScalableVectorValue(_) => {
                return Err(invalid_mir(format!("`{}` is a vector", elem.ty)));
            }
        }
        .into())
    }

    /// Writes the array constant `constant`, one value repeated, to
    /// `destination`: `llvm.memset` when every byte of it is the same, else
    /// a copy of static data. An array of more than [`MAX_STATIC_FILL`]
    /// bytes is written by a loop, not to make the program as large as it.
    fn fill(
        &self,
        destination: PointerValue<'ctx>,
        constant: &Constant,
    ) -> Result<(), BackendError> {
        let (elem, len) = repeated(constant)?;
        let ty = self.llvm_type(&constant.ty)?;
        let layout = self.module.get_data_layout();
        let layout = inkwell::targets::TargetData::create(&layout.as_str().to_string_lossy());
        let bytes = layout.get_abi_size(&ty);
        if bytes == 0 {
            return Ok(());
        }
        let align = layout.get_abi_alignment(&ty);
        let usize_type = self.int_type(self.target.pointer_width())?;
        let size = usize_type.const_int(bytes, false);
        if let Some(byte) = self.repeated_byte(constant) {
            let byte = self
                .context
                .i8_type()
                .const_int(byte.unwrap_or(0).into(), false);
            self.builder
                .build_memset(destination, align, byte, size)
                .map_err(llvm_error("fill array"))?;
            return Ok(());
        }
        if bytes <= MAX_STATIC_FILL {
            let value = self.repeated_constant(&elem, len)?;
            let global = self.module.add_global(value.get_type(), None, "array");
            global.set_initializer(&value);
            global.set_constant(true);
            global.set_linkage(inkwell::module::Linkage::Private);
            global.set_unnamed_addr(true);
            global.set_alignment(align);
            self.builder
                .build_memcpy(destination, align, global.as_pointer_value(), align, size)
                .map_err(llvm_error("copy static array"))?;
            return Ok(());
        }
        let before = self
            .builder
            .get_insert_block()
            .ok_or_else(|| invalid_mir("statement outside of a block".to_owned()))?;
        let body = self.context.insert_basic_block_after(before, "fill");
        let after = self.context.insert_basic_block_after(body, "filled");
        self.builder
            .build_unconditional_branch(body)
            .map_err(llvm_error("fill loop"))?;
        self.builder.position_at_end(body);
        let index = self
            .builder
            .build_phi(usize_type, "fill.index")
            .map_err(llvm_error("fill index"))?;
        let at = index.as_basic_value().into_int_value();
        // SAFETY: the loop runs for the indices of the array only.
        let slot = unsafe {
            self.builder.build_in_bounds_gep(
                self.llvm_type(&elem.ty)?,
                destination,
                &[at],
                "fill.elem",
            )
        }
        .map_err(llvm_error("fill element"))?;
        self.store_constant(slot, &elem)?;
        let next = self
            .builder
            .build_int_nuw_add(at, usize_type.const_int(1, false), "fill.next")
            .map_err(llvm_error("fill step"))?;
        let done = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                next,
                usize_type.const_int(len.into(), false),
                "fill.done",
            )
            .map_err(llvm_error("fill test"))?;
        let end = self
            .builder
            .get_insert_block()
            .ok_or_else(|| invalid_mir("statement outside of a block".to_owned()))?;
        self.builder
            .build_conditional_branch(done, after, body)
            .map_err(llvm_error("fill loop"))?;
        index.add_incoming(&[(&usize_type.const_zero(), before), (&next, end)]);
        self.builder.position_at_end(after);
        Ok(())
    }

    /// Writes `constant` to `destination`, the arrays of one value in it
    /// with [`Self::fill`]: LLVM takes minutes to store a large array as one
    /// value.
    fn store_constant(
        &self,
        destination: PointerValue<'ctx>,
        constant: &Constant,
    ) -> Result<(), BackendError> {
        // Nothing to write, and its LLVM type may not have its parts.
        if constant.ty.is_zero_sized(&self.structs) {
            return Ok(());
        }
        fn holds_repeat(value: &ConstValue) -> bool {
            match value {
                ConstValue::Repeat(_) => true,
                ConstValue::Tuple(values) => values.iter().any(holds_repeat),
                _ => false,
            }
        }
        if let ConstValue::Repeat(_) = constant.value {
            return self.fill(destination, constant);
        }
        if !holds_repeat(&constant.value) {
            self.builder
                .build_store(destination, self.constant(constant)?)
                .map_err(llvm_error("store constant"))?;
            return Ok(());
        }
        let elems = constant
            .elems(&self.structs)
            .ok_or_else(|| invalid_mir(format!("malformed constant `{constant}`")))?;
        let ty = self.llvm_type(&constant.ty)?;
        let i32_type = self.context.i32_type();
        for (index, elem) in (0..).zip(&elems) {
            let indices = [i32_type.const_zero(), i32_type.const_int(index, false)];
            // SAFETY: `index` is that of a part of `ty`.
            let part = unsafe {
                self.builder
                    .build_in_bounds_gep(ty, destination, &indices, "part")
            }
            .map_err(llvm_error("constant part"))?;
            self.store_constant(part, elem)?;
        }
        Ok(())
    }

    /// The byte every byte of `constant` in memory is, if they are all the
    /// same: `Some(None)` when it has none, or only padding.
    fn repeated_byte(&self, constant: &Constant) -> Option<Option<u8>> {
        let same = |bytes: Vec<u8>| {
            let first = bytes.first().copied();
            bytes
                .iter()
                .all(|byte| Some(*byte) == first)
                .then_some(first)
        };
        match &constant.value {
            ConstValue::Bool(value) => Some(Some(u8::from(*value))),
            ConstValue::Int(value) => {
                let width = self.target.int_width(&constant.ty)?;
                // Stored in whole bytes, the bits past the width zero.
                let modulus = BigInt::from(1) << width;
                let bits: BigInt = ((value % &modulus) + &modulus) % &modulus;
                let (_, mut bytes) = bits.to_bytes_le();
                bytes.resize(width.div_ceil(8) as usize, 0);
                // The padding of an odd width is written as zeros too.
                if !matches!(width, 0 | 8 | 16 | 32 | 64 | 128) {
                    bytes.push(0);
                }
                same(bytes)
            }
            // A negative zero is not all zeros.
            ConstValue::Float(value) => (value.to_bits() == 0).then_some(Some(0)),
            ConstValue::Address(value) => (*value == BigInt::ZERO).then_some(Some(0)),
            ConstValue::ZeroSized => Some(None),
            ConstValue::ArrayZero => Some(Some(0)),
            ConstValue::Repeat(_) => self.repeated_byte(&repeated(constant).ok()?.0),
            ConstValue::Bytes(_) => None,
            ConstValue::Tuple(_) => {
                let elems = constant.elems(&self.structs)?;
                let bytes = elems.iter().map(|elem| self.repeated_byte(elem));
                let bytes = bytes.collect::<Option<Vec<_>>>()?;
                same(bytes.into_iter().flatten().collect())
            }
        }
    }

    /// Copies the elements of `copy.src` over those of `copy.dst`, as many,
    /// with `llvm.memmove` when they may overlap and `llvm.memcpy`
    /// otherwise.
    fn copy_elements(&self, copy: &CopyElements, body: &Body) -> Result<(), BackendError> {
        let (dst, len) = self.place_address(&copy.dst, body)?;
        let (src, _) = self.place_address(&copy.src, body)?;
        let elem = typing::place_ty(&copy.dst, body, &self.structs)
            .map_err(|error| invalid_mir(format!("copied elements: {error:?}")))?
            .elem_ty()
            .cloned()
            .ok_or_else(|| invalid_mir("copied places hold no elements".to_owned()))?;
        let len = len.ok_or_else(|| invalid_mir("copied elements have no length".to_owned()))?;
        let usize_type = len.get_type();
        let llvm_elem = self.llvm_type(&elem)?;
        let size = llvm_elem
            .size_of()
            .ok_or_else(|| invalid_mir(format!("`{elem}` has no size")))?;
        // Both places hold elements of this type, so their addresses have
        // its alignment.
        let layout = self.module.get_data_layout();
        let align = inkwell::targets::TargetData::create(&layout.as_str().to_string_lossy())
            .get_abi_alignment(&llvm_elem);
        let size = self
            .builder
            .build_int_cast_sign_flag(size, usize_type, false, "element.size")
            .map_err(llvm_error("element size"))?;
        let bytes = self
            .builder
            .build_int_nuw_mul(len, size, "copy.bytes")
            .map_err(llvm_error("copy size"))?;
        if copy.may_overlap {
            self.builder.build_memmove(dst, align, src, align, bytes)
        } else {
            self.builder.build_memcpy(dst, align, src, align, bytes)
        }
        .map_err(llvm_error("copy elements"))?;
        Ok(())
    }

    /// The address of `place`, loading every pointer it dereferences.
    fn place_ptr(&self, place: &Place, body: &Body) -> Result<PointerValue<'ctx>, BackendError> {
        Ok(self.place_address(place, body)?.0)
    }

    /// The address of `place`, and for elements, their number as a
    /// `usize`.
    fn place_address(
        &self,
        place: &Place,
        body: &Body,
    ) -> Result<(PointerValue<'ctx>, Option<IntValue<'ctx>>), BackendError> {
        let mut pointer = *self
            .local_slots
            .get(&place.local)
            .ok_or_else(|| invalid_mir(format!("missing stack slot for {}", place.local)))?;
        let mut len = None;
        let mut ty = std::borrow::Cow::Borrowed(&body.local_decls()[place.local].ty);
        let usize_type = self.int_type(self.target.pointer_width())?;
        for elem in &place.projection {
            let next = match elem {
                ProjectionElem::Deref if ty.is_view() => {
                    let slice = self
                        .builder
                        .build_load(self.slice_type(), pointer, "slice")
                        .map_err(llvm_error("load slice"))?
                        .into_struct_value();
                    let extract = |index, name| {
                        self.builder
                            .build_extract_value(slice, index, name)
                            .map_err(llvm_error("slice part"))
                    };
                    pointer = extract(0, "slice.pointer")?.into_pointer_value();
                    len = Some(extract(1, "slice.length")?.into_int_value());
                    ty.pointee().cloned()
                }
                ProjectionElem::Deref => {
                    pointer = self
                        .builder
                        .build_load(self.llvm_type(&ty)?, pointer, "deref")
                        .map_err(llvm_error("load pointer"))?
                        .into_pointer_value();
                    ty.pointee().cloned()
                }
                ProjectionElem::Field(index) => {
                    // A field of a struct without data has no data either:
                    // any address will do, and the struct has none to offer.
                    let llvm_ty = self.llvm_type(&ty)?;
                    if !(llvm_ty.is_struct_type() && llvm_ty.into_struct_type().count_fields() == 0)
                    {
                        pointer = self
                            .builder
                            .build_struct_gep(llvm_ty, pointer, *index, "field")
                            .map_err(llvm_error("tuple element address"))?;
                    }
                    self.structs.field_ty(&ty, *index).cloned()
                }
                ProjectionElem::Index(_) | ProjectionElem::ConstantIndex(_) => {
                    let index = self.projection_index(elem, body, 0)?;
                    pointer = self.element_ptr(pointer, &ty, index)?;
                    len = None;
                    ty.elem_ty().cloned()
                }
                ProjectionElem::Subrange { .. } | ProjectionElem::ConstantSubrange { .. } => {
                    let start = self.projection_index(elem, body, 0)?;
                    let end = self.projection_index(elem, body, 1)?;
                    pointer = self.element_ptr(pointer, &ty, start)?;
                    // Construction checked that `start <= end`.
                    let count = self
                        .builder
                        .build_int_sub(end, start, "range.length")
                        .map_err(llvm_error("range length"))?;
                    len = Some(
                        self.builder
                            .build_int_cast_sign_flag(count, usize_type, false, "range.length")
                            .map_err(llvm_error("range length width"))?,
                    );
                    ty.subrange_ty()
                }
            };
            ty = std::borrow::Cow::Owned(
                next.ok_or_else(|| invalid_mir(format!("cannot apply {elem:?} to `{ty}`")))?,
            );
        }
        Ok((pointer, len))
    }

    /// The index `which`, 0 or 1, that `elem` reads: an index, or the
    /// start or end of a range.
    fn projection_index(
        &self,
        elem: &ProjectionElem,
        body: &Body,
        which: usize,
    ) -> Result<IntValue<'ctx>, BackendError> {
        let constant = |value: u32| self.context.i64_type().const_int(u64::from(value), false);
        Ok(match (elem, which) {
            (ProjectionElem::ConstantIndex(index), _)
            | (ProjectionElem::ConstantSubrange { start: index, .. }, 0)
            | (ProjectionElem::ConstantSubrange { end: index, .. }, _) => constant(*index),
            _ => {
                let local = elem
                    .index_locals()
                    .nth(which)
                    .ok_or_else(|| invalid_mir(format!("{elem:?} has no index {which}")))?;
                self.operand(&Operand::Copy(local.into()), body)?
                    .into_int_value()
            }
        })
    }

    fn function(&self, def_id: DefId) -> Result<FunctionValue<'ctx>, BackendError> {
        self.functions
            .get(&def_id)
            .copied()
            .ok_or_else(|| invalid_mir(format!("unknown function {def_id}")))
    }

    /// The address of element `index` of the array or elements of type
    /// `ty` at `pointer`.
    fn element_ptr(
        &self,
        pointer: PointerValue<'ctx>,
        ty: &Type,
        index: IntValue<'ctx>,
    ) -> Result<PointerValue<'ctx>, BackendError> {
        // Bounds checks have established a non-negative index. GEP sign-extends
        // narrow indices, so explicitly zero-extend them to the target width.
        let index = self
            .builder
            .build_int_cast_sign_flag(
                index,
                self.int_type(self.target.pointer_width())?,
                false,
                "index",
            )
            .map_err(llvm_error("array index width conversion"))?;
        // Construction guards dynamic indices and verification checks constant ones.
        unsafe {
            match ty {
                Type::Array(..) => self.builder.build_in_bounds_gep(
                    self.llvm_type(ty)?,
                    pointer,
                    &[self.context.i32_type().const_zero(), index],
                    "element",
                ),
                Type::Elements(_) | Type::Text => self.builder.build_in_bounds_gep(
                    self.llvm_type(ty.elem_ty().expect("runs have elements"))?,
                    pointer,
                    &[index],
                    "element",
                ),
                _ => return Err(invalid_mir(format!("cannot index `{ty}`"))),
            }
        }
        .map_err(llvm_error("array element address"))
    }

    /// The layout of a slice, `{ ptr, usize }`.
    fn slice_type(&self) -> inkwell::types::StructType<'ctx> {
        let usize_type = self
            .context
            .custom_width_int_type(
                NonZero::new(self.target.pointer_width()).expect("pointers have a width"),
            )
            .expect("pointer widths are valid integer widths");
        self.context.struct_type(
            &[
                self.context.ptr_type(AddressSpace::default()).into(),
                usize_type.into(),
            ],
            false,
        )
    }

    fn int_type(&self, width: u32) -> Result<IntType<'ctx>, BackendError> {
        let width =
            NonZero::new(width).ok_or_else(|| unsupported("zero-width integer".to_owned()))?;
        self.context
            .custom_width_int_type(width)
            .map_err(|error| unsupported(error.to_string()))
    }

    fn llvm_type(&self, ty: &Type) -> Result<BasicTypeEnum<'ctx>, BackendError> {
        Ok(match ty {
            Type::Bool => self.context.bool_type().into(),
            // Runtime MIR never computes on a zero-sized integer, so it only
            // needs a size-zero value to store, pass, and return.
            Type::Int(0) | Type::UInt(0) => self.context.struct_type(&[], false).into(),
            Type::Int(width) | Type::UInt(width) => self.int_type(*width)?.into(),
            Type::USize | Type::ISize => self.int_type(self.target.pointer_width())?.into(),
            Type::Float16 => self.context.f16_type().into(),
            Type::BFloat16 => self.context.bf16_type().into(),
            Type::Float32 => self.context.f32_type().into(),
            Type::Float64 => self.context.f64_type().into(),
            Type::Float128 => self.context.f128_type().into(),
            // A slice: the address of its first element and its length.
            Type::Reference(inner, _) if inner.is_unsized() => self.slice_type().into(),
            Type::Pointer(..) | Type::Reference(..) => {
                self.context.ptr_type(AddressSpace::default()).into()
            }
            Type::Array(elem, len) => self.llvm_type(elem)?.array_type(*len).into(),
            Type::Elements(_) | Type::Text => {
                return Err(invalid_mir(format!("`{ty}` has no size to hold")));
            }
            Type::Tuple(elems) => {
                let fields = elems
                    .iter()
                    .map(|elem| self.llvm_type(elem))
                    .collect::<Result<Vec<_>, _>>()?;
                self.context.struct_type(&fields, false).into()
            }
            Type::Struct(struct_ty) => (*self
                .struct_types
                .get(&struct_ty.id)
                .ok_or_else(|| invalid_mir(format!("undefined struct `{ty}`")))?)
            .into(),
        })
    }
}

/// The integer comparison `op` performs, `None` if it is no comparison.
fn int_predicate(op: BinOp, signed: bool) -> Option<IntPredicate> {
    Some(match (op, signed) {
        (BinOp::Eq, _) => IntPredicate::EQ,
        (BinOp::Ne, _) => IntPredicate::NE,
        (BinOp::Lt, true) => IntPredicate::SLT,
        (BinOp::Lt, false) => IntPredicate::ULT,
        (BinOp::Le, true) => IntPredicate::SLE,
        (BinOp::Le, false) => IntPredicate::ULE,
        (BinOp::Gt, true) => IntPredicate::SGT,
        (BinOp::Gt, false) => IntPredicate::UGT,
        (BinOp::Ge, true) => IntPredicate::SGE,
        (BinOp::Ge, false) => IntPredicate::UGE,
        _ => return None,
    })
}

/// The float comparison `op` performs, `None` if it is no comparison.
/// All are ordered (false on NaN) except `!=`, which is true on NaN.
fn float_predicate(op: BinOp) -> Option<FloatPredicate> {
    Some(match op {
        BinOp::Eq => FloatPredicate::OEQ,
        BinOp::Ne => FloatPredicate::UNE,
        BinOp::Lt => FloatPredicate::OLT,
        BinOp::Le => FloatPredicate::OLE,
        BinOp::Gt => FloatPredicate::OGT,
        BinOp::Ge => FloatPredicate::OGE,
        _ => return None,
    })
}

/// The constant `value` of `int_type`, truncated to its width in two's
/// complement.
fn bigint_constant<'ctx>(int_type: IntType<'ctx>, value: &BigInt) -> IntValue<'ctx> {
    let width = int_type.get_bit_width() as usize;
    let fill = if value.sign() == Sign::Minus {
        u64::MAX
    } else {
        0
    };
    let mut words = vec![fill; width.div_ceil(64)];
    for (index, byte) in value.to_signed_bytes_le().into_iter().enumerate() {
        let shift = (index % 8) * 8;
        if let Some(word) = words.get_mut(index / 8) {
            *word = (*word & !(0xff_u64 << shift)) | (u64::from(byte) << shift);
        }
    }
    if let Some(last) = words.last_mut()
        && !width.is_multiple_of(64)
    {
        *last &= (1_u64 << (width % 64)) - 1;
    }
    int_type.const_int_arbitrary_precision(&words)
}

fn operand_type<'a>(
    operand: &'a Operand,
    body: &'a Body,
    structs: &'a StructTable,
) -> Result<std::borrow::Cow<'a, Type>, BackendError> {
    typing::operand_ty(operand, body, structs).map_err(|error| invalid_mir(error.to_string()))
}

/// The value `constant`, a [`ConstValue::Repeat`], repeats, and how many
/// times.
fn repeated(constant: &Constant) -> Result<(Constant, u32), BackendError> {
    match (&constant.value, &constant.ty) {
        (ConstValue::Repeat(value), Type::Array(elem, len)) => Ok((
            Constant {
                ty: (**elem).clone(),
                value: (**value).clone(),
            },
            *len,
        )),
        _ => Err(invalid_mir(format!("`{constant}` repeats no value"))),
    }
}

fn invalid_mir(message: String) -> BackendError {
    BackendError::InvalidMir(message)
}

fn unsupported(message: String) -> BackendError {
    BackendError::Unsupported(message)
}

fn llvm_error(operation: &'static str) -> impl FnOnce(BuilderError) -> BackendError {
    move |error| invalid_mir(format!("{operation}: {error:?}"))
}

#[cfg(test)]
mod tests {
    use super::{CAbi, FunctionAbi, IntExtension};
    use crate::middle::mir::FnSig;
    use crate::types::Type;

    #[test]
    fn riscv64_sign_extends_i32_and_u32_extern_arguments_and_results() {
        for ty in [Type::Int(32), Type::UInt(32)] {
            let abi = FunctionAbi::with_c_abi(
                &FnSig {
                    inputs: vec![ty.clone()],
                    output: ty,
                },
                true,
                CAbi::RiscV64,
            );
            assert!(matches!(abi.params.as_slice(), [Some(IntExtension::Sign)]));
            assert!(matches!(abi.result, Some(IntExtension::Sign)));
        }
    }
}
