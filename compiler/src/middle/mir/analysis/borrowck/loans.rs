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

use std::collections::{BTreeMap, BTreeSet};

use crate::index::{IndexVec, newtype_index};
use crate::middle::mir::body::{Body, Local, Location, START_BLOCK};
use crate::middle::mir::syntax::{
    IndirectionKind, Operand, Place, ProjectionElem, Rvalue, StatementKind, TerminatorKind,
};
use crate::middle::mir::typing::place_ty;
use crate::middle::mir::visit::{MutatingUseContext, NonMutatingUseContext, PlaceContext, Visitor};
use crate::source::Span;
use crate::types::{Mutability, StructTable, Type};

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
    /// For a two-phase `&mut`, like the one a call takes of an argument:
    /// what holds it until the call. The loan is only reserved, and allows
    /// reads of the place, until it is activated.
    pub two_phase: Option<TwoPhase>,
    /// Whether this is a parameter loan, see the module documentation.
    pub param: bool,
}

/// What holds a two-phase loan while it is reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TwoPhase {
    /// A temporary, like the one holding the `@place` given as an
    /// argument, or as a method receiver. The call it is passed to, or the
    /// first assignment through it, activates the loan.
    Temp(Local),
    /// Nothing: the reborrow a call makes of a `&mut` local passed on as
    /// its argument at this position. The call activates it.
    Arg(u32),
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
    /// The compiler temporaries assigned once and then only passed to a
    /// call, like the `@place` given as an argument: the call, and the
    /// argument's position.
    pub arg_temps: BTreeMap<Local, (Location, usize)>,
}

