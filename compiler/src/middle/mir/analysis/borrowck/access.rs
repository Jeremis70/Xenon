//! What each statement and terminator does to places.
//!
//! An [`Access`] reads, writes or borrows a place. At a call, the access
//! that hands a reference argument to the callee is narrowed to the parts
//! of its target the callee's summary says it uses: the reservation and
//! activation of a two-phase argument, the borrow of an `@place` made to
//! be an argument, or the read of a `&T` passed on.

use crate::middle::ids::DefId;
use crate::middle::mir::body::{Local, Location, RETURN_PLACE};
use crate::middle::mir::syntax::{
    CastKind, IndirectionKind, Operand, Place, ProjectionElem, Rvalue, StatementKind,
    TerminatorKind,
};
use crate::types::Type;

use super::holds::Cx;
use super::loans::{LoanId, LoanKind, TwoPhase, reborrow_plan, rvalue_operands};
use super::places::{Depth, Elem, LoanPlace};
use super::summary::Use;

/// What an access does, for the conflict rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccessKind {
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
    pub fn is_write(self) -> bool {
        matches!(
            self,
            AccessKind::Write | AccessKind::Borrow(LoanKind::Mut) | AccessKind::Activate(_)
        )
    }
}

/// The parts of a reference argument's target a callee uses.
#[derive(Debug, Clone)]
pub(super) struct Narrow {
    /// The callee.
    pub callee: DefId,
    /// Each part, by its path below the reference, and how it is used.
    pub parts: Vec<(Vec<Elem>, Use)>,
}

/// One access of a place by a statement or terminator.
#[derive(Debug, Clone)]
pub(super) struct Access {
    pub place: LoanPlace,
    pub kind: AccessKind,
    pub depth: Depth,
    /// The loan the access creates, live for the rest of the statement or
    /// terminator: two arguments of one call conflict with each other.
    pub creates: Option<LoanId>,
    /// The operand the access belongs to, if any: the loans an operand
    /// creates are live for the operands after it, not for itself.
    pub operand: Option<u32>,
    /// For a `&mut` handed to a callee, the parts of `place` it uses: the
    /// access touches those only.
    pub narrow: Option<Narrow>,
}

impl Access {
    pub fn new(place: LoanPlace, kind: AccessKind) -> Self {
        Self {
            place,
            kind,
            depth: Depth::Deep,
            creates: None,
            operand: None,
            narrow: None,
        }
    }

    /// The places the access touches, each with whether it needs them
    /// exclusively now and, for a call, how the callee uses it. A `&mut`
    /// handed to a callee is exclusive over every part the callee touches,
    /// read or written: code may rely on a `&mut` being the only way to
    /// reach its target even if it only reads. Only the parts it never
    /// touches are left out, and a `&T` handed over only reads.
    pub fn parts(&self) -> Vec<(LoanPlace, bool, Option<Use>)> {
        let write = self.kind.is_write();
        match &self.narrow {
            None => vec![(self.place.clone(), write, None)],
            Some(narrow) => narrow
                .parts
                .iter()
                .map(|(path, used)| (self.place.join(path), write, Some(*used)))
                .collect(),
        }
    }
}

/// The accesses of one statement or terminator: those that happen while
/// its operands are evaluated, and the write of its result.
#[derive(Default)]
pub(super) struct Accesses {
    pub before: Vec<Access>,
    pub after: Vec<Access>,
}

