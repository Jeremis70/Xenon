//! Type derivation for MIR places, operands, and rvalues.
//!
//! MIR stores types only on locals and constants; every other type is
//! derived from those by the rules in this module. These rules are the
//! single source of truth for MIR typing: the builder, the verifier, passes,
//! and backends all call them instead of re-implementing type inference.
//!
//! MIR typing is strict. Operands of a binary operation must already have
//! identical types (except shift amounts): any implicit conversions of the
//! source language are made explicit as casts before MIR is built.

use std::borrow::Cow;

use thiserror::Error;

use crate::index::IndexVec;
use crate::types::{StructTable, Type};

use super::body::{Body, Local, LocalDecl};
use super::syntax::{AggregateKind, BinOp, CastKind, Operand, Place, ProjectionElem, Rvalue, UnOp};

/// Anything that owns MIR local declarations and can therefore type places.
pub trait HasLocalDecls {
    /// The declarations of every local, indexed by [`Local`].
    fn local_decls(&self) -> &IndexVec<Local, LocalDecl>;
}

impl HasLocalDecls for IndexVec<Local, LocalDecl> {
    fn local_decls(&self) -> &IndexVec<Local, LocalDecl> {
        self
    }
}

impl HasLocalDecls for Body {
    fn local_decls(&self) -> &IndexVec<Local, LocalDecl> {
        Body::local_decls(self)
    }
}

/// A MIR construct whose type cannot be derived.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum TypingError {
    #[error("use of undeclared local `{0}`")]
    UnknownLocal(Local),

    #[error("cannot dereference a value of non-pointer type `{0}`")]
    DerefOfNonPointer(Type),

    #[error("`{ty}` has no element {index}")]
    InvalidField { ty: Type, index: u32 },
    #[error("cannot index `{0}`")]
    IndexOfNonArray(Type),
    #[error("array index must be integer, found `{0}`")]
    InvalidIndex(Type),

    #[error("aggregate does not match the definition of `{0}`")]
    InvalidAggregate(Type),

    #[error("`{op:?}` operands have different types `{lhs}` and `{rhs}`")]
    OperandMismatch { op: BinOp, lhs: Type, rhs: Type },

    #[error("`{op:?}` is not defined for operands of type `{ty}`")]
    InvalidBinaryOperand { op: BinOp, ty: Type },

    #[error("shift amount must be an integer, found `{0}`")]
    InvalidShiftAmount(Type),

    #[error("exponent must be an unsigned integer, found `{0}`")]
    InvalidExponent(Type),

    #[error("`{op:?}` is not defined for an operand of type `{ty}`")]
    InvalidUnaryOperand { op: UnOp, ty: Type },

    #[error("overflow checks are not defined for `{0:?}`")]
    UncheckableOverflowOp(BinOp),

    #[error("`{kind:?}` cast from `{from}` to `{to}` is invalid")]
    InvalidCast {
        kind: CastKind,
        from: Type,
        to: Type,
    },
}

/// The type of the value stored at `place`. Only a range of elements has
/// a type no local or constant stores.
pub fn place_ty<'a>(
    place: &Place,
    decls: &'a impl HasLocalDecls,
    structs: &'a StructTable,
) -> Result<Cow<'a, Type>, TypingError> {
    let mut ty = Cow::Borrowed(
        &decls
            .local_decls()
            .get(place.local)
            .ok_or(TypingError::UnknownLocal(place.local))?
            .ty,
    );
    for elem in &place.projection {
        ty = match ty {
            Cow::Borrowed(ty) => projection_ty(ty, elem, decls, structs)?,
            Cow::Owned(ty) => Cow::Owned(projection_ty(&ty, elem, decls, structs)?.into_owned()),
        };
    }
    Ok(ty)
}

