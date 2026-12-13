//! The borrow check.
//!
//! At any point, a place has either any number of live `&T` loans or
//! exactly one live `&mut T` loan. While a `&mut` loan is live, the place
//! is reached through that loan only; while a `&T` loan is live, it is not
//! written. A reference must not outlive the storage it refers to.
//!
//! There are no lifetimes in the source. A loan is *live* at a point when
//! some path from that point reaches a use of a value that may carry it
//! ([`holds`] computes what each value may carry, `liveness` which locals
//! are used later), so borrows end at their last use, path by path.
//! Copying a `&mut` is a reborrow through the original: while the copy is
//! live the original cannot be used, and after its last use it can again.
//! The `&mut` a method call takes of its receiver is two-phase: reserved,
//! allowing reads, until the call activates it.
//!
//! A call is understood through its callee's [`FnSummary`]. Raw pointers
//! are not tracked: creating one is an access at that moment, nothing more.
//!
//! # Module map
//!
//! - `places`: places with folded indices, conflict rules, source names.
//! - `loans`: the loans of a body.
//! - `holds`: the forward analysis of what each value may carry.
//! - `summary`: what a call may do with the references it is given.

mod holds;
mod loans;
mod places;
mod summary;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::index::IndexVec;
use crate::middle::ids::DefId;
use crate::middle::mir::body::{BasicBlock, Body, Local, LocalKind, Location, RETURN_PLACE};
use crate::middle::mir::program::MirProgram;
use crate::middle::mir::syntax::{
    IndirectionKind, Operand, Place, ProjectionElem, Rvalue, StatementKind, TerminatorKind,
};
use crate::middle::mir::verify::ErrorSite;
use crate::middle::mir::visit::{MutatingUseContext, PlaceContext, Visitor};
use crate::source::Span;
use crate::types::Type;

use super::dataflow::{BlockStates, iterate_to_fixpoint};
use super::flow::{AnalysisError, AnalysisErrorKind, ErrorLabel, executable_successors};
use super::liveness::LocalLiveness;
use holds::{Cx, Holds, HoldsAnalysis, LoanSet, Memory, Source};
use loans::{LoanId, LoanKind, Loans, reborrow_plan, rvalue_operands};
use places::{Depth, Elem, LoanPlace, Namer, overlaps};

pub use summary::FnSummary;

/// The summary of every function of `program`. For now, each is the
/// conservative summary of its signature.
pub(super) fn summaries(program: &MirProgram) -> BTreeMap<DefId, FnSummary> {
    program
        .decls()
        .iter_enumerated()
        .map(|(def_id, decl)| {
            let has_body = program.body(def_id).is_some();
            let summary = FnSummary::conservative(&decl.sig, program.structs(), has_body);
            (def_id, summary)
        })
        .collect()
}

/// Reports every borrow error of `body`.
pub(super) fn check_body(
    program: &MirProgram,
    body: &Body,
    summaries: &BTreeMap<DefId, FnSummary>,
) -> Vec<AnalysisError> {
    let structs = program.structs();
    let loans = Loans::collect(body, structs);
    let cx = Cx {
        body,
        structs,
        loans: &loans,
        summaries,
    };
    let holds = iterate_to_fixpoint(body, HoldsAnalysis { cx: &cx });
    let liveness = iterate_to_fixpoint(body, LocalLiveness);
    let checker = Checker {
        program,
        cx: &cx,
        namer: Namer::new(body, structs),
        holds: body
            .basic_blocks()
            .indices()
            .map(|block| holds.states_in_block(body, block))
            .collect(),
        live: body
            .basic_blocks()
            .indices()
            .map(|block| liveness.states_in_block(body, block))
            .collect(),
        errors: RefCell::new(Vec::new()),
        reported: RefCell::new(BTreeSet::new()),
    };
    checker.check();
    let mut errors = checker.errors.into_inner();
    errors.sort_by_key(|error| match error.site {
        ErrorSite::Location(location) => Some(location),
        _ => None,
    });
    errors
}

/// What an escaping reference refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefOrigin {
    /// A local variable of the function.
    Local {
        /// The source name of the variable.
        name: String,
    },
    /// A parameter passed by value.
    Param {
        /// The source name of the parameter.
        name: String,
    },
    /// A value the compiler stored in a temporary.
    Temporary,
}

