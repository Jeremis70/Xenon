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
//!
//! A loan may also be *narrowed* to a part of its place, a path below it:
//!
//! - at a call whose summary says the result points into part of what an
//!   argument refers to (`return @self.count;`), each loan of the argument
//!   that borrows exactly what it refers to is narrowed to that part, and
//!   the result carries the narrowed loan instead;
//! - a reference loaded from the caller's memory through a reference
//!   parameter (`return b.r;`) carries the parameter loan narrowed to the
//!   part it was loaded from, so the summary records that path.
//!
//! Every loan also has a *deep twin*: the same borrow, for a reference
//! known only to point somewhere at or below the loan's place, or behind
//! the references stored there. A reference made through other references
//! carries the deep twins of their loans: `@ps.v` points into what `ps`
//! does, at a path the loans of `ps` do not say. So do the references a
//! call returns or stores, which the callee may have made from anything
//! its arguments reach. A store through a deep loan goes to the root of its
//! place, and to what the references there point to; a load reads all of
//! that.
//!
//! A *held* loan is a parameter loan too. The parameter loan narrowed to
//! `src` says "points into `(*p).src`, or behind it"; the held loan of
//! `src` says "is a copy of the shared view stored at `(*p).src`", or was
//! made through one. A value carrying it depends on what that view refers
//! to and not on `p`: a call gives the result the loans the view holds in
//! the caller. Only a shared view in a field, leading to no `&mut`, has one
//! ([`reference_leaves`]); a copy of any other reference stored there
//! carries the deep twin of the narrowed parameter loan.
//!
//! A loan of a place *behind a `&`* (`@(*(*p).src)[1 until 3]`) borrows
//! nothing of the way there: a `&` can be copied out and used on its own,
//! so nothing done to the places leading to it invalidates the reference.
//! What it depends on are the loans of that `&`, which it carries. Such a
//! loan never conflicts.
//!
//! Narrowed loans are made here, ahead of the analysis: for every call,
//! every argument, and every part the callee's result may point into; and
//! for every parameter loan and every path below a reference in the body.
//! A narrowed loan is the same borrow as its base, made by the same
//! expression: only its place is smaller.

use std::collections::{BTreeMap, BTreeSet};

use crate::index::{Idx, IndexVec, newtype_index};
use crate::middle::ids::DefId;
use crate::middle::mir::body::{Body, Local, LocalKind, Location, START_BLOCK};
use crate::middle::mir::syntax::{
    CastKind, IndirectionKind, Operand, Place, ProjectionElem, Rvalue, StatementKind,
    TerminatorKind,
};
use crate::middle::mir::typing::place_ty;
use crate::middle::mir::visit::{MutatingUseContext, NonMutatingUseContext, PlaceContext, Visitor};
use crate::source::Span;
use crate::types::{Mutability, StructTable, Type};

use super::BorrowMode;
use super::places::{Elem, LoanPlace, Path, mut_reference_paths, path_ty, reference_leaves};
use super::summary::{self, FnSummary};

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
    /// For a narrowed loan, the loan it narrows.
    pub narrows: Option<LoanId>,
    /// Whether this is the deep twin of the loan it narrows, see the
    /// module documentation.
    pub deep: bool,
    /// Whether this is the held loan of a parameter, see the module
    /// documentation: its place is what the view stored there refers to.
    pub held: bool,
    /// Whether the place is reached through a `&`, see the module
    /// documentation: the loan conflicts with nothing.
    pub behind_shared: bool,
}

impl Loan {
    /// Whether the loan stands for what the caller lent, or borrows
    /// nothing on its own: no access conflicts with it.
    pub fn never_conflicts(&self) -> bool {
        self.param || self.behind_shared
    }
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
    /// The narrowed loans, by the loan they narrow and the path below its
    /// place.
    narrowed: BTreeMap<(LoanId, Path), LoanId>,
    /// The narrowed loans, by the loan they come from and their place.
    by_place: BTreeMap<(LoanId, LoanPlace), LoanId>,
    /// The deep twin of each loan.
    deep: BTreeMap<LoanId, LoanId>,
    /// The locals assigned exactly once, and then `@place`: the place.
    addresses: BTreeMap<Local, LoanPlace>,
    /// The locals that only hold a reference into the target of a
    /// reference parameter, see [`summary::aliases`].
    pub aliases: BTreeMap<Local, summary::Into>,
    /// The references in what each reference parameter refers to, by path,
    /// with the held loan of those that have one.
    views: BTreeMap<Local, Vec<(Path, Option<LoanId>)>>,
}

