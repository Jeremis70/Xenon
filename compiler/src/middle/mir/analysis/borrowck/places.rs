//! Places as the borrow check compares them, and their source names.
//!
//! A [`LoanPlace`] is a MIR place with every array index known only at
//! runtime folded into [`Elem::AnyIndex`], so a borrow of `a[i]` conflicts
//! with any use of `a[j]`. An index known at compile time stays
//! ([`Elem::Index`]): `a[0]` and `a[1]` are disjoint, as distinct fields of
//! a tuple or struct are, at every depth. [`constant_indices`] finds them.

use std::collections::BTreeSet;
use std::fmt;

use crate::index::IndexVec;
use crate::middle::mir::body::{Body, Local, LocalKind, Location};
use crate::middle::mir::syntax::{
    ConstValue, Operand, Place, ProjectionElem, Rvalue, StatementKind,
};
use crate::middle::mir::visit::MutVisitor;
use crate::middle::target::TargetSpec;
use crate::types::{StructId, StructTable, Type};

use super::super::known_panics::constant_locals;

/// One step of a [`LoanPlace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Elem {
    /// Follows a reference or pointer.
    Deref,
    /// A field of a tuple or struct.
    Field(u32),
    /// Some element of an array, whichever it is.
    AnyIndex,
    /// The element of an array at an index known at compile time.
    Index(u32),
    /// Some elements of an array or of elements, whichever they are.
    AnyRange,
    /// The elements of an array or of elements from the first index up to
    /// the second, exclusive, known at compile time.
    Range(u32, u32),
}

impl Elem {
    /// Whether this is one element of an array or of elements.
    pub fn is_index(self) -> bool {
        matches!(self, Elem::AnyIndex | Elem::Index(_))
    }

    /// Whether this is a range of elements.
    pub fn is_range(self) -> bool {
        matches!(self, Elem::AnyRange | Elem::Range(..))
    }

    /// Whether this step may stand for storage other than what it names
    /// exactly: an element at a runtime index, or a range.
    pub fn is_inexact(self) -> bool {
        matches!(self, Elem::AnyIndex | Elem::AnyRange | Elem::Range(..))
    }

    /// The step an index or range taken inside this range comes to,
    /// counted from the start of what this range is taken from.
    fn inside(self, inner: Elem) -> Elem {
        match (self, inner) {
            // A position past `u32` is out of bounds, which is reported
            // elsewhere: here it is some element.
            (Elem::Range(start, _), Elem::Index(index)) => {
                start.checked_add(index).map_or(Elem::AnyIndex, Elem::Index)
            }
            (Elem::Range(start, _), Elem::Range(from, to)) => {
                match (start.checked_add(from), start.checked_add(to)) {
                    (Some(from), Some(to)) => Elem::Range(from, to),
                    _ => Elem::AnyRange,
                }
            }
            (_, inner) if inner.is_index() => Elem::AnyIndex,
            _ => Elem::AnyRange,
        }
    }
}

/// `elems` with each index or range taken in a range counted from the
/// start of what the range is taken from, so that it compares with the
/// indices and ranges taken there directly: `a[2 until 6][1]` is `a[3]`.
///
/// Every path made by putting two paths together is folded, since the
/// first may end in a range the second indexes: a loan of
/// `a[1 until 2]` followed by `[0][1]` is `a[1][1]`. Any contiguous piece
/// of a folded path (a prefix, a tail), or one with a field added, is
/// folded already: only an index or range right after a range folds.
///
/// Folding names each element one way, and two folded paths of constant
/// steps overlap ([`paths_overlap`]) exactly when they share an element:
/// the test below checks both over every short chain in a `[4][3]T`. The
/// places that compare paths by prefix (`starts_with`) rely on the first;
/// where a prefix test misses an overlap through a range, more stays
/// live or borrowed, never less.
pub(super) fn fold(elems: impl IntoIterator<Item = Elem>) -> Vec<Elem> {
    let mut folded: Vec<Elem> = Vec::new();
    for elem in elems {
        match folded.last_mut() {
            Some(range) if range.is_range() && (elem.is_index() || elem.is_range()) => {
                *range = range.inside(elem);
            }
            _ => folded.push(elem),
        }
    }
    folded
}

/// A place with array indices folded together.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct LoanPlace {
    /// The base local.
    pub local: Local,
    /// The projections, applied left to right.
    pub elems: Vec<Elem>,
}