impl RefOrigin {
    /// The message for returning a reference to this origin.
    pub fn returned(&self) -> String {
        match self {
            RefOrigin::Local { name } => format!(
                "cannot return a reference to `{name}`: it is a local variable and ends with the function; return its value instead"
            ),
            RefOrigin::Param { name } => format!(
                "cannot return a reference to parameter `{name}`: it is passed by value and ends with the function; take the parameter by reference"
            ),
            RefOrigin::Temporary => {
                "cannot return a reference to a temporary value: it ends with the function"
                    .to_owned()
            }
        }
    }

    /// The message for storing a reference to this origin through the
    /// reference parameter `param`.
    pub fn stored(&self, param: &str) -> String {
        match self {
            RefOrigin::Local { name } => format!(
                "cannot store a reference to `{name}` through parameter `{param}`: `{name}` is a local variable and ends with the function"
            ),
            RefOrigin::Param { name } => format!(
                "cannot store a reference to parameter `{name}` through parameter `{param}`: `{name}` is passed by value and ends with the function; take the parameter by reference"
            ),
            RefOrigin::Temporary => format!(
                "cannot store a reference to a temporary value through parameter `{param}`: it ends with the function"
            ),
        }
    }
}

/// What a conflicting access does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessDesc {
    /// Reads the place.
    Read,
    /// Writes the place.
    Write,
    /// Takes a `&T` to it.
    Borrow,
    /// Takes a `&mut T` to it.
    BorrowMut,
}

/// An access that conflicts with a live loan, as reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BorrowConflict {
    /// What the access does.
    pub access: AccessDesc,
    /// The place accessed, as the source names it, in backticks.
    pub place: String,
    /// The place the loan borrows, likewise.
    pub borrowed: String,
    /// Whether the loan is a `&mut`.
    pub exclusive: bool,
}

impl BorrowConflict {
    /// The error message.
    pub fn message(&self) -> String {
        let place = &self.place;
        let borrowed = if self.place == self.borrowed {
            "it".to_owned()
        } else {
            self.borrowed.clone()
        };
        let how = if self.exclusive {
            " exclusively (`&mut`)"
        } else {
            ""
        };
        match self.access {
            AccessDesc::Read => format!("cannot read {place} while {borrowed} is borrowed{how}"),
            AccessDesc::Write => format!("cannot write {place} while {borrowed} is borrowed{how}"),
            AccessDesc::Borrow => {
                format!("cannot borrow {place} while {borrowed} is borrowed{how}")
            }
            AccessDesc::BorrowMut if self.exclusive => format!(
                "cannot borrow {place} exclusively (`&mut`) while {borrowed} is already borrowed exclusively"
            ),
            AccessDesc::BorrowMut => {
                format!("cannot borrow {place} exclusively (`&mut`) while {borrowed} is borrowed")
            }
        }
    }

    /// The label at the access.
    fn access_label(&self) -> String {
        let what = match self.access {
            AccessDesc::Read => "read",
            AccessDesc::Write => "written",
            AccessDesc::Borrow => "borrowed",
            AccessDesc::BorrowMut => "borrowed exclusively",
        };
        let subject = if self.place == self.borrowed {
            "it".to_owned()
        } else {
            self.place.clone()
        };
        format!("so {subject} can't be {what} here")
    }
}

/// What an access does, for the conflict rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccessKind {
    Read,
    Write,
    Borrow(LoanKind),
    /// Takes a two-phase `&mut`: only a read until it is activated.
    Reserve,
    /// Activates a two-phase loan: the `&mut` takes effect.
    Activate(LoanId),
}

impl AccessKind {
    /// Whether the access conflicts with shared loans too.
    fn is_write(self) -> bool {
        matches!(
            self,
            AccessKind::Write | AccessKind::Borrow(LoanKind::Mut) | AccessKind::Activate(_)
        )
    }

    fn desc(self) -> AccessDesc {
        match self {
            AccessKind::Read => AccessDesc::Read,
            AccessKind::Write => AccessDesc::Write,
            AccessKind::Borrow(LoanKind::Shared) => AccessDesc::Borrow,
            AccessKind::Borrow(LoanKind::Mut) | AccessKind::Reserve | AccessKind::Activate(_) => {
                AccessDesc::BorrowMut
            }
        }
    }
}

