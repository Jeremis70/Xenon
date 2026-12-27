//! What a call may do with the references it is given.
//!
//! The borrow check is local to a function: at a call it only knows the
//! callee's [`FnSummary`]. A summary says which parameters a returned
//! reference may point into, which references a callee may store in the
//! target of each parameter, and which parts of each parameter's target it
//! reads or writes.
//!
//! A function without a body, or a public one (seen by another package),
//! gets the conservative summary of its signature. The summary of any other function is
//! inferred from its body ([`infer`]): starting from summaries that say
//! nothing, every body is analyzed again with the summaries found so far,
//! until none changes. Each round only adds to a summary, so this ends,
//! and since the last round agrees with every body, recursion included,
//! the summaries are sound.

use std::collections::{BTreeMap, BTreeSet};

use crate::middle::ids::DefId;
use crate::middle::mir::body::{Body, Local, Location, RETURN_PLACE};
use crate::middle::mir::program::{FnSig, MirProgram};
use crate::middle::mir::syntax::{
    IndirectionKind, Operand, ProjectionElem, Rvalue, StatementKind, TerminatorKind,
};
use crate::types::{StructTable, Type};

use super::super::dataflow::iterate_to_fixpoint;
use super::BorrowMode;
use super::access::accesses;
use super::holds::{Cx, HoldsAnalysis};
use super::loans::{LoanId, Loans};
use super::places::{Depth, Elem, LoanPlace, Path, may_receive_references};

/// How a function uses part of what a parameter refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Use {
    Read,
    Write,
}

/// The parts of a parameter's target a function uses: each by its path
/// below the reference, the empty path being the whole target.
pub(super) type Uses = BTreeMap<Vec<Elem>, Use>;

/// Where a reference a callee makes or passes on comes from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Origin {
    /// It may point into the part at this path of a reference parameter's
    /// target: everything below that path, behind references too. The
    /// empty path for the whole target, or for a parameter of another type,
    /// whose loans are all carried.
    Into(Path),
    /// It is a copy of a shared view stored in the part at this path of a
    /// reference parameter's target, or was made through one: it points
    /// where that view does, not into the target.
    Held(Path),
}

/// A reference a callee makes from, or finds in, one of its arguments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Carried {
    /// The parameter, by position.
    pub param: usize,
    pub origin: Origin,
}

impl Carried {
    /// The part of the parameter's target it comes from.
    pub fn path(&self) -> &Path {
        match &self.origin {
            Origin::Into(path) | Origin::Held(path) => path,
        }
    }

    /// Anything the parameter `param` leads to.
    fn whole(param: usize) -> Self {
        Self {
            param,
            origin: Origin::Into(Path::new()),
        }
    }
}

/// A reference a function's result may hold, and where it may point.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Returned {
    /// The part of the result that may hold it: the empty path for a
    /// returned reference, a field's path for a returned view.
    pub result: Path,
    /// What it is made from.
    pub from: Carried,
}

/// What a function may do with the references its arguments carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::middle::mir::analysis) struct FnSummary {
    /// The references a result may hold: it keeps the loans of those
    /// parameters live while it is used, narrowed to the part of each
    /// target it may point into.
    pub(super) returns_from: BTreeSet<Returned>,
    /// For each parameter, by position, the references the callee may store
    /// in what that parameter refers to.
    pub(super) stores_into: Vec<BTreeSet<Carried>>,
    /// For each parameter, by position, the parts of its target the callee
    /// may read or write: only read, for a `&T`. A call narrows a reference
    /// argument to them.
    pub(super) uses: Vec<Uses>,
}

impl FnSummary {
    /// The summary of a function that does nothing with its arguments.
    fn empty(params: usize) -> Self {
        Self {
            returns_from: BTreeSet::new(),
            stores_into: vec![BTreeSet::new(); params],
            uses: vec![Uses::new(); params],
        }
    }

