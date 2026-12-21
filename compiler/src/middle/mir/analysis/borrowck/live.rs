//! Which parts of which locals may still be read, at every point.
//!
//! [`PlaceLiveness`] is local liveness refined to paths: the state maps a
//! local to the paths of its value that some later statement may read. A
//! read of `v.a`, or of anything reached through the reference `v.a`,
//! makes `v.a` live; a read of `v`, a copy of it, or its address makes all
//! of it live. Assigning `v.a` kills what lies at `v.a`; a live part
//! around it is first split into the fields of its struct or tuple, so the
//! other fields stay live. An element at a runtime index kills nothing.
//!
//! In [`BorrowMode::Whole`] every path is the empty path and assigning a
//! part of a local reads it, as local liveness does.

use std::collections::{BTreeMap, BTreeSet};

use crate::middle::mir::body::{BasicBlock, Body, Local, Location};
use crate::middle::mir::syntax::{Place, ProjectionElem, Statement, Terminator, TerminatorKind};
use crate::middle::mir::visit::{MutatingUseContext, NonMutatingUseContext, PlaceContext, Visitor};
use crate::types::StructTable;

use super::super::dataflow::{Analysis, Direction};
use super::super::edge_definition;
use super::super::flow::executable_successors;
use super::BorrowMode;
use super::places::{Elem, LoanPlace, Path, field_count, path_ty};

/// The live parts of each local. Most live locals are live whole, so they
/// are kept apart, as a plain set: the state is one per statement of a
/// block while it is checked, and a long block has many.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct LivePaths {
    /// The locals live as a whole.
    whole: BTreeSet<Local>,
    /// The live parts of the other locals, never empty, none inside
    /// another.
    parts: BTreeMap<Local, BTreeSet<Path>>,
}

impl LivePaths {
    /// `local`, live as a whole.
    pub fn whole(local: Local) -> Self {
        Self {
            whole: BTreeSet::from([local]),
            parts: BTreeMap::new(),
        }
    }

    /// Each live part, as a local and a path.
    pub fn iter(&self) -> impl Iterator<Item = (Local, &[Elem])> + '_ {
        let whole = self.whole.iter().map(|local| (*local, &[][..]));
        let parts = self
            .parts
            .iter()
            .flat_map(|(local, paths)| paths.iter().map(|path| (*local, path.as_slice())));
        whole.chain(parts)
    }

    /// Makes the part of `local` at `path` live.
    fn add(&mut self, local: Local, path: Path) {
        if self.whole.contains(&local) {
            return;
        }
        if path.is_empty() {
            self.parts.remove(&local);
            self.whole.insert(local);
            return;
        }
        let live = self.parts.entry(local).or_default();
        // A prefix test on folded paths: one that starts with another is
        // inside it. One that overlaps another only through a range is
        // kept beside it: more is live, which is safe.
        if live.iter().any(|around| path.starts_with(around)) {
            return;
        }
        live.retain(|inside| !inside.starts_with(&path));
        live.insert(path);
    }

    /// Makes nothing of `local` live.
    fn remove(&mut self, local: Local) {
        self.whole.remove(&local);
        self.parts.remove(&local);
    }
}

/// The parts a statement or terminator reads and the parts it assigns.
#[derive(Debug, Default)]
pub(super) struct PlaceUses {
    pub uses: Vec<(Local, Path)>,
    defs: Vec<(Local, Path)>,
    mode: BorrowMode,
}

impl PlaceUses {
    pub fn new(mode: BorrowMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    fn key(&self, path: Path) -> Path {
        match self.mode {
            BorrowMode::Places => super::places::fold(path),
            BorrowMode::Whole => Path::new(),
        }
    }

    fn read(&mut self, local: Local, path: Path) {
        let path = self.key(path);
        self.uses.push((local, path));
    }
}

impl Visitor for PlaceUses {
    /// `return` reads `_0` without a place: the caller gets all of it.
    fn visit_local(&mut self, local: &Local, context: PlaceContext, _location: Location) {
        if context == PlaceContext::NonMutatingUse(NonMutatingUseContext::Return) {
            self.uses.push((*local, Path::new()));
        }
    }