/// One access of a place by a statement or terminator.
#[derive(Debug, Clone)]
struct Access {
    place: LoanPlace,
    kind: AccessKind,
    depth: Depth,
    /// The loan the access creates, live for the rest of the statement or
    /// terminator: two arguments of one call conflict with each other.
    creates: Option<LoanId>,
    /// The operand the access belongs to, if any: the loans an operand
    /// creates are live for the operands after it, not for itself.
    operand: Option<u32>,
}

impl Access {
    fn new(place: LoanPlace, kind: AccessKind) -> Self {
        Self {
            place,
            kind,
            depth: Depth::Deep,
            creates: None,
            operand: None,
        }
    }
}

/// The accesses of one statement or terminator: those that happen while
/// its operands are evaluated, and the write of its result.
#[derive(Default)]
struct Accesses {
    before: Vec<Access>,
    after: Vec<Access>,
}

/// Where the use that keeps a loan live is.
enum LaterUse {
    /// A statement or terminator that uses a value carrying it, and
    /// whether the path to it goes around a loop.
    At(Span, bool),
    /// A `return` returning a value carrying it.
    Returned(Span),
}

struct Checker<'a, 'cx> {
    program: &'a MirProgram,
    cx: &'cx Cx<'a>,
    namer: Namer<'a>,
    holds: IndexVec<BasicBlock, Option<BlockStates<Holds>>>,
    live: IndexVec<BasicBlock, Option<BlockStates<BTreeSet<Local>>>>,
    errors: RefCell<Vec<AnalysisError>>,
    /// Loans whose storage error is reported already.
    reported: RefCell<BTreeSet<LoanId>>,
}

impl Checker<'_, '_> {
    fn body(&self) -> &Body {
        self.cx.body
    }

    fn check(&self) {
        let body = self.body();
        for (block, data) in body.basic_blocks().iter_enumerated() {
            let (Some(holds), Some(live)) = (&self.holds[block], &self.live[block]) else {
                continue;
            };
            let count = data.statements.len();
            for index in 0..=count {
                let location = Location {
                    block,
                    statement_index: index,
                };
                let after = if index < count {
                    (&holds.before[index + 1], &live.before[index + 1])
                } else {
                    (&holds.after_terminator, &live.after_terminator)
                };
                self.check_location(location, (&holds.before[index], &live.before[index]), after);
            }
        }
    }

    /// Checks the statement or terminator at `location`, given the states
    /// before and after it.
    fn check_location(
        &self,
        location: Location,
        (holds, live): (&Holds, &BTreeSet<Local>),
        (holds_after, live_after): (&Holds, &BTreeSet<Local>),
    ) {
        let body = self.body();
        let data = &body.basic_blocks()[location.block];
        let accesses = self.accesses(location);
        let live_loans = self.cx.live_loans(holds, live);
        let mut during = live_loans.clone();
        let mut created = Vec::new();
        let mut operand = None;
        let mut found = false;
        for access in &accesses.before {
            if access.operand != operand {
                during.extend(created.drain(..));
                operand = access.operand;
            }
            if self.check_access(location, access, holds, &during, true) {
                found = true;
                break;
            }
            created.extend(access.creates);
        }
        if !found {
            let live_loans = self.cx.live_loans(holds_after, live_after);
            for access in &accesses.after {
                if self.check_access(location, access, holds_after, &live_loans, false) {
                    break;
                }
            }
        }

        match data.statements.get(location.statement_index) {
            Some(statement) => {
                if let StatementKind::StorageDead(local) = statement.kind {
                    self.check_storage_end(location, local, holds, &live_loans);
                }
                if let StatementKind::Assign(assign) = &statement.kind {
                    self.check_self_store(location, &assign.0, &assign.1, holds);
                }
            }
            None => {
                if let TerminatorKind::Return = data.terminator.kind {
                    self.check_return(location, holds);
                }
            }
        }
    }

