//! THIR: the typed high-level intermediate representation.
//!
//! THIR is the output of [type checking](crate::middle::typecheck) and the
//! input of [MIR construction](crate::middle::mir::build). It keeps the tree
//! shape of the source program, but every question the AST leaves open has
//! been answered:
//!
//! - every name is resolved: variables to a [`BindingId`], functions to a
//!   [`DefId`]; shadowed variables are distinct bindings;
//! - every expression carries its concrete [`Type`]; literals have the type
//!   their context gave them and have been range-checked;
//! - every implicit conversion is explicit: integer widening is a
//!   [`ExprKind::Cast`], reading through a reference is an
//!   [`ExprKind::Deref`], and `@x` records whether it builds a `*T` or `&T`.
//!
//! Consumers therefore never re-infer types and never consult the AST.
//!
//! Module map:
//! - this module: the THIR data types;
//! - [`visit`]: a read-only [`Visitor`](visit::Visitor);
//! - [`pretty`]: deterministic textual dumps.

pub mod pretty;
pub mod visit;

use num_bigint::BigInt;

use crate::index::IndexVec;
use crate::middle::ids::{BindingId, DefId};
use crate::middle::ops::{BinOp, CastKind, IndirectionKind, UnOp};
use crate::source::Span;
use crate::types::{Mutability, StructTable, Type};
use std::sync::Arc;

/// A whole type-checked program.
#[derive(Debug, Clone, PartialEq)]
pub struct ThirProgram {
    /// Every function, indexed by [`DefId`] in source order.
    pub functions: IndexVec<DefId, Function>,
    /// The function marked `#[entry]`, if any. Item collection rejects
    /// programs with more than one.
    pub entry: Option<DefId>,
    /// The definition of every struct the program's types refer to.
    pub structs: Arc<StructTable>,
}

/// A type-checked function.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    /// The diagnostic name: a free function's name or a qualified member name.
    pub name: String,
    /// The linker symbol assigned by item collection.
    pub link_name: String,
    /// The bindings of the parameters, in declaration order.
    ///
    /// Unnamed parameters still get a binding so that positions line up
    /// with the signature.
    pub params: Vec<BindingId>,
    /// The declared return type.
    pub return_ty: Type,
    /// The bindings of the named results (`-> i32 q, i32 r`), in order;
    /// empty when the results are unnamed.
    ///
    /// They are ordinary variables that start uninitialized; flow analysis
    /// requires them to be assigned before they are read. `return e` still
    /// returns `e`; a bare `return;` returns the results.
    pub named_returns: Vec<BindingId>,
    /// Every binding of the function, indexed by [`BindingId`].
    pub bindings: IndexVec<BindingId, Binding>,
    /// The function body.
    pub body: Block,
    /// An external declaration has no checked body.
    pub is_extern: bool,
    /// Part of another package's view of this one: exported by an API
    /// file, or a `pub` member of an exported struct. Its body is not part
    /// of its interface.
    pub is_exported: bool,
    /// The span of the whole function.
    pub span: Span,
}

impl Function {
    /// The parameter types, in declaration order.
    pub fn param_tys(&self) -> impl ExactSizeIterator<Item = &Type> + '_ {
        self.params
            .iter()
            .map(|&binding| &self.bindings[binding].ty)
    }
}

/// A variable binding.
#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    /// The source-level name, `None` for unnamed parameters.
    pub name: Option<String>,
    /// The declared type. A binding of type `&T` stores the reference
    /// itself; uses of the variable go through an explicit
    /// [`ExprKind::Deref`].
    pub ty: Type,
    /// What introduced the binding.
    pub kind: BindingKind,
    /// Whether the binding itself can be changed: a `var` or a named
    /// result. A `let`, a parameter, and a loop variable cannot.
    pub mutability: Mutability,
    /// A `let` declared without a value, which is assigned exactly once
    /// later. Typecheck accepts a plain assignment to it; MIR analysis
    /// checks that it happens once on every path.
    pub deferred: bool,
    /// Where the binding was declared.
    pub span: Span,
}

