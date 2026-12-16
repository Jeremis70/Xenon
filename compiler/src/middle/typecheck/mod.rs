//! Type checking: resolves names and types in the AST and produces THIR.
//!
//! The checker runs in two passes. The first collects every function
//! signature, so calls may refer to functions defined later and duplicate
//! definitions are diagnosed deterministically. The second checks each body
//! with a lexical scope stack and builds its [`thir::Function`].
//!
//! The typing rules, in brief (see `docs/internals/thir.md` for details):
//!
//! - Untyped literals take their type from context: the other operand of a
//!   binary operator, the declared type of a variable, a parameter, the
//!   return type, ... Without context they default to `i64` / `f64`. Every
//!   typed integer literal is range-checked against its type.
//! - Arithmetic and bitwise operators require operands of one type.
//! - Comparisons widen integers of the same signedness to the wider type.
//!   Mixed-sign operands widen to a signed type that holds both ranges:
//!   at least one bit wider than the unsigned operand. Floats compare at
//!   the wider width.
//! - Every other conversion is an explicit `x as T`, which is exact or
//!   traps (see [`crate::middle::cast`]).
//! - A variable of type `&T` denotes the `T` it refers to, both when read
//!   and when assigned to.
//! - `@place` builds a `&T` where a reference is expected, a `*T` otherwise.
//!
//! Module map:
//! - this module: the driver, item collection (signatures, attributes, the
//!   entry point), and the per-function context;
//! - `cast`: explicit conversions `x as T`;
//! - `entry`: validation of the executable entry point on THIR;
//! - `scope`: lexical scopes and name resolution;
//! - `literal`: classification of untyped literal expressions;
//! - `expr`: expressions and places;
//! - `operator`: unary, binary, and compound-assignment operators;
//! - `stmt`: statements, blocks, and loops;
//! - `tuple`: tuple expressions, element access, destructuring `let`,
//!   parallel assignment, and bare `return`.

mod array;
mod cast;
mod entry;
mod expr;
mod for_loop;
mod items;
mod literal;
mod operator;
mod place;
mod scope;
mod stmt;
mod structs;
mod tuple;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use crate::error::{SemanticError, SemanticResult};
use crate::frontend::ast;
use crate::index::IndexVec;
use crate::middle::ids::{BindingId, DefId};
use crate::middle::target::TargetSpec;
use crate::middle::thir::{self, BindingKind, ThirProgram};
use crate::source::Span;
use crate::types::{Mutability, Type};

pub use entry::{is_entry_return_type, validate_entry_point};
use items::{FnItem, StructItems};
use scope::Scopes;

/// Type-checks `program` for `target` and returns its THIR.
///
/// `target` resolves the width of `usize`, `isize`, and pointers, which
/// literal range checks depend on.
pub fn check_program(program: &ast::Program, target: &TargetSpec) -> SemanticResult<ThirProgram> {
    let globals = GlobalCtxt::collect(program, target)?;
    let mut functions = IndexVec::with_capacity(globals.items.len());
    for def_id in globals.items.indices() {
        functions.push(FnCtxt::new(&globals, def_id).check_function()?);
    }
    Ok(ThirProgram {
        functions,
        entry: globals.entry,
        structs: Arc::new(globals.structs.table),
    })
}

/// The name of the receiver of a method. The parser spells the keyword
/// `self` as a variable of this name, which no declaration can use.
const SELF_NAME: &str = "self";

/// The attribute marking the program entry point.
const ENTRY_ATTRIBUTE: &str = "entry";

fn validate_extern_type(ty: &Type, is_result: bool, span: Span) -> SemanticResult<()> {
    let supported_integer = |width: &u32| matches!(width, 8 | 16 | 32 | 64);
    let supported = match ty {
        Type::Int(width) | Type::UInt(width) => supported_integer(width),
        Type::USize | Type::ISize | Type::Bool | Type::Pointer(..) => true,
        Type::Tuple(elems) if elems.is_empty() && is_result => true,
        _ => false,
    };
    if supported {
        return Ok(());
    }

    let hint = match ty {
        Type::Int(width) => format!("no C equivalent; use i{} and `as`", c_integer_width(*width)),
        Type::UInt(width) => format!("no C equivalent; use u{} and `as`", c_integer_width(*width)),
        Type::Reference(..) => "use `*T` and pass `@x`".to_owned(),
        Type::Array(..) => "pass a raw pointer and an explicit count".to_owned(),
        Type::Tuple(_) if is_result => {
            "use a C-compatible result type or an out-pointer".to_owned()
        }
        Type::Tuple(_) => "pass each value as a separate C-compatible argument".to_owned(),
        _ => "use a C-compatible integer, bool, or pointer".to_owned(),
    };
    Err(SemanticError::InvalidExternType {
        ty: ty.clone(),
        hint,
        span,
    })
}