    /// The accesses of the statement or terminator at `location`.
    fn accesses(&self, location: Location) -> Accesses {
        let body = self.body();
        let data = &body.basic_blocks()[location.block];
        let mut accesses = Accesses::default();
        match data.statements.get(location.statement_index) {
            Some(statement) => match &statement.kind {
                StatementKind::Assign(assign) => {
                    let (place, rvalue) = &**assign;
                    self.rvalue_accesses(rvalue, place, location, &mut accesses.before);
                    index_reads(place, &mut accesses.before);
                    accesses.after.push(Access {
                        depth: Depth::Shallow,
                        ..Access::new(LoanPlace::of(place), AccessKind::Write)
                    });
                }
                StatementKind::StorageDead(_)
                | StatementKind::StorageLive(_)
                | StatementKind::Nop => {}
            },
            None => match &data.terminator.kind {
                TerminatorKind::Call {
                    args, destination, ..
                } => {
                    for (index, arg) in args.iter().enumerate() {
                        let operand = (location, index as u32);
                        self.operand_accesses(arg, None, operand, &mut accesses.before);
                    }
                    for loan in self
                        .cx
                        .loans
                        .activations
                        .get(&location)
                        .into_iter()
                        .flatten()
                    {
                        let place = self.cx.loans.loans[*loan].place.clone();
                        accesses
                            .before
                            .push(Access::new(place, AccessKind::Activate(*loan)));
                    }
                    index_reads(destination, &mut accesses.before);
                    accesses.after.push(Access {
                        depth: Depth::Shallow,
                        ..Access::new(LoanPlace::of(destination), AccessKind::Write)
                    });
                }
                TerminatorKind::SwitchInt { discr: operand, .. }
                | TerminatorKind::Assert { cond: operand, .. } => {
                    self.operand_accesses(operand, None, (location, 0), &mut accesses.before);
                }
                TerminatorKind::Return => accesses.before.push(Access::new(
                    LoanPlace::local(RETURN_PLACE),
                    AccessKind::Read,
                )),
                TerminatorKind::Goto { .. }
                | TerminatorKind::Unreachable
                | TerminatorKind::EndOfBody => {}
            },
        }
        accesses
    }

    fn rvalue_accesses(
        &self,
        rvalue: &Rvalue,
        destination: &Place,
        location: Location,
        out: &mut Vec<Access>,
    ) {
        match rvalue {
            Rvalue::AddressOf(kind, mutability, place) => {
                index_reads(place, out);
                let two_phase = destination
                    .as_local()
                    .is_some_and(|local| self.body().local_decls()[local].two_phase_borrow);
                let access = match (kind, mutability.is_mut()) {
                    (IndirectionKind::Reference, true) if two_phase => AccessKind::Reserve,
                    (IndirectionKind::Reference, true) => AccessKind::Borrow(LoanKind::Mut),
                    (IndirectionKind::Reference, false) => AccessKind::Borrow(LoanKind::Shared),
                    // A raw pointer is a use at this moment only.
                    (IndirectionKind::Pointer, true) => AccessKind::Write,
                    (IndirectionKind::Pointer, false) => AccessKind::Read,
                };
                out.push(Access::new(LoanPlace::of(place), access));
            }
            _ => {
                for (index, (operand, cast)) in rvalue_operands(rvalue).into_iter().enumerate() {
                    self.operand_accesses(operand, cast, (location, index as u32), out);
                }
            }
        }
    }

    /// The accesses of reading `operand`, cast to `cast` if given, the
    /// operand `index` of `location`.
    fn operand_accesses(
        &self,
        operand: &Operand,
        cast: Option<&Type>,
        (location, index): (Location, u32),
        out: &mut Vec<Access>,
    ) {
        let Operand::Copy(place) = operand else {
            return;
        };
        let start = out.len();
        index_reads(place, out);
        let loan_place = LoanPlace::of(place);
        // A reference cast to a raw pointer is used through at this moment.
        if let Some(Type::Pointer(_, mutability)) = cast
            && let Some(Type::Reference(..)) = self.cx.place_ty(place)
        {
            let kind = if mutability.is_mut() {
                AccessKind::Write
            } else {
                AccessKind::Read
            };
            out.push(Access::new(loan_place.join(&[Elem::Deref]), kind));
            mark_operand(&mut out[start..], index);
            return;
        }
        // The reborrows first: a conflict is best reported as one.
        let plan = reborrow_plan(self.body(), self.cx.structs, operand, cast);
        for ((path, kind), loan) in plan
            .into_iter()
            .zip(self.cx.loans.reborrows(location, index))
        {
            let place = loan_place.join(&path).join(&[Elem::Deref]);
            out.push(Access {
                creates: Some(loan),
                ..Access::new(place, AccessKind::Borrow(kind))
            });
        }
        out.push(Access::new(loan_place, AccessKind::Read));
        mark_operand(&mut out[start..], index);
    }