/// What introduced a [`Binding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingKind {
    /// A function parameter.
    Param,
    /// A named return value.
    NamedReturn,
    /// A local variable declaration.
    Local,
    /// The variable of a `for` loop or one of its `with` counters. It
    /// cannot be assigned.
    LoopName,
}

/// A sequence of statements forming one lexical scope.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// The statements, in execution order.
    pub stmts: Vec<Stmt>,
    /// The source range of the block.
    pub span: Span,
}

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    /// What the statement does.
    pub kind: StmtKind,
    /// The source range of the statement.
    pub span: Span,
}

/// The kinds of [`Stmt`].
#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// Declares `binding`, optionally initialized. The binding is in scope
    /// from the next statement onward, so `init` cannot refer to it.
    Let {
        binding: BindingId,
        init: Option<Expr>,
    },
    /// Evaluates an expression for its side effects.
    Expr(Expr),
    /// Evaluates `place`, then `value`, then stores `value` into `place`.
    Assign { place: Expr, value: Expr },
    /// Copies the elements of `src` into those of `dst`, one by one, in
    /// their orders: ranges, or walks of them. Both have the same number of
    /// elements, else the copy traps before storing anything. `overlap`
    /// says how the two may share elements.
    CopyElements {
        dst: Expr,
        src: Expr,
        overlap: Overlap,
    },
    /// `place op= value`: evaluates `place` once, then `value`, then reads
    /// the old value, applies `op`, and stores the result.
    ///
    /// `value` already has the type `op` requires. `x++` and `x--` are
    /// represented as `x += 1` and `x -= 1`.
    CompoundAssign { op: BinOp, place: Expr, value: Expr },
    /// Returns `value` from the function.
    Return(Expr),
    /// A conditional statement.
    If {
        condition: Expr,
        then_block: Block,
        else_block: Option<Block>,
    },
    /// A loop, optionally guarded by a condition. Loops produce no value.
    ///
    /// `increment` runs after each iteration and on `continue`, before the
    /// condition is tested again; a `break` inside it leaves the loop. It
    /// is only present on a loop whose condition is tested before the body.
    Loop {
        /// The loop's label, unique among the loops around it.
        label: Option<String>,
        condition: Option<Box<LoopCondition>>,
        increment: Option<Block>,
        body: Block,
    },
    /// Evaluates `value` as element `index`, a `usize`, of the array the
    /// innermost [`ExprKind::Comprehension`] around it builds.
    Element { index: BindingId, value: Expr },
    /// Leaves the innermost loop, or the enclosing loop with this label.
    Break(Option<String>),
    /// Starts the next iteration of the innermost loop, or of the enclosing
    /// loop with this label.
    Continue(Option<String>),
}

/// A typed expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    /// What the expression computes.
    pub kind: ExprKind,
    /// The concrete type of the value.
    pub ty: Type,
    /// The source range of the expression.
    pub span: Span,
}

impl Expr {
    /// The value of an integer literal, or of an array's length.
    pub fn as_int(&self) -> Option<&BigInt> {
        match &self.kind {
            ExprKind::Literal(Literal::Int(value))
            | ExprKind::ArrayLength { length: value, .. } => Some(value),
            _ => None,
        }
    }

    /// Whether the value is a constant that needs no evaluation: a literal,
    /// or a tuple, struct or array of them.
    pub fn is_constant(&self) -> bool {
        match &self.kind {
            ExprKind::Literal(_) | ExprKind::Repeat { .. } => true,
            ExprKind::Unary {
                op: UnOp::Neg,
                operand,
            } => match &operand.kind {
                ExprKind::Literal(Literal::Float(_)) => true,
                // `-(-128)` in an `i8` overflows, as does `-1` in a `u8`:
                // those are evaluated, and reported.
                ExprKind::Literal(Literal::Int(value)) => {
                    operand.ty.is_signed_integer() && value.sign() != num_bigint::Sign::Minus
                }
                _ => false,
            },
            ExprKind::Tuple(elems) | ExprKind::Array(elems) => elems.iter().all(Expr::is_constant),
            ExprKind::Struct { fields } => fields.iter().all(|(_, value)| value.is_constant()),
            _ => false,
        }
    }