/// The type of `elem` applied to a place of type `ty`.
fn projection_ty<'a>(
    ty: &'a Type,
    elem: &ProjectionElem,
    decls: &impl HasLocalDecls,
    structs: &'a StructTable,
) -> Result<Cow<'a, Type>, TypingError> {
    for index in elem.index_locals() {
        let index_ty = &decls
            .local_decls()
            .get(index)
            .ok_or(TypingError::UnknownLocal(index))?
            .ty;
        if !index_ty.is_integer() {
            return Err(TypingError::InvalidIndex(index_ty.clone()));
        }
    }
    Ok(match elem {
        ProjectionElem::Deref => Cow::Borrowed(
            ty.pointee()
                .ok_or_else(|| TypingError::DerefOfNonPointer(ty.clone()))?,
        ),
        ProjectionElem::Field(index) => {
            Cow::Borrowed(structs.field_ty(ty, *index).ok_or_else(|| {
                TypingError::InvalidField {
                    ty: ty.clone(),
                    index: *index,
                }
            })?)
        }
        ProjectionElem::Index(_) => Cow::Borrowed(
            ty.elem_ty()
                .ok_or_else(|| TypingError::IndexOfNonArray(ty.clone()))?,
        ),
        ProjectionElem::ConstantIndex(index) => match ty {
            Type::Array(elem, len) if index < len => Cow::Borrowed(elem),
            Type::Array(..) => {
                return Err(TypingError::InvalidField {
                    ty: ty.clone(),
                    index: *index,
                });
            }
            Type::Elements(_) | Type::Text => {
                Cow::Borrowed(ty.elem_ty().expect("runs have elements"))
            }
            _ => return Err(TypingError::IndexOfNonArray(ty.clone())),
        },
        ProjectionElem::Subrange { .. } => match ty {
            Type::Elements(_) | Type::Text => Cow::Borrowed(ty),
            Type::Array(elem, _) => Cow::Owned(Type::Elements(elem.clone())),
            _ => return Err(TypingError::IndexOfNonArray(ty.clone())),
        },
        ProjectionElem::ConstantSubrange { start, end } => match ty {
            Type::Array(_, len) if start > end || end > len => {
                return Err(TypingError::InvalidField {
                    ty: ty.clone(),
                    index: *end,
                });
            }
            Type::Elements(_) | Type::Text => Cow::Borrowed(ty),
            Type::Array(elem, _) => Cow::Owned(Type::Elements(elem.clone())),
            _ => return Err(TypingError::IndexOfNonArray(ty.clone())),
        },
    })
}

/// The type of the value produced by `operand`.
pub fn operand_ty<'a>(
    operand: &'a Operand,
    decls: &'a impl HasLocalDecls,
    structs: &'a StructTable,
) -> Result<Cow<'a, Type>, TypingError> {
    match operand {
        Operand::Copy(place) => place_ty(place, decls, structs),
        Operand::Constant(constant) => Ok(Cow::Borrowed(&constant.ty)),
    }
}

