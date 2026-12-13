//! Escape check for references: a conservative stopgap until the borrow
//! check replaces it.
//!
//! A reference must not outlive what it refers to. Without lifetimes, this
//! pass accepts only references whose target is known to outlive the
//! function: memory reached through a parameter's reference. It rejects
//!
//! - returning a value that may refer to a local, a parameter passed by
//!   value or a temporary, and
//! - storing such a reference into memory reached through a parameter's
//!   reference, where the caller would see it.
//!
//! The analysis is flow-insensitive. For each local it collects the locals
//! whose storage the local's references may point into (its *targets*) and
//! the reference parameters whose memory they may point into (its
//! *params*), then iterates to a fixed point. A place reached through
//! references lives in the memory its last reference points into, followed
//! level by level. Raw pointers are the escape hatch and are not tracked:
//! taking a raw address or reading through a raw pointer gives an untracked
//! value. A call's result may refer to anything its arguments refer to, and
//! the callee may store what the other arguments refer to through any
//! `&mut` argument that leads to a view.

use std::collections::BTreeSet;

use crate::index::IndexVec;
use crate::middle::mir::body::{Body, Local, LocalKind, Location, RETURN_PLACE};
use crate::middle::mir::program::MirProgram;
use crate::middle::mir::syntax::{
    Operand, Place, ProjectionElem, Rvalue, StatementKind, TerminatorKind,
};
use crate::middle::mir::typing::place_ty;
use crate::middle::mir::verify::ErrorSite;
use crate::middle::ops::IndirectionKind;
use crate::types::{StructTable, Type};

use super::flow::{AnalysisError, AnalysisErrorKind};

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

/// What the references in a value may point into.
#[derive(Debug, Clone, Default, PartialEq)]
struct Facts {
    /// Locals of the function whose storage they may point into.
    targets: BTreeSet<Local>,
    /// Reference parameters whose memory they may point into.
    params: BTreeSet<Local>,
}

impl Facts {
    fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.params.is_empty()
    }

    /// Adds `other` to `self`; returns whether `self` changed.
    fn join(&mut self, other: &Facts) -> bool {
        let before = (self.targets.len(), self.params.len());
        self.targets.extend(other.targets.iter().copied());
        self.params.extend(other.params.iter().copied());
        before != (self.targets.len(), self.params.len())
    }
}

/// Where a place lives.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// In the storage of the local itself.
    Storage(Local),
    /// Behind references: in the memory these facts describe.
    Through(Facts),
    /// Behind a raw pointer: not tracked.
    Raw,
}

/// Reports the references of `body` that may outlive their target.
pub(super) fn check_body(program: &MirProgram, body: &Body) -> Vec<AnalysisError> {
    let mut escape = Escape {
        body,
        structs: program.structs(),
        facts: IndexVec::from_elem_n(Facts::default(), body.local_decls().len()),
    };
    for arg in body.args_iter() {
        if escape.is_view(&body.local_decls()[arg].ty) {
            escape.facts[arg].params.insert(arg);
        }
    }
    while escape.propagate() {}

    let mut errors = Vec::new();
    escape.for_each_write(|escape, location, place, value| {
        if let Some(kind) = escape.violation(place, &value) {
            errors.push(AnalysisError::new(
                program,
                body.def_id(),
                ErrorSite::Location(location),
                kind,
            ));
        }
    });
    errors
}

struct Escape<'a> {
    body: &'a Body,
    structs: &'a StructTable,
    facts: IndexVec<Local, Facts>,
}

