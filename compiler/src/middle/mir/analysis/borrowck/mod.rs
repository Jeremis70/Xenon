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
//! The `&mut` a call takes of its receiver or of an argument, written
//! `@place` or a `&mut` local passed on, is two-phase: reserved, allowing
//! reads, until the call activates it.
//!
//! A call is understood through its callee's [`FnSummary`]. Raw pointers
//! are not tracked: creating one is an access at that moment, nothing more.
//!
//! # Invariants
//!
//! Reviewers: every acceptance below rests on these. A change that breaks
//! one is unsound even if the tests pass.
//!
//! - **Paths.** A path ([`places::Path`]) is a list of fields and array
//!   elements from a local, or from what a reference points to, never
//!   through a reference: a path stops at a reference, and what lies behind
//!   it is covered by that reference's loans as a whole.
//!
//! - **Carriers.** The holds state maps each local to entries `(p, s)`: the
//!   part of the local at path `p` *may* carry the loans `s`. A loan is in
//!   the value of a part if it is in some entry whose path overlaps that
//!   part. Sound means: if the value at a part can hold a reference made
//!   by a loan, or derived from one, that loan is in an overlapping entry.
//!   Assigning a part known exactly (fields and constant indices) replaces
//!   the entries at and below it, after splitting an entry around it into
//!   the struct's or tuple's fields, which is equivalent. Assigning a whole
//!   local replaces all of them. Assigning a part at a runtime index only
//!   adds. Nothing else removes a loan from an entry except `kill_through`:
//!   a loan taken *through* a reference held at a part that is reassigned
//!   names a place that no longer exists, and every value made from it
//!   also carries the loans of what that reference pointed to, which stay.
//!   Assigning a part removes loans from that part's entries only: a copy
//!   made before (`q = v.r`, `w = v`) keeps its own.
//!
//! - **Joins are unions.** At every merge of control flow (an `if`, a loop's
//!   back edge, a `break` or `continue`), each entry is the union of the
//!   incoming ones. A loan leaves a part only if every incoming path
//!   removed it.
//!
//! - **Live loans.** The liveness state maps each local to the parts that a
//!   later statement may read on some path ([`live`]). A read of `v.q`, or
//!   of anything reached through the reference at `v.q`, reads `v.q`; a
//!   read, copy or address of `v` reads all of it. A loan is *live* at a
//!   point if a live part carries it, if the caller's memory holds it, or,
//!   to a fixed point, if it is stored in a part of a local that a live
//!   loan borrows (a loan of `x.p` reaches only the parts of `x`
//!   overlapping `p`). Sound because a loan in a part that is never read
//!   again can never be used: a reference to the part would carry a loan
//!   of it, which is live and reaches it, and raw pointers are not
//!   tracked anywhere.
//!
//! - **Overlap is by memory.** Two places overlap unless
//!   [`places::disjoint`] proves two of their steps reach different
//!   storage: distinct fields, or distinct constant indices. A runtime
//!   index overlaps every index. Every overlap decision (conflicts, reads
//!   of entries, liveness) goes through it.
//!
//! - **Narrowed loans.** A narrowed loan ([`loans`]) is its base loan with
//!   a longer place: the same reference, known to point into a part. A
//!   loan is narrowed only where that part is certain: a parameter loan to
//!   the place a reference is made at through that parameter (or an alias
//!   only ever holding it) or loaded from; at a call, a loan whose place is
//!   exactly what the argument refers to, to the part the callee's summary
//!   says its result points into. Any other loan the argument carries,
//!   like those of references followed to reach it, stays whole. A
//!   narrowed place covers everything below it, behind references too.
//!
//! - **Deep loans.** A loan says exactly where a reference points only if
//!   the reference was made by it. A reference made through others
//!   (`@ps.v`) carries their loans as *deep twins* ([`loans`]), and so do
//!   the references a call returns or stores: a deep loan points
//!   somewhere at or below its place, or behind the references stored
//!   there. A store through one adds at the root of every such part (behind
//!   `&mut` references only: nothing writes through a `&T`), and a load
//!   reads all of them, so no path is ever made up below a loan that does
//!   not point exactly at its place. The one exact chain loan is a
//!   parameter's, narrowed to the exact path of a place behind that
//!   parameter alone.
//!
//! - **Behind a `&`.** A reference made behind a `&` (`@(*(*p).src)[i]`)
//!   carries the loans of that `&` only, not those of the references
//!   followed to reach it, and its own loan conflicts with nothing. Sound
//!   because a `&` can be copied out and followed on its own: nothing done
//!   to the places leading to it changes or ends what it refers to, which
//!   its own loans protect. Behind a `&mut` the whole way counts.
//!
//! - **Held views.** A copy of a shared view stored in a reference
//!   parameter's target carries the parameter's *held* loan for that path
//!   ([`loans`]), and a summary passes it on as [`summary::Origin::Held`]:
//!   the caller replaces it by what the view carries there at the call,
//!   and what the callee may have stored there. That is exact for a shared
//!   view in a field (a `&`, `[]T` or `str`) that leads to no `&mut`. A
//!   copy of any other reference, one behind another reference, or in an
//!   array, carries the parameter loan itself, and an argument not known to
//!   point at one place gives the result its own loans too.
//!
//! - **Result summaries.** [`summary::Returned`] records every reference a
//!   result may hold, joined over every `return` of the body and every
//!   round of the least fixed point: a loan of a parameter's target at the
//!   path it was made or loaded at. Every way a reference into the target
//!   is made reaches `_0` through the holds state with that path: an
//!   address taken (`@b.items`, no read needed), a copy or alias of the
//!   parameter, a local holding it, a nested call (through that callee's
//!   summary), a struct field of the result, any path through branches and
//!   loops, recursion. Uncertain ones are whole: a path through another
//!   reference ends at it, a by-value parameter is whole, a function
//!   without a body returns into all of each argument.
//!
//! - **`&mut` arguments are exclusive.** At a call, the access handing a
//!   reference argument over is narrowed to the parts the callee's summary
//!   says it touches ([`access::Access::parts`]); a part it never touches
//!   is not accessed. Through a `&mut`, every part it touches is taken
//!   exclusively, read or written, when the call starts: a live `&T` or
//!   `&mut` overlapping it is an error, so a `&mut` is always the only way
//!   to reach what it refers to while it is used, and code may rely on
//!   that (a lock skipped by `get_mut`, `noalias`). Only a `&T` argument is
//!   narrowed to reads. A two-phase `&mut` is still only read while it is
//!   reserved.
//!
//! - **Old mode.** [`BorrowMode::Whole`] makes every path empty: one entry
//!   per local, writing a part only adds, assigning a part reads the whole
//!   local. That is the check as it was before per-field loans; it accepts
//!   a subset of what [`BorrowMode::Places`] accepts, which the tests
//!   check on every case, probe and doc example.
//!
//! Why each newly accepted program is sound: with the invariants above, a
//! loan the precise check considers dead is one that no later read can
//! reach (no live part carries it, no live loan's memory holds it), and a
//! loan it drops on assignment is one no part holds any more. The old
//! check differs only in counting more parts as carrying or live, so its
//! live loans are a superset, and its errors too. A result narrowed to
//! `b.count` conflicts with every access the callee's result could see: the
//! summary covers every reference the callee may return into `b`, and the
//! narrowed loan covers everything below `b.count`.
//!
//! # Module map
//!
//! - `places`: places with folded indices, conflict rules, source names.
//! - `loans`: the loans of a body.
//! - `holds`: the forward analysis of what each part of each value may carry.
//! - `live`: which parts of which locals may still be read.
//! - `access`: what each statement and terminator does to places.
//! - `summary`: what a call may do with the references it is given.

