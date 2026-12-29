//! Lowering of arrays built element by element, in their destination.

use std::collections::BTreeSet;

use crate::middle::ids::BindingId;
use crate::middle::ops::IndirectionKind;
use crate::middle::thir::visit::{Visitor, walk_expr, walk_stmt};
use crate::middle::thir::{self, Expr, ExprKind, Literal, Stmt, StmtKind};
use crate::types::{Mutability, Type};

use super::super::{BasicBlock, ConstValue, Constant, Place, Rvalue};
use super::expr::constant;
use super::{Builder, Flow, LowerErrorKind, LowerResult};

impl Builder<'_> {
    /// Lowers the array `expr` that `elements` builds into `destination`.
    pub(super) fn build_array(
        &mut self,
        block: BasicBlock,
        destination: Place,
        elements: &thir::Block,
        expr: &Expr,
    ) -> LowerResult<()> {
        let source_info = self.source_info(expr.span);
        let unfilled = Rvalue::Unfilled(expr.ty.clone());
        self.cfg
            .push_assign(block, source_info, destination.clone(), unfilled);
        self.arrays.push(destination.clone());
        let flow = self.lower_block(block, elements);
        self.arrays.pop();
        let (block, ()) = unpack!(flow);
        self.use_whole(block, destination, expr);
        Ok(Flow::Continue(block, ()))
    }

    /// Uses all of `destination`, where the parts of `expr` were written
    /// one by one, if it holds a `&mut`: two parts holding one to the same
    /// place then conflict even if the value is never read, as they do in a
    /// value built at once. (An element written at an index only known at
    /// runtime keeps the loans of the others.)
    fn use_whole(&mut self, block: BasicBlock, destination: Place, expr: &Expr) {
        if expr.ty.contains_mut_reference(self.structs) {
            let ty = Type::Reference(Box::new(expr.ty.clone()), Mutability::Not);
            let whole = self.cfg.new_temp(ty, expr.span);
            let whole_ref =
                Rvalue::AddressOf(IndirectionKind::Reference, Mutability::Not, destination);
            let source_info = self.source_info(expr.span);
            self.cfg
                .push_assign(block, source_info, whole.into(), whole_ref);
        }
    }

    /// Lowers `value` as element `index` of the array being built. The loop
    /// around it runs once per element, so the index needs no check.
    pub(super) fn array_element(
        &mut self,
        block: BasicBlock,
        index: BindingId,
        value: &Expr,
    ) -> LowerResult<()> {
        let index = self.local_of(index)?;
        let array = self.arrays.last().cloned();
        let array = array.ok_or(LowerErrorKind::ElementOutsideArray)?;
        self.into(block, array.index(index), value)
    }

    /// Lowers the tuple, struct or array `expr` into `destination` one part
    /// at a time, in the order written.
    pub(super) fn build_parts(
        &mut self,
        mut block: BasicBlock,
        destination: Place,
        expr: &Expr,
    ) -> LowerResult<()> {
        let source_info = self.source_info(expr.span);
        let unfilled = Rvalue::Unfilled(expr.ty.clone());
        self.cfg
            .push_assign(block, source_info, destination.clone(), unfilled);
        let parts: Vec<(Place, &Expr)> = match &expr.kind {
            ExprKind::Tuple(elems) => (0..)
                .zip(elems)
                .map(|(index, elem)| (destination.clone().field(index), elem))
                .collect(),
            ExprKind::Array(elems) => (0..)
                .zip(elems)
                .map(|(index, elem)| (destination.clone().constant_index(index), elem))
                .collect(),
            ExprKind::Struct { fields } => fields
                .iter()
                .map(|(index, value)| (destination.clone().field(*index), value))
                .collect(),
            _ => unreachable!("only an aggregate has parts"),
        };
        for (place, part) in parts {
            (block, ()) = unpack!(self.into(block, place, part));
        }
        self.use_whole(block, destination, expr);
        Ok(Flow::Continue(block, ()))
    }

    /// Whether `value`, an array built in place, can be built in `place`
    /// itself when assigned to it: nothing it evaluates may see `place`
    /// half written, nor what it held.
    pub(super) fn assigns_in_place(&mut self, place: &Expr, value: &Expr) -> bool {
        if !builds_in_place(value) {
            return false;
        }
        let mut uses = Uses::default();
        uses.visit_expr(value);
        match local_root(place) {
            // A variable is seen by its name, or through a reference made
            // to it somewhere.
            Some(variable) => {
                !uses.bindings.contains(&variable) && !self.address_taken().contains(&variable)
            }
            // Anything may refer to memory reached through a reference: the
            // value may only use what it declares itself.
            None => !uses.memory && uses.bindings.is_subset(&uses.declared),
        }
    }

    /// The bindings whose address is taken in the function.
    fn address_taken(&mut self) -> &BTreeSet<BindingId> {
        struct Taken(BTreeSet<BindingId>);
        impl<'thir> Visitor<'thir> for Taken {
            fn visit_expr(&mut self, expr: &'thir Expr) {
                if let ExprKind::AddressOf { place, .. } = &expr.kind {
                    self.0.extend(local_root(place));
                }
                walk_expr(self, expr);
            }
        }
        let body = &self.function.body;
        self.address_taken.get_or_insert_with(|| {
            let mut taken = Taken(BTreeSet::new());
            taken.visit_block(body);
            taken.0
        })
    }
}

