//! What a call may do with the references it is given.
//!
//! The borrow check is local to a function: at a call it only knows the
//! callee's [`FnSummary`]. A summary says which parameters a returned
//! reference may point into, and which references a callee may store in
//! the target of each `&mut` parameter. For now every summary is the
//! conservative one, computed from the signature alone.

use std::collections::BTreeSet;

use crate::middle::mir::program::FnSig;
use crate::types::StructTable;

use super::places::may_receive_references;

/// What a function may do with the references its arguments carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnSummary {
    /// The parameters, by position, a returned reference or view may point
    /// into: it keeps their loans live while it is used.
    pub returns_from: BTreeSet<usize>,
    /// For each parameter, by position, the parameters whose references
    /// the callee may store in what that parameter refers to.
    pub stores_into: Vec<BTreeSet<usize>>,
}

impl FnSummary {
    /// The summary that assumes the worst of a signature: the result may
    /// point into every argument that carries references, and every `&mut`
    /// argument leading to a view may receive the references of every
    /// other argument.
    ///
    /// With `has_checked_body`, not of itself: the borrow check of the
    /// callee rejects storing into a parameter's target a reference that
    /// points into that same target. A callee without a body may do it.
    pub fn conservative(sig: &FnSig, structs: &StructTable, has_checked_body: bool) -> Self {
        let views: BTreeSet<usize> = sig
            .inputs
            .iter()
            .enumerate()
            .filter(|(_, ty)| ty.contains_reference(structs))
            .map(|(index, _)| index)
            .collect();
        let returns_from = if sig.output.contains_reference(structs) {
            views.clone()
        } else {
            BTreeSet::new()
        };
        let stores_into = sig
            .inputs
            .iter()
            .enumerate()
            .map(|(index, ty)| {
                if may_receive_references(ty, structs) {
                    views
                        .iter()
                        .copied()
                        .filter(|other| !has_checked_body || *other != index)
                        .collect()
                } else {
                    BTreeSet::new()
                }
            })
            .collect();
        Self {
            returns_from,
            stores_into,
        }
    }
}
