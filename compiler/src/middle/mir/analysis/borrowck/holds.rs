//! Which loans each value may carry, at every point of a body.
//!
//! [`HoldsAnalysis`] is a forward may-analysis. Its state maps each local
//! to a [`Tree`]: the loans each part of its value may carry, by the
//! [`Path`] of that part; and each parameter carrying references to the
//! loans stored where the caller can see them, through it. See the module
//! documentation of the borrow check for what a tree entry means.
//!
//! Assigning a whole local replaces its tree. Assigning a field or a
//! constant element replaces what that part carries and keeps the rest;
//! an element at a runtime index only adds to it. Writing through a
//! reference adds to the part of memory that reference may point into. A
//! reference created through other references carries their loans too, so
//! the loans it depends on stay live while it is used.
//!
//! In [`BorrowMode::Whole`] every path is the empty path: a local carries
//! one set, and writing part of it only adds to it, as before per-field
//! loans.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::index::Idx;
use crate::middle::ids::DefId;
use crate::middle::mir::body::{BasicBlock, Body, Local, Location};
use crate::middle::mir::syntax::{
    AggregateKind, IndirectionKind, Operand, Place, ProjectionElem, Rvalue, Statement,
    StatementKind, Terminator, TerminatorKind,
};
use crate::middle::mir::typing::place_ty;
use crate::types::{StructTable, Type};

use super::super::dataflow::{Analysis, Direction};
use super::super::flow::executable_successors;
use super::BorrowMode;
use super::live::LivePaths;
use super::loans::{LoanId, LoanKind, LoanSite, Loans, RVALUE, reborrow_plan, rvalue_operands};
use super::places::{Elem, LoanPlace, Path, field_count, path_ty, paths_overlap};
use super::summary::{Carried, FnSummary, Origin};

/// A set of loans.
pub(super) type LoanSet = BTreeSet<LoanId>;

/// The loans the parts of a value may carry, by path. An entry `(p, s)`
/// says the part at `p`, all of it, may carry the loans `s`; the loans of
/// a part are those of every entry whose path overlaps it.
///
/// A map kept as a sorted vector: almost every tree has one entry, at the
/// empty path, and a block-entry state holds one tree per local carrying
/// loans.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Tree(Vec<(Path, LoanSet)>);

impl Tree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn position(&self, path: &[Elem]) -> Result<usize, usize> {
        self.0.binary_search_by(|(key, _)| key.as_slice().cmp(path))
    }

    /// The entry at `path`, made empty if there is none.
    fn entry(&mut self, path: Path) -> &mut LoanSet {
        let index = match self.position(&path) {
            Ok(index) => index,
            Err(index) => {
                self.0.insert(index, (path, LoanSet::new()));
                index
            }
        };
        &mut self.0[index].1
    }

    fn contains_key(&self, path: &[Elem]) -> bool {
        self.position(path).is_ok()
    }

    fn remove(&mut self, path: &[Elem]) -> Option<LoanSet> {
        let index = self.position(path).ok()?;
        Some(self.0.remove(index).1)
    }

    fn retain(&mut self, mut keep: impl FnMut(&Path, &mut LoanSet) -> bool) {
        self.0.retain_mut(|(key, set)| keep(key, set));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Path, &LoanSet)> {
        self.0.iter().map(|(key, set)| (key, set))
    }

    pub fn values(&self) -> impl Iterator<Item = &LoanSet> {
        self.0.iter().map(|(_, set)| set)
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut LoanSet> {
        self.0.iter_mut().map(|(_, set)| set)
    }
}

impl IntoIterator for Tree {
    type Item = (Path, LoanSet);
    type IntoIter = std::vec::IntoIter<(Path, LoanSet)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'t> IntoIterator for &'t Tree {
    type Item = (&'t Path, &'t LoanSet);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'t, (Path, LoanSet)>,
        fn(&'t (Path, LoanSet)) -> (&'t Path, &'t LoanSet),
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(key, set)| (key, set))
    }
}

impl FromIterator<(Path, LoanSet)> for Tree {
    fn from_iter<I: IntoIterator<Item = (Path, LoanSet)>>(entries: I) -> Self {
        let mut tree = Tree::new();
        for (key, set) in entries {
            tree.entry(key).extend(set);
        }
        tree
    }
}

/// Every loan of `tree`.
pub(super) fn flat(tree: &Tree) -> LoanSet {
    tree.values().flatten().copied().collect()
}

/// A tree with `set` at its root.
fn root(set: LoanSet) -> Tree {
    let mut tree = Tree::new();
    if !set.is_empty() {
        *tree.entry(Path::new()) = set;
    }
    tree
}

