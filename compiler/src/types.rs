//! Semantic types shared by every compiler stage.
//!
//! The AST spells types with its own syntax (`ast::TypeExpr`), which the
//! type checker resolves to this representation. The type itself is a
//! semantic concept: the type checker, MIR, and backends all consume it. It
//! therefore lives below the frontend in the dependency graph so that the
//! middle end never has to depend on syntax modules.

use crate::error::TypeError;
use crate::index::{IndexVec, newtype_index};
use crate::source::Span;
use num_bigint::BigInt;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

/// The widest integer type: LLVM's `IntegerType::MAX_INT_BITS`. Where the
/// compiler needs a wider one of its own, to compare or subtract without
/// overflow, the program is refused.
pub const MAX_INT_WIDTH: u32 = 1 << 23;

/// A fully resolved Xenon type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    /// Signed integer with a bit width from 0 through [`MAX_INT_WIDTH`].
    Int(u32),
    /// Unsigned integer with a bit width from 0 through [`MAX_INT_WIDTH`].
    UInt(u32),

    /// Pointer-sized unsigned integer; its width depends on the target.
    USize,
    /// Pointer-sized signed integer; its width depends on the target.
    ISize,

    Float16,
    BFloat16,
    Float32,
    Float64,
    Float128,

    Bool,

    /// Opaque pointer `*T` or `*mut T`: reads and writes require an
    /// explicit dereference, and only a `*mut T` can be written through.
    Pointer(Box<Type>, Mutability),
    /// Transparent reference `&T` or `&mut T`: the source language
    /// auto-dereferences it, and only a `&mut T` can be written through.
    Reference(Box<Type>, Mutability),

    /// Anonymous positional product `(T1, T2, ..)`. The empty tuple `()` is
    /// the unit type, the return type of functions that return nothing.
    Tuple(Vec<Type>),
    /// A fixed-size homogeneous array, written `[N]T`.
    Array(Box<Type>, u32),
    /// A run of `T` whose length is known only at runtime: what a slice
    /// refers to. A slice `[]T` is a `&` to it, `[]mut T` a `&mut`.
    /// Elements are only ever reached through a slice or as a range of an
    /// array, never held in a variable: they are no type of the source.
    Elements(Box<Type>),
    /// Bytes of valid UTF-8 whose length is known only at runtime: what a
    /// `str` refers to (`str` is a `&` to it). Like [`Type::Elements`] of
    /// `u8`, but cut only between characters and never indexed.
    Text,

    /// A user-defined `struct`. Its fields live in the program's
    /// [`StructTable`].
    Struct(StructTy),
}

/// Whether something can be changed: a variable (`let` or `var`), or what a
/// pointer or reference leads to (`*T` or `*mut T`, `&T` or `&mut T`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Mutability {
    /// Read-only: `let`, `*T`, `&T`.
    Not,
    /// Writable: `var`, `*mut T`, `&mut T`.
    Mut,
}

impl Mutability {
    /// Whether this is [`Mutability::Mut`].
    pub fn is_mut(self) -> bool {
        self == Mutability::Mut
    }

    /// The `mut ` written after `&` or `*`, or nothing.
    pub fn prefix_str(self) -> &'static str {
        match self {
            Mutability::Not => "",
            Mutability::Mut => "mut ",
        }
    }
}

newtype_index! {
    /// Identifies a struct definition within a compiled program.
    pub struct StructId = "struct{}";
}

/// A reference to a struct definition.
///
/// Two struct types are the same type exactly when they have the same
/// [`StructId`]; the name only labels the type in diagnostics and dumps,
/// which therefore need no [`StructTable`] to print a type.
#[derive(Debug, Clone)]
pub struct StructTy {
    pub id: StructId,
    pub name: Arc<str>,
}

impl PartialEq for StructTy {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for StructTy {}

impl std::hash::Hash for StructTy {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// One field of a struct.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
    pub name: String,
    pub ty: Type,
    /// Where the field is declared.
    pub span: Span,
}

/// The definition of a struct: its fields, in declaration order, which is
/// also their layout order.
#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub name: Arc<str>,
    pub fields: Vec<FieldDef>,
    /// Where the struct is declared.
    pub span: Span,
}