    /// Reports `access` if it conflicts with a loan of `live`; returns
    /// whether it did.
    fn check_access(
        &self,
        location: Location,
        access: &Access,
        holds: &Holds,
        live: &LoanSet,
        during: bool,
    ) -> bool {
        let Some(loan_id) = live
            .iter()
            .copied()
            .find(|loan| self.conflicts(*loan, access, holds))
        else {
            return false;
        };
        let loan = &self.cx.loans.loans[loan_id];
        let reserved = self.is_reserved(loan_id, holds);
        let exclusive = loan.kind == LoanKind::Mut && !reserved;
        let conflict = BorrowConflict {
            access: access.kind.desc(),
            place: self.namer.describe(&access.place),
            borrowed: self.namer.describe(&loan.place),
            exclusive,
        };
        let start = if during {
            vec![location]
        } else {
            self.next_locations(location)
        };
        let later = match self.later_use(loan_id, start) {
            Some(LaterUse::At(span, looped)) => Some((
                span,
                "because the borrow is used again here".to_owned(),
                looped,
            )),
            Some(LaterUse::Returned(span)) => Some((
                span,
                "because the reference is returned here".to_owned(),
                false,
            )),
            None => None,
        };
        // A loop that uses its own loan on every iteration, like a `for`
        // over an array, holds it until the loop ends.
        let whole_loop = later
            .as_ref()
            .is_some_and(|(span, _, looped)| *looped && *span == loan.span);
        let loan_label = format!(
            "{} is borrowed{} here{}",
            conflict.borrowed,
            if exclusive {
                " exclusively (`&mut`)"
            } else {
                ""
            },
            if whole_loop {
                ", for the whole loop"
            } else {
                ""
            }
        );
        let span = self.span(location);
        let mut labels = vec![
            ErrorLabel {
                span: loan.span,
                message: loan_label,
            },
            ErrorLabel {
                span,
                message: conflict.access_label(),
            },
        ];
        if let Some((span, message, _)) = later.filter(|_| !whole_loop) {
            labels.push(ErrorLabel { span, message });
        }
        let kind = AnalysisErrorKind::BorrowConflict { conflict };
        self.push(location, kind, labels);
        true
    }

    /// Whether `access` conflicts with `loan`.
    fn conflicts(&self, loan_id: LoanId, access: &Access, holds: &Holds) -> bool {
        let loan = &self.cx.loans.loans[loan_id];
        if loan.param
            || access.kind == AccessKind::Activate(loan_id)
            || !overlaps(&loan.place, &access.place, access.depth)
        {
            return false;
        }
        access.kind.is_write() || (loan.kind == LoanKind::Mut && !self.is_reserved(loan_id, holds))
    }

    /// Whether `loan` is a two-phase loan not activated yet: only its
    /// temporary carries it.
    fn is_reserved(&self, loan_id: LoanId, holds: &Holds) -> bool {
        let loan = &self.cx.loans.loans[loan_id];
        let Some(temp) = loan.two_phase else {
            return false;
        };
        let elsewhere = holds
            .locals
            .iter_enumerated()
            .any(|(local, set)| local != temp && set.contains(&loan_id))
            || holds.callers.values().any(|set| set.contains(&loan_id));
        !elsewhere
    }

    /// Reports the loans of `local` still live where its storage ends.
    fn check_storage_end(&self, location: Location, local: Local, holds: &Holds, live: &LoanSet) {
        let ending = LoanPlace::local(local);
        let next = self.next_locations(location);
        for loan_id in live.clone() {
            let loan = &self.cx.loans.loans[loan_id];
            if loan.param
                || self.reported.borrow().contains(&loan_id)
                || !overlaps(&loan.place, &ending, Depth::Shallow)
            {
                continue;
            }
            let later = self.later_use(loan_id, next.clone());
            self.report_storage(location, loan_id, local, holds, later);
        }
    }