/// Adds `set` to the entry of `tree` at `path`.
fn add_at(tree: &mut Tree, path: Path, set: impl IntoIterator<Item = LoanId>) {
    let mut set = set.into_iter().peekable();
    if set.peek().is_some() {
        tree.entry(path).extend(set);
    }
}

/// The state of [`HoldsAnalysis`]. It is sparse: a local that carries no
/// loan has no entry, so a function without references has empty states.
/// Trees are shared between states until one is changed: the check copies
/// the state at every statement, which then costs one pointer per local.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Holds {
    /// The tree of each local's value, never empty.
    locals: BTreeMap<Local, Rc<Tree>>,
    /// The loans stored in the caller's memory, by the parameter through
    /// which it is reached.
    pub callers: BTreeMap<Local, LoanSet>,
}

/// The empty tree, for locals that carry nothing.
static NO_TREE: Tree = Tree(Vec::new());

impl Holds {
    /// The tree of `local`'s value.
    pub fn tree(&self, local: Local) -> &Tree {
        self.locals.get(&local).map_or(&NO_TREE, |tree| tree)
    }

    /// Every loan `local`'s value may carry.
    pub fn all(&self, local: Local) -> LoanSet {
        self.locals
            .get(&local)
            .map(|tree| flat(tree))
            .unwrap_or_default()
    }

    /// The loans the part of `local` at `path` may carry.
    pub fn read(&self, local: Local, path: &[Elem]) -> LoanSet {
        let Some(tree) = self.locals.get(&local) else {
            return LoanSet::new();
        };
        tree.iter()
            .filter(|(key, _)| paths_overlap(key, path))
            .flat_map(|(_, set)| set.iter().copied())
            .collect()
    }

    /// What the part of `local` at `path` carries, as a tree of that part:
    /// an entry inside it keeps the rest of its path, and one around it is
    /// at the root.
    fn read_tree(&self, local: Local, path: &[Elem]) -> Tree {
        let mut part = Tree::new();
        let Some(tree) = self.locals.get(&local) else {
            return part;
        };
        for (key, set) in tree.iter() {
            if !paths_overlap(key, path) {
                continue;
            }
            // Not a join: the part of `key` below `path`, both folded. When
            // `path` ends in a range that `key` indexes, the index is
            // dropped, so the entry stands for every element of the range:
            // wider, never narrower.
            let rest = key.get(path.len()..).unwrap_or_default().to_vec();
            add_at(&mut part, rest, set.iter().copied());
        }
        part
    }

    /// Sets the tree of `local`.
    fn set(&mut self, local: Local, tree: Tree) {
        let tree: Tree = tree
            .into_iter()
            .filter(|(_, set)| !set.is_empty())
            .collect();
        if tree.is_empty() {
            self.locals.remove(&local);
        } else {
            self.locals.insert(local, Rc::new(tree));
        }
    }

    /// Adds `set` to the entry of `local` at `path`.
    fn add(&mut self, local: Local, path: Path, set: impl IntoIterator<Item = LoanId>) {
        let mut set = set.into_iter().peekable();
        if set.peek().is_some() {
            add_at(
                Rc::make_mut(self.locals.entry(local).or_default()),
                path,
                set,
            );
        }
    }

    /// Removes the entries of `local` at `path` or inside it.
    ///
    /// A prefix test: `path` is exact (fields and constant indices, see
    /// `write`) and the keys are folded, so a key that starts with it is
    /// inside it. A key overlapping it only through a range stays, and
    /// keeps its loans, which is safe.
    fn remove_under(&mut self, local: Local, path: &[Elem]) {
        if let Some(tree) = self.locals.get_mut(&local) {
            if !tree.iter().any(|(key, _)| key.starts_with(path)) {
                return;
            }
            let tree = Rc::make_mut(tree);
            tree.retain(|key, _| !key.starts_with(path));
            if tree.is_empty() {
                self.locals.remove(&local);
            }
        }
    }

    /// Keeps, in every set, only the loans `keep` selects.
    fn retain_loans(&mut self, keep: impl Fn(&LoanId) -> bool) {
        for tree in self.locals.values_mut() {
            // A tree without such a loan stays shared.
            if tree.values().flatten().all(&keep) {
                continue;
            }
            let tree = Rc::make_mut(tree);
            for set in tree.values_mut() {
                set.retain(&keep);
            }
            tree.retain(|_, set| !set.is_empty());
        }
        self.locals.retain(|_, tree| !tree.is_empty());
        for set in self.callers.values_mut() {
            set.retain(&keep);
        }
        self.callers.retain(|_, set| !set.is_empty());
    }
}

