//! The loans of a body: every place a reference is taken of.
//!
//! A loan is created by
//!
//! - `@place` into a `&T` or `&mut T`;
//! - copying a value that holds a `&mut`: the copy is a *reborrow* through
//!   the original, a new loan of what it refers to, never a move. Copying a
//!   `&T` creates nothing: shared loans are copied as they are;
//! - turning a `&mut T` into a `&T`: a shared reborrow.
//!
//! Each parameter carrying references also gets a *parameter loan*, which
//! stands for whatever the caller lent through it. Parameter loans never
//! conflict: they only say where a reference may point.

use std::collections::BTreeMap;

use crate::index::{IndexVec, newtype_index};
use crate::middle::mir::body::{Body, Local, Location, START_BLOCK};
use crate::middle::mir::syntax::{IndirectionKind, Operand, Rvalue, StatementKind, TerminatorKind};
use crate::middle::mir::typing::place_ty;
use crate::source::Span;
use crate::types::{StructTable, Type};

use super::places::{Elem, LoanPlace, mut_reference_paths};

newtype_index! {
    /// A loan of one body.
    pub(super) struct LoanId = "L{}";
}

/// What a loan allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoanKind {
    /// A `&T`: the place may be read, by anyone, but not written.
    Shared,
    /// A `&mut T`: the place is reached through the loan only.
    Mut,
}

/// One loan.
#[derive(Debug, Clone)]
pub(super) struct Loan {
    /// The borrowed place.
    pub place: LoanPlace,
    /// Shared or exclusive.
    pub kind: LoanKind,
    /// Where it is created.
    pub location: Location,
    /// The source of the expression that creates it.
    pub span: Span,
    /// For the `&mut` a method call takes of its receiver: the temporary
    /// holding it. The loan is only reserved, and allows reads of the
    /// place, until the call using that temporary activates it.
    pub two_phase: Option<Local>,
    /// Whether this is a parameter loan, see the module documentation.
    pub param: bool,
}

/// Where in a statement or terminator a loan is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct LoanSite {
    /// The statement or terminator.
    pub location: Location,
    /// The operand that creates it, by position, or [`RVALUE`] for an
    /// `@place`.
    pub operand: u32,
    /// Which of the `&mut` the operand's value holds, by position.
    pub path: u32,
}

/// The [`LoanSite::operand`] of the loan an `@place` creates.
pub(super) const RVALUE: u32 = u32::MAX;

/// Every loan of a body.
pub(super) struct Loans {
    pub loans: IndexVec<LoanId, Loan>,
    sites: BTreeMap<LoanSite, LoanId>,
    /// The parameter loan of each parameter carrying references.
    pub params: BTreeMap<Local, LoanId>,
    /// Two-phase loans, by the location of the call that activates them.
    pub activations: BTreeMap<Location, Vec<LoanId>>,
}

impl Loans {
    /// Collects the loans of `body`.
    pub fn collect(body: &Body, structs: &StructTable) -> Self {
        let mut loans = Loans {
            loans: IndexVec::new(),
            sites: BTreeMap::new(),
            params: BTreeMap::new(),
            activations: BTreeMap::new(),
        };
        for arg in body.args_iter() {
            if body.local_decls()[arg].ty.contains_reference(structs) {
                let id = loans.loans.push(Loan {
                    place: LoanPlace::local(arg).join(&[Elem::Deref]),
                    kind: LoanKind::Shared,
                    location: Location {
                        block: START_BLOCK,
                        statement_index: 0,
                    },
                    span: body.local_decls()[arg].source_info.span,
                    two_phase: None,
                    param: true,
                });
                loans.params.insert(arg, id);
            }
        }

        let mut two_phase_temps = BTreeMap::new();
        for (block, data) in body.basic_blocks().iter_enumerated() {
            for (statement_index, statement) in data.statements.iter().enumerate() {
                let location = Location {
                    block,
                    statement_index,
                };
                let StatementKind::Assign(assign) = &statement.kind else {
                    continue;
                };
                let (destination, rvalue) = &**assign;
                let span = statement.source_info.span;
                if let Rvalue::AddressOf(IndirectionKind::Reference, mutability, place) = rvalue {
                    let two_phase = destination
                        .as_local()
                        .filter(|local| body.local_decls()[*local].two_phase_borrow);
                    let kind = if mutability.is_mut() {
                        LoanKind::Mut
                    } else {
                        LoanKind::Shared
                    };
                    let id = loans.loans.push(Loan {
                        place: LoanPlace::of(place),
                        kind,
                        location,
                        span,
                        two_phase,
                        param: false,
                    });
                    let site = LoanSite {
                        location,
                        operand: RVALUE,
                        path: 0,
                    };
                    loans.sites.insert(site, id);
                    if let Some(temp) = two_phase {
                        two_phase_temps.insert(temp, id);
                    }
                }
                for (index, (operand, cast)) in rvalue_operands(rvalue).into_iter().enumerate() {
                    loans.add_reborrows(body, structs, location, index as u32, operand, cast, span);
                }
            }
            let location = data.terminator_location(block);
            if let TerminatorKind::Call { args, .. } = &data.terminator.kind {
                let span = data.terminator.source_info.span;
                for (index, arg) in args.iter().enumerate() {
                    loans.add_reborrows(body, structs, location, index as u32, arg, None, span);
                }
            }
        }

        // A two-phase loan is activated where its temporary is passed.
        for (block, data) in body.basic_blocks().iter_enumerated() {
            if let TerminatorKind::Call { args, .. } = &data.terminator.kind {
                for arg in args {
                    if let Some(local) = arg.place().and_then(|place| place.as_local())
                        && let Some(&id) = two_phase_temps.get(&local)
                    {
                        loans
                            .activations
                            .entry(data.terminator_location(block))
                            .or_default()
                            .push(id);
                    }
                }
            }
        }
        loans
    }

