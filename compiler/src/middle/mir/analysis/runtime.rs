//! Required runtime-check normalization.
//!
//! Potentially trapping integer operations must have explicit guards before
//! the backend sees them. Operands are snapshotted before guards so neither
//! the checks nor the operation can observe a different value. The overflow
//! mode is supplied explicitly and is independent of optimization level.
//! Casts that may lose information are always guarded, whatever the mode.

use num_bigint::BigInt;
use thiserror::Error;

use crate::middle::cast;
use crate::middle::mir::analysis::zero_sized::erase_zero_sized_computation;
use crate::middle::mir::body::{BasicBlock, BasicBlockData, Body, Local, MirPhase, SourceInfo};
use crate::middle::mir::program::MirProgram;
use crate::middle::mir::syntax::{
    AssertKind, BinOp, CastKind, Constant, Operand, Rvalue, Statement, StatementKind,
    SwitchTargets, Terminator, TerminatorKind, UnOp,
};
use crate::middle::mir::typing::{self, TypingError};
use crate::middle::mir::verify::{VerifyErrors, verify_program};
use crate::middle::target::TargetSpec;
use crate::types::{StructTable, Type};

/// Overflow behavior for integer addition, subtraction, and multiplication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverflowMode {
    /// Trap when an integer operation exceeds the range of its type.
    Checked,
    /// Keep the low bits of the mathematical result.
    Wrapping,
}

/// Runtime semantics supplied to MIR normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RuntimeCheckPolicy {
    /// Behavior of integer addition, subtraction, and multiplication.
    pub overflow: OverflowMode,
}

/// An invalid input or operation during runtime-check normalization.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum RuntimeCheckError {
    /// The pointer-sized integer types have no usable width.
    #[error("target pointer width must be non-zero")]
    InvalidTargetPointerWidth,

    /// Runtime normalization only accepts Checked MIR.
    #[error("expected Checked MIR, found phase `{phase}` in `{function}`")]
    InvalidPhase { function: String, phase: MirPhase },

    /// MIR was malformed before or after normalization.
    #[error("MIR verification failed: {0}")]
    InvalidMir(String),

    /// A type could not be derived from verified MIR.
    #[error(transparent)]
    Typing(#[from] TypingError),

    /// The selected target cannot represent an operation width.
    #[error("target has no integer width for shift operand type `{0}`")]
    MissingIntegerWidth(Type),

    /// The target has no range for a signed integer type.
    #[error("target has no integer range for signed type `{0}`")]
    MissingIntegerBounds(Type),
}

/// Makes all required integer arithmetic traps explicit and advances
/// Checked MIR to Runtime.
///
/// The transformation is transactional: a failed normalization leaves
/// `program` unchanged.
///
/// Integer division/remainder by zero, invalid shifts, and casts that do
/// not represent their value exactly always trap.
/// Signed minimum divided or remaindered by `-1` also traps, rather than
/// relying on backend-specific poison or undefined behavior. Checked
/// overflow guards are added only when `policy.overflow` is `Checked`.
/// Computation on zero-sized integers is then replaced by its result.
pub fn normalize_runtime_checks(
    program: &mut MirProgram,
    target: &TargetSpec,
    policy: RuntimeCheckPolicy,
) -> Result<(), RuntimeCheckError> {
    if target.pointer_width() == 0 {
        return Err(RuntimeCheckError::InvalidTargetPointerWidth);
    }
    let invalid_mir = |errors: VerifyErrors| RuntimeCheckError::InvalidMir(errors.to_string());
    verify_program(program, target).map_err(invalid_mir)?;
    if let Some(body) = program
        .bodies()
        .find(|body| body.phase() != MirPhase::Checked)
    {
        return Err(RuntimeCheckError::InvalidPhase {
            function: program.fn_name(body.def_id()),
            phase: body.phase(),
        });
    }

    let mut normalized = program.clone();
    let structs = normalized.structs().clone();
    for body in normalized.bodies_mut() {
        normalize_body(body, &structs, target, policy)?;
        erase_zero_sized_computation(body, &structs, target)?;
    }
    normalized
        .advance_phase(MirPhase::Runtime)
        .map_err(|error| RuntimeCheckError::InvalidPhase {
            function: program.fn_name(error.def_id),
            phase: error.from,
        })?;
    verify_program(&normalized, target).map_err(invalid_mir)?;
    *program = normalized;
    Ok(())
}