/// Memory a reference may point into.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Memory {
    /// The part at a path of the storage of a local of the body.
    Local(Local, Path),
    /// The caller's memory, reached through a parameter: for a reference
    /// parameter, the part of its target at a path.
    Caller(Local, Path),
    /// What the shared view stored at a path of a reference parameter's
    /// target refers to, or anything behind it: never written.
    Viewed(Local, Path),
}

/// Where a place is.
pub(super) enum Source {
    /// In the storage of its local, at a path.
    Storage(Local, Path),
    /// Behind references.
    Through {
        /// The loans of every reference followed to reach it, from the last
        /// `&` on: what is behind a `&` depends on that `&` alone.
        chain: LoanSet,
        /// The loans of the last reference followed: the place lies in the
        /// memory they point into.
        last: LoanSet,
        /// The path of the place below the last reference.
        below: Path,
    },
    /// Behind a raw pointer: not tracked.
    Raw,
}

/// What the borrow check of one body needs to know.
pub(super) struct Cx<'a> {
    pub body: &'a Body,
    pub structs: &'a StructTable,
    pub loans: &'a Loans,
    pub summaries: &'a BTreeMap<DefId, FnSummary>,
    pub mode: BorrowMode,
}

impl Cx<'_> {
    /// The type of `place`, if it is well formed.
    pub fn place_ty(&self, place: &Place) -> Option<Type> {
        place_ty(place, self.body, self.structs)
            .ok()
            .map(std::borrow::Cow::into_owned)
    }

    /// Whether `place` can hold a reference.
    fn holds_view(&self, place: &Place) -> bool {
        self.place_ty(place)
            .is_some_and(|ty| ty.contains_reference(self.structs))
    }

    /// Whether the part of `local` at `path` can hold a reference, as far
    /// as its type is known.
    fn may_hold_at(&self, local: Local, path: &[Elem]) -> bool {
        let ty = &self.body.local_decls()[local].ty;
        super::places::path_ty(ty, path, self.structs)
            .is_none_or(|ty| ty.contains_reference(self.structs))
    }

    /// `path` as the state records it: the empty path in
    /// [`BorrowMode::Whole`], where a value is one part.
    pub fn key(&self, path: &[Elem]) -> Path {
        match self.mode {
            // Folded, as paths are often put together from two.
            BorrowMode::Places => super::places::fold(path.iter().copied()),
            BorrowMode::Whole => Path::new(),
        }
    }

    /// The part of `local` to record what is written at `path` in: `path`,
    /// cut before the first step its type does not have. A reference known
    /// only to point somewhere in a value may carry the loan of a part of
    /// another type than it refers to: what is stored through it is
    /// recorded there, and stands for that part whole. Every path of a tree
    /// is then one of its local's type, so there are finitely many.
    fn part(&self, local: Local, path: &[Elem]) -> Path {
        let mut path = self.key(path);
        let ty = &self.body.local_decls()[local].ty;
        while !path.is_empty() && path_ty(ty, &path, self.structs).is_none() {
            path.pop();
        }
        path
    }

    /// The loans the part of `local` at `path` may carry.
    pub fn read(&self, holds: &Holds, local: Local, path: &[Elem]) -> LoanSet {
        holds.read(local, &self.key(path))
    }

    /// The memory the loans of `set` may point into.
    pub fn targets(&self, set: &LoanSet) -> BTreeSet<Memory> {
        set.iter()
            .filter_map(|id| {
                let loan = &self.loans.loans[*id];
                if loan.param {
                    // A narrowed parameter loan points into part of the
                    // target: `(*p).q` into `q`.
                    let path: Path = loan
                        .place
                        .elems
                        .iter()
                        .skip(1)
                        .take_while(|elem| **elem != Elem::Deref)
                        .copied()
                        .collect();
                    Some(if loan.held {
                        Memory::Viewed(loan.place.local, path)
                    } else {
                        Memory::Caller(loan.place.local, self.key(&path))
                    })
                } else {
                    // A loan through references lies in memory their own
                    // loans, carried along in `set`, point into.
                    loan.place
                        .is_direct()
                        .then(|| Memory::Local(loan.place.local, self.key(&loan.place.elems)))
                }
            })
            .collect()
    }

    /// The memory a reference carrying the loans of `set` may point into,
    /// each with whether the reference is only known to point somewhere
    /// in it. A deep loan ([`Loans::deep`]) points somewhere at or below
    /// its place, or behind the references stored there, to a fixed point;
    /// when `writing`, only behind those that can write, `&mut` ones.
    pub fn memories(
        &self,
        holds: &Holds,
        set: &LoanSet,
        writing: bool,
    ) -> BTreeSet<(Memory, bool)> {
        let mut found = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut pending: Vec<(LoanId, bool)> = set.iter().map(|id| (*id, false)).collect();
        while let Some((id, behind)) = pending.pop() {
            if !seen.insert((id, behind)) || (behind && writing && !self.writes_through(id)) {
                continue;
            }
            let deep = behind || self.loans.loans[id].deep;
            for memory in self.targets(&LoanSet::from([id])) {
                if deep {
                    let stored = match &memory {
                        Memory::Local(local, path) => holds.read(*local, path),
                        Memory::Caller(param, _) | Memory::Viewed(param, _) => {
                            holds.callers.get(param).cloned().unwrap_or_default()
                        }
                    };
                    pending.extend(stored.into_iter().map(|id| (id, true)));
                }
                found.insert((memory, deep));
            }
        }
        found
    }

    /// What the references stored at `below` in the memory `set` points
    /// into may carry, as a tree of that part. A reference stored in the
    /// caller's memory points into the caller's memory. Through a deep
    /// loan, the part is unknown: everything stored in its memory is read,
    /// at the root.
    pub fn load(&self, holds: &Holds, set: &LoanSet, below: &[Elem]) -> Tree {
        let mut loaded = Tree::new();
        for (memory, deep) in self.memories(holds, set, false) {
            match memory {
                Memory::Local(local, path) if deep => {
                    add_at(&mut loaded, Path::new(), holds.read(local, &path));
                }
                Memory::Local(local, path) => {
                    let at = self.key(&[path.as_slice(), below].concat());
                    for (key, set) in holds.read_tree(local, &at) {
                        add_at(&mut loaded, key, set);
                    }
                }
                Memory::Caller(param, path) => {
                    let full = if deep {
                        path
                    } else {
                        self.key(&[path.as_slice(), below].concat())
                    };
                    // A shared view stored in the caller's memory is copied
                    // as it is: its held loan. Any other reference stored
                    // there points somewhere behind it: the deep twin of
                    // the parameter loan, narrowed to the part it is loaded
                    // from, or to the longest part around it that has a
                    // narrowed loan. Deep, as a path below what it points
                    // to is not one below that part.
                    let mut found = false;
                    if let Some(loan) = self.loans.params.get(&param) {
                        let behind =
                            |path: &[Elem]| self.loans.deep(self.loans.narrowest(*loan, path));
                        if !deep && self.mode == BorrowMode::Places {
                            for (rest, held) in self.loans.views_under(param, &full) {
                                let whole = [full.as_slice(), rest].concat();
                                let loan = held.unwrap_or_else(|| behind(&whole));
                                add_at(&mut loaded, rest.to_vec(), [loan]);
                                found = true;
                            }
                        }
                        if !found {
                            add_at(&mut loaded, Path::new(), [behind(&full)]);
                        }
                    }
                    let stored = holds.callers.get(&param).into_iter().flatten();
                    add_at(&mut loaded, Path::new(), stored.copied());
                }
                Memory::Viewed(param, path) => {
                    // Behind a view is still behind that view.
                    let held = self.loans.held(param, &path);
                    let held = held.map(|loan| self.loans.deep(loan));
                    let stored = holds.callers.get(&param).into_iter().flatten();
                    let all = held.into_iter().chain(stored.copied());
                    add_at(&mut loaded, Path::new(), all);
                }
            }
        }
        loaded
    }

    /// Where `place` is.
    pub fn source(&self, holds: &Holds, place: &Place) -> Source {
        // The steps between two dereferences, folded: folding never
        // crosses a dereference, so each level folds on its own, and
        // positions in the projection stay valid.
        let fold = |steps: &[ProjectionElem]| {
            LoanPlace::of(&Place {
                local: place.local,
                projection: steps.to_vec(),
            })
            .elems
        };
        let mut chain = LoanSet::new();
        let mut last: Option<LoanSet> = None;
        let mut start = 0;
        for (index, elem) in place.projection.iter().enumerate() {
            if *elem != ProjectionElem::Deref {
                continue;
            }
            let prefix = Place {
                local: place.local,
                projection: place.projection[..index].to_vec(),
            };
            let Some(Type::Reference(_, mutability)) = self.place_ty(&prefix) else {
                return Source::Raw;
            };
            // Only the reference followed is read, not the rest of what
            // holds it.
            let between = &fold(&place.projection[start..index])[..];
            let level = match &last {
                None => self.read(holds, place.local, between),
                Some(previous) => flat(&self.load(holds, previous, between)),
            };
            // A `&` could be copied out and followed on its own: what is
            // behind it does not depend on how it was reached.
            if self.mode == BorrowMode::Places && !mutability.is_mut() {
                chain.clear();
            }
            chain.extend(level.iter().copied());
            last = Some(level);
            start = index + 1;
        }
        match last {
            Some(last) => Source::Through {
                chain,
                last,
                below: fold(&place.projection[start..]),
            },
            None => Source::Storage(place.local, fold(&place.projection)),
        }
    }

    /// The tree of the value of operand `index` of `location`, cast to
    /// `cast` if given, with the reborrows it creates, each at the path of
    /// the `&mut` it reborrows.
    pub fn operand_tree(
        &self,
        holds: &Holds,
        operand: &Operand,
        cast: Option<&Type>,
        location: Location,
        index: u32,
    ) -> Tree {
        let Operand::Copy(place) = operand else {
            return Tree::new();
        };
        if !self.holds_view(place) {
            return Tree::new();
        }
        let (mut value, chain) = match self.source(holds, place) {
            Source::Storage(local, path) => {
                (holds.read_tree(local, &self.key(&path)), LoanSet::new())
            }
            Source::Through { chain, last, below } => (self.load(holds, &last, &below), chain),
            Source::Raw => (Tree::new(), LoanSet::new()),
        };
        let plan = reborrow_plan(self.body, self.structs, operand, cast);
        let mut reborrowed = false;
        for ((path, _), loan) in plan.into_iter().zip(self.loans.reborrows(location, index)) {
            add_at(&mut value, self.key(&path), [loan]);
            reborrowed = true;
        }
        if reborrowed {
            add_at(&mut value, Path::new(), self.chain(chain, place));
        }
        value
    }

    /// The loans of the references followed to reach `place`, that a
    /// reference made there carries along, as their deep twins: the new
    /// reference points somewhere in what they borrow, not at their place.
    /// The one exception is the loan of the parameter `place` goes through,
    /// directly or through an alias, behind no other reference: it is
    /// narrowed to exactly the part `place` is in, so `@b.count` carries
    /// the parameter loan of `b` for `b.count`, and a summary records that
    /// part.
    fn chain(&self, chain: LoanSet, place: &Place) -> LoanSet {
        let (param, base) = match self.loans.aliases.get(&place.local) {
            Some((index, base)) => (Local::new(index + 1), &base[..]),
            None => (place.local, &[][..]),
        };
        let elems = LoanPlace::of(place).elems;
        let exact: Option<Path> = match elems.split_first() {
            Some((Elem::Deref, rest)) if self.mode == BorrowMode::Places => Some(
                base.iter()
                    .chain(rest.iter().take_while(|elem| **elem != Elem::Deref))
                    .copied()
                    .collect(),
            ),
            _ => None,
        };
        let single = !elems.iter().skip(1).any(|elem| *elem == Elem::Deref);
        chain
            .into_iter()
            .map(|id| {
                let loan = &self.loans.loans[id];
                match &exact {
                    Some(path)
                        if loan.param
                            && !loan.held
                            && loan.narrows.is_none()
                            && loan.place.local == param =>
                    {
                        match self.loans.narrowed(id, path) {
                            Some(narrowed) if single => narrowed,
                            _ => self.loans.deep(self.loans.narrowest(id, path)),
                        }
                    }
                    _ => self.loans.deep(id),
                }
            })
            .collect()
    }

    /// The loans the value of operand `index` of `location` may carry,
    /// with the reborrows it creates.
    pub fn operand(
        &self,
        holds: &Holds,
        operand: &Operand,
        location: Location,
        index: u32,
    ) -> LoanSet {
        flat(&self.operand_tree(holds, operand, None, location, index))
    }

    /// The tree of the value of `rvalue`, at `location`. A struct or tuple
    /// puts each operand's tree under its field, an array under its index.
    pub fn rvalue_tree(&self, holds: &Holds, rvalue: &Rvalue, location: Location) -> Tree {
        match rvalue {
            Rvalue::AddressOf(IndirectionKind::Reference, _, place) => {
                let site = LoanSite {
                    location,
                    operand: RVALUE,
                    path: 0,
                };
                let mut value: LoanSet = self.loans.at(site).into_iter().collect();
                if let Source::Through { chain, .. } = self.source(holds, place) {
                    value.extend(self.chain(chain, place));
                }
                root(value)
            }
            // Raw pointers carry no loans, nor does the length of a view.
            Rvalue::AddressOf(IndirectionKind::Pointer, ..)
            | Rvalue::Cast(_, _, Type::Pointer(..))
            | Rvalue::Cast(
                crate::middle::ops::CastKind::SliceLength | crate::middle::ops::CastKind::PtrToInt,
                ..,
            ) => Tree::new(),
            Rvalue::Aggregate(kind, operands) => {
                let mut value = Tree::new();
                for (index, operand) in operands.iter().enumerate() {
                    let position = index as u32;
                    let step = match kind {
                        AggregateKind::Array(..) => Elem::Index(position),
                        AggregateKind::Tuple | AggregateKind::Struct(_) => Elem::Field(position),
                    };
                    let part = self.operand_tree(holds, operand, None, location, position);
                    for (key, set) in part {
                        let path = self.key(&[&[step][..], &key].concat());
                        add_at(&mut value, path, set);
                    }
                }
                value
            }
            Rvalue::Use(operand) => self.operand_tree(holds, operand, None, location, 0),
            _ => {
                let mut value = LoanSet::new();
                for (index, (operand, cast)) in rvalue_operands(rvalue).into_iter().enumerate() {
                    let part = self.operand_tree(holds, operand, cast, location, index as u32);
                    value.extend(flat(&part));
                }
                root(value)
            }
        }
    }

    /// The loans the value of `rvalue`, at `location`, may carry.
    pub fn rvalue(&self, holds: &Holds, rvalue: &Rvalue, location: Location) -> LoanSet {
        flat(&self.rvalue_tree(holds, rvalue, location))
    }

    /// Records that `value` is written to `place`.
    pub fn write(&self, holds: &mut Holds, place: &Place, value: Tree) {
        match self.source(holds, place) {
            Source::Storage(local, path) if path.is_empty() => {
                let parts = value.into_iter();
                let value = parts.map(|(key, set)| (self.part(local, &key), set));
                holds.set(local, value.collect());
                self.kill_through(holds, local, &[]);
            }
            Source::Storage(local, path) => {
                // A part known exactly is replaced: what it carried is
                // gone, and so are the loans taken through the references
                // it held. A part at a runtime index may be any element:
                // the value is only added.
                let exact =
                    self.mode == BorrowMode::Places && !path.iter().any(|elem| elem.is_inexact());
                if exact {
                    self.split(holds, local, &path);
                    holds.remove_under(local, &path);
                    self.kill_through(holds, local, &path);
                }
                for (key, set) in value {
                    holds.add(
                        local,
                        self.part(local, &[path.as_slice(), &key].concat()),
                        set,
                    );
                }
            }
            Source::Through { last, below, .. } => self.store(holds, &last, &below, &value),
            Source::Raw => {}
        }
    }

    /// Splits the entries of `local` around `path` into one per field, at
    /// each struct or tuple on the way, so that the part at `path` can be
    /// replaced alone; a field that cannot hold a reference gets nothing.
    /// An entry around an array element stays whole.
    fn split(&self, holds: &mut Holds, local: Local, path: &[Elem]) {
        let Some(tree) = holds.locals.get_mut(&local) else {
            return;
        };
        let tree = Rc::make_mut(tree);
        let ty = &self.body.local_decls()[local].ty;
        for depth in 0..path.len() {
            let around = &path[..depth];
            if !matches!(path[depth], Elem::Field(_)) || !tree.contains_key(around) {
                continue;
            }
            let Some(count) =
                path_ty(ty, around, self.structs).and_then(|ty| field_count(&ty, self.structs))
            else {
                return;
            };
            let Some(set) = tree.remove(around) else {
                continue;
            };
            // A field after a folded path leaves it folded: only an index
            // or a range after a range folds.
            for field in 0..count {
                let inside = [around, &[Elem::Field(field)]].concat();
                // A field that cannot hold a reference carries no loan.
                let holds_reference = path_ty(ty, &inside, self.structs)
                    .is_none_or(|ty| ty.contains_reference(self.structs));
                if holds_reference {
                    add_at(tree, inside, set.iter().copied());
                }
            }
        }
    }

    /// Forgets the loans taken through the references held at `path` in
    /// `local`, now assigned: the place they borrow cannot be reached
    /// through it any more. The loans of what those references pointed
    /// into are carried along with them, and stay.
    ///
    /// A prefix test, as in [`Holds::remove_under`]: a loan whose folded
    /// place starts with the exact `path` goes through it. One reaching it
    /// only through a range is kept, which is safe.
    fn kill_through(&self, holds: &mut Holds, local: Local, path: &[Elem]) {
        let through = |id: &LoanId| {
            let loan = &self.loans.loans[*id];
            !loan.param
                && loan.place.local == local
                && !loan.place.is_direct()
                && loan.place.elems.starts_with(path)
        };
        holds.retain_loans(|id| !through(id));
    }

    /// Adds `value`, the tree of a value stored at `below` in whatever the
    /// loans `into` point into, to that memory: through a deep loan, at the
    /// root of each part it may point into. Memory whose type holds no
    /// reference is left as it is: `into` may reach an `i32` through a
    /// `&mut &mut i32`, but no reference is stored there.
    pub fn store(&self, holds: &mut Holds, into: &LoanSet, below: &[Elem], value: &Tree) {
        if value.is_empty() {
            return;
        }
        for (memory, deep) in self.memories(holds, into, true) {
            match memory {
                Memory::Local(local, path) if !self.may_hold_at(local, &path) => {}
                Memory::Local(local, path) if deep => {
                    holds.add(local, path, flat(value));
                }
                Memory::Local(local, path) => {
                    for (key, set) in value {
                        let at = self.part(local, &[path.as_slice(), below, key].concat());
                        holds.add(local, at, set.iter().copied());
                    }
                }
                Memory::Caller(param, _) | Memory::Viewed(param, _) => {
                    holds.callers.entry(param).or_default().extend(flat(value))
                }
            }
        }
    }

    /// Whether a reference carrying loan `id` can be written through: a
    /// `&mut` loan, or the loan of a parameter that holds a `&mut`: a
    /// `&mut T`, or a value passed by value with a `&mut` in a field, tuple
    /// or array element, at any depth (`H h` with `&mut C c`, `[1]&mut C`).
    /// Not a `&T`: nothing is written through one, whatever it holds.
    fn writes_through(&self, id: LoanId) -> bool {
        let loan = &self.loans.loans[id];
        if loan.held {
            false
        } else if loan.param {
            self.body.local_decls()[loan.place.local]
                .ty
                .contains_mut_reference(self.structs)
        } else {
            loan.kind == LoanKind::Mut
        }
    }

    /// The deep twins of the loans of `set`.
    pub fn deep_set(&self, set: &LoanSet) -> LoanSet {
        set.iter().map(|id| self.loans.deep(*id)).collect()
    }

    /// The values of the arguments of a call at `location`.
    pub fn call_args(&self, holds: &Holds, args: &[Operand], location: Location) -> Vec<LoanSet> {
        args.iter()
            .enumerate()
            .map(|(index, arg)| self.operand(holds, arg, location, index as u32))
            .collect()
    }

    /// Applies a call: the callee may store references in the targets of
    /// its arguments, and its result may carry the loans of its arguments,
    /// as its summary says.
    pub fn call(
        &self,
        holds: &mut Holds,
        func: DefId,
        args: &[Operand],
        destination: &Place,
        location: Location,
    ) {
        let values = self.call_args(holds, args, location);
        let Some(summary) = self.summaries.get(&func) else {
            return;
        };
        // What the callee stores is read before any store: a view it stored
        // earlier is a source of its own in the summary.
        let before = holds.clone();
        for (index, sources) in summary.stores_into.iter().enumerate() {
            let Some(into) = values.get(index) else {
                continue;
            };
            // The callee may store it anywhere its argument reaches.
            let stored = self.carried_all(&before, &values, args, sources);
            let into = self.deep_set(into);
            self.store(holds, &into, &[], &root(stored));
        }
        let mut result = Tree::new();
        if self.holds_view(destination) {
            for returned in &summary.returns_from {
                let carried = self.carried(holds, &values, args, &returned.from);
                add_at(&mut result, self.key(&returned.result), carried);
            }
        }
        self.write(holds, destination, result);
    }

    /// The loans of every reference of `sources`, see [`Self::carried`].
    pub fn carried_all(
        &self,
        holds: &Holds,
        values: &[LoanSet],
        args: &[Operand],
        sources: &BTreeSet<Carried>,
    ) -> LoanSet {
        sources
            .iter()
            .flat_map(|from| self.carried(holds, values, args, from))
            .collect()
    }

    /// The loans of a reference a callee makes from its argument as `from`
    /// says, given the values of the arguments `args`. All are deep: the
    /// reference points somewhere in what they borrow, maybe behind a
    /// reference there.
    fn carried(
        &self,
        holds: &Holds,
        values: &[LoanSet],
        args: &[Operand],
        from: &Carried,
    ) -> LoanSet {
        let (Some(value), Some(arg)) = (values.get(from.param), args.get(from.param)) else {
            return LoanSet::new();
        };
        let mut carried = LoanSet::new();
        let path = from.path();
        if let Origin::Held(path) = &from.origin {
            // A copy of a view stored there: what that view carries.
            carried = self.deep_set(&flat(&self.load(holds, value, path)));
            // Known only if the argument is known to point at one place.
            // Otherwise the reference counts as one into the argument too.
            let known = !value.iter().any(|id| self.loans.loans[*id].deep)
                && !self.targets(value).is_empty();
            if known {
                return carried;
            }
        }
        // A loan borrowing exactly what the argument refers to is narrowed
        // to the part the reference may point into; any other, like the
        // loans of references followed to reach it, is carried whole.
        let pointees = self.loans.pointees(arg);
        let target = self.key(path);
        carried.extend(value.iter().map(|id| {
            let loan = &self.loans.loans[*id];
            let narrowed = if pointees.contains(&loan.place) && !loan.deep {
                self.loans.narrowed(*id, &target).unwrap_or(*id)
            } else {
                *id
            };
            self.loans.deep(narrowed)
        }));
        carried
    }

    /// The loans live when the parts `live` are: what they carry, and what
    /// is stored in memory those loans point into, and so on; with
    /// everything stored in the caller's memory, which outlives the
    /// function.
    pub fn live_loans(&self, holds: &Holds, live: &LivePaths) -> LoanSet {
        let mut loans = LoanSet::new();
        for (local, path) in live.iter() {
            loans.extend(self.read(holds, local, path));
        }
        for stored in holds.callers.values() {
            loans.extend(stored.iter().copied());
        }
        self.close(holds, loans)
    }

    /// `set`, with what is stored in the memory it points into, to a fixed
    /// point.
    pub fn close(&self, holds: &Holds, mut set: LoanSet) -> LoanSet {
        let mut seen = BTreeSet::new();
        loop {
            let pending: Vec<Memory> = self
                .targets(&set)
                .into_iter()
                .filter(|memory| seen.insert(memory.clone()))
                .collect();
            if pending.is_empty() {
                return set;
            }
            for memory in pending {
                match memory {
                    Memory::Local(local, path) => set.extend(holds.read(local, &path)),
                    Memory::Caller(param, _) | Memory::Viewed(param, _) => {
                        set.extend(holds.callers.get(&param).into_iter().flatten().copied());
                    }
                }
            }
        }
    }
}