/// The type of the value produced by `rvalue`.
pub fn rvalue_ty(
    rvalue: &Rvalue,
    decls: &impl HasLocalDecls,
    structs: &StructTable,
) -> Result<Type, TypingError> {
    match rvalue {
        Rvalue::Use(operand) => operand_ty(operand, decls, structs).map(Cow::into_owned),
        Rvalue::UnaryOp(op, operand) => unary_op_ty(*op, &*operand_ty(operand, decls, structs)?),
        Rvalue::BinaryOp(op, operands) => binary_op_ty(
            *op,
            &*operand_ty(&operands.0, decls, structs)?,
            &*operand_ty(&operands.1, decls, structs)?,
        ),
        Rvalue::Overflows(op, operands) => {
            let lhs = operand_ty(&operands.0, decls, structs)?;
            let rhs = operand_ty(&operands.1, decls, structs)?;
            if !op.is_overflow_checkable() {
                return Err(TypingError::UncheckableOverflowOp(*op));
            }
            binary_op_ty(*op, &lhs, &rhs)?;
            if !lhs.is_integer() {
                return Err(TypingError::InvalidBinaryOperand {
                    op: *op,
                    ty: lhs.into_owned(),
                });
            }
            Ok(Type::Bool)
        }
        Rvalue::Cast(kind, operand, target) => {
            let source = operand_ty(operand, decls, structs)?;
            check_cast(*kind, &source, target)?;
            Ok(target.clone())
        }
        Rvalue::CastLoses(kind, operand, target) => {
            let source = operand_ty(operand, decls, structs)?;
            check_cast(*kind, &source, target)?;
            Ok(Type::Bool)
        }
        Rvalue::AddressOf(kind, mutability, place) => {
            Ok(kind.pointer_to(place_ty(place, decls, structs)?.into_owned(), *mutability))
        }
        Rvalue::Unfilled(ty) => Ok(ty.clone()),
        Rvalue::Aggregate(AggregateKind::Tuple, operands) => Ok(Type::Tuple(
            operands
                .iter()
                .map(|operand| operand_ty(operand, decls, structs).map(Cow::into_owned))
                .collect::<Result<_, _>>()?,
        )),
        Rvalue::Aggregate(AggregateKind::Array(elem, len), operands) => {
            let ty = Type::Array(elem.clone(), *len);
            if operands.len() != *len as usize {
                return Err(TypingError::InvalidAggregate(ty));
            }
            for operand in operands {
                if *operand_ty(operand, decls, structs)? != **elem {
                    return Err(TypingError::InvalidAggregate(ty));
                }
            }
            Ok(ty)
        }
        Rvalue::Aggregate(AggregateKind::Struct(struct_ty), operands) => {
            let ty = Type::Struct(struct_ty.clone());
            let fields = structs.get(struct_ty.id).map(|def| def.fields.as_slice());
            let matches = match fields {
                Some(fields) if fields.len() == operands.len() => {
                    let mut all = true;
                    for (field, operand) in fields.iter().zip(operands) {
                        all &= *operand_ty(operand, decls, structs)? == field.ty;
                    }
                    all
                }
                _ => false,
            };
            if matches {
                Ok(ty)
            } else {
                Err(TypingError::InvalidAggregate(ty))
            }
        }
    }
}

/// Whether `rvalue` computes on a zero-sized integer: it is an operation,
/// rather than a plain use or an address, and an operand or its result is
/// zero-sized.
///
/// Zero-sized integers have no bits to compute on, so Runtime MIR contains
/// no such rvalue: runtime normalization replaces each by its result.
pub fn computes_on_zero_sized(
    rvalue: &Rvalue,
    decls: &impl HasLocalDecls,
    structs: &StructTable,
) -> Result<bool, TypingError> {
    let (first, second) = match rvalue {
        Rvalue::Use(_) | Rvalue::AddressOf(..) | Rvalue::Unfilled(_) | Rvalue::Aggregate(..) => {
            return Ok(false);
        }
        Rvalue::UnaryOp(_, operand)
        | Rvalue::Cast(_, operand, _)
        | Rvalue::CastLoses(_, operand, _) => (operand, None),
        Rvalue::BinaryOp(_, operands) | Rvalue::Overflows(_, operands) => {
            (&operands.0, Some(&operands.1))
        }
    };
    for operand in std::iter::once(first).chain(second) {
        if operand_ty(operand, decls, structs)?.is_zero_sized(structs) {
            return Ok(true);
        }
    }
    Ok(rvalue_ty(rvalue, decls, structs)?.is_zero_sized(structs))
}

/// The result type of `op` applied to an operand of type `ty`.
pub fn unary_op_ty(op: UnOp, ty: &Type) -> Result<Type, TypingError> {
    let valid = match op {
        UnOp::Neg => ty.is_integer() || ty.is_float(),
        UnOp::Not => ty.is_integer() || ty.is_bool(),
    };
    if valid {
        Ok(ty.clone())
    } else {
        Err(TypingError::InvalidUnaryOperand { op, ty: ty.clone() })
    }
}