    /// The summary that assumes the worst of a signature: the result may
    /// point into every argument that carries references, every `&mut`
    /// argument leading to a view may receive the references of every
    /// other argument, and the callee may write everything its arguments
    /// refer to.
    ///
    /// With `has_checked_body`, not of itself: the borrow check of the
    /// callee rejects storing into a parameter's target a reference that
    /// points into that same target. It may still move a view stored there to
    /// another part. A callee without a body may do both. The views of a
    /// parameter passed by value are in the argument itself, not behind
    /// it, so its own loans count for it too.
    pub fn conservative(sig: &FnSig, structs: &StructTable, has_checked_body: bool) -> Self {
        let views: BTreeSet<usize> = sig
            .inputs
            .iter()
            .enumerate()
            .filter(|(_, ty)| ty.contains_reference(structs))
            .map(|(index, _)| index)
            .collect();
        let returns_from = if sig.output.contains_reference(structs) {
            views
                .iter()
                .map(|param| Returned {
                    result: Path::new(),
                    from: Carried::whole(*param),
                })
                .collect()
        } else {
            BTreeSet::new()
        };
        let stores_into = sig
            .inputs
            .iter()
            .enumerate()
            .map(|(index, ty)| {
                let from_itself = if has_checked_body && matches!(ty, Type::Reference(..)) {
                    Origin::Held(Path::new())
                } else {
                    Origin::Into(Path::new())
                };
                if may_receive_references(ty, structs) {
                    views
                        .iter()
                        .map(|&other| Carried {
                            param: other,
                            origin: if other == index {
                                from_itself.clone()
                            } else {
                                Origin::Into(Path::new())
                            },
                        })
                        .collect()
                } else {
                    BTreeSet::new()
                }
            })
            .collect();
        Self {
            returns_from,
            stores_into,
            uses: vec![Uses::from([(Vec::new(), Use::Write)]); sig.inputs.len()],
        }
    }

    /// Adds `other` to this summary; returns whether it changed.
    fn join(&mut self, other: &Self) -> bool {
        let before = self.clone();
        self.returns_from.extend(other.returns_from.iter().cloned());
        for (into, from) in self.stores_into.iter_mut().zip(&other.stores_into) {
            into.extend(from.iter().cloned());
        }
        for (into, from) in self.uses.iter_mut().zip(&other.uses) {
            for (path, used) in from {
                let entry = into.entry(path.clone()).or_insert(*used);
                *entry = (*entry).max(*used);
            }
        }
        *self != before
    }
}

/// Whether a function's summary is part of its interface, so it must not
/// depend on its body: whether another package sees it. Within a package,
/// every body is compiled together, so `pub` alone does not count.
fn is_public(program: &MirProgram, def_id: DefId) -> bool {
    program
        .metadata(def_id)
        .is_some_and(|metadata| metadata.public)
}

/// The summary of every function of `program`.
pub(in crate::middle::mir::analysis) fn summaries(
    program: &MirProgram,
    mode: BorrowMode,
) -> BTreeMap<DefId, FnSummary> {
    let structs = program.structs();
    let inferred = |def_id: DefId| program.body(def_id).filter(|_| !is_public(program, def_id));
    let mut summaries: BTreeMap<DefId, FnSummary> = program
        .decls()
        .iter_enumerated()
        .map(|(def_id, decl)| {
            let summary = if inferred(def_id).is_some() {
                FnSummary::empty(decl.sig.inputs.len())
            } else {
                let has_body = program.body(def_id).is_some();
                FnSummary::conservative(&decl.sig, structs, has_body)
            };
            (def_id, summary)
        })
        .collect();
    loop {
        let mut changed = false;
        for def_id in program.decls().indices() {
            let Some(body) = inferred(def_id) else {
                continue;
            };
            let found = infer(program, body, &summaries, mode);
            if let Some(summary) = summaries.get_mut(&def_id) {
                changed |= summary.join(&found);
            }
        }
        if !changed {
            return summaries;
        }
    }
}

