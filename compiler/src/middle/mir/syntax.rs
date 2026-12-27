//! The vocabulary of MIR: statements, terminators, places, operands, and
//! rvalues.
//!
//! MIR is deliberately small. Every source construct is lowered to a
//! combination of these few primitives, so analyses, optimizations, and
//! backends only ever handle this closed set. Adding a language feature
//! should usually mean lowering it to existing primitives; extending this
//! module is reserved for genuinely new runtime capabilities.

use std::fmt;
use std::sync::Arc;

use num_bigint::BigInt;

use crate::middle::ids::DefId;
use crate::types::{Mutability, StructTable, StructTy, Type};

pub use crate::middle::ops::{BinOp, CastKind, IndirectionKind, UnOp};

use super::body::{BasicBlock, Local, SourceInfo};

// ---------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------

/// A non-branching operation inside a basic block.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    /// Where the statement came from.
    pub source_info: SourceInfo,
    /// What the statement does.
    pub kind: StatementKind,
}

impl Statement {
    /// The statement `place = rvalue`.
    pub fn assign(source_info: SourceInfo, place: Place, rvalue: Rvalue) -> Self {
        Self {
            source_info,
            kind: StatementKind::Assign(Box::new((place, rvalue))),
        }
    }
}

/// The operation performed by a [`Statement`].
#[derive(Debug, Clone, PartialEq)]
pub enum StatementKind {
    /// Evaluates the rvalue, then writes it to the place.
    Assign(Box<(Place, Rvalue)>),
    /// Marks the start of the local's live range; its value is uninitialized.
    StorageLive(Local),
    /// Marks the end of the local's live range; its value becomes invalid.
    StorageDead(Local),
    /// Copies the elements of `src` over those of `dst`, first to first:
    /// two places of as many contiguous elements of one type, which holds
    /// no reference. With `may_overlap` they may share elements, and the
    /// copy reads each before storing over it (`memmove`); without, they
    /// share none (`memcpy`).
    CopyElements(Box<CopyElements>),
    /// Does nothing. Passes replace statements with `Nop` instead of
    /// removing them so that [`Location`](super::Location)s stay stable.
    Nop,
}

/// The parts of a [`StatementKind::CopyElements`].
#[derive(Debug, Clone, PartialEq)]
pub struct CopyElements {
    pub dst: Place,
    pub src: Place,
    pub may_overlap: bool,
}