impl LoanPlace {
    /// The place `place` refers to, with its indices folded.
    ///
    /// An index or range taken in a range is counted from the start of
    /// what the range is taken from, so that it compares with the indices
    /// and ranges taken there directly: `a[2 until 6][1]` is `a[3]`.
    pub fn of(place: &Place) -> Self {
        let elems = place.projection.iter().map(|elem| match elem {
            ProjectionElem::Deref => Elem::Deref,
            ProjectionElem::Field(index) => Elem::Field(*index),
            ProjectionElem::Index(_) => Elem::AnyIndex,
            ProjectionElem::ConstantIndex(index) => Elem::Index(*index),
            ProjectionElem::Subrange { .. } => Elem::AnyRange,
            ProjectionElem::ConstantSubrange { start, end } => Elem::Range(*start, *end),
        });
        Self {
            local: place.local,
            elems: fold(elems),
        }
    }

    /// The local itself.
    pub fn local(local: Local) -> Self {
        Self {
            local,
            elems: Vec::new(),
        }
    }

    /// This place followed by `path`, folded: a place ending in a range
    /// followed by an index into it is that element of what the range is
    /// taken from.
    pub fn join(&self, path: &[Elem]) -> Self {
        Self {
            local: self.local,
            elems: fold(self.elems.iter().chain(path).copied()),
        }
    }

    /// Whether the place lies in the storage of its local, without
    /// following a reference or pointer.
    pub fn is_direct(&self) -> bool {
        !self.elems.contains(&Elem::Deref)
    }
}

/// How far an access reaches below the place it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Depth {
    /// The place and everything reachable from it, through references too:
    /// a read, or a borrow.
    Deep,
    /// The place's own storage only: an assignment, or the end of a
    /// local's storage. What references stored there point to is not
    /// touched.
    Shallow,
}

/// A path inside the storage of a local, or of what a reference points
/// to: fields and array elements, never a [`Elem::Deref`]. A path stops at
/// a reference: what lies behind it belongs to the reference's own loans.
pub(super) type Path = Vec<Elem>;

/// Whether two steps taken from the same place reach provably different
/// storage. Every overlap decision of the borrow check comes down to this
/// function: it may say "disjoint" only when the two steps cannot share a
/// byte, and anything it does not know overlaps.
///
/// - Two distinct fields of a tuple or struct are disjoint, and so are two
///   distinct constant indices of an array.
/// - A runtime index (`[_]`) overlaps every index, constant or not. A
///   summary keeps `[_]`, so it overlaps a caller's constants.
/// - A field and an index cannot both apply to one place; if they ever
///   did, they overlap.
///
/// TODO(enums): when enums land, paths into different variants of one
/// enum share storage and must overlap; only fields of one variant are
/// disjoint.
///
/// TODO(packed): if structs get a `#[packed]` layout, any two fields of a
/// packed struct may share bytes and must overlap. Structs carry no
/// attributes yet, so every field is its own storage.
pub(super) fn disjoint(a: Elem, b: Elem) -> bool {
    match (a, b) {
        (Elem::Field(a), Elem::Field(b)) | (Elem::Index(a), Elem::Index(b)) => a != b,
        // An empty range holds no storage.
        (Elem::Range(start, end), _) | (_, Elem::Range(start, end)) if start == end => true,
        (Elem::Range(start, end), Elem::Index(index))
        | (Elem::Index(index), Elem::Range(start, end)) => index < start || index >= end,
        (Elem::Range(a_start, a_end), Elem::Range(b_start, b_end)) => {
            a_end <= b_start || b_end <= a_start
        }
        _ => false,
    }
}

/// Whether two paths from the same place may reach the same storage: one
/// is inside the other, as far as [`disjoint`] can tell.
///
/// A path through an empty range names no storage, even where the other
/// path stops above it: `a[0]` and `a[0][1 until 1]` share nothing.
pub(super) fn paths_overlap(a: &[Elem], b: &[Elem]) -> bool {
    let empty = |path: &[Elem]| {
        path.iter()
            .any(|elem| matches!(elem, Elem::Range(start, end) if start == end))
    };
    !empty(a) && !empty(b) && !a.iter().zip(b).any(|(a, b)| disjoint(*a, *b))
}

