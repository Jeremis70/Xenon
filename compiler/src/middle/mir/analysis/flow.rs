//! CFG reachability and forward definite-initialization analysis.
//!
//! Definite initialization is a forward must-analysis. At a join, a local is
//! initialized only when it is initialized on every reachable incoming edge.
//! A block's entry state starts at the lattice top (unvisited) and only
//! shrinks, so loops converge to the greatest fixed point.
//!
//! Possible initialization is the matching may-analysis: at a join, a local
//! may hold a value when it does on any incoming edge. A `let` declared
//! without a value is assigned exactly once, so a store to one that may
//! already hold a value is an error.

use std::collections::BTreeSet;
use std::fmt;

use num_bigint::BigInt;
use thiserror::Error;

use crate::index::IndexVec;
use crate::middle::ids::DefId;
use crate::middle::mir::body::{
    BasicBlock, Body, Local, Location, MirPhase, PhaseError, RETURN_PLACE, START_BLOCK,
};
use crate::middle::mir::program::MirProgram;
use crate::middle::mir::syntax::{ConstValue, Operand, TerminatorKind};
use crate::middle::mir::verify::{ErrorSite, VerifyErrors, verify_program};
use crate::middle::mir::visit::{MutatingUseContext, PlaceContext, Visitor};
use crate::middle::target::TargetSpec;
use crate::source::Span;

use super::borrowck::{self, BorrowConflict, BorrowMode, RefOrigin};
use super::edge_definition;

/// A source-level flow error or an invalid-MIR precondition.
#[derive(Debug, Clone, PartialEq, Error)]
#[error("flow analysis of `{function}` at {site}: {kind}")]
pub struct AnalysisError {
    /// The function containing the error.
    pub function: String,
    /// The stable function identity.
    pub def_id: DefId,
    /// Where in the body the error is.
    pub site: ErrorSite,
    /// Original source location.
    pub span: Span,
    /// The diagnosed condition.
    pub kind: AnalysisErrorKind,
    /// Other source locations that explain the error, such as where a
    /// conflicting loan was taken.
    pub labels: Vec<ErrorLabel>,
}

/// A secondary source location of an [`AnalysisError`], with what happens
/// there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorLabel {
    /// The source range.
    pub span: Span,
    /// What happens there.
    pub message: String,
}

/// The kinds of [`AnalysisError`].
#[derive(Debug, Clone, PartialEq, Error)]
pub enum AnalysisErrorKind {
    /// A reachable path leaves a value-returning function without returning.
    #[error("reachable path falls through without returning a value")]
    MissingReturn,

    /// A local is read before it has a value on every incoming path.
    #[error("local `{name}` may be used before it is initialized")]
    UninitializedLocal {
        /// The source name, or the MIR local name for generated locals.
        name: String,
        /// The local being read.
        local: Local,
    },

    /// A named result is read before it is assigned on every path, most
    /// often by a `return` that returns it.
    #[error("named result `{name}` is not assigned on every path to this point")]
    UnassignedNamedResult {
        /// The source name of the result.
        name: String,
        /// The local holding the result.
        local: Local,
    },

    /// A `let` declared without a value is assigned where it may already
    /// have one.
    #[error(
        "`{name}` is `let` and may already have a value here; declare it with `var` to assign it more than once"
    )]
    AssignedTwice {
        /// The source name of the variable.
        name: String,
        /// The local being assigned.
        local: Local,
    },

    /// A returned value may refer to storage that ends with the function.
    #[error("{}", origin.returned())]
    EscapingReference {
        /// What the reference refers to.
        origin: RefOrigin,
    },

    /// A reference to storage that ends with the function is stored where
    /// the caller sees it, through a parameter's reference.
    #[error("{}", origin.stored(param))]
    StoredReference {
        /// What the reference refers to.
        origin: RefOrigin,
        /// The parameter it is stored through.
        param: String,
    },

    /// An access to a place conflicts with a live loan of it.
    #[error("{}", conflict.message())]
    BorrowConflict {
        /// The access and the loan.
        conflict: BorrowConflict,
    },

    /// A local's storage ends at the end of its block while a reference
    /// to it is still used.
    #[error(
        "a reference to `{name}` is used after its block ends; declare `{name}` outside the block to keep it"
    )]
    BorrowedStorageEnds {
        /// The source name of the local.
        name: String,
    },

    /// A temporary value, such as a function result a `for` loop walks,
    /// ends while a reference into it is still used.
    #[error(
        "a reference into a temporary value is used after the value ends; store the value in \
         a variable declared where the reference is used"
    )]
    BorrowedTemporaryEnds,

    /// A `&mut` is copied out of memory reached through a `&`: the copy
    /// could write what the `&` only lets be read.
    #[error("cannot copy the `&mut` in {place}: it is reached through {reference}")]
    MutBehindShared {
        /// The place holding the `&mut`, in backticks.
        place: String,
        /// The `&` it is reached through, as the message says it.
        reference: String,
    },

    /// A reference into what a parameter refers to is stored there too:
    /// the caller could not change or move that value safely.
    #[error("cannot store a reference into what parameter `{param}` refers to in that same place")]
    SelfReference {
        /// The parameter.
        param: String,
    },

    /// A return reads `_0` before assigning the return value.
    #[error("return value may be uninitialized")]
    UninitializedReturn,

    /// The analysis was invoked on a phase it does not accept.
    #[error("expected Built MIR, found phase `{0}`")]
    InvalidPhase(MirPhase),

    /// The MIR verifier rejected the input before analysis.
    #[error("MIR verification failed: {0}")]
    InvalidMir(String),
}