impl StatementKind {
    /// The statement as a store of a value into a place, for analyses that
    /// only see what is read and what is written: an assignment, or a copy
    /// of elements, which writes `dst` with a copy of `src`. A copy moves
    /// no reference, so nothing else about it matters to them.
    pub fn assignment(&self) -> Option<(&Place, std::borrow::Cow<'_, Rvalue>)> {
        match self {
            StatementKind::Assign(assign) => {
                Some((&assign.0, std::borrow::Cow::Borrowed(&assign.1)))
            }
            StatementKind::CopyElements(copy) => Some((
                &copy.dst,
                std::borrow::Cow::Owned(Rvalue::Use(Operand::Copy(copy.src.clone()))),
            )),
            StatementKind::StorageLive(_) | StatementKind::StorageDead(_) | StatementKind::Nop => {
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Terminators
// ---------------------------------------------------------------------------

/// The control-flow transfer that ends a basic block.
#[derive(Debug, Clone, PartialEq)]
pub struct Terminator {
    /// Where the terminator came from.
    pub source_info: SourceInfo,
    /// Where control goes next.
    pub kind: TerminatorKind,
}

/// The kind of control-flow transfer performed by a [`Terminator`].
#[derive(Debug, Clone, PartialEq)]
pub enum TerminatorKind {
    /// Unconditionally jumps to `target`.
    Goto { target: BasicBlock },
    /// Jumps to the target matching the integer or boolean `discr`.
    SwitchInt {
        discr: Operand,
        targets: SwitchTargets,
    },
    /// Calls `func` with `args`, stores the result to `destination`, then
    /// continues at `target`. `target` is `None` if the callee never returns.
    Call {
        func: DefId,
        args: Vec<Operand>,
        destination: Place,
        target: Option<BasicBlock>,
    },
    /// Continues at `target` if `cond == expected`; otherwise aborts the
    /// program with the runtime error described by `kind`.
    Assert {
        cond: Operand,
        expected: bool,
        kind: AssertKind,
        target: BasicBlock,
    },
    /// Returns the value in the return place `_0` to the caller.
    Return,
    /// Marks code that can never execute. Reaching it is undefined behavior.
    Unreachable,
    /// Control reaches the end of the function body without a `return`.
    ///
    /// Only valid in [`MirPhase::Built`](super::MirPhase::Built): flow
    /// checking either reports it as a missing return or replaces it.
    EndOfBody,
}

impl TerminatorKind {
    /// The blocks control may transfer to, in a deterministic order.
    pub fn successors(&self) -> impl DoubleEndedIterator<Item = BasicBlock> + '_ {
        let (single, many): (Option<BasicBlock>, &[BasicBlock]) = match self {
            TerminatorKind::Goto { target } | TerminatorKind::Assert { target, .. } => {
                (Some(*target), &[])
            }
            TerminatorKind::Call { target, .. } => (*target, &[]),
            TerminatorKind::SwitchInt { targets, .. } => (None, targets.all_targets()),
            TerminatorKind::Return | TerminatorKind::Unreachable | TerminatorKind::EndOfBody => {
                (None, &[])
            }
        };
        single.into_iter().chain(many.iter().copied())
    }

    /// Mutable references to every successor, e.g. to retarget edges.
    pub fn successors_mut(&mut self) -> impl Iterator<Item = &mut BasicBlock> + '_ {
        let (single, many): (Option<&mut BasicBlock>, &mut [BasicBlock]) = match self {
            TerminatorKind::Goto { target } | TerminatorKind::Assert { target, .. } => {
                (Some(target), &mut [])
            }
            TerminatorKind::Call { target, .. } => (target.as_mut(), &mut []),
            TerminatorKind::SwitchInt { targets, .. } => (None, targets.all_targets_mut()),
            TerminatorKind::Return | TerminatorKind::Unreachable | TerminatorKind::EndOfBody => {
                (None, &mut [])
            }
        };
        single.into_iter().chain(many.iter_mut())
    }
}

/// The value-to-block table of a [`TerminatorKind::SwitchInt`].
///
/// Values are paired with targets positionally; the extra final target is
/// taken when no value matches. Booleans switch on `0` (false) and `1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchTargets {
    values: Vec<BigInt>,
    // Invariant: `targets.len() == values.len() + 1`.
    targets: Vec<BasicBlock>,
}

impl SwitchTargets {
    /// Builds a table from `(value, target)` pairs and a fallback target.
    pub fn new(
        branches: impl IntoIterator<Item = (BigInt, BasicBlock)>,
        otherwise: BasicBlock,
    ) -> Self {
        let (values, mut targets): (Vec<_>, Vec<_>) = branches.into_iter().unzip();
        targets.push(otherwise);
        Self { values, targets }
    }

    /// The table of an `if`: `0` (false) goes to `else_`, anything else to
    /// `then`.
    pub fn bool(then: BasicBlock, else_: BasicBlock) -> Self {
        Self::new([(BigInt::ZERO, else_)], then)
    }

    /// The explicit `(value, target)` branches, excluding the fallback.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&BigInt, BasicBlock)> + '_ {
        self.values.iter().zip(self.targets.iter().copied())
    }

    /// The target taken when the discriminant is `value`.
    pub fn target_for(&self, value: &BigInt) -> BasicBlock {
        self.iter()
            .find_map(|(candidate, target)| (candidate == value).then_some(target))
            .unwrap_or_else(|| self.otherwise())
    }

    /// The target taken when no explicit value matches.
    pub fn otherwise(&self) -> BasicBlock {
        // The constructors always push the fallback last, so this never
        // falls back to the default.
        self.targets
            .last()
            .copied()
            .unwrap_or(BasicBlock::from_u32(0))
    }

    /// Every target, explicit branches first, fallback last.
    pub fn all_targets(&self) -> &[BasicBlock] {
        &self.targets
    }

    /// Mutable access to every target, explicit branches first.
    pub fn all_targets_mut(&mut self) -> &mut [BasicBlock] {
        &mut self.targets
    }

    /// The block control reaches when the discriminant equals `value`.
    pub fn target_for_value(&self, value: &BigInt) -> BasicBlock {
        self.iter()
            .find_map(|(candidate, target)| (candidate == value).then_some(target))
            .unwrap_or_else(|| self.otherwise())
    }
}