/// The forward analysis of what each value may carry.
pub(super) struct HoldsAnalysis<'a, 'cx> {
    pub cx: &'cx Cx<'a>,
}

impl Analysis for HoldsAnalysis<'_, '_> {
    type Domain = Holds;

    const DIRECTION: Direction = Direction::Forward;

    fn bottom(&self, _body: &Body) -> Holds {
        Holds::default()
    }

    fn initialize(&self, _body: &Body, state: &mut Holds) {
        for (param, loan) in &self.cx.loans.params {
            state.add(*param, Path::new(), [*loan]);
        }
    }

    /// The union, entry by entry: a loan a path carries on any incoming
    /// edge is carried after the join.
    fn join(&self, into: &mut Holds, from: &Holds) -> bool {
        let mut changed = false;
        for (local, from) in &from.locals {
            let into = into.locals.entry(*local).or_default();
            if Rc::ptr_eq(into, from) {
                continue;
            }
            let adds = from.iter().any(|(path, from)| {
                into.iter()
                    .find(|(key, _)| *key == path)
                    .is_none_or(|(_, into)| !from.is_subset(into))
            });
            if !adds {
                continue;
            }
            let into = Rc::make_mut(into);
            for (path, from) in from.iter() {
                let into = into.entry(path.clone());
                let before = into.len();
                into.extend(from.iter().copied());
                changed |= into.len() != before;
            }
        }
        for (param, from) in &from.callers {
            let into = into.callers.entry(*param).or_default();
            let before = into.len();
            into.extend(from.iter().copied());
            changed |= into.len() != before;
        }
        changed
    }

    fn apply_statement(&self, state: &mut Holds, statement: &Statement, location: Location) {
        match &statement.kind {
            StatementKind::Assign(_) | StatementKind::CopyElements(_) => {
                let (place, rvalue) = statement.kind.assignment().expect("a store");
                let value = self.cx.rvalue_tree(state, &rvalue, location);
                self.cx.write(state, place, value);
            }
            StatementKind::StorageLive(local) | StatementKind::StorageDead(local) => {
                state.set(*local, Tree::new());
            }
            StatementKind::Nop => {}
        }
    }

    fn apply_terminator(&self, state: &mut Holds, terminator: &Terminator, location: Location) {
        if let TerminatorKind::Call {
            func,
            args,
            destination,
            ..
        } = &terminator.kind
        {
            self.cx.call(state, *func, args, destination, location);
        }
    }

    fn successors(&self, terminator: &TerminatorKind) -> Vec<BasicBlock> {
        executable_successors(terminator)
    }
}