/// Whether an access of `access` at `depth` touches memory that `loan`
/// borrows.
pub(super) fn overlaps(loan: &LoanPlace, access: &LoanPlace, depth: Depth) -> bool {
    if loan.local != access.local || !paths_overlap(&loan.elems, &access.elems) {
        return false;
    }
    if access.elems.len() >= loan.elems.len() {
        // The access is inside the borrowed place.
        return true;
    }
    // The access is to a place around the borrowed one.
    match depth {
        Depth::Deep => true,
        Depth::Shallow => !loan.elems[access.elems.len()..].contains(&Elem::Deref),
    }
}

/// The type at `path` inside a value of type `ty`, if it is well formed.
pub(super) fn path_ty(ty: &Type, path: &[Elem], structs: &StructTable) -> Option<Type> {
    let mut ty = ty.clone();
    for elem in path {
        ty = match (elem, &ty) {
            (Elem::Field(index), _) => structs.field_ty(&ty, *index)?.clone(),
            (elem, _) if elem.is_index() => ty.elem_ty()?.clone(),
            (elem, _) if elem.is_range() => ty.subrange_ty()?,
            _ => return None,
        };
    }
    Some(ty)
}

/// The number of fields of a struct or tuple type, which a path into it
/// may be split into; `None` for any other type.
pub(super) fn field_count(ty: &Type, structs: &StructTable) -> Option<u32> {
    match ty {
        Type::Tuple(_) | Type::Struct(_) => u32::try_from(structs.field_tys(ty)?.len()).ok(),
        _ => None,
    }
}

/// `body` with each array index known at compile time written as a
/// constant index, if it has any. Only indices held by a local defined
/// once, from constants, are known: see `known_panics::constant_locals`.
pub(super) fn constant_indices(
    body: &Body,
    structs: &StructTable,
    target: &TargetSpec,
) -> Option<Body> {
    struct Rewrite {
        known: IndexVec<Local, Option<u32>>,
        changed: bool,
    }
    impl MutVisitor for Rewrite {
        fn visit_projection_elem(&mut self, elem: &mut ProjectionElem, _location: Location) {
            match *elem {
                ProjectionElem::Index(local) if let Some(index) = self.known[local] => {
                    *elem = ProjectionElem::ConstantIndex(index);
                    self.changed = true;
                }
                ProjectionElem::Subrange { start, end }
                    if let (Some(start), Some(end)) = (self.known[start], self.known[end]) =>
                {
                    *elem = ProjectionElem::ConstantSubrange { start, end };
                    self.changed = true;
                }
                _ => {}
            }
        }
    }
    let known = constant_locals(body, structs, target)
        .into_iter()
        .map(|constant| match constant?.value {
            ConstValue::Int(value) => u32::try_from(value).ok(),
            _ => None,
        })
        .collect();
    let mut rewrite = Rewrite {
        known,
        changed: false,
    };
    let mut precise = body.clone();
    rewrite.visit_body(&mut precise);
    rewrite.changed.then_some(precise)
}

/// The paths, through fields and array elements but not through
/// references, from a value of type `ty` to each `&mut` it holds.
pub(super) fn mut_reference_paths(ty: &Type, structs: &StructTable) -> Vec<Vec<Elem>> {
    // Types without `&mut` are not walked: a struct without one can still
    // be an enormous tree of fields.
    if !ty.contains_mut_reference(structs) {
        return Vec::new();
    }
    let prefixed = |elem: Elem, inner: &Type| {
        mut_reference_paths(inner, structs)
            .into_iter()
            .map(move |mut path| {
                path.insert(0, elem);
                path
            })
    };
    match ty {
        Type::Reference(_, mutability) if mutability.is_mut() => vec![Vec::new()],
        Type::Array(elem, len) if *len > 0 => prefixed(Elem::AnyIndex, elem).collect(),
        Type::Elements(elem) => prefixed(Elem::AnyIndex, elem).collect(),
        Type::Tuple(_) | Type::Struct(_) => structs
            .field_tys(ty)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .flat_map(|(index, field)| {
                prefixed(Elem::Field(index as u32), field).collect::<Vec<_>>()
            })
            .collect(),
        // A struct cannot contain itself by value, so this terminates.
        Type::Reference(..)
        | Type::Array(..)
        | Type::Int(_)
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
        | Type::Text => Vec::new(),
    }
}

/// A reference inside a value, not behind another reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReferenceLeaf {
    /// Where it is; an array holding references is one leaf, at its path.
    pub path: Path,
    /// Whether it is a shared view that a copy fully describes: a `&T`,
    /// `[]T` or `str` in a field, with no `&mut` anywhere it leads to.
    pub shared_view: bool,
}