/// The runtime failure reported when an [`TerminatorKind::Assert`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssertKind {
    /// The arithmetic operation overflowed its type.
    Overflow(BinOp),
    /// Integer division by zero.
    DivisionByZero,
    /// Integer remainder by zero.
    RemainderByZero,
    /// Signed division of the minimum value by `-1`.
    SignedDivisionOverflow,
    /// Signed remainder of the minimum value by `-1`.
    SignedRemainderOverflow,
    /// Shift amount is negative or not smaller than the bit width.
    ShiftOutOfRange,
    /// A cast whose target type cannot represent the value exactly.
    LossyCast,
    /// An array index is negative or not smaller than its length.
    BoundsCheck,
    /// A range of elements does not lie within its array or slice, or
    /// ends before it starts.
    RangeCheck,
    /// `last` of something with no elements.
    LastOfEmpty,
    /// A range of a `str` cuts through a character.
    CharBoundary,
    /// A copy between range places of different lengths.
    LengthMismatch,
}

impl AssertKind {
    /// The panic message reported to the user when the assertion fails.
    pub fn description(&self) -> &'static str {
        match self {
            AssertKind::BoundsCheck => "array index out of bounds",
            AssertKind::RangeCheck => "range out of bounds",
            AssertKind::LastOfEmpty => "`last` of an empty slice",
            AssertKind::CharBoundary => "range of a `str` cuts through a character",
            AssertKind::LengthMismatch => "ranges of different lengths",

            AssertKind::Overflow(BinOp::Add) => "attempt to add with overflow",
            AssertKind::Overflow(BinOp::Sub) => "attempt to subtract with overflow",
            AssertKind::Overflow(BinOp::Mul) => "attempt to multiply with overflow",
            AssertKind::Overflow(BinOp::Pow) => "attempt to compute power with overflow",
            AssertKind::Overflow(_) => "arithmetic overflow",
            AssertKind::DivisionByZero => "attempt to divide by zero",
            AssertKind::RemainderByZero => {
                "attempt to calculate the remainder with a divisor of zero"
            }
            AssertKind::SignedDivisionOverflow => "attempt to divide with overflow",
            AssertKind::SignedRemainderOverflow => "attempt to calculate remainder with overflow",
            AssertKind::ShiftOutOfRange => "attempt to shift out of range",
            AssertKind::LossyCast => {
                "attempt to cast a value the target type cannot represent exactly"
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Places
// ---------------------------------------------------------------------------

/// A memory location: a local, optionally followed by projections.
///
/// `(*_1)` is `Place { local: _1, projection: [Deref] }`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Place {
    /// The base local.
    pub local: Local,
    /// Projections applied left to right to the base local.
    pub projection: Vec<ProjectionElem>,
}

impl Place {
    /// Returns the place `*self`.
    pub fn deref(mut self) -> Self {
        self.projection.push(ProjectionElem::Deref);
        self
    }

    /// Returns the place `self.index`, an element of a tuple.
    pub fn field(mut self, index: u32) -> Self {
        self.projection.push(ProjectionElem::Field(index));
        self
    }

    /// Selects an array element using a snapshotted integer local.
    pub fn index(mut self, index: Local) -> Self {
        self.projection.push(ProjectionElem::Index(index));
        self
    }

    /// Selects a statically in-bounds array element.
    pub fn constant_index(mut self, index: u32) -> Self {
        self.projection.push(ProjectionElem::ConstantIndex(index));
        self
    }

    /// Returns the local if the place has no projections.
    pub fn as_local(&self) -> Option<Local> {
        self.projection.is_empty().then_some(self.local)
    }

    /// Returns `true` if accessing the place goes through a pointer.
    pub fn is_indirect(&self) -> bool {
        self.projection.contains(&ProjectionElem::Deref)
    }
}

impl From<Local> for Place {
    fn from(local: Local) -> Self {
        Self {
            local,
            projection: Vec::new(),
        }
    }
}

/// One step of a [`Place`] projection.
///
/// Index locals are reported as reads by [`super::visit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectionElem {
    /// Follows a pointer or reference to its pointee.
    Deref,
    /// Selects element `index` of a tuple.
    Field(u32),
    /// Selects an array element; construction must guard its bounds.
    Index(Local),
    /// Selects an array element with a compile-time index.
    ConstantIndex(u32),
    /// Selects the elements from `start` up to `end`, exclusive, of an
    /// array or of elements, as elements; construction must guard the
    /// bounds. Both locals hold integers of one type.
    Subrange { start: Local, end: Local },
    /// [`ProjectionElem::Subrange`] with bounds known at compile time.
    ConstantSubrange { start: u32, end: u32 },
}

impl ProjectionElem {
    /// The locals the projection reads: an index or the bounds of a range.
    pub fn index_locals(&self) -> impl Iterator<Item = Local> {
        let (first, second) = match *self {
            ProjectionElem::Index(index) => (Some(index), None),
            ProjectionElem::Subrange { start, end } => (Some(start), Some(end)),
            _ => (None, None),
        };
        first.into_iter().chain(second)
    }
}

// ---------------------------------------------------------------------------
// Operands and constants
// ---------------------------------------------------------------------------

/// A value consumed by an rvalue or terminator.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// Reads the current value of a place.
    Copy(Place),
    /// A compile-time constant.
    Constant(Box<Constant>),
}