impl Loans {
    /// Collects the loans of `body`.
    pub fn collect(body: &Body, structs: &StructTable) -> Self {
        let mut loans = Loans {
            loans: IndexVec::new(),
            sites: BTreeMap::new(),
            params: BTreeMap::new(),
            activations: BTreeMap::new(),
            arg_temps: arg_temps(body),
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
                    let temp = destination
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
                        two_phase: temp.map(TwoPhase::Temp),
                        param: false,
                    });
                    let site = LoanSite {
                        location,
                        operand: RVALUE,
                        path: 0,
                    };
                    loans.sites.insert(site, id);
                    if let Some(temp) = temp {
                        two_phase_temps.insert(temp, id);
                    }
                }
                // A temporary only used through, like the copy of a
                // reference indexing makes, borrows only the part it uses:
                // shared if it only reads it, two-phase if it writes it.
                let temp = match rvalue {
                    Rvalue::Use(_) => temp_use(body, structs, destination),
                    _ => None,
                };
                // The copy of a `&mut` argument made before a later
                // argument is evaluated is reserved until the call, like
                // the argument itself.
                let snapshot = match rvalue {
                    Rvalue::Use(_) => destination.as_local().filter(|local| {
                        loans.arg_temps.contains_key(local)
                            && matches!(
                                body.local_decls()[*local].ty,
                                Type::Reference(_, Mutability::Mut)
                            )
                    }),
                    _ => None,
                };
                for (index, (operand, cast)) in rvalue_operands(rvalue).into_iter().enumerate() {
                    let at = (location, index as u32, span);
                    let whole = temp
                        .as_ref()
                        .map(|(below, through)| Whole {
                            below: below.clone(),
                            kind: match through {
                                Through::Read => LoanKind::Shared,
                                Through::Written => LoanKind::Mut,
                            },
                            two_phase: destination
                                .as_local()
                                .filter(|_| *through == Through::Written)
                                .map(TwoPhase::Temp),
                        })
                        .or_else(|| {
                            snapshot.map(|temp| Whole {
                                below: Vec::new(),
                                kind: LoanKind::Mut,
                                two_phase: Some(TwoPhase::Temp(temp)),
                            })
                        });
                    for (id, two_phase) in
                        loans.add_reborrows(body, structs, at, operand, cast, whole)
                    {
                        if let Some(TwoPhase::Temp(temp)) = two_phase {
                            two_phase_temps.insert(temp, id);
                        }
                    }
                }
            }
            let location = data.terminator_location(block);
            if let TerminatorKind::Call { args, .. } = &data.terminator.kind {
                let span = data.terminator.source_info.span;
                for (index, arg) in args.iter().enumerate() {
                    let at = (location, index as u32, span);
                    // A `&mut` local passed on is reborrowed two-phase.
                    let passed_on = arg.place().and_then(Place::as_local).filter(|local| {
                        matches!(
                            body.local_decls()[*local].ty,
                            Type::Reference(_, Mutability::Mut)
                        )
                    });
                    let whole = passed_on.map(|_| Whole {
                        below: Vec::new(),
                        kind: LoanKind::Mut,
                        two_phase: Some(TwoPhase::Arg(index as u32)),
                    });
                    for (id, two_phase) in loans.add_reborrows(body, structs, at, arg, None, whole)
                    {
                        if two_phase.is_some() {
                            loans.activations.entry(location).or_default().push(id);
                        }
                    }
                }
            }
        }

        // A two-phase loan is activated where its temporary is passed, or
        // first written through: the writes of one assignment follow each
        // other.
        let mut activated = BTreeSet::new();
        for (block, data) in body.basic_blocks().iter_enumerated() {
            for (statement_index, statement) in data.statements.iter().enumerate() {
                if let StatementKind::Assign(assign) = &statement.kind
                    && assign.0.projection.first() == Some(&ProjectionElem::Deref)
                    && let Some(&id) = two_phase_temps.get(&assign.0.local)
                    && activated.insert(id)
                {
                    let location = Location {
                        block,
                        statement_index,
                    };
                    loans.activations.entry(location).or_default().push(id);
                }
            }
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

    /// Records the reborrows operand `operand_index` of `location`
    /// creates, see [`reborrow_plan`], and returns them with their
    /// two-phase temporaries. The reborrow of a whole reference follows
    /// `whole` if given.
    fn add_reborrows(
        &mut self,
        body: &Body,
        structs: &StructTable,
        (location, operand_index, span): (Location, u32, Span),
        operand: &Operand,
        cast: Option<&Type>,
        whole: Option<Whole>,
    ) -> Vec<(LoanId, Option<TwoPhase>)> {
        let Operand::Copy(place) = operand else {
            return Vec::new();
        };
        let mut created = Vec::new();
        for (path_index, (path, kind)) in reborrow_plan(body, structs, operand, cast)
            .into_iter()
            .enumerate()
        {
            let (below, kind, two_phase) = match &whole {
                Some(whole) if path.is_empty() && kind == LoanKind::Mut => {
                    (&whole.below[..], whole.kind, whole.two_phase)
                }
                _ => (&[][..], kind, None),
            };
            let id = self.loans.push(Loan {
                place: LoanPlace::of(place)
                    .join(&path)
                    .join(&[Elem::Deref])
                    .join(below),
                kind,
                location,
                span,
                two_phase,
                param: false,
            });
            let site = LoanSite {
                location,
                operand: operand_index,
                path: path_index as u32,
            };
            self.sites.insert(site, id);
            created.push((id, two_phase));
        }
        created
    }
}

/// How to reborrow a whole `&mut` copied into a compiler temporary.
struct Whole {
    /// The path below the reference the temporary is used under.
    below: Vec<Elem>,
    kind: LoanKind,
    two_phase: Option<TwoPhase>,
}

/// How a compiler temporary holding a `&mut` is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Through {
    /// Only read through.
    Read,
    /// Read through, and written through by assignments.
    Written,
}