    /// The loan created at `site`, if any.
    pub fn at(&self, site: LoanSite) -> Option<LoanId> {
        self.sites.get(&site).copied()
    }

    /// The reborrows operand `operand` of `location` creates.
    pub fn reborrows(&self, location: Location, operand: u32) -> impl Iterator<Item = LoanId> + '_ {
        let start = LoanSite {
            location,
            operand,
            path: 0,
        };
        let end = LoanSite {
            location,
            operand,
            path: u32::MAX,
        };
        self.sites.range(start..=end).map(|(_, id)| *id)
    }

    /// Records the reborrows `operand` creates, see [`reborrow_plan`].
    #[allow(clippy::too_many_arguments)]
    fn add_reborrows(
        &mut self,
        body: &Body,
        structs: &StructTable,
        location: Location,
        operand_index: u32,
        operand: &Operand,
        cast: Option<&Type>,
        span: Span,
    ) {
        let Operand::Copy(place) = operand else {
            return;
        };
        for (path_index, (path, kind)) in reborrow_plan(body, structs, operand, cast)
            .into_iter()
            .enumerate()
        {
            let id = self.loans.push(Loan {
                place: LoanPlace::of(place).join(&path).join(&[Elem::Deref]),
                kind,
                location,
                span,
                two_phase: None,
                param: false,
            });
            let site = LoanSite {
                location,
                operand: operand_index,
                path: path_index as u32,
            };
            self.sites.insert(site, id);
        }
    }
}

/// The operands of an rvalue, each with the type it is cast to, if any.
pub(super) fn rvalue_operands(rvalue: &Rvalue) -> Vec<(&Operand, Option<&Type>)> {
    match rvalue {
        Rvalue::Use(operand) | Rvalue::UnaryOp(_, operand) | Rvalue::CastLoses(_, operand, _) => {
            vec![(operand, None)]
        }
        Rvalue::Cast(_, operand, ty) => vec![(operand, Some(ty))],
        Rvalue::BinaryOp(_, operands) | Rvalue::Overflows(_, operands) => {
            vec![(&operands.0, None), (&operands.1, None)]
        }
        Rvalue::Aggregate(_, operands) => operands.iter().map(|operand| (operand, None)).collect(),
        Rvalue::AddressOf(..) => Vec::new(),
    }
}

/// The reborrows copying `operand` creates, as paths to the references
/// reborrowed and the kind of each new loan. A `&mut` converted to a `&T`
/// is reborrowed shared; one converted to a raw pointer is not reborrowed.
pub(super) fn reborrow_plan(
    body: &Body,
    structs: &StructTable,
    operand: &Operand,
    cast: Option<&Type>,
) -> Vec<(Vec<Elem>, LoanKind)> {
    let Operand::Copy(place) = operand else {
        return Vec::new();
    };
    let Ok(ty) = place_ty(place, body, structs) else {
        return Vec::new();
    };
    match (ty, cast) {
        (_, Some(Type::Pointer(..))) => Vec::new(),
        (Type::Reference(_, from), Some(Type::Reference(_, to)))
            if from.is_mut() && !to.is_mut() =>
        {
            vec![(Vec::new(), LoanKind::Shared)]
        }
        _ => mut_reference_paths(ty, structs)
            .into_iter()
            .map(|path| (path, LoanKind::Mut))
            .collect(),
    }
}