impl Operand {
    /// Builds a constant operand.
    pub fn constant(constant: Constant) -> Self {
        Operand::Constant(Box::new(constant))
    }

    /// Returns the place read by this operand, if any.
    pub fn place(&self) -> Option<&Place> {
        match self {
            Operand::Copy(place) => Some(place),
            Operand::Constant(_) => None,
        }
    }
}

/// A typed compile-time value.
#[derive(Debug, Clone, PartialEq)]
pub struct Constant {
    /// The type of the value.
    pub ty: Type,
    /// The value itself.
    pub value: ConstValue,
}

impl Constant {
    /// A `bool` constant.
    pub fn bool(value: bool) -> Self {
        Self {
            ty: Type::Bool,
            value: ConstValue::Bool(value),
        }
    }

    /// An integer constant of integer type `ty`.
    pub fn int(value: impl Into<BigInt>, ty: Type) -> Self {
        Self {
            ty,
            value: ConstValue::Int(value.into()),
        }
    }

    /// A floating-point constant of float type `ty`.
    pub fn float(value: f64, ty: Type) -> Self {
        Self {
            ty,
            value: ConstValue::Float(value),
        }
    }

    /// The unit value `()`.
    pub fn unit() -> Self {
        Self {
            ty: Type::unit(),
            value: ConstValue::Tuple(Vec::new()),
        }
    }

    /// The zero value of `ty`: `false`, `0`, `0.0`, the null pointer, or a
    /// tuple, struct, or array of zero values.
    ///
    /// Returns `None` for types without a zero value, such as references,
    /// which must never be null, and tuples containing them.
    pub fn zero(ty: &Type, structs: &StructTable) -> Option<Self> {
        Some(Self {
            ty: ty.clone(),
            value: zero_value(ty, structs)?,
        })
    }

    /// The explicit elements of a tuple, struct, or array constant, each
    /// with its type; `None` for malformed or compact constants.
    pub fn elems(&self, structs: &StructTable) -> Option<Vec<Constant>> {
        let ConstValue::Tuple(values) = &self.value else {
            return None;
        };
        if let Type::Array(elem, len) = &self.ty {
            return (values.len() == *len as usize).then(|| {
                values
                    .iter()
                    .map(|value| Constant {
                        ty: (**elem).clone(),
                        value: value.clone(),
                    })
                    .collect()
            });
        }
        let tys = structs.field_tys(&self.ty)?;
        (values.len() == tys.len()).then(|| {
            tys.into_iter()
                .zip(values)
                .map(|(ty, value)| Constant {
                    ty,
                    value: value.clone(),
                })
                .collect()
        })
    }

    /// A raw address constant of pointer type `ty`.
    pub fn address(value: impl Into<BigInt>, ty: Type) -> Self {
        Self {
            ty,
            value: ConstValue::Address(value.into()),
        }
    }
}