mod access;
mod holds;
mod live;
mod loans;
mod places;
mod summary;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::middle::ids::DefId;
use crate::middle::mir::body::{Body, Local, LocalKind, Location, RETURN_PLACE};
use crate::middle::mir::program::MirProgram;
use crate::middle::mir::syntax::{Operand, Place, Rvalue, StatementKind, TerminatorKind};
use crate::middle::mir::verify::ErrorSite;
use crate::middle::mir::visit::Visitor;
use crate::middle::target::TargetSpec;
use crate::source::Span;
use crate::types::Type;

use super::dataflow::{Results, iterate_to_fixpoint};
use super::flow::{AnalysisError, AnalysisErrorKind, ErrorLabel, executable_successors};
use access::{Access, AccessKind, accesses};
use holds::{Cx, Holds, HoldsAnalysis, LoanSet, Memory, Source};
use live::{LivePaths, PlaceLiveness, PlaceUses};
use loans::{LoanId, LoanKind, Loans, TwoPhase};
use places::{Depth, Elem, LoanPlace, Namer, constant_indices, overlaps};
use summary::Use;

pub(super) use summary::{FnSummary, summaries};

/// How precisely the borrow check tells parts of a value apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorrowMode {
    /// Loans are carried, live, and returned per path: a field of a view,
    /// the part of an argument a result points into.
    #[default]
    Places,
    /// Each local carries its loans as one set, and a result keeps whole
    /// every argument it may point into: the check before per-field loans,
    /// kept to compare with (`-Z borrowck=whole`). It accepts a subset of
    /// what [`BorrowMode::Places`] accepts.
    Whole,
}