/// Every struct definition of a program, indexed by [`StructId`].
///
/// A [`Type::Struct`] only names its definition, so whatever depends on the
/// fields of a struct (its layout, the type of a field, whether it has any
/// bits) is answered here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StructTable {
    defs: IndexVec<StructId, StructDef>,
}

impl StructTable {
    /// Adds a definition and returns its identifier.
    pub fn push(&mut self, def: StructDef) -> StructId {
        self.defs.push(def)
    }

    /// The definition of `id`, if it exists.
    pub fn get(&self, id: StructId) -> Option<&StructDef> {
        self.defs.get(id)
    }

    /// Mutable access to the definition of `id`, if it exists.
    pub fn get_mut(&mut self, id: StructId) -> Option<&mut StructDef> {
        self.defs.get_mut(id)
    }

    /// Every definition with its identifier, in declaration order.
    pub fn iter_enumerated(&self) -> impl DoubleEndedIterator<Item = (StructId, &StructDef)> + '_ {
        self.defs.iter_enumerated()
    }

    /// The type of the struct `id`.
    ///
    /// # Panics
    ///
    /// Panics if `id` is not defined in this table.
    pub fn ty(&self, id: StructId) -> Type {
        Type::Struct(StructTy {
            id,
            name: self.defs[id].name.clone(),
        })
    }

    /// The type of element `index` of a tuple or struct `ty`; `None` for
    /// other types, unknown structs, and indices out of range.
    pub fn field_ty<'a>(&'a self, ty: &'a Type, index: u32) -> Option<&'a Type> {
        match ty {
            Type::Tuple(elems) => elems.get(index as usize),
            Type::Struct(struct_ty) => {
                let field = self.get(struct_ty.id)?.fields.get(index as usize)?;
                Some(&field.ty)
            }
            _ => None,
        }
    }

    /// The element types of a tuple or struct `ty`, in order; `None` for
    /// other types and unknown structs.
    pub fn field_tys(&self, ty: &Type) -> Option<Vec<Type>> {
        match ty {
            Type::Tuple(elems) => Some(elems.clone()),
            Type::Struct(struct_ty) => {
                let def = self.get(struct_ty.id)?;
                Some(def.fields.iter().map(|field| field.ty.clone()).collect())
            }
            _ => None,
        }
    }
}

impl Type {
    /// Returns `(min, max)` bounds for fixed-width integer types.
    ///
    /// Returns `None` for non-integer types and for `usize`/`isize`, whose
    /// width depends on the target (see `middle::target::TargetSpec`).
    pub fn bounds(&self) -> Option<(BigInt, BigInt)> {
        match self {
            Type::UInt(n) => Some(unsigned_bounds(*n)),
            Type::Int(n) => Some(signed_bounds(*n)),
            _ => None,
        }
    }

    /// Returns the pointee type for `*T` and `&T`, `None` otherwise.
    pub fn pointee(&self) -> Option<&Type> {
        match self {
            Type::Pointer(inner, _) | Type::Reference(inner, _) => Some(inner),
            _ => None,
        }
    }

    /// Whether a pointer or reference can be written through; `None` for
    /// any other type.
    pub fn indirect_mutability(&self) -> Option<Mutability> {
        match self {
            Type::Pointer(_, mutability) | Type::Reference(_, mutability) => Some(*mutability),
            _ => None,
        }
    }

    /// The slice `[]elem`, or `[]mut elem` for [`Mutability::Mut`].
    pub fn slice(elem: Type, mutability: Mutability) -> Self {
        Type::Reference(Box::new(Type::Elements(Box::new(elem))), mutability)
    }