/// The accesses of the statement or terminator at `location`.
pub(super) fn accesses(cx: &Cx, location: Location) -> Accesses {
    let data = &cx.body.basic_blocks()[location.block];
    let mut accesses = Accesses::default();
    match data.statements.get(location.statement_index) {
        Some(statement) => match &statement.kind {
            StatementKind::Assign(_) | StatementKind::CopyElements(_) => {
                let (place, rvalue) = statement.kind.assignment().expect("a store");
                let rvalue = &*rvalue;
                rvalue_accesses(cx, rvalue, place, location, &mut accesses.before);
                index_reads(place, &mut accesses.before);
                // A copy of elements writes while it reads: the loans its
                // source is reached through are live during the write, so
                // a view of the destination ending at the copy conflicts.
                if let StatementKind::CopyElements(_) = &statement.kind {
                    accesses.before.push(Access {
                        depth: Depth::Shallow,
                        ..Access::new(LoanPlace::of(place), AccessKind::Write)
                    });
                }
                // A write through a two-phase temporary activates it once
                // the value is read.
                activations(cx, location, &mut accesses.after);
                accesses.after.push(Access {
                    depth: Depth::Shallow,
                    ..Access::new(LoanPlace::of(place), AccessKind::Write)
                });
            }
            StatementKind::StorageDead(_) | StatementKind::StorageLive(_) | StatementKind::Nop => {}
        },
        None => match &data.terminator.kind {
            TerminatorKind::Call {
                func,
                args,
                destination,
                ..
            } => {
                for (index, arg) in args.iter().enumerate() {
                    let narrow = narrow(cx, *func, index);
                    let operand = (location, index as u32);
                    operand_accesses(cx, arg, None, operand, narrow, &mut accesses.before);
                }
                activations(cx, location, &mut accesses.before);
                index_reads(destination, &mut accesses.before);
                accesses.after.push(Access {
                    depth: Depth::Shallow,
                    ..Access::new(LoanPlace::of(destination), AccessKind::Write)
                });
            }
            TerminatorKind::SwitchInt { discr: operand, .. }
            | TerminatorKind::Assert { cond: operand, .. } => {
                operand_accesses(cx, operand, None, (location, 0), None, &mut accesses.before);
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

/// The activations of two-phase loans at `location`.
fn activations(cx: &Cx, location: Location, out: &mut Vec<Access>) {
    for id in cx.loans.activations.get(&location).into_iter().flatten() {
        let loan = &cx.loans.loans[*id];
        let narrow = match loan.two_phase {
            Some(TwoPhase::Temp(temp)) => call_narrow(cx, location, temp),
            Some(TwoPhase::Arg(index)) => {
                match &cx.body.basic_blocks()[location.block].terminator.kind {
                    TerminatorKind::Call { func, .. } => narrow(cx, *func, index as usize),
                    _ => None,
                }
            }
            None => None,
        };
        out.push(Access {
            narrow,
            ..Access::new(loan.place.clone(), AccessKind::Activate(*id))
        });
    }
}

/// The parts of the target of argument `index` that `func` uses, unless it
/// may use all of it.
fn narrow(cx: &Cx, func: DefId, index: usize) -> Option<Narrow> {
    let uses = cx.summaries.get(&func)?.uses.get(index)?;
    if uses.get(&Vec::new()) == Some(&Use::Write) {
        return None;
    }
    Some(Narrow {
        callee: func,
        parts: uses
            .iter()
            .map(|(path, used)| (path.clone(), *used))
            .collect(),
    })
}

/// The narrowing of the call at `call` for its argument `temp`.
fn call_narrow(cx: &Cx, call: Location, temp: Local) -> Option<Narrow> {
    let data = &cx.body.basic_blocks()[call.block];
    let TerminatorKind::Call { func, args, .. } = &data.terminator.kind else {
        return None;
    };
    if call.statement_index != data.statements.len() {
        return None;
    }
    let index = args.iter().position(|arg| {
        matches!(arg, Operand::Copy(place) if place.local == temp && place.projection.is_empty())
    })?;
    narrow(cx, *func, index)
}

/// The narrowing of the call `destination` is then passed to, if it is a
/// temporary only made to be an argument.
fn arg_narrow(cx: &Cx, destination: &Place) -> Option<Narrow> {
    let (call, index) = cx.loans.arg_temps.get(&destination.as_local()?)?;
    let data = &cx.body.basic_blocks()[call.block];
    let TerminatorKind::Call { func, .. } = &data.terminator.kind else {
        return None;
    };
    narrow(cx, *func, *index)
}

fn rvalue_accesses(
    cx: &Cx,
    rvalue: &Rvalue,
    destination: &Place,
    location: Location,
    out: &mut Vec<Access>,
) {
    match rvalue {
        // A slice's length is in the slice itself, not in its elements, and
        // an address in the pointer, not in what it points to.
        Rvalue::Cast(CastKind::SliceLength | CastKind::PtrToInt, Operand::Copy(place), _) => {
            index_reads(place, out);
            out.push(Access {
                depth: Depth::Shallow,
                operand: Some(0),
                ..Access::new(LoanPlace::of(place), AccessKind::Read)
            });
        }
        Rvalue::AddressOf(kind, mutability, place) => {
            index_reads(place, out);
            let two_phase = destination
                .as_local()
                .filter(|local| cx.body.local_decls()[*local].two_phase_borrow);
            let access = match (kind, mutability.is_mut()) {
                (IndirectionKind::Reference, true) if two_phase.is_some() => AccessKind::Reserve,
                (IndirectionKind::Reference, true) => AccessKind::Borrow(LoanKind::Mut),
                (IndirectionKind::Reference, false) => AccessKind::Borrow(LoanKind::Shared),
                // A raw pointer is a use at this moment only.
                (IndirectionKind::Pointer, true) => AccessKind::Write,
                (IndirectionKind::Pointer, false) => AccessKind::Read,
            };
            // An `@place` given as an argument uses only what the call
            // will use.
            let narrow = match kind {
                IndirectionKind::Reference => arg_narrow(cx, destination),
                IndirectionKind::Pointer => None,
            };
            out.push(Access {
                narrow,
                ..Access::new(LoanPlace::of(place), access)
            });
        }
        _ => {
            let narrow = arg_narrow(cx, destination);
            for (index, (operand, cast)) in rvalue_operands(rvalue).into_iter().enumerate() {
                let at = (location, index as u32);
                operand_accesses(cx, operand, cast, at, narrow.clone(), out);
            }
        }
    }
}

/// The accesses of reading `operand`, cast to `cast` if given, the operand
/// `index` of `location`. A reference handed to a callee whole, reborrowed
/// or a `&T`, is narrowed to `narrow`.
fn operand_accesses(
    cx: &Cx,
    operand: &Operand,
    cast: Option<&Type>,
    (location, index): (Location, u32),
    narrow: Option<Narrow>,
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
        && let Some(Type::Reference(..)) = cx.place_ty(place)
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
    let plan = reborrow_plan(cx.body, cx.structs, operand, cast);
    let mut reborrowed_whole = false;
    for ((path, _), loan) in plan.into_iter().zip(cx.loans.reborrows(location, index)) {
        let whole = path.is_empty();
        reborrowed_whole |= whole;
        let loan_data = &cx.loans.loans[loan];
        let kind = match (loan_data.two_phase, loan_data.kind) {
            (Some(_), _) => AccessKind::Reserve,
            (None, kind) => AccessKind::Borrow(kind),
        };
        out.push(Access {
            creates: Some(loan),
            narrow: narrow.clone().filter(|_| whole),
            ..Access::new(loan_data.place.clone(), kind)
        });
    }
    // A `&T` handed to a callee whole is read through as far as the
    // callee reads.
    let shared_whole = cast.is_none()
        && narrow.is_some()
        && matches!(cx.place_ty(place), Some(Type::Reference(_, mutability)) if !mutability.is_mut());
    if shared_whole {
        out.push(Access {
            narrow: narrow.clone(),
            ..Access::new(loan_place.join(&[Elem::Deref]), AccessKind::Read)
        });
    }
    // A reference reborrowed whole is itself only read: its target is
    // accessed by the reborrow, narrowed or not.
    let depth = if reborrowed_whole || shared_whole {
        Depth::Shallow
    } else {
        Depth::Deep
    };
    out.push(Access {
        depth,
        ..Access::new(loan_place, AccessKind::Read)
    });
    mark_operand(&mut out[start..], index);
}

/// Marks `accesses` as those of operand `index`.
fn mark_operand(accesses: &mut [Access], index: u32) {
    for access in accesses {
        access.operand = Some(index);
    }
}

/// The reads of the index locals of `place`.
fn index_reads(place: &Place, out: &mut Vec<Access>) {
    for index in place
        .projection
        .iter()
        .flat_map(ProjectionElem::index_locals)
    {
        out.push(Access::new(LoanPlace::local(index), AccessKind::Read));
    }
}