impl Loans {
    /// Collects the loans of `body`, with the narrowed loans its calls
    /// need, as `summaries` describe the callees.
    pub fn collect(
        body: &Body,
        structs: &StructTable,
        summaries: &BTreeMap<DefId, FnSummary>,
        mode: BorrowMode,
    ) -> Self {
        let mut loans = Loans {
            loans: IndexVec::new(),
            sites: BTreeMap::new(),
            params: BTreeMap::new(),
            activations: BTreeMap::new(),
            arg_temps: arg_temps(body),
            narrowed: BTreeMap::new(),
            by_place: BTreeMap::new(),
            deep: BTreeMap::new(),
            addresses: addresses(body),
            aliases: summary::aliases(body, |local| {
                (body.local_kind(local) == LocalKind::Argument
                    && matches!(body.local_decls()[local].ty, Type::Reference(..)))
                .then(|| local.index() - 1)
            }),
            views: BTreeMap::new(),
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
                    narrows: None,
                    deep: false,
                    held: false,
                    behind_shared: false,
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
                        narrows: None,
                        deep: false,
                        held: false,
                        behind_shared: false,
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
        if mode == BorrowMode::Places {
            for loan in loans.loans.iter_mut() {
                loan.behind_shared = !loan.param
                    && loan.kind == LoanKind::Shared
                    && is_behind_shared(&loan.place, body, structs);
            }
            loans.hold_views(body, structs);
            loans.narrow_params(body, structs);
            loans.narrow_results(body, summaries);
        }
        for id in loans.loans.indices() {
            let twin = Loan {
                narrows: Some(id),
                deep: true,
                ..loans.loans[id].clone()
            };
            let twin = loans.loans.push(twin);
            loans.deep.insert(id, twin);
        }
        loans
    }

    /// Makes the held loan of each shared view in what a reference
    /// parameter refers to.
    fn hold_views(&mut self, body: &Body, structs: &StructTable) {
        let params: Vec<(Local, LoanId)> = self.params.iter().map(|(l, id)| (*l, *id)).collect();
        for (param, base) in params {
            let Type::Reference(pointee, _) = &body.local_decls()[param].ty else {
                continue;
            };
            let Some(leaves) = reference_leaves(pointee, structs) else {
                continue;
            };
            let views = leaves
                .into_iter()
                .map(|leaf| {
                    let held = leaf.shared_view.then(|| {
                        let base = &self.loans[base];
                        let loan = Loan {
                            place: base.place.join(&leaf.path).join(&[Elem::Deref]),
                            held: true,
                            ..base.clone()
                        };
                        self.loans.push(loan)
                    });
                    (leaf.path, held)
                })
                .collect();
            self.views.insert(param, views);
        }
    }

    /// The references in the part at `path` of what `param` refers to, each
    /// with its path below that part and its held loan, if it is a shared
    /// view; empty if the part is not one the references are known in.
    pub fn views_under(
        &self,
        param: Local,
        path: &[Elem],
    ) -> impl Iterator<Item = (&[Elem], Option<LoanId>)> {
        self.views
            .get(&param)
            .into_iter()
            .flatten()
            .filter_map(move |(leaf, held)| Some((leaf.strip_prefix(path)?, *held)))
    }

    /// The held loan of the view at `path` in what `param` refers to.
    pub fn held(&self, param: Local, path: &[Elem]) -> Option<LoanId> {
        let views = self.views.get(&param)?;
        views.iter().find(|(leaf, _)| leaf == path)?.1
    }

    /// Narrows each parameter loan to every path below a reference in the
    /// body: what a load from the caller's memory may read.
    fn narrow_params(&mut self, body: &Body, structs: &StructTable) {
        let mut paths = BTreeSet::new();
        for data in body.basic_blocks().iter() {
            for statement in &data.statements {
                if let Some((place, rvalue)) = statement.kind.assignment() {
                    collect_paths(place, &mut paths);
                    match &*rvalue {
                        Rvalue::AddressOf(_, _, place) => collect_paths(place, &mut paths),
                        rvalue => {
                            for (operand, _) in rvalue_operands(rvalue) {
                                if let Some(place) = operand.place() {
                                    collect_paths(place, &mut paths);
                                }
                            }
                        }
                    }
                }
            }
            if let TerminatorKind::Call { args, .. } = &data.terminator.kind {
                for place in args.iter().filter_map(Operand::place) {
                    collect_paths(place, &mut paths);
                }
            }
        }
        let params: Vec<(Local, LoanId)> = self.params.iter().map(|(l, id)| (*l, *id)).collect();
        for (local, param) in params {
            // A reference parameter's loan is only narrowed to paths its
            // target's type has; a parameter passed by value has no one
            // target type, so it keeps them all.
            let pointee = match &body.local_decls()[local].ty {
                Type::Reference(inner, _) => Some((**inner).clone()),
                _ => None,
            };
            for path in &paths {
                let fits = pointee
                    .as_ref()
                    .is_none_or(|ty| path_ty(ty, path, structs).is_some());
                if fits {
                    self.narrow(param, path);
                }
            }
        }
    }

    /// Narrows, at each call, the loans of each argument that borrow
    /// exactly what it refers to, to each part of it the callee's result
    /// may point into; to a fixed point, as a narrowed loan may borrow
    /// exactly what another argument refers to.
    fn narrow_results(&mut self, body: &Body, summaries: &BTreeMap<DefId, FnSummary>) {
        let mut wanted: Vec<(LoanPlace, Path)> = Vec::new();
        for data in body.basic_blocks().iter() {
            let TerminatorKind::Call { func, args, .. } = &data.terminator.kind else {
                continue;
            };
            let Some(summary) = summaries.get(func) else {
                continue;
            };
            for returned in &summary.returns_from {
                let Some(arg) = args.get(returned.from.param) else {
                    continue;
                };
                if returned.from.path().is_empty() {
                    continue;
                }
                for pointee in self.pointees(arg) {
                    wanted.push((pointee, returned.from.path().clone()));
                }
            }
        }
        loop {
            let mut added = false;
            for (pointee, target) in &wanted {
                let bases: Vec<LoanId> = self
                    .loans
                    .iter_enumerated()
                    .filter(|(_, loan)| loan.place == *pointee)
                    .map(|(id, _)| id)
                    .collect();
                for base in bases {
                    added |= self.narrow(base, target).1;
                }
            }
            if !added {
                return;
            }
        }
    }

    /// The loan `base` narrowed to `path` below its place, made if it does
    /// not exist yet; and whether it was made.
    fn narrow(&mut self, base: LoanId, path: &[Elem]) -> (LoanId, bool) {
        if path.is_empty() {
            return (base, false);
        }
        if let Some(id) = self.narrowed.get(&(base, path.to_vec())) {
            return (*id, false);
        }
        let loan = &self.loans[base];
        let place = loan.place.join(path);
        // One loan per root and place, however it is reached: narrowing
        // `.inner` twice and `.inner.inner` once give the same loan, so
        // nested narrowings do not multiply.
        let canonical = (self.root(base), place.clone());
        if let Some(id) = self.by_place.get(&canonical).copied() {
            self.narrowed.insert((base, path.to_vec()), id);
            return (id, false);
        }
        let narrowed = Loan {
            place,
            two_phase: None,
            narrows: Some(base),
            ..loan.clone()
        };
        let id = self.loans.push(narrowed);
        self.narrowed.insert((base, path.to_vec()), id);
        self.by_place.insert(canonical, id);
        (id, true)
    }

    /// The loan `base` narrowed to `path` below its place, if it was made;
    /// `base` itself for the empty path.
    ///
    /// Looked up by path: every path given here and to `narrow` is folded
    /// (a summary's target, a path made by `HoldsAnalysis::key`, or a
    /// prefix of one), and folding names one element one way, so the same
    /// part always finds the same loan.
    pub fn narrowed(&self, base: LoanId, path: &[Elem]) -> Option<LoanId> {
        if path.is_empty() {
            return Some(base);
        }
        self.narrowed.get(&(base, path.to_vec())).copied()
    }

    /// The loan `base` narrowed to the longest prefix of `path` it was
    /// narrowed to: what covers that part, and maybe more.
    pub fn narrowest(&self, base: LoanId, path: &[Elem]) -> LoanId {
        (0..=path.len())
            .rev()
            .find_map(|len| self.narrowed(base, &path[..len]))
            .unwrap_or(base)
    }

    /// The deep twin of loan `id`: `id` itself if it is one.
    pub fn deep(&self, id: LoanId) -> LoanId {
        self.deep.get(&id).copied().unwrap_or(id)
    }

    /// The loan a narrowed loan comes from, through every narrowing; the
    /// loan itself for any other.
    pub fn root(&self, mut id: LoanId) -> LoanId {
        while let Some(base) = self.loans[id].narrows {
            id = base;
        }
        id
    }

    /// The places a call argument refers to: a loan the argument carries
    /// borrows exactly what the callee is given only if its place is one
    /// of them. That is `*arg`, and, for a local assigned once with
    /// `@place`, that place too.
    pub fn pointees(&self, arg: &Operand) -> Vec<LoanPlace> {
        let Operand::Copy(place) = arg else {
            return Vec::new();
        };
        let mut pointees = vec![LoanPlace::of(place).join(&[Elem::Deref])];
        if let Some(address) = place
            .as_local()
            .and_then(|local| self.addresses.get(&local))
        {
            pointees.push(address.clone());
        }
        pointees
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
                narrows: None,
                deep: false,
                held: false,
                behind_shared: false,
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

/// Whether `place` is reached through a `&`.
fn is_behind_shared(place: &LoanPlace, body: &Body, structs: &StructTable) -> bool {
    let mut ty = body.local_decls()[place.local].ty.clone();
    for elem in &place.elems {
        ty = match (elem, ty) {
            (Elem::Deref, Type::Reference(_, mutability)) if !mutability.is_mut() => return true,
            (Elem::Deref, Type::Reference(inner, _)) => *inner,
            // Behind a raw pointer nothing is tracked.
            (Elem::Deref, _) => return false,
            (elem, ty) => match path_ty(&ty, &[*elem], structs) {
                Some(ty) => ty,
                None => return false,
            },
        };
    }
    false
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

        fn visit_rvalue(&mut self, rvalue: &Rvalue, location: Location) {
            // The length of a view, read to check an index, reads none of
            // what it refers to.
            if let Rvalue::Cast(CastKind::SliceLength, Operand::Copy(view), _) = rvalue
                && view.local == self.temp
                && view.projection.is_empty()
            {
                return;
            }
            self.super_rvalue(rvalue, location);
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

/// Adds to `paths` each path of `place` below a reference: the parts of
/// what references point to that it reaches.
fn collect_paths(place: &Place, paths: &mut BTreeSet<Path>) {
    let elems = LoanPlace::of(place).elems;
    for segment in elems.split(|elem| *elem == Elem::Deref).skip(1) {
        if !segment.is_empty() {
            paths.insert(segment.to_vec());
        }
    }
}

/// The locals assigned exactly once, by `@place` making a reference, or by
/// copying a reference `r`, with the place they refer to: `place`, `*r`. A call's destination counts as an assignment, and so does a
/// write to a part of the local.
fn addresses(body: &Body) -> BTreeMap<Local, LoanPlace> {
    let mut assigned: BTreeMap<Local, Option<LoanPlace>> = BTreeMap::new();
    let mut assign = |local: Local, place: Option<LoanPlace>| {
        assigned
            .entry(local)
            .and_modify(|seen| *seen = None)
            .or_insert(place);
    };
    for data in body.basic_blocks().iter() {
        for statement in &data.statements {
            let Some((destination, rvalue)) = statement.kind.assignment() else {
                continue;
            };
            let Some(local) = destination.as_local() else {
                // A write to a part is an assignment too.
                if destination.projection.first() != Some(&ProjectionElem::Deref) {
                    assign(destination.local, None);
                }
                continue;
            };
            let place = match &*rvalue {
                Rvalue::AddressOf(IndirectionKind::Reference, _, place) => {
                    Some(LoanPlace::of(place))
                }
                // A copy of a reference, maybe made shared, refers to what
                // the reference refers to.
                Rvalue::Use(Operand::Copy(source))
                | Rvalue::Cast(CastKind::PtrToPtr, Operand::Copy(source), _)
                    if source.projection.is_empty()
                        && matches!(body.local_decls()[source.local].ty, Type::Reference(..)) =>
                {
                    Some(LoanPlace::of(source).join(&[Elem::Deref]))
                }
                _ => None,
            };
            assign(local, place);
        }
        if let TerminatorKind::Call { destination, .. } = &data.terminator.kind
            && destination.projection.first() != Some(&ProjectionElem::Deref)
        {
            assign(destination.local, None);
        }
    }
    // A parameter refers to the caller's memory until it is assigned.
    assigned
        .into_iter()
        .filter(|(local, _)| body.local_kind(*local) != LocalKind::Argument)
        .filter_map(|(local, place)| Some((local, place?)))
        .collect()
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
        Rvalue::AddressOf(..) | Rvalue::Unfilled(_) => Vec::new(),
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
    match (&*ty, cast) {
        // Only a reference keeps what a copy of a reference refers to.
        (_, Some(target)) if !matches!(target, Type::Reference(..)) => Vec::new(),
        (Type::Reference(_, from), Some(Type::Reference(_, to)))
            if from.is_mut() && !to.is_mut() =>
        {
            vec![(Vec::new(), LoanKind::Shared)]
        }
        _ => mut_reference_paths(&ty, structs)
            .into_iter()
            .map(|path| (path, LoanKind::Mut))
            .collect(),
    }
}