/// The payload of the zero value of `ty`, see [`Constant::zero`].
fn zero_value(ty: &Type, structs: &StructTable) -> Option<ConstValue> {
    Some(if ty.is_bool() {
        ConstValue::Bool(false)
    } else if ty.is_integer() {
        ConstValue::Int(BigInt::ZERO)
    } else if ty.is_float() {
        ConstValue::Float(0.0)
    } else if matches!(ty, Type::Pointer(..)) {
        ConstValue::Address(BigInt::ZERO)
    } else if matches!(ty, Type::Struct(_) | Type::Array(..)) && ty.is_zero_sized(structs) {
        // Not spelled out field by field: the fields of a struct without
        // data can still form an enormous tree.
        ConstValue::ZeroSized
    } else if let Type::Array(elem, _) = ty {
        zero_value(elem, structs)?;
        ConstValue::ArrayZero
    } else if ty.is_aggregate() {
        let elems = structs.field_tys(ty)?;
        ConstValue::Tuple(
            elems
                .iter()
                .map(|elem| zero_value(elem, structs))
                .collect::<Option<_>>()?,
        )
    } else {
        return None;
    })
}

/// The payload of a [`Constant`].
#[derive(Debug, Clone, PartialEq)]
pub enum ConstValue {
    /// A boolean.
    Bool(bool),
    /// A mathematical integer; must fit the constant's integer type.
    Int(BigInt),
    /// A floating-point value, rounded to the constant's float type by the
    /// backend.
    Float(f64),
    /// A machine address; must fit the target pointer width.
    Address(BigInt),
    /// The elements of a tuple or array, or fields of a struct, typed by the
    /// constant's type.
    Tuple(Vec<ConstValue>),
    /// The only value of a zero-sized struct or array.
    ZeroSized,
    /// An all-zero array, without expanding its elements.
    ArrayZero,
    /// An array of this one value, as many times as the constant's type
    /// says.
    Repeat(Box<ConstValue>),
    /// The bytes a `str` or `[]u8` constant refers to: static data, which
    /// lives as long as the program.
    Bytes(Arc<[u8]>),
}

// ---------------------------------------------------------------------------
// Rvalues
// ---------------------------------------------------------------------------

/// A computation producing a value, written to a place by an assignment.
#[derive(Debug, Clone, PartialEq)]
pub enum Rvalue {
    /// The operand's value, unchanged.
    Use(Operand),
    /// A unary operation.
    UnaryOp(UnOp, Operand),
    /// A binary operation; the result type follows [`BinOp`].
    BinaryOp(BinOp, Box<(Operand, Operand)>),
    /// `true` if the binary operation would overflow its integer type.
    ///
    /// Only `Add`, `Sub`, and `Mul` are allowed. Runtime lowering pairs it
    /// with an [`TerminatorKind::Assert`] to implement checked arithmetic.
    Overflows(BinOp, Box<(Operand, Operand)>),
    /// Converts the operand to the given type.
    ///
    /// In Checked MIR the conversion is exact or traps with
    /// [`AssertKind::LossyCast`]; runtime lowering makes the check an
    /// explicit [`Rvalue::CastLoses`] guard, after which the cast is the raw
    /// conversion its [`CastKind`] describes.
    Cast(CastKind, Operand, Type),
    /// `true` if the cast of the operand to the given type would not
    /// represent its value exactly. Never traps, whatever the value.
    CastLoses(CastKind, Operand, Type),
    /// Takes the address of a place, producing a `*T` or `&T`, or with
    /// [`Mutability::Mut`] a `*mut T` or `&mut T`.
    AddressOf(IndirectionKind, Mutability, Place),
    /// An array of this type whose elements the statements that follow
    /// write, every one of them, before it is read. It computes nothing:
    /// it says that the array has a value from here on, and that what was
    /// there before is gone.
    Unfilled(Type),
    /// Builds a compound value from its elements, in one step. Its type is
    /// derived from the operands.
    Aggregate(AggregateKind, Vec<Operand>),
}

/// The kind of value an [`Rvalue::Aggregate`] builds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AggregateKind {
    /// A tuple whose element types are the operand types.
    Tuple,
    /// A struct whose fields, in declaration order, are the operands.
    Struct(StructTy),
    /// An array with the given element type and length.
    Array(Box<Type>, u32),
}

impl Rvalue {
    /// The rvalue `op(lhs, rhs)`.
    pub fn binary(op: BinOp, lhs: Operand, rhs: Operand) -> Self {
        Rvalue::BinaryOp(op, Box::new((lhs, rhs)))
    }

    /// The rvalue `Overflows<op>(lhs, rhs)`.
    pub fn overflows(op: BinOp, lhs: Operand, rhs: Operand) -> Self {
        Rvalue::Overflows(op, Box::new((lhs, rhs)))
    }
}

