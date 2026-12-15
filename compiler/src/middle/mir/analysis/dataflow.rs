//! A generic dataflow engine with per-statement results.
//!
//! An [`Analysis`] describes a lattice (its [`Analysis::Domain`]), how each
//! statement and terminator changes a state, and how states meet at a join.
//! [`iterate_to_fixpoint`] solves it over the CFG, forward or backward, and
//! keeps one state per block; [`Results::states_in_block`] replays a block
//! to give the state at every point inside it.
//!
//! States are described in program order whatever the direction: the state
//! *before* a statement is the one that holds just before it executes. For a
//! backward analysis that is the state after its transfer function ran.

use std::fmt;

use crate::index::IndexVec;
use crate::middle::mir::body::{BasicBlock, Body, Location, START_BLOCK};
use crate::middle::mir::syntax::{Statement, Terminator, TerminatorKind};

/// Which way facts flow along the CFG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// From the start block along edges: facts about the past.
    Forward,
    /// Against edges, from the returns: facts about the future.
    Backward,
}

/// A dataflow problem over one body.
pub trait Analysis {
    /// One state of the lattice.
    type Domain: Clone + PartialEq;

    /// The direction facts flow in.
    const DIRECTION: Direction;

    /// The state no path has contributed to yet: the identity of `join`.
    fn bottom(&self, body: &Body) -> Self::Domain;

    /// Sets the boundary state: on entry to the start block for a forward
    /// analysis, on exit from a block without successors for a backward
    /// one. `state` starts as [`Analysis::bottom`].
    fn initialize(&self, body: &Body, state: &mut Self::Domain);

    /// Merges `from` into `into`; returns whether `into` changed.
    fn join(&self, into: &mut Self::Domain, from: &Self::Domain) -> bool;

    /// Applies one statement, in the analysis direction.
    fn apply_statement(&self, state: &mut Self::Domain, statement: &Statement, location: Location);

    /// Applies one terminator, in the analysis direction.
    fn apply_terminator(
        &self,
        state: &mut Self::Domain,
        terminator: &Terminator,
        location: Location,
    );

    /// Applies what happens on the edge from a block ending in
    /// `terminator` to `successor`, such as a call writing its destination
    /// only when it returns. The default does nothing.
    fn apply_edge(
        &self,
        _state: &mut Self::Domain,
        _terminator: &TerminatorKind,
        _successor: BasicBlock,
    ) {
    }

    /// The successors whose edges carry facts. Defaults to every CFG edge.
    fn successors(&self, terminator: &TerminatorKind) -> Vec<BasicBlock> {
        terminator.successors().collect()
    }
}

/// The fixed point of an [`Analysis`]: one state per block, at the block's
/// boundary in the analysis direction (its entry for a forward analysis,
/// its exit for a backward one). `None` marks a block no path reaches.
pub struct Results<A: Analysis> {
    /// The solved analysis.
    pub analysis: A,
    boundary: IndexVec<BasicBlock, Option<A::Domain>>,
}

impl<A: Analysis + fmt::Debug> fmt::Debug for Results<A>
where
    A::Domain: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Results")
            .field("analysis", &self.analysis)
            .field("boundary", &self.boundary)
            .finish()
    }
}

/// Solves `analysis` over `body` to its fixed point.
pub fn iterate_to_fixpoint<A: Analysis>(body: &Body, analysis: A) -> Results<A> {
    let blocks = body.basic_blocks();
    let mut boundary: IndexVec<BasicBlock, Option<A::Domain>> =
        IndexVec::from_elem_n(None, blocks.len());
    match A::DIRECTION {
        Direction::Forward => {
            if blocks.get(START_BLOCK).is_some() {
                let mut state = analysis.bottom(body);
                analysis.initialize(body, &mut state);
                boundary[START_BLOCK] = Some(state);
            }
            let mut pending = vec![START_BLOCK];
            while let Some(block) = pending.pop() {
                let Some(mut state) = boundary.get(block).cloned().flatten() else {
                    continue;
                };
                let data = &blocks[block];
                for (statement_index, statement) in data.statements.iter().enumerate() {
                    let location = Location {
                        block,
                        statement_index,
                    };
                    analysis.apply_statement(&mut state, statement, location);
                }
                let location = data.terminator_location(block);
                analysis.apply_terminator(&mut state, &data.terminator, location);
                for successor in analysis.successors(&data.terminator.kind) {
                    let mut edge = state.clone();
                    analysis.apply_edge(&mut edge, &data.terminator.kind, successor);
                    // Edges to nonexistent blocks are left to the verifier.
                    let Some(slot) = boundary.get_mut(successor) else {
                        continue;
                    };
                    let changed = match slot {
                        Some(current) => analysis.join(current, &edge),
                        None => {
                            *slot = Some(edge);
                            true
                        }
                    };
                    if changed {
                        pending.push(successor);
                    }
                }
            }
        }
        Direction::Backward => {
            // Round-robin in reverse order: most edges point forward, so
            // this converges in few passes.
            let mut changed = true;
            while changed {
                changed = false;
                for block in blocks.indices().rev() {
                    let exit = exit_state(&analysis, body, &boundary, block);
                    let slot = &mut boundary[block];
                    if slot.as_ref() != Some(&exit) {
                        *slot = Some(exit);
                        changed = true;
                    }
                }
            }
        }
    }
    Results { analysis, boundary }
}

