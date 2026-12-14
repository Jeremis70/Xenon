//! Backward liveness of MIR locals.
//!
//! Liveness is intentionally a query result, not cached on `Body`: any MIR
//! mutation invalidates it, and analysis clients can scope its lifetime to a
//! pass invocation. [`LocalLiveness`] is the [`Analysis`] itself, for
//! clients that need the live locals at every statement; [`Liveness`]
//! keeps the block boundaries only.

use std::collections::BTreeSet;

use crate::index::IndexVec;
use crate::middle::mir::body::{BasicBlock, Body, Local, Location};
use crate::middle::mir::syntax::{Statement, Terminator, TerminatorKind};
use crate::middle::mir::visit::{MutatingUseContext, PlaceContext, Visitor};

use super::dataflow::{Analysis, Direction, iterate_to_fixpoint};
use super::edge_definition;
use super::flow::executable_successors;

/// The locals live on entry to and exit from each basic block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Liveness {
    /// Locals whose current value may be read in a block.
    pub live_in: IndexVec<BasicBlock, BTreeSet<Local>>,
    /// Locals whose current value may be needed after a block.
    pub live_out: IndexVec<BasicBlock, BTreeSet<Local>>,
}

impl Liveness {
    /// Returns whether `local` is live on entry to `block`.
    pub fn is_live_in(&self, block: BasicBlock, local: Local) -> bool {
        self.live_in
            .get(block)
            .is_some_and(|locals| locals.contains(&local))
    }

    /// Returns whether `local` is live on exit from `block`.
    pub fn is_live_out(&self, block: BasicBlock, local: Local) -> bool {
        self.live_out
            .get(block)
            .is_some_and(|locals| locals.contains(&local))
    }
}

/// Computes backward liveness to a fixed point over all blocks.
///
/// A call destination is a definition on its normal-return edge only. A
/// projected place uses its base pointer, but does not use the value of the
/// pointee. Taking the address of a direct local counts as a use of its
/// storage.
pub fn analyze_liveness(body: &Body) -> Liveness {
    let results = iterate_to_fixpoint(body, LocalLiveness);
    let mut live_in = IndexVec::with_capacity(body.basic_blocks().len());
    let mut live_out = IndexVec::with_capacity(body.basic_blocks().len());
    for block in body.basic_blocks().indices() {
        let states = results
            .states_in_block(body, block)
            .expect("a backward analysis has a state for every block");
        live_in.push(states.before[0].clone());
        live_out.push(states.after_terminator);
    }
    Liveness { live_in, live_out }
}

/// Liveness of locals as a backward [`Analysis`]: the state at a point is
/// the set of locals whose current value may still be read.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalLiveness;

impl Analysis for LocalLiveness {
    type Domain = BTreeSet<Local>;

    const DIRECTION: Direction = Direction::Backward;

    fn bottom(&self, _body: &Body) -> Self::Domain {
        BTreeSet::new()
    }

    fn initialize(&self, _body: &Body, _state: &mut Self::Domain) {}

    fn join(&self, into: &mut Self::Domain, from: &Self::Domain) -> bool {
        let before = into.len();
        into.extend(from.iter().copied());
        into.len() != before
    }

    fn apply_statement(&self, state: &mut Self::Domain, statement: &Statement, location: Location) {
        let mut use_def = UseDef::default();
        use_def.visit_statement(statement, location);
        use_def.apply(state);
    }

    fn apply_terminator(
        &self,
        state: &mut Self::Domain,
        terminator: &Terminator,
        location: Location,
    ) {
        let mut use_def = UseDef::default();
        use_def.visit_terminator(terminator, location);
        use_def.apply(state);
    }

    fn apply_edge(
        &self,
        state: &mut Self::Domain,
        terminator: &TerminatorKind,
        successor: BasicBlock,
    ) {
        if let Some(local) = edge_definition(terminator, successor) {
            state.remove(&local);
        }
    }

    // A branch that cannot run uses nothing.
    fn successors(&self, terminator: &TerminatorKind) -> Vec<BasicBlock> {
        executable_successors(terminator)
    }
}

/// The uses and the definitions of one statement or terminator.
#[derive(Debug, Default)]
struct UseDef {
    uses: BTreeSet<Local>,
    defs: BTreeSet<Local>,
}

impl UseDef {
    /// Applies the statement backward: what it defines is dead before it,
    /// unless it also reads it.
    fn apply(self, state: &mut BTreeSet<Local>) {
        for local in &self.defs {
            state.remove(local);
        }
        state.extend(self.uses);
    }
}

impl Visitor for UseDef {
    fn visit_local(&mut self, local: &Local, context: PlaceContext, _location: Location) {
        match context {
            PlaceContext::MutatingUse(MutatingUseContext::Store) => {
                self.defs.insert(*local);
            }
            // Writing one element keeps the others: a use, not a kill.
            PlaceContext::NonMutatingUse(_)
            | PlaceContext::MutatingUse(
                MutatingUseContext::AddressOf(_)
                | MutatingUseContext::MutBorrow
                | MutatingUseContext::Projection,
            ) => {
                self.uses.insert(*local);
            }
            // Call destinations are defined on the return edge, see
            // `edge_definition`; storage markers neither use nor define.
            PlaceContext::MutatingUse(MutatingUseContext::Call) | PlaceContext::NonUse(_) => {}
        }
    }
}