    /// Returns `true` if the expression denotes a memory location rather
    /// than a value.
    pub fn is_place(&self) -> bool {
        match &self.kind {
            ExprKind::Binding(_) | ExprKind::Deref(_) => true,
            ExprKind::Field { base, .. } => base.is_place(),
            ExprKind::Index { base, .. } | ExprKind::Range { base, .. } => base.is_place(),
            ExprKind::Walk { hull, .. } => hull.is_place(),
            _ => false,
        }
    }
}

/// The kinds of [`Expr`].
///
/// Place expressions ([`Binding`](ExprKind::Binding),
/// [`Deref`](ExprKind::Deref), and a [`Field`](ExprKind::Field) or
/// [`Index`](ExprKind::Index) of a place)
/// denote memory locations; using one as a value reads it. Every other
/// expression produces a value.
/// What a walk down allows of no elements beyond what its hull does: an
/// empty range is valid whenever its bounds are within the elements or at
/// their end, which a hull ending at the walk's start cannot say alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyWalk {
    /// Only what the hull allows.
    Hull,
    /// `s until e` down, whose hull starts at `e + 1`: with `e` at the
    /// end of the elements, or equal to `s`, it is empty there rather than
    /// a start past the end.
    Until,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// A constant of the expression's type.
    Literal(Literal),
    /// The storage of a binding. For a binding of type `&T` this is the
    /// reference itself; the auto-dereferenced `T` is a [`ExprKind::Deref`]
    /// of it.
    Binding(BindingId),
    /// The location a pointer or reference points to.
    Deref(Box<Expr>),
    /// Element `index` of a tuple, or field `index` of a struct in
    /// declaration order. A place if `base` is one; otherwise the element
    /// of a value.
    Field { base: Box<Expr>, index: u32 },
    /// Builds a tuple from its elements, evaluated left to right. `()` is
    /// the empty tuple.
    Tuple(Vec<Expr>),
    /// Builds a fixed-size array, evaluating elements left to right.
    Array(Vec<Expr>),
    /// An array whose elements are all `value`, a constant
    /// ([`Expr::is_constant`]): as many as the expression's type says.
    Repeat { value: Box<Expr> },
    /// Builds an array by running the block, which gives each element once,
    /// in order, with [`StmtKind::Element`].
    Comprehension(Block),
    /// An array element, with an integer index. A place when `base` is one.
    Index { base: Box<Expr>, index: Box<Expr> },
    /// The elements of the array or elements `base` from `start`, as far
    /// as `end` says: a place of elements. Both bounds have one integer
    /// type, wide enough to hold any `usize`.
    Range {
        base: Box<Expr>,
        start: Box<Expr>,
        end: RangeEnd,
        /// The end was written first: `hi to lo by -1` is the ascending
        /// `lo to hi`, whose bounds are evaluated in the written order.
        end_first: bool,
    },
    /// The elements of a range in another order than up one by one: down
    /// from its end, or every `step`-th one. `hull` is the ascending
    /// [`ExprKind::Range`] they lie in, checked like any range; the walk
    /// starts at its end when `descending`, at its start otherwise.
    ///
    /// A walk is no place of its own: it is copied, compared or looped
    /// over element by element, never sliced.
    Walk {
        hull: Box<Expr>,
        step: Option<Box<Expr>>,
        descending: bool,
        /// What the walk allows of no elements beyond what its hull does.
        empty: EmptyWalk,
        /// The range as written, for messages.
        range_span: Span,
    },
    /// The last index of the elements in the innermost brackets around
    /// it, a `usize`: `last` in `s[last]` when `s` is a slice. MIR
    /// construction checks that there are elements, unless `or_zero`: a
    /// bare `last` bound of a range is 0 of none, so that the range is
    /// empty there rather than a trap.
    LastIndex { or_zero: bool },
    /// The length of an array reached through `pointer`, a `usize`: a
    /// constant ([`Expr::as_int`]), as the array's type gives it, but the
    /// pointer is read first, so it must be initialized. What it points to
    /// is neither read nor borrowed.
    ArrayLength { pointer: Box<Expr>, length: BigInt },
    /// Builds a struct, the expression's type, from all of its fields.
    ///
    /// Each value is paired with the index of its field. The values are in
    /// source order, which is their evaluation order and need not be the
    /// order of the fields.
    Struct { fields: Vec<(u32, Expr)> },
    /// The address of a place, as a `*T` or `&T`.
    AddressOf {
        kind: IndirectionKind,
        place: Box<Expr>,
        /// Whether this is a `&mut` a call takes of its receiver or of an
        /// argument: the borrow check only reserves it until the other
        /// arguments are evaluated, then activates it at the call.
        two_phase: bool,
    },
    /// A unary operation; the result has the operand's type.
    Unary { op: UnOp, operand: Box<Expr> },
    /// A binary operation whose operands already have the types MIR typing
    /// requires (identical, except for shift amounts).
    ///
    /// The one exception is `==` / `!=` on aggregates of the same type: MIR
    /// has no aggregate comparison, so MIR construction evaluates both operands
    /// into temporaries and compares them element by element.
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// A logical operation on two `bool`s, the left one evaluated first:
    /// see [`LogicalOp`] for when the right one is.
    Logical {
        op: LogicalOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Converts the operand to the expression's type.
    Cast { kind: CastKind, operand: Box<Expr> },
    /// Calls a function; arguments already have the parameter types.
    Call { callee: DefId, args: Vec<Expr> },
    /// A conditional expression; both branches have the expression's type.
    If {
        condition: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
}

/// The value of an [`ExprKind::Literal`].
/// How the two sides of a [`StmtKind::CopyElements`] may share elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlap {
    /// They share none: any order of copying is right.
    None,
    /// They may share some, but both run up with step 1 (or both down): a
    /// copy in the right direction, picked at runtime, reads each element
    /// before storing over it.
    SameDirection,
}