    /// The element type and mutability of a slice `[]T` or `[]mut T`.
    pub fn as_slice(&self) -> Option<(&Type, Mutability)> {
        match self {
            Type::Reference(inner, mutability) => match &**inner {
                Type::Elements(elem) => Some((elem, *mutability)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The text type `str`.
    pub fn str() -> Self {
        Type::Reference(Box::new(Type::Text), Mutability::Not)
    }

    /// Whether this is `str`.
    pub fn is_str(&self) -> bool {
        matches!(self, Type::Reference(inner, _) if **inner == Type::Text)
    }

    /// Whether this is a slice, `[]T` or `[]mut T`.
    pub fn is_slice(&self) -> bool {
        self.as_slice().is_some()
    }

    /// The element type of an array `[N]T` or of elements `[_]T`; `u8`
    /// for the bytes of a `str`.
    pub fn elem_ty(&self) -> Option<&Type> {
        static BYTE: Type = Type::UInt(8);
        match self {
            Type::Array(elem, _) | Type::Elements(elem) => Some(elem),
            Type::Text => Some(&BYTE),
            _ => None,
        }
    }

    /// Whether this is a reference to a run known at runtime: a slice or
    /// `str`, held as an address and a length.
    pub fn is_view(&self) -> bool {
        matches!(self, Type::Reference(inner, _) if inner.is_unsized())
    }

    /// The type of a range of this array or run: `[_]T` for `[N]T` and
    /// `[_]T`, the bytes of a `str` for those bytes.
    pub fn subrange_ty(&self) -> Option<Type> {
        match self {
            Type::Array(elem, _) | Type::Elements(elem) => Some(Type::Elements(elem.clone())),
            Type::Text => Some(Type::Text),
            _ => None,
        }
    }

    /// Whether this is a run of elements known at runtime: `[_]T` or the
    /// bytes of a `str`.
    pub fn is_unsized(&self) -> bool {
        matches!(self, Type::Elements(_) | Type::Text)
    }

    /// Returns `true` for pointer and reference types.
    pub fn is_indirect(&self) -> bool {
        matches!(self, Type::Pointer(..) | Type::Reference(..))
    }

    /// The type a value of this type converts to implicitly where `target`
    /// is expected: `&mut T` to `&T` and `*mut T` to `*T`, at the outer
    /// level only. Returns whether the conversion applies.
    pub fn coerces_to(&self, target: &Type) -> bool {
        match (self, target) {
            (Type::Reference(inner, Mutability::Mut), Type::Reference(other, Mutability::Not))
            | (Type::Pointer(inner, Mutability::Mut), Type::Pointer(other, Mutability::Not)) => {
                inner == other || self.unsizes_to(target)
            }
            _ => self.unsizes_to(target),
        }
    }

    /// Whether this `&[N]T` or `&mut [N]T` converts to the slice `target`,
    /// `[]T`, or `[]mut T` from a `&mut`.
    pub fn unsizes_to(&self, target: &Type) -> bool {
        match (self, target.as_slice()) {
            (Type::Reference(array, mutability), Some((elem, slice_mut))) => {
                matches!(&**array, Type::Array(inner, _) if **inner == *elem)
                    && (mutability.is_mut() || !slice_mut.is_mut())
            }
            _ => false,
        }
    }

    /// Returns `true` for every integer type, including `usize`/`isize`.
    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            Type::Int(_) | Type::UInt(_) | Type::USize | Type::ISize
        )
    }

    /// Returns `true` for types with a single value and no bits: `i0` and
    /// `u0`, which only hold `0`, and aggregates of such types,
    /// including `()`, structs without fields, and empty arrays.
    pub fn is_zero_sized(&self, structs: &StructTable) -> bool {
        self.is_zero_sized_with(structs, &mut HashMap::new())
    }

    /// [`Self::is_zero_sized`], deciding each struct once: `known` holds
    /// the answers so far. A struct used for many fields is one definition,
    /// however large the tree of fields it spans.
    fn is_zero_sized_with(
        &self,
        structs: &StructTable,
        known: &mut HashMap<StructId, bool>,
    ) -> bool {
        match self {
            Type::Int(0) | Type::UInt(0) => true,
            Type::Array(elem, len) => *len == 0 || elem.is_zero_sized_with(structs, known),
            Type::Tuple(elems) => elems
                .iter()
                .all(|elem| elem.is_zero_sized_with(structs, known)),
            Type::Struct(struct_ty) => {
                if let Some(&zero_sized) = known.get(&struct_ty.id) {
                    return zero_sized;
                }
                let zero_sized = structs.get(struct_ty.id).is_some_and(|def| {
                    def.fields
                        .iter()
                        .all(|field| field.ty.is_zero_sized_with(structs, known))
                });
                known.insert(struct_ty.id, zero_sized);
                zero_sized
            }
            _ => false,
        }
    }

    /// Returns `true` for tuples, structs, and arrays, the types made of elements.
    pub fn is_aggregate(&self) -> bool {
        matches!(self, Type::Tuple(_) | Type::Struct(_) | Type::Array(..))
    }

    /// Returns `true` for a view: a reference type, or a tuple, array or
    /// struct with a reference anywhere in it. A struct `structs` does not
    /// define yet contains none.
    pub fn contains_reference(&self, structs: &StructTable) -> bool {
        self.contains_reference_memo(structs, false, &mut HashMap::new())
    }

    /// Returns `true` for a type with a `&mut` in it, not behind another
    /// reference.
    pub fn contains_mut_reference(&self, structs: &StructTable) -> bool {
        self.contains_reference_memo(structs, true, &mut HashMap::new())
    }

    /// [`Self::contains_reference`], or [`Self::contains_mut_reference`]
    /// with `mut_only`, remembering the answer for each struct so that
    /// structs sharing field types are looked at once.
    fn contains_reference_memo(
        &self,
        structs: &StructTable,
        mut_only: bool,
        memo: &mut HashMap<StructId, bool>,
    ) -> bool {
        match self {
            Type::Reference(_, mutability) => !mut_only || mutability.is_mut(),
            Type::Array(elem, _) | Type::Elements(elem) => {
                elem.contains_reference_memo(structs, mut_only, memo)
            }
            Type::Tuple(elems) => elems
                .iter()
                .any(|elem| elem.contains_reference_memo(structs, mut_only, memo)),
            Type::Struct(struct_ty) => {
                if let Some(&known) = memo.get(&struct_ty.id) {
                    return known;
                }
                // A struct cannot contain itself, so this terminates.
                let found = structs.get(struct_ty.id).is_some_and(|def| {
                    def.fields
                        .iter()
                        .any(|field| field.ty.contains_reference_memo(structs, mut_only, memo))
                });
                memo.insert(struct_ty.id, found);
                found
            }
            // Every type is listed: the borrow check records no loan in a
            // type said to hold no reference, so a new one must be decided.
            Type::Int(_)
            | Type::UInt(_)
            | Type::USize
            | Type::ISize
            | Type::Float16
            | Type::BFloat16
            | Type::Float32
            | Type::Float64
            | Type::Float128
            | Type::Bool
            | Type::Pointer(..)
            | Type::Text => false,
        }
    }

    /// The unit type `()`.
    pub fn unit() -> Self {
        Type::Tuple(Vec::new())
    }

    /// Returns `true` for the unit type `()`.
    pub fn is_unit(&self) -> bool {
        matches!(self, Type::Tuple(elems) if elems.is_empty())
    }

    /// The element types of a tuple, `None` for other types.
    pub fn tuple_elems(&self) -> Option<&[Type]> {
        match self {
            Type::Tuple(elems) => Some(elems),
            _ => None,
        }
    }

    /// Returns `true` for signed integer types (`iN`, `isize`).
    pub fn is_signed_integer(&self) -> bool {
        matches!(self, Type::Int(_) | Type::ISize)
    }

    /// Returns `true` for unsigned integer types (`uN`, `usize`).
    pub fn is_unsigned_integer(&self) -> bool {
        matches!(self, Type::UInt(_) | Type::USize)
    }

    /// Returns `true` for every floating-point type.
    pub fn is_float(&self) -> bool {
        matches!(
            self,
            Type::Float16 | Type::BFloat16 | Type::Float32 | Type::Float64 | Type::Float128
        )
    }

    /// Returns `true` for `bool`.
    pub fn is_bool(&self) -> bool {
        matches!(self, Type::Bool)
    }

    /// Bit width of a floating-point type, `None` for non-floats.
    ///
    /// Float widths are target-independent, unlike `usize`/`isize`.
    pub fn float_width(&self) -> Option<u32> {
        match self {
            Type::Float16 | Type::BFloat16 => Some(16),
            Type::Float32 => Some(32),
            Type::Float64 => Some(64),
            Type::Float128 => Some(128),
            _ => None,
        }
    }

    /// Significand precision of a floating-point type in bits, counting the
    /// implicit leading bit; `None` for non-floats. Every integer of at most
    /// this many bits is exactly representable.
    pub fn float_precision(&self) -> Option<u32> {
        match self {
            Type::Float16 => Some(11),
            Type::BFloat16 => Some(8),
            Type::Float32 => Some(24),
            Type::Float64 => Some(53),
            Type::Float128 => Some(113),
            _ => None,
        }
    }

    /// Largest finite exponent of a floating-point type: every finite value
    /// is below `2^(max_exponent + 1)`. `None` for non-floats.
    pub fn float_max_exponent(&self) -> Option<i32> {
        match self {
            Type::Float16 => Some(15),
            Type::BFloat16 | Type::Float32 => Some(127),
            Type::Float64 => Some(1023),
            Type::Float128 => Some(16383),
            _ => None,
        }
    }
}

/// Inclusive value range of an unsigned integer of `width` bits.
pub(crate) fn unsigned_bounds(width: u32) -> (BigInt, BigInt) {
    (BigInt::ZERO, (BigInt::from(1) << width) - 1)
}

/// Inclusive value range of a two's-complement integer of `width` bits.
/// A zero-width integer has no sign bit and holds only `0`.
pub(crate) fn signed_bounds(width: u32) -> (BigInt, BigInt) {
    let Some(magnitude_width) = width.checked_sub(1) else {
        return (BigInt::ZERO, BigInt::ZERO);
    };
    let half = BigInt::from(1) << magnitude_width;
    (-half.clone(), half - 1)
}

impl FromStr for Type {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "usize" => return Ok(Type::USize),
            "isize" => return Ok(Type::ISize),
            "bool" => return Ok(Type::Bool),
            "str" => return Ok(Type::str()),
            "f16" => return Ok(Type::Float16),
            "bf16" => return Ok(Type::BFloat16),
            "f32" => return Ok(Type::Float32),
            "f64" => return Ok(Type::Float64),
            "f128" => return Ok(Type::Float128),
            _ => {}
        }

        // Parameterised integer types: (i|u)<width>. Any other name, such
        // as `item` or `u`, is no built-in type.
        let (signed, digits) = if let Some(rest) = s.strip_prefix('i') {
            (true, rest)
        } else if let Some(rest) = s.strip_prefix('u') {
            (false, rest)
        } else {
            return Err(TypeError::Unknown(s.to_owned()));
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(TypeError::Unknown(s.to_owned()));
        }

        // Too many digits for a `u32` is too wide as well.
        let width = digits
            .parse::<u32>()
            .ok()
            .filter(|width| *width <= MAX_INT_WIDTH)
            .ok_or_else(|| TypeError::IntegerTooWide { ty: s.to_owned() })?;

        Ok(if signed {
            Type::Int(width)
        } else {
            Type::UInt(width)
        })
    }
}