    fn visit_place(&mut self, place: &Place, context: PlaceContext, _location: Location) {
        for index in place
            .projection
            .iter()
            .flat_map(ProjectionElem::index_locals)
        {
            self.uses.push((index, Path::new()));
        }
        let elems = LoanPlace::of(place).elems;
        let indirect = elems.contains(&Elem::Deref);
        // The part of the local itself that is read: up to the first
        // reference followed.
        let direct: Path = elems
            .iter()
            .take_while(|elem| **elem != Elem::Deref)
            .copied()
            .collect();
        match context {
            PlaceContext::NonUse(_) => {}
            PlaceContext::MutatingUse(MutatingUseContext::Store) if !indirect => {
                if elems.is_empty() {
                    self.defs.push((place.local, Path::new()));
                } else if self.mode == BorrowMode::Whole {
                    self.read(place.local, Path::new());
                } else if !elems.iter().any(|elem| elem.is_inexact()) {
                    self.defs.push((place.local, elems));
                }
                // An element at a runtime index is neither read nor known
                // to be assigned.
            }
            // A call's destination local is assigned on its return edge.
            PlaceContext::MutatingUse(MutatingUseContext::Call) if elems.is_empty() => {}
            _ => self.read(place.local, direct),
        }
    }
}

/// Liveness of the parts of locals, as a backward analysis.
pub(super) struct PlaceLiveness<'a> {
    pub body: &'a Body,
    pub structs: &'a StructTable,
    pub mode: BorrowMode,
}

impl PlaceLiveness<'_> {
    /// Applies `uses` backward: what is assigned is dead before it, unless
    /// it is also read.
    fn apply(&self, state: &mut LivePaths, uses: PlaceUses) {
        for (local, path) in uses.defs {
            self.kill(state, local, &path);
        }
        for (local, path) in uses.uses {
            state.add(local, path);
        }
    }

    /// Kills the part of `local` at `path`, splitting the live parts
    /// around it into fields so the others stay live.
    fn kill(&self, state: &mut LivePaths, local: Local, path: &[Elem]) {
        if path.is_empty() {
            state.remove(local);
            return;
        }
        let mut live = if state.whole.remove(&local) {
            BTreeSet::from([Path::new()])
        } else {
            match state.parts.remove(&local) {
                Some(live) => live,
                None => return,
            }
        };
        let ty = &self.body.local_decls()[local].ty;
        for depth in 0..path.len() {
            let around = &path[..depth];
            if !matches!(path[depth], Elem::Field(_)) || !live.contains(around) {
                continue;
            }
            let Some(count) =
                path_ty(ty, around, self.structs).and_then(|ty| field_count(&ty, self.structs))
            else {
                break;
            };
            live.remove(around);
            // A field after a folded path leaves it folded: only an index
            // or a range after a range folds.
            for field in 0..count {
                live.insert([around, &[Elem::Field(field)]].concat());
            }
        }
        // Only what is inside the written part stops being live; a part
        // overlapping it through a range stays live, which is safe.
        live.retain(|live| !live.starts_with(path));
        if live.contains(&Path::new()) {
            state.whole.insert(local);
        } else if !live.is_empty() {
            state.parts.insert(local, live);
        }
    }
}

impl Analysis for PlaceLiveness<'_> {
    type Domain = LivePaths;

    const DIRECTION: Direction = Direction::Backward;

    fn bottom(&self, _body: &Body) -> LivePaths {
        LivePaths::default()
    }

    fn initialize(&self, _body: &Body, _state: &mut LivePaths) {}

    /// The union: a part live on any outgoing edge is live.
    fn join(&self, into: &mut LivePaths, from: &LivePaths) -> bool {
        let before = into.clone();
        for (local, path) in from.iter() {
            into.add(local, path.to_vec());
        }
        *into != before
    }

    fn apply_statement(&self, state: &mut LivePaths, statement: &Statement, location: Location) {
        let mut uses = PlaceUses::new(self.mode);
        uses.visit_statement(statement, location);
        self.apply(state, uses);
    }

    fn apply_terminator(&self, state: &mut LivePaths, terminator: &Terminator, location: Location) {
        let mut uses = PlaceUses::new(self.mode);
        uses.visit_terminator(terminator, location);
        self.apply(state, uses);
    }

    fn apply_edge(
        &self,
        state: &mut LivePaths,
        terminator: &TerminatorKind,
        successor: BasicBlock,
    ) {
        if let Some(local) = edge_definition(terminator, successor) {
            state.remove(local);
        }
    }

    // A branch that cannot run uses nothing.
    fn successors(&self, terminator: &TerminatorKind) -> Vec<BasicBlock> {
        executable_successors(terminator)
    }
}
