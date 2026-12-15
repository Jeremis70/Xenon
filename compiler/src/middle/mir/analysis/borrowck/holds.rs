//! Which loans each value may carry, at every point of a body.
//!
//! [`HoldsAnalysis`] is a forward may-analysis. Its state maps each local
//! to the loans its value may carry, and each parameter carrying references
//! to the loans stored where the caller can see them, through it. Assigning
//! a whole local replaces what it carries; writing part of it adds to it;
//! writing through a reference adds to whatever that reference may point
//! into. A reference created through other references carries their loans
//! too, so the loans it depends on stay live while it is used.

use std::collections::{BTreeMap, BTreeSet};

use crate::middle::ids::DefId;
use crate::middle::mir::body::{BasicBlock, Body, Local, Location};
use crate::middle::mir::syntax::{
    IndirectionKind, Operand, Place, ProjectionElem, Rvalue, Statement, StatementKind, Terminator,
    TerminatorKind,
};
use crate::middle::mir::typing::place_ty;
use crate::types::{StructTable, Type};

use super::super::dataflow::{Analysis, Direction};
use super::super::flow::executable_successors;
use super::loans::{LoanId, LoanSite, Loans, RVALUE, rvalue_operands};
use super::summary::FnSummary;

/// A set of loans.
pub(super) type LoanSet = BTreeSet<LoanId>;

/// The empty set, for locals that carry nothing.
static NO_LOANS: LoanSet = LoanSet::new();

/// The state of [`HoldsAnalysis`]. It is sparse: a local that carries no
/// loan has no entry, so a function without references has empty states.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Holds {
    /// The loans each local's value may carry, never empty.
    locals: BTreeMap<Local, LoanSet>,
    /// The loans stored in the caller's memory, by the parameter through
    /// which it is reached.
    pub callers: BTreeMap<Local, LoanSet>,
}

impl Holds {
    /// The loans `local`'s value may carry.
    pub fn local(&self, local: Local) -> &LoanSet {
        self.locals.get(&local).unwrap_or(&NO_LOANS)
    }

    /// Sets what `local`'s value carries.
    fn set(&mut self, local: Local, value: LoanSet) {
        if value.is_empty() {
            self.locals.remove(&local);
        } else {
            self.locals.insert(local, value);
        }
    }

    /// Adds `value` to what `local`'s value carries.
    fn add(&mut self, local: Local, value: impl IntoIterator<Item = LoanId>) {
        let mut value = value.into_iter().peekable();
        if value.peek().is_some() {
            self.locals.entry(local).or_default().extend(value);
        }
    }

    /// Keeps, in every set, only the loans `keep` selects.
    fn retain_loans(&mut self, keep: impl Fn(&LoanId) -> bool) {
        for set in self.locals.values_mut().chain(self.callers.values_mut()) {
            set.retain(&keep);
        }
        self.locals.retain(|_, set| !set.is_empty());
        self.callers.retain(|_, set| !set.is_empty());
    }
}

/// Memory a reference may point into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Memory {
    /// The storage of a local of the body.
    Local(Local),
    /// The caller's memory, reached through a parameter.
    Caller(Local),
}

/// Where a place is.
pub(super) enum Source {
    /// In the storage of its local.
    Storage(Local),
    /// Behind references.
    Through {
        /// The loans of every reference followed to reach it.
        chain: LoanSet,
        /// The loans of the last reference followed: the place lies in the
        /// memory they point into.
        last: LoanSet,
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
}

impl Cx<'_> {
    /// The type of `place`, if it is well formed.
    pub fn place_ty(&self, place: &Place) -> Option<&Type> {
        place_ty(place, self.body, self.structs).ok()
    }

    /// Whether `place` can hold a reference.
    fn holds_view(&self, place: &Place) -> bool {
        self.place_ty(place)
            .is_some_and(|ty| ty.contains_reference(self.structs))
    }