/// Every reference in a value of type `ty`, or `None` if `ty` is a tree of
/// more fields than is worth walking.
pub(super) fn reference_leaves(ty: &Type, structs: &StructTable) -> Option<Vec<ReferenceLeaf>> {
    fn walk(
        ty: &Type,
        path: &mut Path,
        structs: &StructTable,
        budget: &mut u32,
        leaves: &mut Vec<ReferenceLeaf>,
    ) -> Option<()> {
        *budget = budget.checked_sub(1)?;
        if !ty.contains_reference(structs) {
            return Some(());
        }
        match ty {
            Type::Tuple(_) | Type::Struct(_) => {
                for (index, field) in structs.field_tys(ty)?.iter().enumerate() {
                    path.push(Elem::Field(u32::try_from(index).ok()?));
                    walk(field, path, structs, budget, leaves)?;
                    path.pop();
                }
            }
            // Only a type that holds a reference gets here.
            Type::Reference(..)
            | Type::Array(..)
            | Type::Elements(_)
            | Type::Int(_)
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
            | Type::Text => leaves.push(ReferenceLeaf {
                path: path.clone(),
                shared_view: matches!(ty, Type::Reference(inner, mutability)
                    if !mutability.is_mut() && !leads_to_mut(inner, structs, &mut BTreeSet::new())),
            }),
        }
        Some(())
    }
    let mut leaves = Vec::new();
    walk(ty, &mut Path::new(), structs, &mut 256, &mut leaves)?;
    Some(leaves)
}