    /// Reports the loans of locals that a `return` lets escape: storage of
    /// every local ends with the function.
    fn check_return(&self, location: Location, holds: &Holds) {
        let escaping = self.cx.live_loans(holds, &[RETURN_PLACE]);
        let returned = self.cx.close(holds, holds.locals[RETURN_PLACE].clone());
        let span = self.span(location);
        for loan_id in escaping {
            let loan = &self.cx.loans.loans[loan_id];
            if loan.param || self.reported.borrow().contains(&loan_id) || !loan.place.is_direct() {
                continue;
            }
            let local = loan.place.local;
            let later = returned
                .contains(&loan_id)
                .then_some(LaterUse::Returned(span));
            self.report_storage(location, loan_id, local, holds, later);
        }
    }

    /// Reports that `local`'s storage ends at `location` while `loan_id`
    /// is live, its next use being `later`.
    fn report_storage(
        &self,
        location: Location,
        loan_id: LoanId,
        local: Local,
        holds: &Holds,
        later: Option<LaterUse>,
    ) {
        self.reported.borrow_mut().insert(loan_id);
        let loan = &self.cx.loans.loans[loan_id];
        let origin = self.origin(local);
        let borrowed = ErrorLabel {
            span: loan.span,
            message: format!("{} is borrowed here", self.namer.describe(&loan.place)),
        };
        // A local that ends with its block is reported where the
        // reference is taken; one that ends with the function where it does.
        let mut site = location;
        let (kind, labels) = match later {
            Some(LaterUse::Returned(span)) => (
                AnalysisErrorKind::EscapingReference { origin },
                vec![
                    borrowed,
                    ErrorLabel {
                        span,
                        message: "and returned here".to_owned(),
                    },
                ],
            ),
            Some(LaterUse::At(span, _)) if !self.stored_in_caller(loan_id, holds) => {
                site = loan.location;
                (
                    AnalysisErrorKind::BorrowedStorageEnds {
                        name: self.namer.local_name(local),
                    },
                    vec![
                        borrowed,
                        ErrorLabel {
                            span: self.span(location),
                            message: format!(
                                "`{}` ends with this block",
                                self.namer.local_name(local)
                            ),
                        },
                        ErrorLabel {
                            span,
                            message: "but the reference is used again here".to_owned(),
                        },
                    ],
                )
            }
            _ => {
                let param = self
                    .caller_param(loan_id, holds)
                    .map_or_else(|| "?".to_owned(), |param| self.namer.local_name(param));
                // Reported where the reference is taken: the store may be
                // anywhere after it, the end of the function is not useful.
                let kind = AnalysisErrorKind::StoredReference { origin, param };
                self.push(loan.location, kind, vec![borrowed]);
                return;
            }
        };
        self.push(site, kind, labels);
    }

    /// Whether `loan_id` is stored where the caller sees it.
    fn stored_in_caller(&self, loan_id: LoanId, holds: &Holds) -> bool {
        self.caller_param(loan_id, holds).is_some()
    }

    /// The parameter through which the caller's memory holding `loan_id`
    /// is reached, if any.
    fn caller_param(&self, loan_id: LoanId, holds: &Holds) -> Option<Local> {
        holds.callers.iter().find_map(|(param, stored)| {
            self.cx
                .close(holds, stored.clone())
                .contains(&loan_id)
                .then_some(*param)
        })
    }

    /// Reports a store, through a parameter, of a reference into what that
    /// same parameter refers to.
    fn check_self_store(&self, location: Location, place: &Place, rvalue: &Rvalue, holds: &Holds) {
        let Source::Through { last, .. } = self.cx.source(holds, place) else {
            return;
        };
        let value = self.cx.rvalue(holds, rvalue, location);
        for memory in self.cx.targets(&last) {
            let Memory::Caller(param) = memory else {
                continue;
            };
            let into_itself = value.iter().any(|id| {
                let loan = &self.cx.loans.loans[*id];
                !loan.param && loan.place.local == param && !loan.place.is_direct()
            });
            if into_itself {
                let kind = AnalysisErrorKind::SelfReference {
                    param: self.namer.local_name(param),
                };
                self.push(location, kind, Vec::new());
                return;
            }
        }
    }