    /// The memory the loans of `set` may point into.
    pub fn targets(&self, set: &LoanSet) -> BTreeSet<Memory> {
        set.iter()
            .filter_map(|id| {
                let loan = &self.loans.loans[*id];
                if loan.param {
                    Some(Memory::Caller(loan.place.local))
                } else {
                    // A loan through references lies in memory their own
                    // loans, carried along in `set`, point into.
                    loan.place
                        .is_direct()
                        .then_some(Memory::Local(loan.place.local))
                }
            })
            .collect()
    }

    /// What the references stored in the memory `set` points into may
    /// carry. A reference stored in the caller's memory points into the
    /// caller's memory.
    pub fn load(&self, holds: &Holds, set: &LoanSet) -> LoanSet {
        let mut loaded = LoanSet::new();
        for memory in self.targets(set) {
            match memory {
                Memory::Local(local) => loaded.extend(holds.local(local).iter().copied()),
                Memory::Caller(param) => {
                    loaded.extend(self.loans.params.get(&param).copied());
                    loaded.extend(holds.callers.get(&param).into_iter().flatten().copied());
                }
            }
        }
        loaded
    }

    /// Where `place` is.
    pub fn source(&self, holds: &Holds, place: &Place) -> Source {
        let mut chain = LoanSet::new();
        let mut last: Option<LoanSet> = None;
        for (index, elem) in place.projection.iter().enumerate() {
            if *elem != ProjectionElem::Deref {
                continue;
            }
            let prefix = Place {
                local: place.local,
                projection: place.projection[..index].to_vec(),
            };
            if !matches!(self.place_ty(&prefix), Some(Type::Reference(..))) {
                return Source::Raw;
            }
            let level = match &last {
                None => holds.local(place.local).clone(),
                Some(previous) => self.load(holds, previous),
            };
            chain.extend(level.iter().copied());
            last = Some(level);
        }
        match last {
            Some(last) => Source::Through { chain, last },
            None => Source::Storage(place.local),
        }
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
        let Operand::Copy(place) = operand else {
            return LoanSet::new();
        };
        if !self.holds_view(place) {
            return LoanSet::new();
        }
        let (mut value, chain) = match self.source(holds, place) {
            Source::Storage(local) => (holds.local(local).clone(), LoanSet::new()),
            Source::Through { chain, last } => (self.load(holds, &last), chain),
            Source::Raw => (LoanSet::new(), LoanSet::new()),
        };
        let mut reborrows = self.loans.reborrows(location, index).peekable();
        if reborrows.peek().is_some() {
            value.extend(reborrows);
            value.extend(chain);
        }
        value
    }

    /// The loans the value of `rvalue`, at `location`, may carry.
    pub fn rvalue(&self, holds: &Holds, rvalue: &Rvalue, location: Location) -> LoanSet {
        match rvalue {
            Rvalue::AddressOf(IndirectionKind::Reference, _, place) => {
                let site = LoanSite {
                    location,
                    operand: RVALUE,
                    path: 0,
                };
                let mut value: LoanSet = self.loans.at(site).into_iter().collect();
                if let Source::Through { chain, .. } = self.source(holds, place) {
                    value.extend(chain);
                }
                value
            }
            // Raw pointers carry no loans.
            Rvalue::AddressOf(IndirectionKind::Pointer, ..)
            | Rvalue::Cast(_, _, Type::Pointer(..)) => LoanSet::new(),
            _ => {
                let mut value = LoanSet::new();
                for (index, (operand, _)) in rvalue_operands(rvalue).into_iter().enumerate() {
                    value.extend(self.operand(holds, operand, location, index as u32));
                }
                value
            }
        }
    }