/// Where a [`ExprKind::Range`] ends.
#[derive(Debug, Clone, PartialEq)]
pub enum RangeEnd {
    /// Before this index: `until end`.
    Exclusive(Box<Expr>),
    /// At this index: `to end`.
    Inclusive(Box<Expr>),
    /// At the end of the elements: `to last`.
    Length,
}

impl RangeEnd {
    /// The index expression, if any.
    pub fn expr(&self) -> Option<&Expr> {
        match self {
            RangeEnd::Exclusive(expr) | RangeEnd::Inclusive(expr) => Some(expr),
            RangeEnd::Length => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    /// A boolean.
    Bool(bool),
    /// An integer that fits the expression's integer type.
    Int(BigInt),
    /// A float, rounded to the expression's float type by the backend.
    Float(f64),
    /// A machine address that fits the target pointer width.
    Address(BigInt),
    /// The bytes of a string literal, held as a `str` or a `[]u8`: static
    /// data.
    Bytes(Arc<[u8]>),
}

/// Logical operators. `and` and `or` evaluate their right operand only when
/// the left one does not decide the result; `xor` always needs both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalOp {
    /// `and`
    And,
    /// `or`
    Or,
    /// `xor`
    Xor,
}

impl LogicalOp {
    /// The name used in dumps.
    pub fn name(self) -> &'static str {
        match self {
            LogicalOp::And => "And",
            LogicalOp::Or => "Or",
            LogicalOp::Xor => "Xor",
        }
    }
}

/// The guard of a conditional loop.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopCondition {
    /// The `bool` condition.
    pub expr: Expr,
    /// Whether the condition is tested before or after each iteration.
    pub placement: ConditionPlacement,
    /// The condition value that keeps the loop running: `true` for `while`,
    /// `false` for `until`.
    pub continue_if: bool,
}

/// When a [`LoopCondition`] is tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConditionPlacement {
    /// Before each iteration (`while c { .. }`).
    Before,
    /// After each iteration (`do { .. } while c`).
    After,
}