/// The summary of `body`, calls in it understood through `summaries`.
fn infer(
    program: &MirProgram,
    body: &Body,
    summaries: &BTreeMap<DefId, FnSummary>,
    mode: BorrowMode,
) -> FnSummary {
    let structs = program.structs();
    let loans = Loans::collect(body, structs, summaries, mode);
    let cx = Cx {
        body,
        structs,
        loans: &loans,
        summaries,
        mode,
    };
    let holds = iterate_to_fixpoint(body, HoldsAnalysis { cx: &cx });
    let params: Vec<Local> = body.args_iter().collect();
    let position = |local: Local| params.iter().position(|param| *param == local);
    let ref_param = |local: Local| {
        position(local).filter(|_| matches!(body.local_decls()[local].ty, Type::Reference(..)))
    };
    let aliases = &loans.aliases;
    // What a loan says a reference is made from, if it is the caller's. A
    // loan behind a `&` says nothing: the loans of that `&` do.
    let carried = |id: LoanId| -> Option<Carried> {
        let loan = &loans.loans[id];
        if loan.behind_shared {
            return None;
        }
        let into_target = loan.param || !loan.place.is_direct();
        // A loan made through an alias of a reference parameter, like the
        // copy indexing makes, borrows its target too.
        let alias = aliases.get(&loan.place.local);
        let param = position(loan.place.local)
            .filter(|_| into_target)
            .or(alias.map(|(index, _)| *index))?;
        // The part of a reference parameter's target the loan borrows, up
        // to the next reference: taking `@b.items` touches `b.items`, and
        // `@b.items[0]` its elements.
        let base = alias.map_or(&[][..], |(_, base)| &base[..]);
        let target = match loan.place.elems.split_first() {
            Some((Elem::Deref, rest))
                if ref_param(loan.place.local).is_some() || alias.is_some() =>
            {
                super::places::fold(
                    base.iter()
                        .chain(rest.iter().take_while(|elem| **elem != Elem::Deref))
                        .copied(),
                )
            }
            _ => Path::new(),
        };
        let target = cx.key(&target);
        Some(Carried {
            param,
            origin: if loan.held {
                Origin::Held(target)
            } else {
                Origin::Into(target)
            },
        })
    };
    let mut summary = FnSummary::empty(params.len());
    for (block, data) in body.basic_blocks().iter_enumerated() {
        // One state at a time: a block may be long.
        let Some(mut state) = holds.boundary(block).cloned() else {
            continue;
        };
        for statement_index in 0..=data.statements.len() {
            let location = Location {
                block,
                statement_index,
            };
            if let Some(previous) = statement_index.checked_sub(1) {
                let previous = Location {
                    block,
                    statement_index: previous,
                };
                holds.apply_at(body, &mut state, previous);
            }
            let accesses = accesses(&cx, location);
            // Making an alias is not a use: what is done through it is.
            let makes_alias = data
                .statements
                .get(statement_index)
                .is_some_and(|statement| {
                    matches!(&statement.kind, StatementKind::Assign(assign)
                    if assign.0.projection.is_empty() && aliases.contains_key(&assign.0.local))
                });
            let before = if makes_alias {
                &[][..]
            } else {
                &accesses.before[..]
            };
            for access in before.iter().chain(&accesses.after) {
                for (place, write, callee) in access.parts() {
                    // A part handed to a callee is used as the callee
                    // uses it: handing it over exclusively does not write.
                    let write = callee.map_or(write, |used| used == Use::Write);
                    let (index, base) = match (ref_param(place.local), aliases.get(&place.local)) {
                        (Some(index), _) => (index, &[][..]),
                        (None, Some((index, base))) => (*index, &base[..]),
                        (None, None) => continue,
                    };
                    let (path, used) = match place.elems.split_first() {
                        Some((Elem::Deref, rest)) => {
                            let below = rest.iter().take_while(|elem| **elem != Elem::Deref);
                            // An alias may be a range: `v[0]` of
                            // `@(*p)[1 until 3]` is `p[1]`.
                            let path = super::places::fold(base.iter().chain(below).copied());
                            (path, if write { Use::Write } else { Use::Read })
                        }
                        // Copying a `&T` parameter or an alias out lets the
                        // copy read the target. A `&mut` copied out is
                        // reborrowed, which the reborrow records.
                        None if !write && access.depth == Depth::Deep => (base.to_vec(), Use::Read),
                        _ => continue,
                    };
                    let entry = summary.uses[index].entry(path).or_insert(used);
                    *entry = (*entry).max(used);
                }
            }
        }
        if let TerminatorKind::Return = data.terminator.kind {
            for (result, set) in state.tree(RETURN_PLACE).iter() {
                let result = cx.key(result);
                summary
                    .returns_from
                    .extend(
                        set.iter()
                            .filter_map(|id| carried(*id))
                            .map(|from| Returned {
                                result: result.clone(),
                                from,
                            }),
                    );
            }
            for (index, param) in params.iter().enumerate() {
                if let Some(stored) = state.callers.get(param) {
                    summary.stores_into[index].extend(
                        stored
                            .iter()
                            .filter_map(|id| carried(*id))
                            // Stored references are not narrowed.
                            .map(|from| match from.origin {
                                Origin::Into(_) => Carried::whole(from.param),
                                Origin::Held(_) => from,
                            }),
                    );
                }
            }
        }
    }
    // Only a reference argument is narrowed: any other is used whole.
    for (index, param) in params.iter().enumerate() {
        if !matches!(body.local_decls()[*param].ty, Type::Reference(..)) {
            summary.uses[index] = Uses::from([(Vec::new(), Use::Write)]);
        }
    }
    summary
}