    /// Records that `value` is written to `place`.
    pub fn write(&self, holds: &mut Holds, place: &Place, value: LoanSet) {
        match self.source(holds, place) {
            Source::Storage(local) if place.projection.is_empty() => {
                holds.set(local, value);
                self.kill_through(holds, local);
            }
            Source::Storage(local) => holds.add(local, value),
            Source::Through { last, .. } => self.store(holds, &last, &value),
            Source::Raw => {}
        }
    }

    /// Forgets the loans taken through the references `local` held before
    /// it is assigned: the place they borrow cannot be reached through
    /// `local` any more. The loans of what those references pointed into
    /// are carried along with them, and stay.
    fn kill_through(&self, holds: &mut Holds, local: Local) {
        let through = |id: &LoanId| {
            let loan = &self.loans.loans[*id];
            !loan.param && loan.place.local == local && !loan.place.is_direct()
        };
        holds.retain_loans(|id| !through(id));
    }

    /// Adds `value` to whatever the loans `into` point into.
    pub fn store(&self, holds: &mut Holds, into: &LoanSet, value: &LoanSet) {
        if value.is_empty() {
            return;
        }
        for memory in self.targets(into) {
            match memory {
                Memory::Local(local) => holds.add(local, value.iter().copied()),
                Memory::Caller(param) => holds
                    .callers
                    .entry(param)
                    .or_default()
                    .extend(value.iter().copied()),
            }
        }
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
        for (index, sources) in summary.stores_into.iter().enumerate() {
            let Some(into) = values.get(index) else {
                continue;
            };
            let mut stored = LoanSet::new();
            for source in sources {
                stored.extend(values.get(*source).into_iter().flatten().copied());
            }
            let into = into.clone();
            self.store(holds, &into, &stored);
        }
        let mut result = LoanSet::new();
        if self.holds_view(destination) {
            for source in &summary.returns_from {
                result.extend(values.get(*source).into_iter().flatten().copied());
            }
        }
        self.write(holds, destination, result);
    }

    /// The loans live when `locals` are: what they carry, and what is
    /// stored in memory those loans point into, and so on; with everything
    /// stored in the caller's memory, which outlives the function.
    pub fn live_loans<'l>(
        &self,
        holds: &Holds,
        locals: impl IntoIterator<Item = &'l Local>,
    ) -> LoanSet {
        let mut live = LoanSet::new();
        for local in locals {
            live.extend(holds.local(*local).iter().copied());
        }
        for stored in holds.callers.values() {
            live.extend(stored.iter().copied());
        }
        self.close(holds, live)
    }

    /// `set`, with what is stored in the memory it points into, to a fixed
    /// point.
    pub fn close(&self, holds: &Holds, mut set: LoanSet) -> LoanSet {
        let mut seen = BTreeSet::new();
        loop {
            let pending: Vec<Memory> = self
                .targets(&set)
                .into_iter()
                .filter(|memory| seen.insert(*memory))
                .collect();
            if pending.is_empty() {
                return set;
            }
            for memory in pending {
                match memory {
                    Memory::Local(local) => set.extend(holds.local(local).iter().copied()),
                    Memory::Caller(param) => {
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
            state.add(*param, [*loan]);
        }
    }

    fn join(&self, into: &mut Holds, from: &Holds) -> bool {
        let mut changed = false;
        for (into, from) in [
            (&mut into.locals, &from.locals),
            (&mut into.callers, &from.callers),
        ] {
            for (local, from) in from {
                let into = into.entry(*local).or_default();
                let before = into.len();
                into.extend(from.iter().copied());
                changed |= into.len() != before;
            }
        }
        changed
    }

    fn apply_statement(&self, state: &mut Holds, statement: &Statement, location: Location) {
        match &statement.kind {
            StatementKind::Assign(assign) => {
                let (place, rvalue) = &**assign;
                let value = self.cx.rvalue(state, rvalue, location);
                self.cx.write(state, place, value);
            }
            StatementKind::StorageLive(local) | StatementKind::StorageDead(local) => {
                state.set(*local, LoanSet::new());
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