fn normalize_body(
    body: &mut Body,
    structs: &StructTable,
    target: &TargetSpec,
    policy: RuntimeCheckPolicy,
) -> Result<(), RuntimeCheckError> {
    // Blocks appended while splitting contain no unchecked operations.
    for block in body.basic_blocks().indices() {
        let BasicBlockData {
            statements,
            terminator,
        } = body.basic_blocks()[block].clone();
        let mut guards = Guards {
            body: &mut *body,
            structs,
            target,
            policy,
            block,
            statements: Vec::new(),
            source_info: terminator.source_info,
        };
        for mut statement in statements {
            match &mut statement.kind {
                StatementKind::Assign(assign) => {
                    guards.source_info = statement.source_info;
                    guards.guard_rvalue(&mut assign.1)?;
                }
                // Construction checked the bounds and the lengths.
                StatementKind::CopyElements(_)
                | StatementKind::StorageLive(_)
                | StatementKind::StorageDead(_)
                | StatementKind::Nop => {}
            }
            guards.statements.push(statement);
        }
        guards.finish(terminator);
    }
    Ok(())
}

/// Inserts guards in front of the operations of one block, splitting it at
/// every guard.
struct Guards<'a> {
    body: &'a mut Body,
    structs: &'a StructTable,
    target: &'a TargetSpec,
    policy: RuntimeCheckPolicy,
    /// The block being filled.
    block: BasicBlock,
    /// Statements of `block` so far.
    statements: Vec<Statement>,
    /// Source info of the guarded operation.
    source_info: SourceInfo,
}