fn c_integer_width(width: u32) -> u32 {
    [8, 16, 32, 64]
        .into_iter()
        .find(|&candidate| width <= candidate)
        .unwrap_or(64)
}

/// The signature of a function, as seen by callers.
#[derive(Debug)]
struct Signature {
    params: Vec<Type>,
    /// The types after `->`, in order.
    results: Vec<Type>,
    /// `()` without results, the type of a single result, or the tuple of
    /// several results' types.
    return_ty: Type,
}

/// Program-wide facts shared by every function check.
#[derive(Debug)]
struct GlobalCtxt<'a> {
    target: &'a TargetSpec,
    signatures: IndexVec<DefId, Signature>,
    by_name: HashMap<&'a str, DefId>,
    /// Prelude implementation items are callable only from prelude bodies.
    private_by_name: HashMap<&'a str, DefId>,
    /// The function marked `#[entry]`, if any.
    entry: Option<DefId>,
    structs: StructItems<'a>,
    /// Every function, free or member of an `impl`.
    items: IndexVec<DefId, FnItem<'a>>,
}

impl<'a> GlobalCtxt<'a> {
    /// Collects the structs, then assigns a [`DefId`] to every function:
    /// free functions in source order, then the members of `impl` blocks.
    /// Checks names and attributes.
    fn collect(program: &'a ast::Program, target: &'a TargetSpec) -> SemanticResult<Self> {
        let mut structs = StructItems::collect(program)?;
        let items = structs.collect_functions(program)?;
        let mut signatures: IndexVec<DefId, Signature> = IndexVec::with_capacity(items.len());
        let mut by_name = HashMap::with_capacity(program.functions.len());
        let mut private_by_name = HashMap::new();
        let mut entry: Option<DefId> = None;
        for function in items.iter() {
            let resolve_all = |bindings: &[ast::Binding]| -> SemanticResult<Vec<Type>> {
                bindings.iter().map(|b| structs.resolve(&b.ty)).collect()
            };
            // A method receives the value it is called on first.
            let mut params = Vec::with_capacity(function.params.len() + 1);
            if let (Some(owner), Some(receiver)) = (function.owner, function.receiver) {
                params.push(structs.receiver_ty(owner, receiver));
            }
            params.extend(resolve_all(function.params)?);
            let results = match function.property_ty {
                Some(ty) => vec![structs.resolve(ty)?],
                None => resolve_all(function.returns)?,
            };
            if function.is_extern {
                for (binding, ty) in function.params.iter().zip(&params) {
                    validate_extern_type(ty, false, binding.span)?;
                }
                let return_ty = match results.as_slice() {
                    [] => Type::unit(),
                    [single] => single.clone(),
                    results => Type::Tuple(results.to_vec()),
                };
                validate_extern_type(&return_ty, true, function.span)?;
            }
            let def_id = signatures.push(Signature {
                params,
                return_ty: match results.as_slice() {
                    [] => Type::unit(),
                    [single] => single.clone(),
                    results => Type::Tuple(results.to_vec()),
                },
                results,
            });
            // Members are named within their struct, which checked them.
            if function.owner.is_some() {
                continue;
            }
            if function.is_prelude && function.name != "print" {
                private_by_name.insert(function.name, def_id);
                continue;
            }
            // A call `Name(..)` must mean one thing.
            if let Some(id) = structs.ids.get(function.name) {
                let decl = &program.structs[id.as_u32() as usize];
                let (first, second) = if decl.span.start < function.span.start {
                    (decl.name_span, function.span)
                } else {
                    (function.span, decl.name_span)
                };
                return Err(SemanticError::NameConflict {
                    name: function.name.to_owned(),
                    first_span: first,
                    span: second,
                });
            }
            match by_name.entry(function.name) {
                Entry::Vacant(entry) => {
                    entry.insert(def_id);
                }
                Entry::Occupied(entry) => {
                    return Err(SemanticError::DuplicateFunction {
                        name: function.name.to_owned(),
                        first_span: items[*entry.get()].span,
                        span: function.span,
                    });
                }
            }
            for attribute in function.attributes {
                if attribute.name != ENTRY_ATTRIBUTE {
                    return Err(SemanticError::UnknownAttribute {
                        name: attribute.name.clone(),
                        span: attribute.span,
                    });
                }
                if let Some(first) = entry
                    && first != def_id
                {
                    return Err(SemanticError::MultipleEntryPoints {
                        first_span: items[first].span,
                        span: function.span,
                    });
                }
                entry = Some(def_id);
            }
        }
        if entry.is_some()
            && let Some(function) = items
                .iter()
                .find(|function| function.is_extern && function.link_name == "main")
        {
            return Err(SemanticError::ExternEntrySymbolConflict {
                span: function.span,
            });
        }
        Ok(Self {
            target,
            signatures,
            by_name,
            private_by_name,
            entry,
            structs,
            items,
        })
    }