    /// The first use, on some path from `start`, of a value carrying
    /// `loan_id`.
    fn later_use(&self, loan_id: LoanId, start: Vec<Location>) -> Option<LaterUse> {
        let body = self.body();
        // Each location with whether the path to it went back to an
        // earlier block, around a loop.
        let mut pending: VecDeque<(Location, bool)> = start
            .into_iter()
            .map(|location| (location, false))
            .collect();
        let mut seen = BTreeSet::new();
        while let Some((location, looped)) = pending.pop_front() {
            if !seen.insert(location) {
                continue;
            }
            let Some(holds) = &self.holds[location.block] else {
                continue;
            };
            let holds = holds.before(location);
            let mut uses = UsedLocals::default();
            let data = &body.basic_blocks()[location.block];
            match data.statements.get(location.statement_index) {
                Some(statement) => uses.visit_statement(statement, location),
                None => uses.visit_terminator(&data.terminator, location),
            }
            let carries = uses.locals.iter().any(|local| {
                self.cx
                    .close(holds, holds.locals[*local].clone())
                    .contains(&loan_id)
            });
            if carries {
                let span = self.span(location);
                let returned = data.statements.get(location.statement_index).is_none()
                    && matches!(data.terminator.kind, TerminatorKind::Return);
                return Some(if returned {
                    LaterUse::Returned(span)
                } else {
                    LaterUse::At(span, looped)
                });
            }
            pending.extend(self.next_locations(location).into_iter().map(|next| {
                let back = next.statement_index == 0 && next.block <= location.block;
                (next, looped || back)
            }));
        }
        None
    }

    /// The locations control may reach right after `location`.
    fn next_locations(&self, location: Location) -> Vec<Location> {
        let data = &self.body().basic_blocks()[location.block];
        if location.statement_index < data.statements.len() {
            return vec![Location {
                block: location.block,
                statement_index: location.statement_index + 1,
            }];
        }
        executable_successors(&data.terminator.kind)
            .into_iter()
            .map(|block| Location {
                block,
                statement_index: 0,
            })
            .collect()
    }

    fn origin(&self, local: Local) -> RefOrigin {
        match self.body().local_kind(local) {
            LocalKind::Argument => RefOrigin::Param {
                name: self.namer.local_name(local),
            },
            LocalKind::UserVariable => RefOrigin::Local {
                name: self.namer.local_name(local),
            },
            LocalKind::ReturnPlace | LocalKind::Temporary => RefOrigin::Temporary,
        }
    }

    fn span(&self, location: Location) -> Span {
        self.body()
            .source_info(location)
            .map_or(self.body().span(), |info| info.span)
    }

    fn push(&self, location: Location, kind: AnalysisErrorKind, labels: Vec<ErrorLabel>) {
        let body = self.body();
        let error = AnalysisError::new(
            self.program,
            body.def_id(),
            ErrorSite::Location(location),
            kind,
        )
        .with_labels(labels);
        self.errors.borrow_mut().push(error);
    }
}

/// Marks `accesses` as those of operand `index`.
fn mark_operand(accesses: &mut [Access], index: u32) {
    for access in accesses {
        access.operand = Some(index);
    }
}

/// The reads of the index locals of `place`.
fn index_reads(place: &Place, out: &mut Vec<Access>) {
    for elem in &place.projection {
        if let ProjectionElem::Index(index) = elem {
            out.push(Access::new(LoanPlace::local(*index), AccessKind::Read));
        }
    }
}

/// The locals a statement or terminator uses the value of.
#[derive(Default)]
struct UsedLocals {
    locals: BTreeSet<Local>,
}

impl Visitor for UsedLocals {
    fn visit_local(&mut self, local: &Local, context: PlaceContext, _location: Location) {
        match context {
            PlaceContext::NonMutatingUse(_)
            | PlaceContext::MutatingUse(
                MutatingUseContext::Projection
                | MutatingUseContext::MutBorrow
                | MutatingUseContext::AddressOf(_),
            ) => {
                self.locals.insert(*local);
            }
            PlaceContext::MutatingUse(MutatingUseContext::Store | MutatingUseContext::Call)
            | PlaceContext::NonUse(_) => {}
        }
    }
}