/// How the compiler temporary `destination` is used, when it is a
/// reference assigned once and only used through, like the copy of a
/// reference indexing makes so the index cannot move it: the path all
/// uses go below, and whether they write.
fn temp_use(
    body: &Body,
    structs: &StructTable,
    destination: &Place,
) -> Option<(Vec<Elem>, Through)> {
    struct Uses<'a> {
        body: &'a Body,
        structs: &'a StructTable,
        temp: Local,
        assigned: usize,
        below: Option<Vec<Elem>>,
        written: bool,
        other: bool,
    }
    impl Visitor for Uses<'_> {
        fn visit_place(&mut self, place: &Place, context: PlaceContext, location: Location) {
            if place.local != self.temp {
                self.super_place(place, context, location);
                return;
            }
            let elems = LoanPlace::of(place).elems;
            match (elems.split_first(), context) {
                (None, PlaceContext::MutatingUse(MutatingUseContext::Store)) => self.assigned += 1,
                (None, _) => self.other = true,
                (Some((Elem::Deref, rest)), _) => {
                    match context {
                        PlaceContext::MutatingUse(MutatingUseContext::Store) => self.written = true,
                        // Copying a `&mut` out reborrows it.
                        PlaceContext::NonMutatingUse(NonMutatingUseContext::Copy) => {
                            self.other |= place_ty(place, self.body, self.structs)
                                .map_or(true, |ty| ty.contains_mut_reference(self.structs));
                        }
                        PlaceContext::NonMutatingUse(_) => {}
                        _ => self.other = true,
                    }
                    let path: Vec<Elem> = rest
                        .iter()
                        .take_while(|elem| **elem != Elem::Deref)
                        .copied()
                        .collect();
                    let common = match self.below.take() {
                        None => path,
                        Some(below) => below
                            .into_iter()
                            .zip(path)
                            .take_while(|(a, b)| a == b)
                            .map(|(a, _)| a)
                            .collect(),
                    };
                    self.below = Some(common);
                }
                (Some(_), _) => self.other = true,
            }
            self.super_place(place, context, location);
        }
    }
    let temp = destination.as_local()?;
    let decl = &body.local_decls()[temp];
    if decl.debug_name.is_some() || !matches!(decl.ty, Type::Reference(_, Mutability::Mut)) {
        return None;
    }
    let mut uses = Uses {
        body,
        structs,
        temp,
        assigned: 0,
        below: None,
        written: false,
        other: false,
    };
    uses.visit_body(body);
    if uses.assigned != 1 || uses.other {
        return None;
    }
    let through = if uses.written {
        Through::Written
    } else {
        Through::Read
    };
    Some((uses.below?, through))
}

/// The compiler temporaries assigned once, whole, and otherwise only
/// passed whole as an argument of one call: the call and the position.
fn arg_temps(body: &Body) -> BTreeMap<Local, (Location, usize)> {
    #[derive(Default)]
    struct Mentions {
        stores: BTreeMap<Local, usize>,
        others: BTreeMap<Local, usize>,
    }
    impl Visitor for Mentions {
        fn visit_local(&mut self, local: &Local, context: PlaceContext, _location: Location) {
            // A store to part of a local is a projection of it.
            let count = match context {
                PlaceContext::NonUse(_) => return,
                PlaceContext::MutatingUse(MutatingUseContext::Store) => &mut self.stores,
                _ => &mut self.others,
            };
            *count.entry(*local).or_default() += 1;
        }
    }
    let mut mentions = Mentions::default();
    mentions.visit_body(body);
    let mut temps = BTreeMap::new();
    for (block, data) in body.basic_blocks().iter_enumerated() {
        let TerminatorKind::Call { args, .. } = &data.terminator.kind else {
            continue;
        };
        for (index, arg) in args.iter().enumerate() {
            let Some(temp) = arg.place().and_then(Place::as_local) else {
                continue;
            };
            let once = |counts: &BTreeMap<Local, usize>| counts.get(&temp) == Some(&1);
            if body.local_decls()[temp].debug_name.is_none()
                && once(&mentions.stores)
                && once(&mentions.others)
            {
                temps.insert(temp, (data.terminator_location(block), index));
            }
        }
    }
    temps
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