    /// Resolves a type written in the source to the type it names.
    fn resolve(&self, ty: &ast::TypeExpr) -> SemanticResult<Type> {
        self.structs.resolve(ty)
    }

    /// Resolves a function call, making private prelude declarations
    /// available only while checking another prelude item.
    fn function_named(&self, name: &'a str, from_prelude: bool) -> Option<DefId> {
        if from_prelude {
            self.private_by_name.get(name).copied().or_else(|| {
                self.by_name
                    .get(name)
                    .copied()
                    .filter(|&def_id| self.items[def_id].is_extern)
            })
        } else {
            self.by_name.get(name).copied()
        }
    }
}

/// What a context knows about the type of an expression it checks.
///
/// Unlike a plain `Option<&Type>`, it can describe a tuple whose elements
/// are only partly known, as for `let u8 a, _ = e;`: the first element is
/// expected to be `u8`, the second is unconstrained. Like any expectation,
/// it only guides context-dependent expressions such as literals; callers
/// still check the resulting type.
#[derive(Debug, Clone, PartialEq)]
enum Expectation {
    /// Nothing is known.
    Unknown,
    /// The whole type is known.
    Type(Type),
    /// A tuple of this arity, each element with its own expectation.
    Tuple(Vec<Expectation>),
}

impl Expectation {
    /// The expected type, if every part of it is known.
    fn to_type(&self) -> Option<Type> {
        match self {
            Expectation::Unknown => None,
            Expectation::Type(ty) => Some(ty.clone()),
            Expectation::Tuple(elems) => elems
                .iter()
                .map(Expectation::to_type)
                .collect::<Option<_>>()
                .map(Type::Tuple),
        }
    }
}

/// The innermost-first stack entry of an enclosing loop.
#[derive(Debug)]
struct LoopFrame {
    /// The loop's label, if it has one.
    label: Option<String>,
}

/// The state of checking one function body.
#[derive(Debug)]
struct FnCtxt<'g, 'a> {
    globals: &'g GlobalCtxt<'a>,
    /// The function being checked.
    def_id: DefId,
    return_ty: Type,
    /// The bindings of the named results, in order.
    named_returns: Vec<BindingId>,
    bindings: IndexVec<BindingId, thir::Binding>,
    scopes: Scopes,
    loops: Vec<LoopFrame>,
}

impl<'g, 'a> FnCtxt<'g, 'a> {
    fn new(globals: &'g GlobalCtxt<'a>, def_id: DefId) -> Self {
        Self {
            globals,
            def_id,
            return_ty: globals.signatures[def_id].return_ty.clone(),
            named_returns: Vec::new(),
            bindings: IndexVec::new(),
            scopes: Scopes::default(),
            loops: Vec::new(),
        }
    }

    fn target(&self) -> &TargetSpec {
        self.globals.target
    }

