//! Operators shared by THIR and MIR.
//!
//! Both IRs speak the same operator vocabulary, so lowering THIR to MIR maps
//! operators one to one and never re-derives their meaning. Operator
//! *typing* rules live in [`crate::middle::mir::typing`].

use crate::types::{Mutability, Type};

/// Binary operators.
///
/// The logical operators `and`, `or`, and `xor` are not binary operators:
/// THIR keeps them as [`LogicalOp`](crate::middle::thir::LogicalOp), and MIR
/// construction lowers `and` and `or` to control flow, and `xor` to `BitXor`
/// on `bool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    /// Integer addition that keeps the low bits, whatever the overflow
    /// mode: `+%`, and sums the compiler makes that are known to fit.
    AddWrapping,
    /// Integer subtraction that keeps the low bits: `-%`.
    SubWrapping,
    /// Integer multiplication that keeps the low bits: `*%`.
    MulWrapping,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// Integer power with an unsigned exponent. Checked MIR only: runtime
    /// normalization expands it into a loop of multiplications.
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl BinOp {
    /// `+ - * / %`, on integers and floats.
    pub fn is_arithmetic(self) -> bool {
        matches!(
            self,
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
        )
    }

    /// `& | ^`
    pub fn is_bitwise(self) -> bool {
        matches!(self, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor)
    }

    /// `<< >>`
    pub fn is_shift(self) -> bool {
        matches!(self, BinOp::Shl | BinOp::Shr)
    }

    /// `== != < <= > >=`; these produce `bool`.
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
    }

    /// Operators that [`Rvalue::Overflows`](crate::middle::mir::Rvalue::Overflows) accepts.
    pub fn is_overflow_checkable(self) -> bool {
        matches!(self, BinOp::Add | BinOp::Sub | BinOp::Mul)
    }

    /// The name used in pretty-printed MIR.
    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "Add",
            BinOp::Sub => "Sub",
            BinOp::Mul => "Mul",
            BinOp::Div => "Div",
            BinOp::Rem => "Rem",
            BinOp::AddWrapping => "AddWrapping",
            BinOp::SubWrapping => "SubWrapping",
            BinOp::MulWrapping => "MulWrapping",
            BinOp::BitAnd => "BitAnd",
            BinOp::BitOr => "BitOr",
            BinOp::BitXor => "BitXor",
            BinOp::Shl => "Shl",
            BinOp::Shr => "Shr",
            BinOp::Pow => "Pow",
            BinOp::Eq => "Eq",
            BinOp::Ne => "Ne",
            BinOp::Lt => "Lt",
            BinOp::Le => "Le",
            BinOp::Gt => "Gt",
            BinOp::Ge => "Ge",
        }
    }
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnOp {
    /// Arithmetic negation of an integer or float.
    Neg,
    /// Logical not of a `bool`, bitwise not of an integer.
    Not,
}

impl UnOp {
    /// The name used in pretty-printed MIR.
    pub fn name(self) -> &'static str {
        match self {
            UnOp::Neg => "Neg",
            UnOp::Not => "Not",
        }
    }
}

/// The conversion performed by an [`Rvalue::Cast`](crate::middle::mir::Rvalue::Cast) or a THIR
/// [`ExprKind::Cast`](crate::middle::thir::ExprKind::Cast).
///
/// In THIR and in Checked MIR every cast is *exact or traps*: a value the
/// target type cannot represent exactly fails the cast at runtime (see
/// [`crate::middle::cast`]). Runtime MIR makes that check an explicit
/// [`Rvalue::CastLoses`](crate::middle::mir::Rvalue::CastLoses) guard, and
/// its casts are the raw machine conversions documented on each variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CastKind {
    /// Integer to integer. Raw: truncates, zero-extends, or sign-extends
    /// according to the widths and the source signedness.
    IntToInt,
    /// Integer to an integer that is not wider, keeping the low bits:
    /// `T.truncate(x)`. Never traps, whatever is lost.
    Truncate,
    /// `bool` to integer: 0 or 1.
    BoolToInt,
    /// Float to float. Raw: rounds to nearest or extends.
    FloatToFloat,
    /// Integer to float. Raw: rounds to nearest.
    IntToFloat,
    /// Float to integer. Raw: rounds toward zero; only defined for values
    /// in range, which the guard guarantees.
    FloatToInt,
    /// Pointer or reference to pointer or reference; the bits are unchanged.
    PtrToPtr,
    /// Pointer to `usize`; the bits are unchanged.
    PtrToInt,
    /// `usize` to pointer; the bits are unchanged.
    IntToPtr,
    /// A slice to its length, a `usize`.
    SliceLength,
    /// A slice to the address of its first element, a `*T` or `*mut T`.
    SlicePointer,
}

/// Whether an address is a raw pointer (`*T`) or a reference (`&T`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndirectionKind {
    /// `*T`, an opaque pointer.
    Pointer,
    /// `&T`, an auto-dereferenced reference.
    Reference,
}

impl IndirectionKind {
    /// The pointer type of this kind pointing at `pointee`, which can be
    /// written through when `mutability` is [`Mutability::Mut`].
    pub fn pointer_to(self, pointee: Type, mutability: Mutability) -> Type {
        match self {
            IndirectionKind::Pointer => Type::Pointer(Box::new(pointee), mutability),
            IndirectionKind::Reference => Type::Reference(Box::new(pointee), mutability),
        }
    }
}