impl AnalysisError {
    pub(super) fn new(
        program: &MirProgram,
        def_id: DefId,
        site: ErrorSite,
        kind: AnalysisErrorKind,
    ) -> Self {
        let span = program
            .body(def_id)
            .map_or(Span::ZERO, |body| site_span(body, site));
        Self {
            function: program.fn_name(def_id),
            def_id,
            site,
            span,
            kind,
            labels: Vec::new(),
        }
    }

    /// The error with `labels` as its secondary locations.
    pub(super) fn with_labels(mut self, labels: Vec<ErrorLabel>) -> Self {
        self.labels = labels;
        self
    }
}

/// A deterministic collection of flow-analysis errors.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisErrors(pub Vec<AnalysisError>);

impl fmt::Display for AnalysisErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "MIR flow analysis found {} error(s)", self.0.len())?;
        for error in &self.0 {
            writeln!(f, "  {error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AnalysisErrors {}

/// Checks reachable fallthrough and definite initialization, then advances
/// every body from Built to Checked if the whole program is valid.
///
/// The phase transition is atomic: if any body has a source error, no body
/// advances. Unreachable `EndOfBody` markers are replaced with
/// `Unreachable`, since the Checked phase cannot contain fallthrough markers.
pub fn analyze_program(
    program: &mut MirProgram,
    target: &TargetSpec,
) -> Result<(), AnalysisErrors> {
    analyze_program_with_mode(program, target, BorrowMode::default())
}

/// [`analyze_program`] with the borrow check in `mode`. Internal: the
/// old whole-value mode is kept to compare with, and behind
/// `-Z borrowck=whole`.
#[doc(hidden)]
pub fn analyze_program_with_mode(
    program: &mut MirProgram,
    target: &TargetSpec,
    mode: BorrowMode,
) -> Result<(), AnalysisErrors> {
    verify_program(program, target).map_err(|errors| invalid_mir(program, errors))?;

    let mut errors = Vec::new();
    let summaries = borrowck::summaries(program, mode);
    for body in program.bodies() {
        if body.phase() == MirPhase::Built {
            errors.extend(check_body(program, body));
            errors.extend(borrowck::check_body(
                program, body, &summaries, target, mode,
            ));
        } else {
            let kind = AnalysisErrorKind::InvalidPhase(body.phase());
            errors.push(AnalysisError::new(
                program,
                body.def_id(),
                ErrorSite::Body,
                kind,
            ));
        }
    }
    if !errors.is_empty() {
        return Err(AnalysisErrors(errors));
    }

    for body in program.bodies_mut() {
        replace_unreachable_fallthrough(body);
    }
    program
        .advance_phase(MirPhase::Checked)
        .map_err(|error: PhaseError| {
            let kind = AnalysisErrorKind::InvalidPhase(error.from);
            AnalysisErrors(vec![AnalysisError::new(
                program,
                error.def_id,
                ErrorSite::Body,
                kind,
            )])
        })?;
    verify_program(program, target).map_err(|errors| invalid_mir(program, errors))
}

/// Returns the blocks reachable from `bb0` along executable edges: a switch
/// or assert on a constant only follows the edge that constant selects.
///
/// Unlike [`traversal::reachable_set`](crate::middle::mir::traversal::reachable_set),
/// which follows every CFG edge, this is the reachability source-level
/// diagnostics are based on.
pub fn reachable_blocks(body: &Body) -> BTreeSet<BasicBlock> {
    let blocks = body.basic_blocks();
    let mut reachable = BTreeSet::new();
    let mut pending = vec![START_BLOCK];
    while let Some(block) = pending.pop() {
        if let Some(data) = blocks.get(block)
            && reachable.insert(block)
        {
            pending.extend(executable_successors(&data.terminator.kind));
        }
    }
    reachable
}

/// The successors control can actually reach from a terminator.
pub(super) fn executable_successors(terminator: &TerminatorKind) -> Vec<BasicBlock> {
    executable_successors_with(terminator, |operand| match operand {
        Operand::Constant(constant) => Some(constant.value.clone()),
        Operand::Copy(_) => None,
    })
}

/// The successors control can actually reach from a terminator, given the
/// operand values `value_of` knows at compile time: a switch or assert on a
/// known value only follows the edge that value selects.
pub(super) fn executable_successors_with(
    terminator: &TerminatorKind,
    value_of: impl Fn(&Operand) -> Option<ConstValue>,
) -> Vec<BasicBlock> {
    match terminator {
        TerminatorKind::SwitchInt { discr, targets } => match value_of(discr) {
            Some(ConstValue::Bool(value)) => {
                vec![targets.target_for_value(&BigInt::from(u8::from(value)))]
            }
            Some(ConstValue::Int(value)) => vec![targets.target_for_value(&value)],
            _ => terminator.successors().collect(),
        },
        TerminatorKind::Assert { cond, expected, .. }
            if value_of(cond) == Some(ConstValue::Bool(!*expected)) =>
        {
            Vec::new()
        }
        _ => terminator.successors().collect(),
    }
}

/// Which locals hold a value, indexed by local.
type InitState = IndexVec<Local, bool>;

/// Reports every read of a possibly uninitialized local and every
/// reachable fallthrough in `body`.
fn check_body(program: &MirProgram, body: &Body) -> Vec<AnalysisError> {
    let mut findings = BTreeSet::new();
    for (block, state) in initialization(body, intersect).into_iter_enumerated() {
        // Blocks without an entry state are unreachable.
        let Some(state) = state else {
            continue;
        };
        let data = &body.basic_blocks()[block];
        let mut walker = InitWalker {
            state,
            uninitialized_reads: Some(&mut findings),
            repeated_stores: None,
        };
        walker.visit_basic_block_data(block, data);
        if matches!(data.terminator.kind, TerminatorKind::EndOfBody) {
            findings.insert((data.terminator_location(block), None));
        }
    }

    let mut repeated = BTreeSet::new();
    for (block, state) in initialization(body, union).into_iter_enumerated() {
        let Some(state) = state else {
            continue;
        };
        let mut walker = InitWalker {
            state,
            uninitialized_reads: None,
            repeated_stores: Some(RepeatedStores {
                body,
                found: &mut repeated,
            }),
        };
        walker.visit_basic_block_data(block, &body.basic_blocks()[block]);
    }

    let name = |local: Local| {
        body.local_decls()[local]
            .debug_name
            .clone()
            .unwrap_or_else(|| local.to_string())
    };
    let repeated = repeated.into_iter().map(|(location, local)| {
        let kind = AnalysisErrorKind::AssignedTwice {
            name: name(local),
            local,
        };
        (location, kind)
    });
    let mut errors: Vec<_> = findings
        .into_iter()
        .map(|(location, local)| {
            let kind = match local {
                None => AnalysisErrorKind::MissingReturn,
                Some(RETURN_PLACE) => AnalysisErrorKind::UninitializedReturn,
                Some(local) if body.local_decls()[local].is_named_result => {
                    AnalysisErrorKind::UnassignedNamedResult {
                        name: name(local),
                        local,
                    }
                }
                Some(local) => AnalysisErrorKind::UninitializedLocal {
                    name: name(local),
                    local,
                },
            };
            (location, kind)
        })
        .chain(repeated)
        .collect();
    errors.sort_by_key(|(location, _)| *location);
    errors
        .into_iter()
        .map(|(location, kind)| {
            AnalysisError::new(program, body.def_id(), ErrorSite::Location(location), kind)
        })
        .collect()
}

/// The initialized locals on entry to each block, `None` for blocks that no
/// executable path reaches. `join` combines the states of incoming edges:
/// [`intersect`] for the locals initialized on every path, [`union`] for
/// those initialized on some path.
fn initialization(
    body: &Body,
    join: fn(&mut InitState, &InitState) -> bool,
) -> IndexVec<BasicBlock, Option<InitState>> {
    let blocks = body.basic_blocks();
    let mut entry_states = IndexVec::from_elem_n(None, blocks.len());
    let mut arguments = IndexVec::from_elem_n(false, body.local_decls().len());
    for arg in body.args_iter() {
        arguments[arg] = true;
    }
    entry_states[START_BLOCK] = Some(arguments);

    let mut pending = vec![START_BLOCK];
    while let Some(block) = pending.pop() {
        let Some(state) = entry_states[block].clone() else {
            continue;
        };
        let data = &blocks[block];
        let mut walker = InitWalker {
            state,
            uninitialized_reads: None,
            repeated_stores: None,
        };
        walker.visit_basic_block_data(block, data);

        let terminator = &data.terminator.kind;
        for successor in executable_successors(terminator) {
            let mut state = walker.state.clone();
            if let Some(local) = edge_definition(terminator, successor) {
                state[local] = true;
            }
            let changed = match &mut entry_states[successor] {
                Some(current) => join(current, &state),
                slot @ None => {
                    *slot = Some(state);
                    true
                }
            };
            if changed {
                pending.push(successor);
            }
        }
    }
    entry_states
}

/// Intersects `state` into `current`; returns whether `current` changed.
fn intersect(current: &mut InitState, state: &InitState) -> bool {
    let mut changed = false;
    for (slot, &initialized) in current.iter_mut().zip(state) {
        changed |= *slot && !initialized;
        *slot &= initialized;
    }
    changed
}

/// Unites `state` into `current`; returns whether `current` changed.
fn union(current: &mut InitState, state: &InitState) -> bool {
    let mut changed = false;
    for (slot, &initialized) in current.iter_mut().zip(state) {
        changed |= !*slot && initialized;
        *slot |= initialized;
    }
    changed
}

/// Where stores to single-assignment locals that may already hold a value
/// are recorded.
struct RepeatedStores<'a> {
    body: &'a Body,
    found: &'a mut BTreeSet<(Location, Local)>,
}

/// Applies a block's statements to an initialization state, optionally
/// recording the reads of locals that are not initialized.
struct InitWalker<'a> {
    state: InitState,
    /// Where `(location, Some(local))` reads of uninitialized locals are
    /// recorded; `None` while the fixed point is being computed.
    uninitialized_reads: Option<&'a mut BTreeSet<(Location, Option<Local>)>>,
    /// Set while walking possible-initialization states.
    repeated_stores: Option<RepeatedStores<'a>>,
}