/// Reports every borrow error of `body`.
pub(super) fn check_body(
    program: &MirProgram,
    body: &Body,
    summaries: &BTreeMap<DefId, FnSummary>,
    target: &TargetSpec,
    mode: BorrowMode,
) -> Vec<AnalysisError> {
    let structs = program.structs();
    // Constant indices are told apart here, not in summaries: a summary
    // keeps `[_]`.
    let precise = constant_indices(body, structs, target);
    let body = precise.as_ref().unwrap_or(body);
    let loans = Loans::collect(body, structs, summaries, mode);
    let cx = Cx {
        body,
        structs,
        loans: &loans,
        summaries,
        mode,
    };
    let holds = iterate_to_fixpoint(body, HoldsAnalysis { cx: &cx });
    let liveness = iterate_to_fixpoint(
        body,
        PlaceLiveness {
            body,
            structs,
            mode,
        },
    );
    let checker = Checker {
        program,
        cx: &cx,
        namer: Namer::new(body, structs),
        holds,
        live: liveness,
        errors: RefCell::new(Vec::new()),
        outlived: RefCell::new(Vec::new()),
        reported: RefCell::new(BTreeSet::new()),
        reserve_conflicts: RefCell::new(BTreeSet::new()),
    };
    checker.check();
    let reported = checker.reported.into_inner();
    let mut errors = checker.errors.into_inner();
    // A conflict that needs a loan to outlive its storage is the mistake
    // reported where that storage ends.
    errors.extend(
        checker
            .outlived
            .into_inner()
            .into_iter()
            .filter(|(root, _)| !reported.contains(root))
            .map(|(_, error)| error),
    );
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

impl AccessKind {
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

/// The state at a point: what each value carries, and the live parts.
type At<'s> = (&'s Holds, &'s LivePaths);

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
    /// The states at block boundaries only: a block is walked again with
    /// one state at a time when its points are needed, so memory grows
    /// with blocks, not with statements.
    holds: Results<HoldsAnalysis<'a, 'cx>>,
    live: Results<PlaceLiveness<'a>>,
    errors: RefCell<Vec<AnalysisError>>,
    /// Conflicts with a loan that only reaches the access past the end of
    /// what it borrows, around a loop, by the loan it narrows.
    outlived: RefCell<Vec<(LoanId, AnalysisError)>>,
    /// Loans whose storage error is reported already, by the loan they
    /// narrow: a narrowed loan is the same borrow.
    reported: RefCell<BTreeSet<LoanId>>,
    /// Loans a reservation was reported to conflict with.
    reserve_conflicts: RefCell<BTreeSet<LoanId>>,
}

impl Checker<'_, '_> {
    fn body(&self) -> &Body {
        self.cx.body
    }

    fn check(&self) {
        let body = self.body();
        self.check_mut_behind_shared();
        for (block, data) in body.basic_blocks().iter_enumerated() {
            let (Some(entry), Some(live)) = (
                self.holds.boundary(block),
                self.live.states_in_block(body, block),
            ) else {
                continue;
            };
            let count = data.statements.len();
            let mut holds = entry.clone();
            for index in 0..=count {
                let location = Location {
                    block,
                    statement_index: index,
                };
                let mut after = holds.clone();
                self.holds.apply_at(body, &mut after, location);
                let live_after = live.before.get(index + 1).unwrap_or(&live.after_terminator);
                self.check_location(
                    location,
                    (&holds, &live.before[index]),
                    (&after, live_after),
                );
                holds = after;
            }
        }
    }

    /// Checks the statement or terminator at `location`, given the states
    /// before and after it.
    fn check_location(
        &self,
        location: Location,
        (holds, live): (&Holds, &LivePaths),
        (holds_after, live_after): (&Holds, &LivePaths),
    ) {
        let body = self.body();
        let data = &body.basic_blocks()[location.block];
        let accesses = accesses(self.cx, location);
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
            if self.check_access(location, access, (holds, live), &during, true) {
                found = true;
                break;
            }
            created.extend(access.creates);
        }
        if !found {
            let live_loans = self.cx.live_loans(holds_after, live_after);
            for access in &accesses.after {
                if self.check_access(
                    location,
                    access,
                    (holds_after, live_after),
                    &live_loans,
                    false,
                ) {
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
            None => match &data.terminator.kind {
                TerminatorKind::Return => self.check_return(location, holds),
                TerminatorKind::Call { func, args, .. } => {
                    self.check_call_self_store(location, *func, args, holds);
                }
                _ => {}
            },
        }
    }

    /// Reports `access` if it conflicts with a loan of `live`; returns
    /// whether it did.
    fn check_access(
        &self,
        location: Location,
        access: &Access,
        at: At<'_>,
        live: &LoanSet,
        during: bool,
    ) -> bool {
        let mut conflicts = live
            .iter()
            .copied()
            .filter(|loan| self.conflicts(location, *loan, access, at))
            .peekable();
        let Some(&first) = conflicts.peek() else {
            return false;
        };
        let within = conflicts.find(|loan| !self.outlives_storage(*loan, location));
        let loan_id = within.unwrap_or(first);
        // A reservation that conflicts is reported, not its activation too.
        match access.kind {
            AccessKind::Reserve => {
                self.reserve_conflicts.borrow_mut().insert(loan_id);
            }
            AccessKind::Activate(_) if self.reserve_conflicts.borrow().contains(&loan_id) => {
                return true;
            }
            _ => {}
        }
        let loan = &self.cx.loans.loans[loan_id];
        let reserved = self.is_reserved(loan_id, at);
        // Two arguments of one call are activated together.
        let passed = matches!(access.kind, AccessKind::Activate(_))
            && self.passed_to(location, loan_id, at.0);
        let exclusive = loan.kind == LoanKind::Mut && (!reserved || passed);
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
        let loan_label = if passed {
            // An argument of the call activating another.
            format!(
                "{} is also passed{} here",
                conflict.borrowed,
                if loan.kind == LoanKind::Mut {
                    " exclusively (`&mut`)"
                } else {
                    ""
                }
            )
        } else if reserved {
            format!(
                "{} is reserved here for {}",
                conflict.borrowed,
                self.activated_by(loan_id)
            )
        } else {
            format!(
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
            )
        };
        let span = self.span(location);
        let mut access_label = conflict.access_label();
        // A call that uses part of its argument says which.
        if let Some(narrow) = &access.narrow
            && let Some((part, _, Some(used))) =
                self.conflicting_part(location, loan_id, access, at)
        {
            access_label = format!(
                "{access_label}: `{}` {} {}",
                self.program.fn_name(narrow.callee),
                match used {
                    Use::Write => "writes",
                    Use::Read => "reads",
                },
                self.namer.describe(&part),
            );
        }
        let mut labels = vec![ErrorLabel {
            span: loan.span,
            message: loan_label,
        }];
        // Of two arguments, the one activated is named too.
        if let AccessKind::Activate(activated) = access.kind
            && passed
            && self.cx.loans.loans[activated].span != loan.span
        {
            let activated = &self.cx.loans.loans[activated];
            labels.insert(
                0,
                ErrorLabel {
                    span: activated.span,
                    message: format!(
                        "{} is passed exclusively (`&mut`) here",
                        self.namer.describe(&activated.place)
                    ),
                },
            );
        }
        labels.push(ErrorLabel {
            span,
            message: access_label,
        });
        if let Some((later, message, _)) =
            later.filter(|(later, _, _)| !whole_loop && *later != span)
        {
            labels.push(ErrorLabel {
                span: later,
                message,
            });
        }
        let kind = AnalysisErrorKind::BorrowConflict { conflict };
        let error = self.error(location, kind, labels);
        if within.is_some() {
            self.errors.borrow_mut().push(error);
        } else {
            let root = self.cx.loans.root(loan_id);
            self.outlived.borrow_mut().push((root, error));
        }
        true
    }

    /// Whether `loan_id` borrows a local's own storage and reaches
    /// `location` only past the end of that storage: on the next iteration
    /// of the loop the local is in.
    fn outlives_storage(&self, loan_id: LoanId, location: Location) -> bool {
        let loan = &self.cx.loans.loans[self.cx.loans.root(loan_id)];
        if loan.param || !loan.place.is_direct() || loan.location == location {
            return false;
        }
        let ends = |at: Location| {
            self.body().basic_blocks()[at.block]
                .statements
                .get(at.statement_index)
                .is_some_and(
                    |statement| matches!(statement.kind, StatementKind::StorageDead(local) if local == loan.place.local),
                )
        };
        let mut pending = self.next_locations(loan.location);
        let mut seen = BTreeSet::new();
        while let Some(at) = pending.pop() {
            if at == location {
                return false;
            }
            if !ends(at) && seen.insert(at) {
                pending.extend(self.next_locations(at));
            }
        }
        true
    }

    /// Whether `access` conflicts with `loan`.
    fn conflicts(&self, location: Location, loan_id: LoanId, access: &Access, at: At<'_>) -> bool {
        self.conflicting_part(location, loan_id, access, at)
            .is_some()
    }

    /// The first part of `access` that conflicts with `loan`, see
    /// [`Access::parts`].
    fn conflicting_part(
        &self,
        location: Location,
        loan_id: LoanId,
        access: &Access,
        at: At<'_>,
    ) -> Option<(LoanPlace, bool, Option<Use>)> {
        let loan = &self.cx.loans.loans[loan_id];
        if loan.never_conflicts() || access.kind == AccessKind::Activate(loan_id) {
            return None;
        }
        let exclusive = loan.kind == LoanKind::Mut && !self.is_reserved(loan_id, at);
        let part = access.parts().into_iter().find(|(place, write, _)| {
            overlaps(&loan.place, place, access.depth) && (*write || exclusive)
        });
        if part.is_some() {
            return part;
        }
        // Two arguments of one call must not overlap if one is `&mut`,
        // whatever the callee does with them.
        let AccessKind::Activate(activated) = access.kind else {
            return None;
        };
        let activated = &self.cx.loans.loans[activated].place;
        (overlaps(&loan.place, activated, Depth::Deep) && self.passed_to(location, loan_id, at.0))
            .then(|| (activated.clone(), true, None))
    }

    /// Whether `loan_id` is passed to the call at `location`, by one of
    /// its arguments.
    fn passed_to(&self, location: Location, loan_id: LoanId, holds: &Holds) -> bool {
        let data = &self.body().basic_blocks()[location.block];
        if location.statement_index != data.statements.len() {
            return false;
        }
        let TerminatorKind::Call { args, .. } = &data.terminator.kind else {
            return false;
        };
        self.cx
            .call_args(holds, args, location)
            .iter()
            .any(|value| value.contains(&loan_id))
    }

    /// What activates the two-phase loan `loan_id`: a call, by its callee,
    /// or an assignment.
    fn activated_by(&self, loan_id: LoanId) -> String {
        let at = self
            .cx
            .loans
            .activations
            .iter()
            .find(|(_, loans)| loans.contains(&loan_id))
            .map(|(location, _)| *location);
        let call = at.and_then(|location| {
            let data = &self.body().basic_blocks()[location.block];
            match &data.terminator.kind {
                TerminatorKind::Call { func, .. }
                    if location.statement_index == data.statements.len() =>
                {
                    Some(*func)
                }
                _ => None,
            }
        });
        match call {
            Some(func) => format!(
                "`{}`, which borrows it exclusively (`&mut`)",
                self.program.fn_name(func)
            ),
            None => "an assignment through it".to_owned(),
        }
    }

    /// Whether `loan` is a two-phase loan not activated yet: of the live
    /// locals, only its temporary carries it, if it has one. A local
    /// carries what the references it holds lead to as well: `w`, a `&mut`
    /// a call returned, may only be used through `@w` from then on.
    fn is_reserved(&self, loan_id: LoanId, (holds, live): At<'_>) -> bool {
        let loan = &self.cx.loans.loans[loan_id];
        let temp = match loan.two_phase {
            None => return false,
            Some(TwoPhase::Temp(temp)) => Some(temp),
            Some(TwoPhase::Arg(_)) => None,
        };
        if holds.callers.values().any(|set| set.contains(&loan_id)) {
            return false;
        }
        let mut elsewhere = LoanSet::new();
        for (local, path) in live.iter().filter(|(local, _)| Some(*local) != temp) {
            elsewhere.extend(self.cx.read(holds, local, path));
        }
        !elsewhere.contains(&loan_id) && !self.cx.close(holds, elsewhere).contains(&loan_id)
    }

    /// Reports the loans of `local` still live where its storage ends.
    fn check_storage_end(&self, location: Location, local: Local, holds: &Holds, live: &LoanSet) {
        let ending = LoanPlace::local(local);
        let next = self.next_locations(location);
        for loan_id in live.clone() {
            let loan = &self.cx.loans.loans[loan_id];
            if loan.param
                || self
                    .reported
                    .borrow()
                    .contains(&self.cx.loans.root(loan_id))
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
        let escaping = self.cx.live_loans(holds, &LivePaths::whole(RETURN_PLACE));
        let returned = self.cx.close(holds, holds.all(RETURN_PLACE));
        let span = self.span(location);
        for loan_id in escaping {
            let loan = &self.cx.loans.loans[loan_id];
            if loan.param
                || self
                    .reported
                    .borrow()
                    .contains(&self.cx.loans.root(loan_id))
                || !loan.place.is_direct()
            {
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
        self.reported
            .borrow_mut()
            .insert(self.cx.loans.root(loan_id));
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
                let temporary = self.body().local_decls()[local].debug_name.is_none();
                (
                    if temporary {
                        AnalysisErrorKind::BorrowedTemporaryEnds
                    } else {
                        AnalysisErrorKind::BorrowedStorageEnds {
                            name: self.namer.local_name(local),
                        }
                    },
                    vec![
                        borrowed,
                        ErrorLabel {
                            span: self.span(location),
                            message: if temporary {
                                "the temporary value ends here".to_owned()
                            } else {
                                format!("`{}` ends with this block", self.namer.local_name(local))
                            },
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
        for (memory, _) in self.cx.memories(holds, &last, true) {
            let Memory::Caller(param, _) = memory else {
                continue;
            };
            let into_itself = value.iter().any(|id| {
                let loan = &self.cx.loans.loans[*id];
                !loan.never_conflicts() && loan.place.local == param && !loan.place.is_direct()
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

    /// Reports the `&mut` loans taken through a `&`, such as the reborrow
    /// copying a `&mut` out of a struct behind a `&` makes.
    fn check_mut_behind_shared(&self) {
        let mut reported = BTreeSet::new();
        for loan in self.cx.loans.loans.iter() {
            if loan.kind != LoanKind::Mut || loan.param {
                continue;
            }
            let Some(shared) = self.shared_deref(&loan.place) else {
                continue;
            };
            if !reported.insert(loan.location) {
                continue;
            }
            // A prefix of a folded place, folded too; only named.
            let prefix = |len: usize| LoanPlace {
                local: loan.place.local,
                elems: loan.place.elems[..len].to_vec(),
            };
            let held = loan.place.elems.len().saturating_sub(1);
            // A `&` the compiler made, like the one a `for` loop reads its
            // array through, has no name.
            let reference = if shared == 0
                && self.body().local_decls()[loan.place.local]
                    .debug_name
                    .is_none()
            {
                "a `&`, which is read-only".to_owned()
            } else {
                format!(
                    "{}, which is read-only (`&`)",
                    self.namer.describe(&prefix(shared))
                )
            };
            let kind = AnalysisErrorKind::MutBehindShared {
                place: self.namer.describe(&prefix(held)),
                reference,
            };
            let label = ErrorLabel {
                span: loan.span,
                message: "copied here".to_owned(),
            };
            self.push(loan.location, kind, vec![label]);
        }
    }

    /// The length of the prefix of `place` that is a `&` it goes through,
    /// if any.
    fn shared_deref(&self, place: &LoanPlace) -> Option<usize> {
        let structs = self.cx.structs;
        let mut ty = self.body().local_decls()[place.local].ty.clone();
        for (index, elem) in place.elems.iter().enumerate() {
            ty = match (elem, ty) {
                (Elem::Deref, Type::Reference(_, mutability)) if !mutability.is_mut() => {
                    return Some(index);
                }
                (Elem::Deref, Type::Reference(inner, _)) => *inner,
                (Elem::Field(field), ty) => structs.field_tys(&ty)?.get(*field as usize)?.clone(),
                (elem, ty) if elem.is_index() || elem.is_range() => {
                    places::path_ty(&ty, &[*elem], structs)?
                }
                _ => return None,
            };
        }
        None
    }

    /// Reports a call that may store, through a parameter's reference, a
    /// reference into that same parameter's target, as its summary says.
    fn check_call_self_store(
        &self,
        location: Location,
        func: DefId,
        args: &[Operand],
        holds: &Holds,
    ) {
        let Some(summary) = self.cx.summaries.get(&func) else {
            return;
        };
        let values = self.cx.call_args(holds, args, location);
        for (into, sources) in summary.stores_into.iter().enumerate() {
            let Some(into) = values.get(into) else {
                continue;
            };
            // The callee may store anywhere its argument reaches.
            for (memory, _) in self.cx.memories(holds, &self.cx.deep_set(into), true) {
                let Memory::Caller(param, _) = memory else {
                    continue;
                };
                let into_itself = self
                    .cx
                    .carried_all(holds, &values, args, sources)
                    .iter()
                    .any(|id| {
                        let loan = &self.cx.loans.loans[*id];
                        !loan.never_conflicts()
                            && loan.place.local == param
                            && !loan.place.is_direct()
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
    }

    /// The first use, on some path from `start`, of a value carrying
    /// `loan_id`.
    fn later_use(&self, loan_id: LoanId, start: Vec<Location>) -> Option<LaterUse> {
        let body = self.body();
        // Each location with whether the path to it went back to an
        // earlier block, around a loop. A block is walked from its entry
        // state, one state at a time.
        let mut pending: VecDeque<(Location, bool)> = start
            .into_iter()
            .map(|location| (location, false))
            .collect();
        let mut seen = BTreeSet::new();
        while let Some((first, looped)) = pending.pop_front() {
            let Some(entry) = self.holds.boundary(first.block) else {
                continue;
            };
            let data = &body.basic_blocks()[first.block];
            let mut holds = entry.clone();
            for statement_index in 0..=data.statements.len() {
                let location = Location {
                    block: first.block,
                    statement_index,
                };
                if statement_index < first.statement_index {
                    self.holds.apply_at(body, &mut holds, location);
                    continue;
                }
                // The rest of the block is walked already.
                if !seen.insert(location) {
                    break;
                }
                if let Some(found) = self.use_of(loan_id, location, &holds, looped) {
                    return Some(found);
                }
                if statement_index == data.statements.len() {
                    pending.extend(self.next_locations(location).into_iter().map(|next| {
                        let back = next.block <= location.block;
                        (next, looped || back)
                    }));
                } else {
                    self.holds.apply_at(body, &mut holds, location);
                }
            }
        }
        None
    }

    /// The use of a value carrying `loan_id` at `location`, if any, given
    /// the state before it.
    fn use_of(
        &self,
        loan_id: LoanId,
        location: Location,
        holds: &Holds,
        looped: bool,
    ) -> Option<LaterUse> {
        let data = &self.body().basic_blocks()[location.block];
        let mut uses = PlaceUses::new(self.cx.mode);
        match data.statements.get(location.statement_index) {
            Some(statement) => uses.visit_statement(statement, location),
            None => uses.visit_terminator(&data.terminator, location),
        }
        let carries = uses.uses.iter().any(|(local, path)| {
            self.cx
                .close(holds, self.cx.read(holds, *local, path))
                .contains(&loan_id)
        });
        if !carries {
            return None;
        }
        let span = self.span(location);
        let returned = data.statements.get(location.statement_index).is_none()
            && matches!(data.terminator.kind, TerminatorKind::Return);
        Some(if returned {
            LaterUse::Returned(span)
        } else {
            LaterUse::At(span, looped)
        })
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
        let error = self.error(location, kind, labels);
        self.errors.borrow_mut().push(error);
    }

    fn error(
        &self,
        location: Location,
        kind: AnalysisErrorKind,
        labels: Vec<ErrorLabel>,
    ) -> AnalysisError {
        AnalysisError::new(
            self.program,
            self.body().def_id(),
            ErrorSite::Location(location),
            kind,
        )
        .with_labels(labels)
    }
}