/// Whether a value of type `ty` holds a `&mut`, or leads to one through
/// any number of references. `seen` holds the structs looked at already: a
/// struct may refer to itself.
fn leads_to_mut(ty: &Type, structs: &StructTable, seen: &mut BTreeSet<StructId>) -> bool {
    match ty {
        Type::Reference(inner, mutability) => {
            mutability.is_mut() || leads_to_mut(inner, structs, seen)
        }
        Type::Array(elem, _) | Type::Elements(elem) => leads_to_mut(elem, structs, seen),
        Type::Struct(struct_ty) if !seen.insert(struct_ty.id) => false,
        Type::Tuple(_) | Type::Struct(_) => structs
            .field_tys(ty)
            .unwrap_or_default()
            .iter()
            .any(|field| leads_to_mut(field, structs, seen)),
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

/// Whether a value of type `ty` holds a `&mut` to something that can hold
/// a reference: a callee given it may store references there. Only `&mut`
/// can be written through, and a `&mut` to a view covers every level below.
pub(super) fn may_receive_references(ty: &Type, structs: &StructTable) -> bool {
    if !ty.contains_reference(structs) {
        return false;
    }
    match ty {
        Type::Reference(inner, mutability) => {
            mutability.is_mut() && inner.contains_reference(structs)
        }
        Type::Array(elem, _) | Type::Elements(elem) => may_receive_references(elem, structs),
        Type::Tuple(_) | Type::Struct(_) => structs
            .field_tys(ty)
            .unwrap_or_default()
            .iter()
            .any(|field| may_receive_references(field, structs)),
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

/// Names places as the source spells them.
pub(super) struct Namer<'a> {
    body: &'a Body,
    structs: &'a StructTable,
    /// The value of each temporary assigned exactly once, to see through
    /// the temporaries MIR construction introduces.
    temp_values: IndexVec<Local, Option<&'a Rvalue>>,
}

impl<'a> Namer<'a> {
    pub fn new(body: &'a Body, structs: &'a StructTable) -> Self {
        let mut temp_values: IndexVec<Local, Option<&Rvalue>> =
            IndexVec::from_elem_n(None, body.local_decls().len());
        let mut assignments: IndexVec<Local, u32> =
            IndexVec::from_elem_n(0, body.local_decls().len());
        for data in body.basic_blocks().iter() {
            for statement in &data.statements {
                if let StatementKind::Assign(assign) = &statement.kind
                    && let Some(local) = assign.0.as_local()
                {
                    assignments[local] += 1;
                    temp_values[local] = Some(&assign.1);
                }
            }
        }
        for (local, count) in assignments.iter_enumerated() {
            if *count != 1 || body.local_kind(local) != LocalKind::Temporary {
                temp_values[local] = None;
            }
        }
        Self {
            body,
            structs,
            temp_values,
        }
    }

    /// The source name of `place`, or `None` for a temporary value.
    pub fn name(&self, place: &LoanPlace) -> Option<String> {
        self.name_at_depth(place, 0)
    }

    /// The source name of `place`, or "a temporary value".
    pub fn describe(&self, place: &LoanPlace) -> String {
        self.name(place).map_or_else(
            || "a temporary value".to_owned(),
            |name| format!("`{name}`"),
        )
    }

    /// The source name of a local, or its MIR name.
    pub fn local_name(&self, local: Local) -> String {
        self.body.local_decls()[local]
            .debug_name
            .clone()
            .unwrap_or_else(|| local.to_string())
    }

    fn name_at_depth(&self, place: &LoanPlace, depth: u32) -> Option<String> {
        let decl = &self.body.local_decls()[place.local];
        if decl.debug_name.is_none() && depth < 16 {
            // A temporary standing for a place: name that place instead.
            let rest = &place.elems;
            match self.temp_values[place.local]? {
                Rvalue::AddressOf(_, _, target) if rest.first() == Some(&Elem::Deref) => {
                    return self.name_at_depth(&LoanPlace::of(target).join(&rest[1..]), depth + 1);
                }
                Rvalue::Use(Operand::Copy(source)) | Rvalue::Cast(_, Operand::Copy(source), _) => {
                    return self.name_at_depth(&LoanPlace::of(source).join(rest), depth + 1);
                }
                _ => return None,
            }
        }
        let mut text = decl.debug_name.clone()?;
        let mut ty = &decl.ty;
        for elem in &place.elems {
            match elem {
                Elem::Deref => match ty {
                    // References are transparent in the source.
                    Type::Reference(inner, _) => ty = inner,
                    Type::Pointer(inner, _) => {
                        text = format!("(*{text})");
                        ty = inner;
                    }
                    _ => return Some(text),
                },
                Elem::Field(index) => {
                    let name = match ty {
                        Type::Struct(struct_ty) => self
                            .structs
                            .get(struct_ty.id)
                            .and_then(|def| def.fields.get(*index as usize))
                            .map(|field| field.name.clone()),
                        _ => None,
                    };
                    text = format!("{text}.{}", name.unwrap_or_else(|| index.to_string()));
                    ty = self.structs.field_ty(ty, *index)?;
                }
                Elem::AnyIndex | Elem::Index(_) => {
                    text = match elem {
                        Elem::Index(index) => format!("{text}[{index}]"),
                        _ => format!("{text}[_]"),
                    };
                    match ty.elem_ty() {
                        Some(elem) => ty = elem,
                        None => return Some(text),
                    }
                }
                // What follows a range counts from its start: name the
                // range alone.
                Elem::AnyRange | Elem::Range(..) => {
                    // All the elements of an array: the array itself.
                    if let (Elem::Range(0, end), Type::Array(_, len)) = (elem, ty)
                        && end == len
                    {
                        return Some(text);
                    }
                    return Some(match elem {
                        Elem::Range(start, end) => format!("{text}[{start} until {end}]"),
                        _ => format!("{text}[_ until _]"),
                    });
                }
            }
        }
        Some(text)
    }
}

impl fmt::Display for LoanPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = self.local.to_string();
        for elem in &self.elems {
            text = match elem {
                Elem::Deref => format!("(*{text})"),
                Elem::Field(index) => format!("{text}.{index}"),
                Elem::AnyIndex => format!("{text}[_]"),
                Elem::Index(index) => format!("{text}[{index}]"),
                Elem::AnyRange => format!("{text}[_.._]"),
                Elem::Range(start, end) => format!("{text}[{start}..{end}]"),
            };
        }
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{Elem, disjoint, fold, paths_overlap};

    /// The lengths of the outer and inner arrays of a `[4][3]T`.
    const LENGTHS: [u32; 2] = [4, 3];
    /// The most steps taken at one level: two ranges, then an index.
    const STEPS: u32 = 3;

    /// An element of the array of arrays: its outer and inner index.
    type Cell = (u32, u32);

    /// What a chain names: its elements, its level, and whether it is an
    /// element rather than a range.
    type Kind<'a> = (&'a BTreeSet<Cell>, usize, bool);

    /// A chain of constant indices and ranges, such as
    /// `a[0 until 4][1 until 3][1]`, with what it names concretely.
    #[derive(Debug)]
    struct Chain {
        /// The steps as written, each counted from the start of the
        /// range before it.
        written: Vec<Elem>,
        /// The elements it names.
        cells: BTreeSet<Cell>,
        /// How many indices it takes: 0 names rows of the outer array, 1
        /// elements of one row, 2 one element.
        level: usize,
        /// Whether its last step is an index: an element, not a range.
        element: bool,
    }

    /// Where a chain being built is: the indices taken so far, absolute,
    /// and the part of the current level its last range leaves.
    #[derive(Clone)]
    struct State {
        written: Vec<Elem>,
        taken: Vec<u32>,
        start: u32,
        length: u32,
        steps: u32,
    }

    impl State {
        fn chain(&self) -> Chain {
            let level = self.taken.len();
            let view = self.start..self.start + self.length;
            let cells = match self.taken[..] {
                [] => view
                    .flat_map(|row| (0..LENGTHS[1]).map(move |col| (row, col)))
                    .collect(),
                [row] => view.map(|col| (row, col)).collect(),
                [row, col] => BTreeSet::from([(row, col)]),
                _ => unreachable!(),
            };
            Chain {
                written: self.written.clone(),
                cells,
                level,
                element: matches!(self.written.last(), Some(Elem::Index(_))),
            }
        }
    }

    /// Every chain in bounds of at most [`STEPS`] steps a level, empty
    /// ranges included.
    fn chains() -> Vec<Chain> {
        fn grow(state: State, out: &mut Vec<Chain>) {
            if !state.written.is_empty() {
                out.push(state.chain());
            }
            let level = state.taken.len();
            if level == LENGTHS.len() || state.steps == STEPS {
                return;
            }
            for index in 0..state.length {
                let mut next = state.clone();
                next.written.push(Elem::Index(index));
                next.taken.push(state.start + index);
                next.start = 0;
                next.length = LENGTHS.get(level + 1).copied().unwrap_or(1);
                next.steps = 0;
                grow(next, out);
            }
            for start in 0..=state.length {
                for end in start..=state.length {
                    let mut next = state.clone();
                    next.written.push(Elem::Range(start, end));
                    next.start = state.start + start;
                    next.length = end - start;
                    next.steps += 1;
                    grow(next, out);
                }
            }
        }
        let mut out = Vec::new();
        let whole = State {
            written: Vec::new(),
            taken: Vec::new(),
            start: 0,
            length: LENGTHS[0],
            steps: 0,
        };
        grow(whole, &mut out);
        out
    }

    #[test]
    fn folded_paths_name_their_elements_and_overlap_exactly_when_they_share_one() {
        let chains = chains();
        assert!(chains.len() > 10_000, "{} chains", chains.len());
        // One folded path names one set of elements.
        let mut named: BTreeMap<Vec<Elem>, (&Chain, BTreeSet<Cell>)> = BTreeMap::new();
        // Chains naming the same elements, of one kind, fold to one path.
        let mut paths: BTreeMap<Kind, (&Chain, Vec<Elem>)> = BTreeMap::new();
        for chain in &chains {
            let folded = fold(chain.written.iter().copied());
            let (first, cells) = named
                .entry(folded.clone())
                .or_insert_with(|| (chain, chain.cells.clone()));
            assert_eq!(
                *cells, chain.cells,
                "{folded:?} folds from {:?} and {:?}",
                first.written, chain.written
            );
            // Empty ranges name nothing wherever they are.
            if chain.cells.is_empty() {
                continue;
            }
            let (first, path) = paths
                .entry((&chain.cells, chain.level, chain.element))
                .or_insert_with(|| (chain, folded.clone()));
            assert_eq!(
                *path, folded,
                "{:?} and {:?} name the same elements",
                first.written, chain.written
            );
        }
        // Two paths overlap exactly when they share an element: `disjoint`
        // is exact on constant steps.
        let named: Vec<_> = named.into_iter().collect();
        for (a, (_, a_cells)) in &named {
            for (b, (_, b_cells)) in &named {
                let share = !a_cells.is_disjoint(b_cells);
                assert_eq!(
                    paths_overlap(a, b),
                    share,
                    "{a:?} and {b:?}: they share an element: {share}"
                );
                // At the first step, `disjoint` alone.
                if let (Some(&x), Some(&y)) = (a.first(), b.first())
                    && share
                {
                    assert!(!disjoint(x, y), "{x:?} and {y:?}");
                }
            }
        }
    }
}