/// The state on exit from `block` of a backward analysis: the join of the
/// entry states of its successors, or the boundary state at an exit.
fn exit_state<A: Analysis>(
    analysis: &A,
    body: &Body,
    boundary: &IndexVec<BasicBlock, Option<A::Domain>>,
    block: BasicBlock,
) -> A::Domain {
    let terminator = &body.basic_blocks()[block].terminator.kind;
    let successors = analysis.successors(terminator);
    let mut exit = analysis.bottom(body);
    if successors.is_empty() {
        analysis.initialize(body, &mut exit);
        return exit;
    }
    for successor in successors {
        let Some(data) = body.basic_blocks().get(successor) else {
            continue;
        };
        let mut entry = boundary
            .get(successor)
            .cloned()
            .flatten()
            .unwrap_or_else(|| analysis.bottom(body));
        backward_through_block(analysis, &mut entry, successor, data);
        analysis.apply_edge(&mut entry, terminator, successor);
        analysis.join(&mut exit, &entry);
    }
    exit
}

/// Runs a backward analysis from the exit of `block` to its entry.
fn backward_through_block<A: Analysis>(
    analysis: &A,
    state: &mut A::Domain,
    block: BasicBlock,
    data: &crate::middle::mir::body::BasicBlockData,
) {
    let location = data.terminator_location(block);
    analysis.apply_terminator(state, &data.terminator, location);
    for (statement_index, statement) in data.statements.iter().enumerate().rev() {
        let location = Location {
            block,
            statement_index,
        };
        analysis.apply_statement(state, statement, location);
    }
}

/// The states at every point of one block, in program order.
#[derive(Debug)]
pub struct BlockStates<D> {
    /// `before[i]` holds just before statement `i`; the last entry holds
    /// just before the terminator.
    pub before: Vec<D>,
    /// The state just after the terminator, before any edge effect.
    pub after_terminator: D,
}

impl<D> BlockStates<D> {
    /// The state just before `location`, a statement or the terminator.
    pub fn before(&self, location: Location) -> &D {
        &self.before[location.statement_index]
    }
}

impl<A: Analysis> Results<A> {
    /// Whether some path reaches `block`. Always `true` for backward
    /// analyses, which have a state for every block.
    pub fn is_reached(&self, block: BasicBlock) -> bool {
        self.boundary.get(block).is_some_and(Option::is_some)
    }

    /// Replays `block` and returns the state at each of its points, or
    /// `None` if no path reaches it.
    pub fn states_in_block(
        &self,
        body: &Body,
        block: BasicBlock,
    ) -> Option<BlockStates<A::Domain>> {
        let data = body.basic_blocks().get(block)?;
        let boundary = self.boundary.get(block)?.clone()?;
        let analysis = &self.analysis;
        match A::DIRECTION {
            Direction::Forward => {
                let mut state = boundary;
                let mut before = Vec::with_capacity(data.statements.len() + 1);
                for (statement_index, statement) in data.statements.iter().enumerate() {
                    before.push(state.clone());
                    let location = Location {
                        block,
                        statement_index,
                    };
                    analysis.apply_statement(&mut state, statement, location);
                }
                before.push(state.clone());
                let location = data.terminator_location(block);
                analysis.apply_terminator(&mut state, &data.terminator, location);
                Some(BlockStates {
                    before,
                    after_terminator: state,
                })
            }
            Direction::Backward => {
                let after_terminator = boundary.clone();
                let mut state = boundary;
                let mut before = vec![analysis.bottom(body); data.statements.len() + 1];
                let location = data.terminator_location(block);
                analysis.apply_terminator(&mut state, &data.terminator, location);
                before[data.statements.len()] = state.clone();
                for (statement_index, statement) in data.statements.iter().enumerate().rev() {
                    let location = Location {
                        block,
                        statement_index,
                    };
                    analysis.apply_statement(&mut state, statement, location);
                    before[statement_index] = state.clone();
                }
                Some(BlockStates {
                    before,
                    after_terminator,
                })
            }
        }
    }

    /// Applies the statement or terminator at `location` to `state`, in
    /// the analysis direction. With [`Results::boundary`], this walks a
    /// block keeping one state at a time, where
    /// [`Results::states_in_block`] keeps one per statement.
    ///
    /// Panics if `location` is past the block's terminator: callers walk
    /// the block, so that is a compiler bug.
    pub fn apply_at(&self, body: &Body, state: &mut A::Domain, location: Location) {
        let data = &body.basic_blocks()[location.block];
        match data.statements.get(location.statement_index) {
            Some(statement) => self.analysis.apply_statement(state, statement, location),
            None => {
                assert_eq!(
                    location.statement_index,
                    data.statements.len(),
                    "{location:?} is past the terminator of its block"
                );
                self.analysis
                    .apply_terminator(state, &data.terminator, location)
            }
        }
    }

    /// The state at the boundary of `block` in the analysis direction.
    pub fn boundary(&self, block: BasicBlock) -> Option<&A::Domain> {
        self.boundary.get(block)?.as_ref()
    }
}
