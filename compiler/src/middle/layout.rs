//! The size of types in memory.
//!
//! A type whose size in bytes does not fit in `isize` is refused by the
//! type checker, so sizes and offsets computed later cannot wrap around.
//! The layouts are those LLVM gives the same types on 64-bit targets: the
//! backend compares the two in debug builds.

use std::collections::HashMap;

use crate::middle::target::TargetSpec;
use crate::types::{StructId, StructTable, Type};

/// The widest alignment of a scalar, in bytes.
const MAX_ALIGN: u64 = 16;

/// The size and alignment of a type, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
}

impl Layout {
    /// A value of `bytes` bytes aligned to its size, as scalars are.
    fn scalar(bytes: u64) -> Self {
        let align = bytes.next_power_of_two().min(MAX_ALIGN);
        Self {
            size: bytes.next_multiple_of(align),
            align,
        }
    }
}

/// The layouts of the types of a program. Those of its structs are computed
/// once, however many fields and types use them.
#[derive(Debug)]
pub struct Layouts {
    target: TargetSpec,
    structs: HashMap<StructId, Option<Layout>>,
}

impl Layouts {
    /// The layouts for the structs of `table`, none of which contains
    /// itself.
    pub fn new(target: TargetSpec, table: &StructTable) -> Self {
        let mut layouts = Self {
            target,
            structs: HashMap::new(),
        };
        for (id, _) in table.iter_enumerated() {
            layouts.define(id, table);
        }
        layouts
    }

    /// The layout of `ty`, `None` if its size does not fit in `isize`.
    /// Elements and text have no size of their own: they are only reached
    /// through a slice.
    pub fn of(&self, ty: &Type) -> Option<Layout> {
        layout_of(self.target, ty, &mut |id| {
            self.structs.get(&id).copied().flatten()
        })
    }

    fn define(&mut self, id: StructId, table: &StructTable) -> Option<Layout> {
        if let Some(known) = self.structs.get(&id) {
            return *known;
        }
        let fields = table.get(id).into_iter().flat_map(|def| &def.fields);
        let layout = layout_of_fields(self.target, fields.map(|field| &field.ty), &mut |id| {
            self.define(id, table)
        })
        .map(|layout| match layout.size {
            // A struct without data is the empty struct, whatever its
            // fields are aligned to.
            0 => Layout { size: 0, align: 1 },
            _ => layout,
        });
        self.structs.insert(id, layout);
        layout
    }
}

/// [`Layouts::of`], where `of_struct` gives the layouts of structs.
fn layout_of(
    target: TargetSpec,
    ty: &Type,
    of_struct: &mut dyn FnMut(StructId) -> Option<Layout>,
) -> Option<Layout> {
    let pointer = u64::from(target.pointer_width().div_ceil(8));
    let layout = match ty {
        Type::Int(0) | Type::UInt(0) | Type::Elements(_) | Type::Text => {
            Layout { size: 0, align: 1 }
        }
        Type::Int(width) | Type::UInt(width) => Layout::scalar(width.div_ceil(8).into()),
        Type::USize | Type::ISize | Type::Pointer(..) => Layout::scalar(pointer),
        // A view also holds a length.
        Type::Reference(inner, _) => Layout {
            size: if inner.is_unsized() {
                2 * pointer
            } else {
                pointer
            },
            align: Layout::scalar(pointer).align,
        },
        Type::Bool => Layout::scalar(1),
        Type::Float16 | Type::BFloat16 => Layout::scalar(2),
        Type::Float32 => Layout::scalar(4),
        Type::Float64 => Layout::scalar(8),
        Type::Float128 => Layout::scalar(16),
        Type::Array(elem, len) => {
            let elem = layout_of(target, elem, of_struct)?;
            Layout {
                size: elem.size.checked_mul((*len).into())?,
                align: elem.align,
            }
        }
        Type::Tuple(elems) => layout_of_fields(target, elems, of_struct)?,
        Type::Struct(struct_ty) => of_struct(struct_ty.id)?,
    };
    fits(target, layout.size).then_some(layout)
}

/// The layout of values of types `tys` one after the other, each at its
/// alignment.
fn layout_of_fields<'t>(
    target: TargetSpec,
    tys: impl IntoIterator<Item = &'t Type>,
    of_struct: &mut dyn FnMut(StructId) -> Option<Layout>,
) -> Option<Layout> {
    let mut all = Layout { size: 0, align: 1 };
    for ty in tys {
        let field = layout_of(target, ty, of_struct)?;
        // Both sizes fit in `isize`, so this cannot overflow a `u64`
        // but for the padding.
        let start = all.size.checked_next_multiple_of(field.align)?;
        all.size = start.checked_add(field.size)?;
        all.align = all.align.max(field.align);
        if !fits(target, all.size) {
            return None;
        }
    }
    all.size = all.size.checked_next_multiple_of(all.align)?;
    fits(target, all.size).then_some(all)
}

/// Whether `size` is at most the largest `isize`.
fn fits(target: TargetSpec, size: u64) -> bool {
    let unused = 65_u32.saturating_sub(target.pointer_width());
    size <= u64::MAX.checked_shr(unused).unwrap_or(0)
}