impl std::fmt::Display for Type {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Type::Int(w) => write!(f, "i{w}"),
            Type::UInt(w) => write!(f, "u{w}"),
            Type::USize => write!(f, "usize"),
            Type::ISize => write!(f, "isize"),
            Type::Float16 => write!(f, "f16"),
            Type::BFloat16 => write!(f, "bf16"),
            Type::Float32 => write!(f, "f32"),
            Type::Float64 => write!(f, "f64"),
            Type::Float128 => write!(f, "f128"),
            Type::Bool => write!(f, "bool"),
            Type::Pointer(inner, mutability) => write!(f, "*{}{inner}", mutability.prefix_str()),
            Type::Reference(inner, mutability) => match &**inner {
                Type::Elements(elem) => write!(f, "[]{}{elem}", mutability.prefix_str()),
                Type::Text => f.write_str("str"),
                _ => write!(f, "&{}{inner}", mutability.prefix_str()),
            },
            Type::Array(elem, len) => write!(f, "[{len}]{elem}"),
            Type::Elements(elem) => write!(f, "[_]{elem}"),
            Type::Text => f.write_str("[_]str"),
            Type::Tuple(elems) => {
                f.write_str("(")?;
                for (index, elem) in elems.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{elem}")?;
                }
                // A one-tuple keeps its comma: `(i32,)` is not `(i32)`.
                if elems.len() == 1 {
                    f.write_str(",")?;
                }
                f.write_str(")")
            }
            Type::Struct(struct_ty) => f.write_str(&struct_ty.name),
        }
    }
}