impl Guards<'_> {
    /// Adds the guards `rvalue` needs, rewriting its operands to snapshots
    /// where a guard reads them too.
    fn guard_rvalue(&mut self, rvalue: &mut Rvalue) -> Result<(), RuntimeCheckError> {
        match rvalue {
            Rvalue::BinaryOp(BinOp::Pow, operands) => {
                let (base, exponent) = (**operands).clone();
                *rvalue = Rvalue::Use(self.expand_pow(base, exponent)?);
                Ok(())
            }
            Rvalue::BinaryOp(op, operands) => {
                let (lhs, rhs) = &mut **operands;
                self.guard_binary(*op, lhs, rhs)
            }
            Rvalue::UnaryOp(UnOp::Neg, operand)
                if self.policy.overflow == OverflowMode::Checked =>
            {
                let ty = typing::operand_ty(operand, &*self.body, self.structs)?.into_owned();
                if ty.is_integer() {
                    self.snapshot(operand, &ty);
                    let zero = Operand::constant(Constant::int(0, ty));
                    let overflows = self.temp(
                        Type::Bool,
                        Rvalue::overflows(BinOp::Sub, zero, operand.clone()),
                    );
                    self.trap_if(overflows, AssertKind::Overflow(BinOp::Sub));
                }
                Ok(())
            }
            Rvalue::Cast(kind, operand, to) => {
                let from = typing::operand_ty(operand, &*self.body, self.structs)?.into_owned();
                if !cast::cannot_trap(*kind, &from, to, self.target) {
                    self.snapshot(operand, &from);
                    let loses = self.temp(
                        Type::Bool,
                        Rvalue::CastLoses(*kind, operand.clone(), to.clone()),
                    );
                    self.trap_if(loses, AssertKind::LossyCast);
                }
                Ok(())
            }
            Rvalue::Use(_)
            | Rvalue::UnaryOp(..)
            | Rvalue::Overflows(..)
            | Rvalue::CastLoses(..)
            | Rvalue::AddressOf(..)
            | Rvalue::Unfilled(_)
            | Rvalue::Aggregate(..) => Ok(()),
        }
    }

    fn guard_binary(
        &mut self,
        op: BinOp,
        lhs: &mut Operand,
        rhs: &mut Operand,
    ) -> Result<(), RuntimeCheckError> {
        let lhs_ty = typing::operand_ty(lhs, &*self.body, self.structs)?.into_owned();
        let rhs_ty = typing::operand_ty(rhs, &*self.body, self.structs)?.into_owned();
        if !lhs_ty.is_integer() {
            return Ok(());
        }
        let checks_overflow =
            self.policy.overflow == OverflowMode::Checked && op.is_overflow_checkable();
        let checks_divisor = matches!(op, BinOp::Div | BinOp::Rem);
        if !(checks_overflow || checks_divisor || op.is_shift()) {
            return Ok(());
        }

        self.snapshot(lhs, &lhs_ty);
        self.snapshot(rhs, &rhs_ty);

        if checks_overflow {
            let overflows = self.temp(Type::Bool, Rvalue::overflows(op, lhs.clone(), rhs.clone()));
            self.trap_if(overflows, AssertKind::Overflow(op));
        }

        if checks_divisor {
            let is_rem = op == BinOp::Rem;
            let zero = Operand::constant(Constant::int(0, rhs_ty.clone()));
            let is_zero = self.temp(Type::Bool, Rvalue::binary(BinOp::Eq, rhs.clone(), zero));
            let kind = if is_rem {
                AssertKind::RemainderByZero
            } else {
                AssertKind::DivisionByZero
            };
            self.trap_if(is_zero, kind);

            // `i0` cannot hold `-1`, and its divisor always traps above.
            if lhs_ty.is_signed_integer() && !lhs_ty.is_zero_sized(self.structs) {
                let (min, _) = self
                    .target
                    .int_bounds(&lhs_ty)
                    .ok_or_else(|| RuntimeCheckError::MissingIntegerBounds(lhs_ty.clone()))?;
                let min = Operand::constant(Constant::int(min, lhs_ty.clone()));
                let minus_one = Operand::constant(Constant::int(-1, rhs_ty.clone()));
                let is_min = self.temp(Type::Bool, Rvalue::binary(BinOp::Eq, lhs.clone(), min));
                let is_minus_one = self.temp(
                    Type::Bool,
                    Rvalue::binary(BinOp::Eq, rhs.clone(), minus_one),
                );
                let overflows = self.temp(
                    Type::Bool,
                    Rvalue::binary(BinOp::BitAnd, is_min, is_minus_one),
                );
                let kind = if is_rem {
                    AssertKind::SignedRemainderOverflow
                } else {
                    AssertKind::SignedDivisionOverflow
                };
                self.trap_if(overflows, kind);
            }
        }

        if op.is_shift() {
            self.guard_shift_amount(&lhs_ty, rhs, &rhs_ty)?;
        }
        Ok(())
    }

    /// Traps unless `0 <= amount < bit width of value_ty`.
    ///
    /// The amount is compared as an unsigned integer wide enough to hold
    /// both the amount and the bit width, so a negative amount compares as
    /// too large.
    fn guard_shift_amount(
        &mut self,
        value_ty: &Type,
        amount: &Operand,
        amount_ty: &Type,
    ) -> Result<(), RuntimeCheckError> {
        let width_of = |ty: &Type| {
            self.target
                .int_width(ty)
                .ok_or_else(|| RuntimeCheckError::MissingIntegerWidth(ty.clone()))
        };
        let value_width = width_of(value_ty)?;
        let amount_width = width_of(amount_ty)?;
        let limit_width = u32::BITS - value_width.leading_zeros();
        let comparison_ty = Type::UInt(amount_width.max(limit_width));

        let amount = if *amount_ty == comparison_ty {
            amount.clone()
        } else {
            let cast = Rvalue::Cast(CastKind::IntToInt, amount.clone(), comparison_ty.clone());
            self.temp(comparison_ty.clone(), cast)
        };
        let limit = Operand::constant(Constant::int(BigInt::from(value_width), comparison_ty));
        let too_large = self.temp(Type::Bool, Rvalue::binary(BinOp::Ge, amount, limit));
        self.trap_if(too_large, AssertKind::ShiftOutOfRange);
        Ok(())
    }

    /// Computes `base ** exponent` by squaring, with a guarded
    /// multiplication per step, and returns the result.
    ///
    /// ```text
    /// acc = 1; b = base; e = exponent
    /// head:   if e == 0 goto done
    /// step:   if e & 1 != 0 { acc = acc * b }
    ///         e = e >> 1
    ///         if e == 0 goto done
    ///         b = b * b; goto step
    /// done:
    /// ```
    ///
    /// The base is not squared after the last bit, so a square that is not
    /// needed never reports an overflow. Types that cannot hold `1` take
    /// [`Self::expand_narrow_pow`] instead.
    fn expand_pow(
        &mut self,
        base: Operand,
        exponent: Operand,
    ) -> Result<Operand, RuntimeCheckError> {
        let ty = typing::operand_ty(&base, &*self.body, self.structs)?.into_owned();
        let exponent_ty = typing::operand_ty(&exponent, &*self.body, self.structs)?.into_owned();

        // `e >> 1` needs a width of at least 2 bits; widen narrow exponents.
        let width = self
            .target
            .int_width(&exponent_ty)
            .ok_or_else(|| RuntimeCheckError::MissingIntegerWidth(exponent_ty.clone()))?;
        let e_ty = if width < 8 {
            Type::UInt(8)
        } else {
            exponent_ty.clone()
        };
        let exponent = if e_ty == exponent_ty {
            Rvalue::Use(exponent)
        } else {
            Rvalue::Cast(CastKind::IntToInt, exponent, e_ty.clone())
        };

        let b = self.local(ty.clone(), Rvalue::Use(base));
        let e = self.local(e_ty.clone(), exponent);
        let copy = |local: Local| Operand::Copy(local.into());
        let int = |value: i32| Operand::constant(Constant::int(value, e_ty.clone()));

        let (min, max) = self
            .target
            .int_bounds(&ty)
            .ok_or_else(|| RuntimeCheckError::MissingIntegerBounds(ty.clone()))?;
        if max < BigInt::from(1) {
            return Ok(self.expand_narrow_pow(&ty, min, b, e, &e_ty));
        }

        let acc = self.local(
            ty.clone(),
            Rvalue::Use(Operand::constant(Constant::int(1, ty.clone()))),
        );

        let step = self.new_block();
        let multiply = self.new_block();
        let shift = self.new_block();
        let square = self.new_block();
        let done = self.new_block();

        // head
        let is_zero = self.temp(Type::Bool, Rvalue::binary(BinOp::Eq, copy(e), int(0)));
        self.switch(is_zero, done, step);

        // step
        self.block = step;
        let bit = self.temp(e_ty.clone(), Rvalue::binary(BinOp::BitAnd, copy(e), int(1)));
        let odd = self.temp(Type::Bool, Rvalue::binary(BinOp::Ne, bit, int(0)));
        self.switch(odd, multiply, shift);

        self.block = multiply;
        self.checked_mul(acc, copy(acc), copy(b));
        self.goto(shift);

        self.block = shift;
        self.assign(e, Rvalue::binary(BinOp::Shr, copy(e), int(1)));
        let is_zero = self.temp(Type::Bool, Rvalue::binary(BinOp::Eq, copy(e), int(0)));
        self.switch(is_zero, done, square);

        self.block = square;
        self.checked_mul(b, copy(b), copy(b));
        self.goto(step);

        self.block = done;
        Ok(copy(acc))
    }

    /// `b ** e` for `i1`, `i0`, and `u0`, which cannot hold `1`: the base is
    /// `0` or `-1`, so the result is `b` for an odd exponent and `b * b`
    /// for a non-zero even one. `b ** 0` is `1`, which overflows: it traps
    /// in checked mode and wraps to the type's minimum otherwise.
    fn expand_narrow_pow(
        &mut self,
        ty: &Type,
        min: BigInt,
        b: Local,
        e: Local,
        e_ty: &Type,
    ) -> Operand {
        let copy = |local: Local| Operand::Copy(local.into());
        let int = |value: i32| Operand::constant(Constant::int(value, e_ty.clone()));
        let result = self.body.new_temp(ty.clone(), self.source_info.span);
        let done = self.new_block();

        let is_zero = self.temp(Type::Bool, Rvalue::binary(BinOp::Eq, copy(e), int(0)));
        if self.policy.overflow == OverflowMode::Checked {
            self.trap_if(is_zero, AssertKind::Overflow(BinOp::Pow));
        } else {
            let zero = self.new_block();
            let nonzero = self.new_block();
            self.switch(is_zero, zero, nonzero);
            self.block = zero;
            let wrapped_one = Operand::constant(Constant::int(min, ty.clone()));
            self.assign(result, Rvalue::Use(wrapped_one));
            self.goto(done);
            self.block = nonzero;
        }

        let odd_block = self.new_block();
        let even_block = self.new_block();
        let bit = self.temp(e_ty.clone(), Rvalue::binary(BinOp::BitAnd, copy(e), int(1)));
        let odd = self.temp(Type::Bool, Rvalue::binary(BinOp::Ne, bit, int(0)));
        self.switch(odd, odd_block, even_block);

        self.block = odd_block;
        self.assign(result, Rvalue::Use(copy(b)));
        self.goto(done);

        self.block = even_block;
        self.checked_mul(result, copy(b), copy(b));
        self.goto(done);

        self.block = done;
        copy(result)
    }

    /// `dest = lhs * rhs`, trapping as a power overflow in checked mode.
    fn checked_mul(&mut self, dest: Local, lhs: Operand, rhs: Operand) {
        if self.policy.overflow == OverflowMode::Checked {
            let overflows = self.temp(
                Type::Bool,
                Rvalue::overflows(BinOp::Mul, lhs.clone(), rhs.clone()),
            );
            self.trap_if(overflows, AssertKind::Overflow(BinOp::Pow));
        }
        self.assign(dest, Rvalue::binary(BinOp::Mul, lhs, rhs));
    }

    /// A fresh local of type `ty` initialized to `rvalue`.
    fn local(&mut self, ty: Type, rvalue: Rvalue) -> Local {
        let local = self.body.new_temp(ty, self.source_info.span);
        self.assign(local, rvalue);
        local
    }

    fn assign(&mut self, local: Local, rvalue: Rvalue) {
        self.statements
            .push(Statement::assign(self.source_info, local.into(), rvalue));
    }

    /// An empty block, filled in later.
    fn new_block(&mut self) -> BasicBlock {
        self.body.basic_blocks_mut().push(BasicBlockData {
            statements: Vec::new(),
            terminator: Terminator {
                source_info: self.source_info,
                kind: TerminatorKind::Unreachable,
            },
        })
    }

    fn goto(&mut self, target: BasicBlock) {
        self.finish(Terminator {
            source_info: self.source_info,
            kind: TerminatorKind::Goto { target },
        });
    }

    /// Ends the current block, going to `then` if `condition` holds and to
    /// `else_` otherwise.
    fn switch(&mut self, condition: Operand, then: BasicBlock, else_: BasicBlock) {
        self.finish(Terminator {
            source_info: self.source_info,
            kind: TerminatorKind::SwitchInt {
                discr: condition,
                targets: SwitchTargets::bool(then, else_),
            },
        });
    }

    /// Evaluates `rvalue` into a fresh temporary of type `ty`.
    fn temp(&mut self, ty: Type, rvalue: Rvalue) -> Operand {
        let temp = self.body.new_temp(ty, self.source_info.span);
        self.statements
            .push(Statement::assign(self.source_info, temp.into(), rvalue));
        Operand::Copy(temp.into())
    }

    /// Copies a place operand into a temporary, so that the guards and the
    /// operation read the same value.
    fn snapshot(&mut self, operand: &mut Operand, ty: &Type) {
        if let Operand::Copy(_) = operand {
            *operand = self.temp(ty.clone(), Rvalue::Use(operand.clone()));
        }
    }

    /// Ends the current block with an assertion that traps with `kind` when
    /// `condition` is true, and continues in a new block.
    fn trap_if(&mut self, condition: Operand, kind: AssertKind) {
        let continuation = self.body.basic_blocks_mut().push(BasicBlockData {
            statements: Vec::new(),
            terminator: Terminator {
                source_info: self.source_info,
                kind: TerminatorKind::Unreachable,
            },
        });
        self.finish(Terminator {
            source_info: self.source_info,
            kind: TerminatorKind::Assert {
                cond: condition,
                expected: false,
                kind,
                target: continuation,
            },
        });
        self.block = continuation;
    }

    /// Stores the statements collected so far into the current block, ended
    /// by `terminator`.
    fn finish(&mut self, terminator: Terminator) {
        self.body.basic_blocks_mut()[self.block] = BasicBlockData {
            statements: std::mem::take(&mut self.statements),
            terminator,
        };
    }
}