// ---------------------------------------------------------------------------
// Textual forms (shared by the pretty-printer and diagnostics)
// ---------------------------------------------------------------------------

impl fmt::Display for Place {
    /// Writes `(*_1)` for a dereference and `_1.0` for an element.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = self.local.to_string();
        for elem in &self.projection {
            text = match elem {
                ProjectionElem::Deref => format!("(*{text})"),
                ProjectionElem::Field(index) => format!("{text}.{index}"),
                ProjectionElem::Index(index) => format!("{text}[{index}]"),
                ProjectionElem::ConstantIndex(index) => format!("{text}[{index}]"),
                ProjectionElem::Subrange { start, end } => format!("{text}[{start}..{end}]"),
                ProjectionElem::ConstantSubrange { start, end } => {
                    format!("{text}[{start}..{end}]")
                }
            };
        }
        f.write_str(&text)
    }
}

impl fmt::Display for Constant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("const ")?;
        write_const_value(f, &self.value, &self.ty)
    }
}

/// Writes `value`, of type `ty`, without the `const` keyword.
fn write_const_value(f: &mut fmt::Formatter<'_>, value: &ConstValue, ty: &Type) -> fmt::Result {
    match value {
        ConstValue::Bool(value) => write!(f, "{value}"),
        ConstValue::Int(value) => write!(f, "{value}_{ty}"),
        ConstValue::Float(value) => write!(f, "{value:?}_{ty}"),
        ConstValue::Address(value) => write!(f, "@{value:#x}: {ty}"),
        ConstValue::ZeroSized => write!(f, "{ty}()"),
        ConstValue::ArrayZero => write!(f, "zero::<{ty}>"),
        ConstValue::Repeat(value) => {
            let Type::Array(elem, len) = ty else {
                return write_untyped_value(f, value);
            };
            f.write_str("[")?;
            write_const_value(f, value, elem)?;
            write!(f, "; {len}]")
        }
        ConstValue::Bytes(bytes) => write!(f, "{}: {ty}", BytesText(bytes)),
        ConstValue::Tuple(values) => {
            if let Type::Array(elem, _) = ty {
                f.write_str("[")?;
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write_const_value(f, value, elem)?;
                }
                return f.write_str("]");
            }
            // A struct's field types are not at hand here: its name and the
            // bare values have to do.
            if let Type::Struct(struct_ty) = ty {
                f.write_str(&struct_ty.name)?;
            }
            f.write_str("(")?;
            let tys = ty.tuple_elems().unwrap_or_default();
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    f.write_str(", ")?;
                }
                match tys.get(index) {
                    Some(ty) => write_const_value(f, value, ty)?,
                    None => write_untyped_value(f, value)?,
                }
            }
            let one_tuple = values.len() == 1 && !matches!(ty, Type::Struct(_));
            f.write_str(if one_tuple { ",)" } else { ")" })
        }
    }
}

/// Writes `value` without its type, which is not known.
fn write_untyped_value(f: &mut fmt::Formatter<'_>, value: &ConstValue) -> fmt::Result {
    match value {
        ConstValue::Bool(value) => write!(f, "{value}"),
        ConstValue::Int(value) => write!(f, "{value}"),
        ConstValue::Float(value) => write!(f, "{value:?}"),
        ConstValue::Address(value) => write!(f, "@{value:#x}"),
        ConstValue::ZeroSized => f.write_str("()"),
        ConstValue::ArrayZero => f.write_str("zero_array"),
        ConstValue::Repeat(value) => {
            f.write_str("[")?;
            write_untyped_value(f, value)?;
            f.write_str("; _]")
        }
        ConstValue::Bytes(bytes) => write!(f, "{}", BytesText(bytes)),
        ConstValue::Tuple(values) => {
            f.write_str("(")?;
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    f.write_str(", ")?;
                }
                write_untyped_value(f, value)?;
            }
            f.write_str(")")
        }
    }
}

impl fmt::Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Operand::Copy(place) => write!(f, "copy {place}"),
            Operand::Constant(constant) => write!(f, "{constant}"),
        }
    }
}