    fn check_function(mut self) -> SemanticResult<thir::Function> {
        self.scopes.push();
        let globals = self.globals;
        let function = &globals.items[self.def_id];
        let signature = &globals.signatures[self.def_id];
        let mut param_tys = signature.params.iter();
        let mut params = Vec::with_capacity(signature.params.len());
        if let Some(receiver) = function.receiver {
            let (ast::Receiver::Value(span) | ast::Receiver::Reference(_, span)) = receiver;
            let ty = param_tys.next().expect("a method has a receiver type");
            let name = Some(SELF_NAME.to_owned());
            params.push(self.declare_named(name, ty.clone(), BindingKind::Param, span));
        }
        for (param, ty) in function.params.iter().zip(param_tys) {
            params.push(self.declare(param, ty.clone(), BindingKind::Param));
        }
        let results = function.returns.iter().zip(&signature.results);
        for (result, ty) in results.filter(|(r, _)| r.name.is_some()) {
            let id = self.declare(result, ty.clone(), BindingKind::NamedReturn);
            self.named_returns.push(id);
        }
        let body = if function.is_extern {
            thir::Block {
                stmts: Vec::new(),
                span: function.span,
            }
        } else {
            self.check_block(function.body, function.span)?
        };
        self.scopes.pop();

        Ok(thir::Function {
            name: function.symbol.clone(),
            link_name: function.link_name.clone(),
            params,
            return_ty: self.return_ty,
            named_returns: self.named_returns,
            bindings: self.bindings,
            body,
            is_extern: function.is_extern,
            span: function.span,
        })
    }

    /// Creates a binding for `binding`, whose resolved type is `ty`, and
    /// brings it into scope.
    fn declare(&mut self, binding: &ast::Binding, ty: Type, kind: BindingKind) -> BindingId {
        let id = self.declare_named(binding.name.clone(), ty, kind, binding.span);
        if kind == BindingKind::Local {
            self.bindings[id].mutability = binding.mutability;
        }
        id
    }

    /// Creates a binding called `name`, if it has a name, and brings it
    /// into scope.
    fn declare_named(
        &mut self,
        name: Option<String>,
        ty: Type,
        kind: BindingKind,
        span: Span,
    ) -> BindingId {
        // A named result is filled in by the body; parameters and loop
        // variables keep the value they were given. A local takes the
        // mutability of its keyword, set by `declare`.
        let mutability = match kind {
            BindingKind::NamedReturn => Mutability::Mut,
            BindingKind::Param | BindingKind::LoopName | BindingKind::Local => Mutability::Not,
        };
        let id = self.bindings.push(thir::Binding {
            name: name.clone(),
            ty,
            kind,
            mutability,
            deferred: false,
            span,
        });
        if let Some(name) = name {
            self.scopes.insert(name, id);
        }
        id
    }

    /// Creates an unnamed binding of type `ty` for a compiler temporary.
    /// It is never in scope, so it cannot shadow anything.
    fn declare_temp(&mut self, ty: Type, span: Span) -> BindingId {
        // The compiler's own temporaries are assigned as the desugaring
        // needs.
        self.bindings.push(thir::Binding {
            name: None,
            ty,
            kind: BindingKind::Local,
            mutability: Mutability::Mut,
            deferred: false,
            span,
        })
    }

    /// Checks that `expr` has type `expected`, converting a `&mut T` to a
    /// `&T` or a `*mut T` to a `*T`.
    ///
    /// Literals already took their type from the expectation when they were
    /// checked, so no other conversion happens here.
    fn coerce(&self, expr: thir::Expr, expected: &Type) -> SemanticResult<thir::Expr> {
        let expr = place::convert(expr, expected);
        if &expr.ty != expected {
            return Err(SemanticError::TypeMismatch {
                expected: expected.to_string(),
                found: expr.ty.to_string(),
                span: expr.span,
            });
        }
        Ok(expr)
    }

    /// The span covering the statements of `block`, or `fallback` if it is
    /// empty. AST blocks do not record their own braces.
    fn block_span(block: &[ast::Stmt], fallback: Span) -> Span {
        match (block.first(), block.last()) {
            (Some(first), Some(last)) => first.span.to(last.span),
            _ => fallback,
        }
    }
}