/// A reference into the target of a parameter: the parameter's position,
/// and the path below the reference.
pub(super) type Into = (usize, Vec<Elem>);

/// The locals that only ever hold a reference into the target of a
/// reference parameter (`ref_param` gives its position), made by copying
/// it or by borrowing through it, like the copy of its base that indexing
/// makes. What is done through such a local is done to that target.
///
/// The return place is not one: what it holds is used by the caller. Nor
/// is a local whose address is taken: it can be used through that address.
/// A parameter assigned another reference has no aliases: a copy of it may
/// point anywhere.
pub(super) fn aliases(
    body: &Body,
    ref_param: impl Fn(Local) -> Option<usize>,
) -> BTreeMap<Local, Into> {
    let mut excluded = BTreeSet::from([RETURN_PLACE]);
    let mut rebound = BTreeSet::new();
    for data in body.basic_blocks().iter() {
        for statement in &data.statements {
            if let Some((place, rvalue)) = statement.kind.assignment() {
                if let Rvalue::AddressOf(_, _, source) = &*rvalue
                    && source.projection.first() != Some(&ProjectionElem::Deref)
                {
                    excluded.insert(source.local);
                }
                if place.projection.first() != Some(&ProjectionElem::Deref) {
                    rebound.insert(place.local);
                }
            }
        }
        if let TerminatorKind::Call { destination, .. } = &data.terminator.kind {
            rebound.insert(destination.local);
        }
    }
    let ref_param = |local: Local| ref_param(local).filter(|_| !rebound.contains(&local));
    let mut found: BTreeMap<Local, Option<Into>> = BTreeMap::new();
    // An alias of an alias is found a round after it.
    for _ in 0..=body.local_decls().len() {
        let resolve = |local: Local, path: &[Elem]| -> Option<Into> {
            if let Some(index) = ref_param(local) {
                return Some((index, path.to_vec()));
            }
            let (index, base) = found.get(&local)?.as_ref()?;
            Some((
                *index,
                super::places::fold(base.iter().chain(path).copied()),
            ))
        };
        let mut next: BTreeMap<Local, Option<Into>> = BTreeMap::new();
        // A local assigned anything else, or two different references, is
        // not an alias.
        let mut assign = |local: Local, into: Option<Into>| {
            let into = into.filter(|_| !excluded.contains(&local));
            next.entry(local)
                .and_modify(|seen| {
                    if *seen != into {
                        *seen = None;
                    }
                })
                .or_insert(into);
        };
        for data in body.basic_blocks().iter() {
            for statement in &data.statements {
                let Some((place, rvalue)) = statement.kind.assignment() else {
                    continue;
                };
                // A write through the local leaves it as it is.
                if place.projection.first() == Some(&ProjectionElem::Deref) {
                    continue;
                }
                if !place.projection.is_empty() {
                    assign(place.local, None);
                    continue;
                }
                let into = match &*rvalue {
                    Rvalue::Use(Operand::Copy(source)) if source.projection.is_empty() => {
                        resolve(source.local, &[])
                    }
                    Rvalue::AddressOf(IndirectionKind::Reference, _, source) => {
                        match LoanPlace::of(source).elems.split_first() {
                            Some((Elem::Deref, rest)) if !rest.contains(&Elem::Deref) => {
                                resolve(source.local, rest)
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                assign(place.local, into);
            }
            if let TerminatorKind::Call { destination, .. } = &data.terminator.kind
                && destination.projection.first() != Some(&ProjectionElem::Deref)
            {
                assign(destination.local, None);
            }
        }
        if next == found {
            break;
        }
        found = next;
    }
    found
        .into_iter()
        .filter_map(|(local, into)| Some((local, into?)))
        .collect()
}