/// The result type of `op` applied to operands of types `lhs` and `rhs`.
pub fn binary_op_ty(op: BinOp, lhs: &Type, rhs: &Type) -> Result<Type, TypingError> {
    if op.is_shift() {
        if !lhs.is_integer() {
            return Err(TypingError::InvalidBinaryOperand {
                op,
                ty: lhs.clone(),
            });
        }
        if !rhs.is_integer() {
            return Err(TypingError::InvalidShiftAmount(rhs.clone()));
        }
        return Ok(lhs.clone());
    }

    if op == BinOp::Pow {
        if !lhs.is_integer() {
            return Err(TypingError::InvalidBinaryOperand {
                op,
                ty: lhs.clone(),
            });
        }
        if !rhs.is_unsigned_integer() {
            return Err(TypingError::InvalidExponent(rhs.clone()));
        }
        return Ok(lhs.clone());
    }

    if lhs != rhs {
        return Err(TypingError::OperandMismatch {
            op,
            lhs: lhs.clone(),
            rhs: rhs.clone(),
        });
    }

    let valid = match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
            lhs.is_integer() || lhs.is_float()
        }
        BinOp::AddWrapping | BinOp::SubWrapping | BinOp::MulWrapping => lhs.is_integer(),
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => lhs.is_integer() || lhs.is_bool(),
        // Compound values have no comparison: MIR construction compares
        // tuples element by element.
        BinOp::Eq | BinOp::Ne => {
            lhs.is_integer()
                || lhs.is_float()
                || lhs.is_bool()
                || (lhs.is_indirect() && !lhs.is_view())
        }
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            lhs.is_integer() || lhs.is_float() || lhs.is_bool()
        }
        // Shifts and powers are fully handled above.
        BinOp::Shl | BinOp::Shr | BinOp::Pow => false,
    };
    if !valid {
        return Err(TypingError::InvalidBinaryOperand {
            op,
            ty: lhs.clone(),
        });
    }

    Ok(if op.is_comparison() {
        Type::Bool
    } else {
        lhs.clone()
    })
}

/// Checks that a cast of `kind` may convert `from` into `to`.
pub fn check_cast(kind: CastKind, from: &Type, to: &Type) -> Result<(), TypingError> {
    let valid = match kind {
        CastKind::IntToInt => from.is_integer() && to.is_integer(),
        // That `to` is no wider is for the type checker: only it knows the
        // width of `usize`.
        CastKind::Truncate => from.is_integer() && to.is_integer(),
        CastKind::BoolToInt => from.is_bool() && to.is_integer(),
        CastKind::FloatToFloat => from.is_float() && to.is_float(),
        CastKind::IntToFloat => from.is_integer() && to.is_float(),
        CastKind::FloatToInt => from.is_float() && to.is_integer(),
        // A view stays a view: `[]mut T` to `[]T`, `str` to `[]u8`.
        CastKind::PtrToPtr => {
            from.is_indirect() && to.is_indirect() && from.is_view() == to.is_view()
        }
        // A view is an address and a length: no integer is one.
        CastKind::PtrToInt => from.is_indirect() && !from.is_view() && *to == Type::USize,
        CastKind::IntToPtr => *from == Type::USize && to.is_indirect() && !to.is_view(),
        CastKind::SliceLength => from.is_view() && *to == Type::USize,
        CastKind::SlicePointer => match (from, to) {
            (Type::Reference(run, from_mut), Type::Pointer(pointee, to_mut)) => {
                run.is_unsized()
                    && run.elem_ty() == Some(pointee)
                    && (from_mut.is_mut() || !to_mut.is_mut())
            }
            _ => false,
        },
    };
    if valid {
        Ok(())
    } else {
        Err(TypingError::InvalidCast {
            kind,
            from: from.clone(),
            to: to.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Mutability;

    /// A slice or `str` is an address and a length, which no integer is.
    #[test]
    fn views_are_not_cast_to_or_from_addresses() {
        let bytes = Type::slice(Type::UInt(8), Mutability::Not);
        let pointer = Type::Pointer(Box::new(Type::UInt(8)), Mutability::Not);
        for (ty, valid) in [(Type::str(), false), (bytes, false), (pointer, true)] {
            for (kind, from, to) in [
                (CastKind::PtrToInt, &ty, &Type::USize),
                (CastKind::IntToPtr, &Type::USize, &ty),
            ] {
                assert_eq!(check_cast(kind, from, to).is_ok(), valid, "{from} to {to}");
            }
        }
    }
}