impl fmt::Display for Rvalue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rvalue::Use(operand) => write!(f, "{operand}"),
            Rvalue::UnaryOp(op, operand) => write!(f, "{}({operand})", op.name()),
            Rvalue::BinaryOp(op, operands) => {
                write!(f, "{}({}, {})", op.name(), operands.0, operands.1)
            }
            Rvalue::Overflows(op, operands) => {
                write!(f, "Overflows{}({}, {})", op.name(), operands.0, operands.1)
            }
            Rvalue::Cast(kind, operand, ty) => write!(f, "{operand} as {ty} ({kind:?})"),
            Rvalue::CastLoses(kind, operand, ty) => {
                write!(f, "CastLoses({operand} as {ty} ({kind:?}))")
            }
            Rvalue::AddressOf(kind, mutability, place) => {
                let kind = match kind {
                    IndirectionKind::Pointer => "raw",
                    IndirectionKind::Reference => "ref",
                };
                write!(f, "@{kind} {}{place}", mutability.prefix_str())
            }
            Rvalue::Unfilled(ty) => write!(f, "unfilled {ty}"),
            Rvalue::Aggregate(kind, operands) => {
                let array = matches!(kind, AggregateKind::Array(..));
                if let AggregateKind::Struct(struct_ty) = kind {
                    f.write_str(&struct_ty.name)?;
                }
                f.write_str(if array { "[" } else { "(" })?;
                for (index, operand) in operands.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{operand}")?;
                }
                let one_tuple = operands.len() == 1 && *kind == AggregateKind::Tuple;
                f.write_str(if array {
                    "]"
                } else if one_tuple {
                    ",)"
                } else {
                    ")"
                })
            }
        }
    }
}

impl fmt::Display for StatementKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StatementKind::Assign(assign) => write!(f, "{} = {}", assign.0, assign.1),
            StatementKind::StorageLive(local) => write!(f, "StorageLive({local})"),
            StatementKind::StorageDead(local) => write!(f, "StorageDead({local})"),
            StatementKind::CopyElements(copy) => write!(
                f,
                "{}({}, {})",
                if copy.may_overlap {
                    "move_elements"
                } else {
                    "copy_elements"
                },
                copy.dst,
                copy.src
            ),
            StatementKind::Nop => f.write_str("nop"),
        }
    }
}

impl fmt::Display for TerminatorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TerminatorKind::Goto { target } => write!(f, "goto -> {target}"),
            TerminatorKind::SwitchInt { discr, targets } => {
                write!(f, "switchInt({discr}) -> [")?;
                for (value, target) in targets.iter() {
                    write!(f, "{value}: {target}, ")?;
                }
                write!(f, "otherwise: {}]", targets.otherwise())
            }
            TerminatorKind::Call {
                func,
                args,
                destination,
                target,
            } => write_call(f, func, args, destination, *target),
            TerminatorKind::Assert {
                cond,
                expected,
                kind,
                target,
            } => {
                let negation = if *expected { "" } else { "!" };
                write!(
                    f,
                    "assert({negation}{cond}, \"{}\") -> {target}",
                    kind.description()
                )
            }
            TerminatorKind::Return => f.write_str("return"),
            TerminatorKind::Unreachable => f.write_str("unreachable"),
            TerminatorKind::EndOfBody => f.write_str("end_of_body"),
        }
    }
}

/// Writes a call terminator as `destination = callee(args) -> target`.
///
/// `callee` is a parameter so that dumps can print a function name where
/// plain `Display` only knows the [`DefId`].
pub(super) fn write_call(
    out: &mut dyn fmt::Write,
    callee: impl fmt::Display,
    args: &[Operand],
    destination: &Place,
    target: Option<BasicBlock>,
) -> fmt::Result {
    write!(out, "{destination} = {callee}(")?;
    for (index, arg) in args.iter().enumerate() {
        if index > 0 {
            out.write_str(", ")?;
        }
        write!(out, "{arg}")?;
    }
    match target {
        Some(target) => write!(out, ") -> {target}"),
        None => out.write_str(") -> !"),
    }
}

/// Bytes written as a string literal: printable ASCII as is, the rest
/// escaped.
struct BytesText<'a>(&'a [u8]);

impl fmt::Display for BytesText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"")?;
        for &byte in self.0 {
            match byte {
                b'"' | b'\\' | b'{' => write!(f, "\\{}", byte as char)?,
                b'\n' => f.write_str("\\n")?,
                0x20..=0x7e => write!(f, "{}", byte as char)?,
                _ => write!(f, "\\x{byte:02X}")?,
            }
        }
        f.write_str("\"")
    }
}