impl Visitor for InitWalker<'_> {
    fn visit_local(&mut self, local: &Local, context: PlaceContext, location: Location) {
        if let PlaceContext::MutatingUse(MutatingUseContext::Store | MutatingUseContext::Call) =
            context
            && self.state[*local]
            && let Some(stores) = &mut self.repeated_stores
            && stores.body.local_decls()[*local].single_assignment
        {
            stores.found.insert((location, *local));
        }
        match context {
            // Writing one element keeps the others, which must hold values;
            // so must whatever a reference refers to.
            PlaceContext::NonMutatingUse(_)
            | PlaceContext::MutatingUse(
                MutatingUseContext::Projection | MutatingUseContext::MutBorrow,
            ) => {
                if !self.state[*local]
                    && let Some(reads) = &mut self.uninitialized_reads
                {
                    reads.insert((location, Some(*local)));
                }
            }
            PlaceContext::MutatingUse(MutatingUseContext::Store) => self.state[*local] = true,
            // A fresh or dead storage slot holds no value.
            PlaceContext::NonUse(_) => self.state[*local] = false,
            // Call destinations are initialized on the return edge, see
            // `edge_definition`; taking a pointer neither reads nor writes.
            PlaceContext::MutatingUse(
                MutatingUseContext::Call | MutatingUseContext::AddressOf(_),
            ) => {}
        }
    }
}

fn replace_unreachable_fallthrough(body: &mut Body) {
    let reachable = reachable_blocks(body);
    for (block, data) in body.basic_blocks_mut().iter_enumerated_mut() {
        if !reachable.contains(&block) && matches!(data.terminator.kind, TerminatorKind::EndOfBody)
        {
            data.terminator.kind = TerminatorKind::Unreachable;
        }
    }
}

/// The source span of `site` in `body`, or the body's span if the site
/// does not exist.
fn site_span(body: &Body, site: ErrorSite) -> Span {
    let span = match site {
        ErrorSite::Body => None,
        ErrorSite::LocalDecl(local) => body
            .local_decls()
            .get(local)
            .map(|decl| decl.source_info.span),
        ErrorSite::Location(location) => body.source_info(location).map(|info| info.span),
    };
    span.unwrap_or(body.span())
}

fn invalid_mir(program: &MirProgram, errors: VerifyErrors) -> AnalysisErrors {
    AnalysisErrors(
        errors
            .0
            .into_iter()
            .map(|error| {
                let kind = AnalysisErrorKind::InvalidMir(error.kind.to_string());
                AnalysisError::new(program, error.def_id, error.site, kind)
            })
            .collect(),
    )
}