/// What evaluating an expression uses.
#[derive(Default)]
struct Uses {
    bindings: BTreeSet<BindingId>,
    declared: BTreeSet<BindingId>,
    /// Whether it follows a reference or calls a function.
    memory: bool,
}

impl<'thir> Visitor<'thir> for Uses {
    fn visit_stmt(&mut self, stmt: &'thir Stmt) {
        if let StmtKind::Let { binding, .. } = &stmt.kind {
            self.declared.insert(*binding);
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'thir Expr) {
        match &expr.kind {
            ExprKind::Binding(binding) => {
                self.bindings.insert(*binding);
            }
            ExprKind::Deref(_) | ExprKind::Call { .. } => self.memory = true,
            _ => {}
        }
        walk_expr(self, expr);
    }
}

/// The variable whose own storage `place` lies in, if it follows no
/// reference.
fn local_root(place: &Expr) -> Option<BindingId> {
    match &place.kind {
        ExprKind::Binding(binding) => Some(*binding),
        ExprKind::Field { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::Range { base, .. } => local_root(base),
        ExprKind::Walk { hull, .. } => local_root(hull),
        _ => None,
    }
}

/// Whether `expr` is an array one expression gives the elements of, or
/// holds one: its parts are then written where they belong, rather than
/// built elsewhere and copied.
pub(super) fn builds_in_place(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Comprehension(_) | ExprKind::Repeat { .. } => true,
        ExprKind::Tuple(elems) | ExprKind::Array(elems) => elems.iter().any(builds_in_place),
        ExprKind::Struct { fields } => fields.iter().any(|(_, value)| builds_in_place(value)),
        _ => false,
    }
}

/// The MIR constant of `expr`, if [`Expr::is_constant`].
pub(super) fn constant_of(expr: &Expr) -> Option<Constant> {
    let values = |exprs: &mut dyn Iterator<Item = &Expr>| {
        exprs
            .map(|expr| Some(constant_of(expr)?.value))
            .collect::<Option<Vec<_>>>()
    };
    let value = match &expr.kind {
        ExprKind::Literal(literal) => return Some(constant(literal, expr)),
        ExprKind::Repeat { value } => ConstValue::Repeat(Box::new(constant_of(value)?.value)),
        ExprKind::Unary { operand, .. } => match &operand.kind {
            ExprKind::Literal(Literal::Int(value)) => ConstValue::Int(-value),
            ExprKind::Literal(Literal::Float(value)) => ConstValue::Float(-value),
            _ => return None,
        },
        ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
            ConstValue::Tuple(values(&mut elems.iter())?)
        }
        ExprKind::Struct { fields } => {
            // Written in any order, stored as declared.
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by_key(|(index, _)| *index);
            ConstValue::Tuple(values(&mut fields.into_iter().map(|(_, value)| value))?)
        }
        _ => return None,
    };
    Some(Constant {
        ty: expr.ty.clone(),
        value,
    })
}