impl Escape<'_> {
    fn is_view(&self, ty: &Type) -> bool {
        ty.contains_reference(self.structs)
    }

    /// Applies every write once; returns whether any facts grew.
    fn propagate(&mut self) -> bool {
        let mut changed = false;
        self.for_each_write(|escape, _, place, value| changed |= escape.write(place, &value));
        changed
    }

    /// Calls `visit` with every write of the body and the facts of the
    /// value written.
    fn for_each_write(&mut self, mut visit: impl FnMut(&mut Self, Location, &Place, Facts)) {
        let body = self.body;
        for (block, data) in body.basic_blocks().iter_enumerated() {
            for (statement_index, statement) in data.statements.iter().enumerate() {
                if let StatementKind::Assign(assign) = &statement.kind {
                    let (place, rvalue) = &**assign;
                    let value = self.rvalue(rvalue);
                    let location = Location {
                        block,
                        statement_index,
                    };
                    visit(self, location, place, value);
                }
            }
            if let TerminatorKind::Call {
                args, destination, ..
            } = &data.terminator.kind
            {
                let location = data.terminator_location(block);
                let facts: Vec<Facts> = args.iter().map(|arg| self.operand(arg)).collect();
                let mut value = Facts::default();
                for arg in &facts {
                    value.join(arg);
                }
                visit(self, location, destination, value);
                // The callee may store what the other arguments refer to
                // through a `&mut` argument leading to a view.
                for (index, arg) in args.iter().enumerate() {
                    let Operand::Copy(place) = arg else {
                        continue;
                    };
                    let target_is_view = matches!(
                        place_ty(place, body, self.structs),
                        Ok(Type::Reference(inner, mutability))
                            if mutability.is_mut() && self.is_view(inner)
                    );
                    if !target_is_view {
                        continue;
                    }
                    let mut stored = Facts::default();
                    for (other, facts) in facts.iter().enumerate() {
                        if other != index {
                            stored.join(facts);
                        }
                    }
                    let mut target = place.clone();
                    target.projection.push(ProjectionElem::Deref);
                    visit(self, location, &target, stored);
                }
            }
        }
    }

    /// Where `place` lives.
    fn source(&self, place: &Place) -> Source {
        let mut memory: Option<Facts> = None;
        for (index, elem) in place.projection.iter().enumerate() {
            if *elem != ProjectionElem::Deref {
                continue;
            }
            let prefix = Place {
                local: place.local,
                projection: place.projection[..index].to_vec(),
            };
            match place_ty(&prefix, self.body, self.structs) {
                Ok(Type::Reference(..)) => {
                    memory = Some(match memory {
                        None => self.facts[place.local].clone(),
                        Some(memory) => self.load(&memory),
                    });
                }
                _ => return Source::Raw,
            }
        }
        match memory {
            Some(memory) => Source::Through(memory),
            None => Source::Storage(place.local),
        }
    }

    /// What the references stored in `memory` may point into. Those stored
    /// in a parameter's memory point into the caller's.
    fn load(&self, memory: &Facts) -> Facts {
        let mut facts = Facts {
            targets: BTreeSet::new(),
            params: memory.params.clone(),
        };
        for &target in &memory.targets {
            facts.join(&self.facts[target]);
        }
        facts
    }

    fn operand(&self, operand: &Operand) -> Facts {
        match operand {
            // A value without references carries no facts.
            Operand::Copy(place) if !self.holds_view(place) => Facts::default(),
            Operand::Copy(place) => match self.source(place) {
                Source::Storage(local) => self.facts[local].clone(),
                Source::Through(memory) => self.load(&memory),
                Source::Raw => Facts::default(),
            },
            Operand::Constant(_) => Facts::default(),
        }
    }

    fn rvalue(&self, rvalue: &Rvalue) -> Facts {
        match rvalue {
            Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => self.operand(operand),
            Rvalue::AddressOf(IndirectionKind::Reference, _, place) => match self.source(place) {
                Source::Storage(local) => Facts {
                    targets: BTreeSet::from([local]),
                    params: BTreeSet::new(),
                },
                Source::Through(memory) => memory,
                Source::Raw => Facts::default(),
            },
            Rvalue::Aggregate(_, operands) => {
                let mut facts = Facts::default();
                for operand in operands {
                    facts.join(&self.operand(operand));
                }
                facts
            }
            _ => Facts::default(),
        }
    }

    /// Whether `place` can hold a reference.
    fn holds_view(&self, place: &Place) -> bool {
        place_ty(place, self.body, self.structs).is_ok_and(|ty| self.is_view(ty))
    }

    /// Records that `value` is written to `place`; returns whether any
    /// facts grew.
    fn write(&mut self, place: &Place, value: &Facts) -> bool {
        if value.is_empty() || !self.holds_view(place) {
            return false;
        }
        match self.source(place) {
            Source::Storage(local) => self.facts[local].join(value),
            // The write lands in whatever the reference points to.
            Source::Through(memory) => {
                let mut changed = false;
                for target in memory.targets {
                    changed |= self.facts[target].join(value);
                }
                changed
            }
            Source::Raw => false,
        }
    }

    /// The error for writing `value` to `place`, if it lets a reference
    /// outlive its target.
    fn violation(&self, place: &Place, value: &Facts) -> Option<AnalysisErrorKind> {
        let target = *value.targets.first()?;
        if !self.holds_view(place) {
            return None;
        }
        let origin = self.origin(target);
        match self.source(place) {
            Source::Storage(RETURN_PLACE) => Some(AnalysisErrorKind::EscapingReference { origin }),
            Source::Through(memory) => {
                let param = *memory.params.first()?;
                Some(AnalysisErrorKind::StoredReference {
                    origin,
                    param: self.name(param),
                })
            }
            _ => None,
        }
    }

    fn origin(&self, local: Local) -> RefOrigin {
        match self.body.local_kind(local) {
            LocalKind::Argument => RefOrigin::Param {
                name: self.name(local),
            },
            LocalKind::UserVariable => RefOrigin::Local {
                name: self.name(local),
            },
            LocalKind::ReturnPlace | LocalKind::Temporary => RefOrigin::Temporary,
        }
    }

    fn name(&self, local: Local) -> String {
        self.body.local_decls()[local]
            .debug_name
            .clone()
            .unwrap_or_else(|| local.to_string())
    }
}
