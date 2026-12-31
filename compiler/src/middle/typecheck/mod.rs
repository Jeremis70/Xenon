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
//! - `size`: refuses types too large for `isize`;
//! - `stmt`: statements, blocks, and loops;
//! - `tuple`: tuple expressions, element access, destructuring `let`,
//!   parallel assignment, and bare `return`.

mod array;
mod cast;
mod comprehension;
mod constant;
mod entry;
mod expr;
mod for_loop;
mod items;
mod literal;
mod operator;
mod overload;
mod place;
mod range_place;
mod resolve;
mod scope;
mod size;
mod stmt;
mod structs;
mod tuple;

use std::sync::Arc;

use crate::error::{SemanticError, SemanticResult, Warning};
use crate::frontend::ast;
use crate::frontend::modules::{ModuleId, ModuleTree};
use crate::index::IndexVec;
use crate::middle::ids::{BindingId, DefId};
use crate::middle::layout::Layouts;
use crate::middle::ops::BinOp;
use crate::middle::target::TargetSpec;
use crate::middle::thir::visit::{Visitor, walk_expr, walk_stmt};
use crate::middle::thir::{self, BindingKind, ThirProgram};
use crate::source::Span;
use crate::types::{Mutability, Type};

pub use entry::{is_entry_return_type, validate_entry_point};
use items::{FnItem, StructItems};
use resolve::{Decl, Resolver};
use scope::Scopes;

/// Type-checks `program`, a program of one file that imports nothing, for
/// `target` and returns its THIR.
///
/// `target` resolves the width of `usize`, `isize`, and pointers, which
/// literal range checks depend on.
pub fn check_program(program: &ast::Program, target: &TargetSpec) -> SemanticResult<ThirProgram> {
    EXPRESSION_CHECKS.set(0);
    if let Some(import) = program.imports.first() {
        return Err(SemanticError::ImportsInSingleFile { span: import.span });
    }
    let tree = ModuleTree::single(program.clone());
    check_modules(&tree, &[], target).map(|checked| checked.program)
}

/// A checked program, and what is worth a warning in it.
#[derive(Debug)]
pub struct Checked {
    pub program: ThirProgram,
    pub warnings: Vec<Warning>,
}

/// Type-checks every module of `tree` for `target` into one THIR program.
///
/// `std_exports` are the names std exports, to suggest the import of a
/// name that is not defined.
pub fn check_modules(
    tree: &ModuleTree,
    std_exports: &[String],
    target: &TargetSpec,
) -> SemanticResult<Checked> {
    let globals = GlobalCtxt::collect(tree, std_exports, target)?;
    let mut functions = IndexVec::with_capacity(globals.items.len());
    for def_id in globals.items.indices() {
        let function = FnCtxt::new(&globals, def_id).check_function()?;
        size::check_expressions(&globals.layouts, &function)?;
        functions.push(function);
    }
    let mut warnings = globals.resolver.unused_imports();
    let mut wide = WideProducts {
        target,
        warnings: Vec::new(),
    };
    for function in &functions {
        wide.visit_function(function);
    }
    warnings.append(&mut wide.warnings);
    Ok(Checked {
        program: ThirProgram {
            functions,
            entry: globals.entry,
            structs: Arc::new(globals.structs.table),
        },
        warnings,
    })
}

/// The widest integers multiplied without a warning.
const MAX_FAST_PRODUCT: u32 = 4096;

/// Collects a warning for every product of integers wider than
/// [`MAX_FAST_PRODUCT`] bits.
struct WideProducts<'a> {
    target: &'a TargetSpec,
    warnings: Vec<Warning>,
}

impl WideProducts<'_> {
    fn check(&mut self, op: BinOp, ty: &Type, span: Span) {
        let op = match op {
            BinOp::Mul => "*",
            BinOp::MulWrapping => "*%",
            BinOp::Pow => "**",
            _ => return,
        };
        if self.target.int_width(ty) > Some(MAX_FAST_PRODUCT) {
            self.warnings.push(Warning {
                code: "wide-multiplication",
                message: format!("compiling `{op}` on `{ty}` can take minutes"),
                span,
            });
        }
    }
}

impl<'thir> Visitor<'thir> for WideProducts<'_> {
    fn visit_stmt(&mut self, stmt: &'thir thir::Stmt) {
        if let thir::StmtKind::CompoundAssign { op, place, .. } = &stmt.kind {
            self.check(*op, &place.ty, stmt.span);
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'thir thir::Expr) {
        if let thir::ExprKind::Binary { op, .. } = &expr.kind {
            self.check(*op, &expr.ty, expr.span);
        }
        walk_expr(self, expr);
    }
}

/// The name of the receiver of a method. The parser spells the keyword
/// `self` as a variable of this name, which no declaration can use.
const SELF_NAME: &str = "self";

/// What `last` refers to in the innermost `[]` around it.
#[derive(Debug, Clone)]
pub(super) enum LastOf {
    /// An array of this type and length: `last` is a constant.
    Array(Type, u32),
    /// Elements whose length is known at runtime.
    Elements,
    /// Elements whose length is known at runtime, read by this `usize`
    /// expression wherever `last` is used: an index of an index list is
    /// evaluated outside its brackets.
    Length(crate::middle::thir::Expr),
}

thread_local! {
    static EXPRESSION_CHECKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many expressions the last [`check_program`] on this thread typed:
/// tests use it to show that the work grows with the size of the program,
/// whatever overload resolution tries.
#[doc(hidden)]
pub fn expression_checks() -> u64 {
    EXPRESSION_CHECKS.get()
}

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
        Type::Reference(..) if ty.is_view() => {
            "pass `s.pointer` and `s.length` as separate arguments".to_owned()
        }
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

/// An extern function's signature, as its conflict error shows it.
fn extern_signature(params: &[Type], return_ty: &Type) -> String {
    let params = params
        .iter()
        .map(Type::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!("fn({params}) -> {return_ty}")
}

fn c_integer_width(width: u32) -> u32 {
    [8, 16, 32, 64]
        .into_iter()
        .find(|&candidate| width <= candidate)
        .unwrap_or(64)
}

/// Checks that the functions of every overload set take different
/// parameter types, and gives each Xenon function of a set of two or more
/// its parameter types as a suffix of its symbol: `xe.std.io.print(i128)`.
/// An `extern fn` keeps its C name. Methods are keyed and named by their
/// parameters after the receiver: a call `x.f(..)` cannot tell `self` from
/// `&self`.
fn name_overloads(
    resolver: &Resolver<'_>,
    structs: &StructItems<'_>,
    items: &mut IndexVec<DefId, FnItem<'_>>,
    signatures: &IndexVec<DefId, Signature>,
) -> SemanticResult<()> {
    let free = resolver
        .namespaces
        .iter()
        .flat_map(|names| names.values())
        .filter_map(|entry| match &entry.decl {
            Decl::Fn(set) => Some(set),
            _ => None,
        });
    let members = structs
        .members
        .iter()
        .flat_map(|members| members.values())
        .filter_map(|entry| match &entry.member {
            items::Member::Functions(set) => Some(set),
            _ => None,
        });
    for set in free.chain(members) {
        if set.len() < 2 {
            continue;
        }
        let keys: Vec<&[Type]> = set
            .iter()
            .map(|&def| {
                let receiver = usize::from(items[def].receiver.is_some());
                &signatures[def].params[receiver..]
            })
            .collect();
        for (index, &def) in set.iter().enumerate() {
            if let Some(first) = keys[..index].iter().position(|key| *key == keys[index]) {
                let item = &items[def];
                return Err(SemanticError::DuplicateOverload {
                    name: item.symbol.clone(),
                    params: keys[index]
                        .iter()
                        .map(Type::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    first_span: items[set[first]].span,
                    span: item.span,
                });
            }
        }
        // When arguments of one overload's parameter types all pass in the
        // other too, the two may not be declared together.
        let hidden_by = |one: &[Type], other: &[Type]| {
            one.len() == other.len()
                && one
                    .iter()
                    .zip(other)
                    .all(|(from, to)| place::passes_as(from, to))
        };
        for (index, &def) in set.iter().enumerate() {
            for (&first, first_key) in set[..index].iter().zip(&keys) {
                let key = keys[index];
                let signature = |def: DefId, key: &[Type]| {
                    let params: Vec<String> = key.iter().map(Type::to_string).collect();
                    format!("{}({})", items[def].name, params.join(", "))
                };
                let (never, other) = if hidden_by(key, first_key) {
                    (signature(def, key), signature(first, first_key))
                } else if hidden_by(first_key, key) {
                    (signature(first, first_key), signature(def, key))
                } else {
                    continue;
                };
                return Err(SemanticError::OverloadNeverChosen {
                    never,
                    other,
                    first_span: items[first].span,
                    span: items[def].span,
                });
            }
        }
        for (&def, key) in set.iter().zip(&keys) {
            if items[def].is_extern {
                continue;
            }
            let suffix = key
                .iter()
                .map(|ty| mangled_type(ty, structs, resolver))
                .collect::<Vec<_>>()
                .join(",");
            let item = &mut items[def];
            item.link_name = format!("{}({suffix})", item.link_name);
        }
    }
    Ok(())
}

/// A type as an overload suffix writes it: as in source, without spaces
/// (`&mut_i32`, `(i32,u8)`), and a struct by its full module path
/// (`xe.app.geo.Rect`).
fn mangled_type(ty: &Type, structs: &StructItems<'_>, resolver: &Resolver<'_>) -> String {
    let inner = |ty: &Type| mangled_type(ty, structs, resolver);
    match ty {
        Type::Pointer(pointee, mutability) => {
            format!("*{}{}", mutability_prefix(*mutability), inner(pointee))
        }
        Type::Reference(referent, mutability) => match &**referent {
            Type::Elements(elem) => format!("[]{}{}", mutability_prefix(*mutability), inner(elem)),
            Type::Text => "str".to_owned(),
            _ => format!("&{}{}", mutability_prefix(*mutability), inner(referent)),
        },
        Type::Array(elem, len) => format!("[{len}]{}", inner(elem)),
        Type::Tuple(elems) if elems.len() == 1 => format!("({},)", inner(&elems[0])),
        Type::Tuple(elems) => format!(
            "({})",
            elems.iter().map(inner).collect::<Vec<_>>().join(",")
        ),
        Type::Struct(struct_ty) => {
            let module = structs.modules[struct_ty.id];
            let name = &structs
                .table
                .get(struct_ty.id)
                .expect("a declared struct")
                .name;
            let bare = name.rsplit('.').next().unwrap_or(name);
            format!("{}.{bare}", resolver.path(module).symbol_prefix())
        }
        other => other.to_string(),
    }
}

/// `mut_` for a mutable pointer or reference in a symbol, else nothing.
fn mutability_prefix(mutability: Mutability) -> &'static str {
    if mutability.is_mut() { "mut_" } else { "" }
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
    /// Every name of every module and file.
    resolver: Resolver<'a>,
    /// The function marked `#[entry]` in the entry file, if any.
    entry: Option<DefId>,
    structs: StructItems<'a>,
    layouts: Layouts,
    /// Every function, free or member of an `impl`.
    items: IndexVec<DefId, FnItem<'a>>,
    /// The functions other packages see.
    exported: std::collections::BTreeSet<DefId>,
}

impl<'a> GlobalCtxt<'a> {
    /// Collects the structs and assigns a [`DefId`] to every function:
    /// free functions in module then source order, then the members of
    /// `impl` blocks. Builds every file's scope, resolves the field types
    /// and signatures, and checks names and attributes.
    fn collect(
        tree: &'a ModuleTree,
        std_exports: &'a [String],
        target: &'a TargetSpec,
    ) -> SemanticResult<Self> {
        let mut resolver = Resolver::new(tree, std_exports);
        let mut structs = StructItems::default();
        structs.declare_all(&mut resolver)?;
        let (mut items, repeats) = StructItems::collect_free_functions(&mut resolver)?;
        resolver.add_children()?;
        resolver.build_apis()?;
        resolver.build_scopes()?;
        structs.define_all(&resolver)?;
        let layouts = Layouts::new(*target, &structs.table);
        structs.check_sizes(&layouts)?;
        structs.collect_members(&resolver, &mut items)?;
        let resolve = |module: ModuleId, ty: &ast::TypeExpr| -> SemanticResult<Type> {
            let resolved = structs.resolve(&resolver, module, ty)?;
            size::check_written(&layouts, ty, &resolved)?;
            Ok(resolved)
        };
        let mut signatures: IndexVec<DefId, Signature> = IndexVec::with_capacity(items.len());
        let mut entry: Option<DefId> = None;
        for function in items.iter() {
            let module = function.module;
            let resolve_all = |bindings: &[ast::Binding]| -> SemanticResult<Vec<Type>> {
                bindings.iter().map(|b| resolve(module, &b.ty)).collect()
            };
            // A method receives the value it is called on first.
            let mut params = Vec::with_capacity(function.params.len() + 1);
            if let (Some(owner), Some(receiver)) = (function.owner, function.receiver) {
                params.push(structs.receiver_ty(owner, receiver));
            }
            params.extend(resolve_all(function.params)?);
            let results = match function.property_ty {
                Some(ty) => vec![resolve(module, ty)?],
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
            let return_ty = match results.as_slice() {
                [] => Type::unit(),
                [single] => single.clone(),
                results => Type::Tuple(results.to_vec()),
            };
            // Several results are one tuple, which is not written.
            if let [first, .., last] = function.returns {
                size::check_size(&layouts, &return_ty, first.ty.span.to(last.ty.span))?;
            }
            let def_id = signatures.push(Signature {
                params,
                return_ty,
                results,
            });
            // Members are named within their struct, which checked them.
            if function.owner.is_some() {
                continue;
            }
            for attribute in function.attributes {
                if attribute.name != ENTRY_ATTRIBUTE {
                    return Err(SemanticError::UnknownAttribute {
                        name: attribute.name.clone(),
                        span: attribute.span,
                    });
                }
                // An `#[entry]` outside the entry file marks an ordinary
                // function: that file can be built as its own program.
                if module != tree.entry {
                    continue;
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
        name_overloads(&resolver, &structs, &mut items, &signatures)?;
        // Symbols are module paths and names joined by `.`, so two
        // spellings can meet: a property `g` of the struct `main` in the
        // entry file, also the module `main`, and a function `get` of
        // `main/g.xe` are both `xe.app.main.g.get`.
        let mut symbols: std::collections::HashMap<&str, DefId> = Default::default();
        for (def, item) in items.iter_enumerated() {
            if let Some(&first) = symbols.get(item.link_name.as_str()) {
                return Err(SemanticError::SymbolClash {
                    symbol: item.link_name.clone(),
                    first_span: items[first].span,
                    span: item.span,
                });
            }
            symbols.insert(&item.link_name, def);
        }

        // A C symbol declared again: its types, resolved in the scope of
        // its own file, must be those of the first declaration.
        for repeat in &repeats {
            // Its names, as the first declaration's are when its body is
            // checked.
            let function = repeat.function;
            for binding in function.params.iter().chain(&function.returns) {
                let Some(name) = &binding.name else {
                    continue;
                };
                resolve::check_not_root(name, binding.span)?;
                if let Some(first_span) = resolver.module_binding(repeat.module, name) {
                    return Err(SemanticError::VariableShadowsModule {
                        name: name.clone(),
                        first_span,
                        span: binding.span,
                    });
                }
            }
            let resolve_all = |bindings: &[ast::Binding]| -> SemanticResult<Vec<Type>> {
                bindings
                    .iter()
                    .map(|b| resolve(repeat.module, &b.ty))
                    .collect()
            };
            let params = resolve_all(&repeat.function.params)?;
            let return_ty = match resolve_all(&repeat.function.returns)?.as_slice() {
                [] => Type::unit(),
                [single] => single.clone(),
                results => Type::Tuple(results.to_vec()),
            };
            let first = &signatures[repeat.def];
            if first.params != params || first.return_ty != return_ty {
                return Err(SemanticError::ConflictingExtern {
                    name: repeat.function.name.clone(),
                    first_signature: extern_signature(&first.params, &first.return_ty),
                    signature: extern_signature(&params, &return_ty),
                    first_span: items[repeat.def].span,
                    span: repeat.function.span,
                });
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
        let exported = resolver.exported_functions(&structs, &items);
        Ok(Self {
            exported,
            target,
            signatures,
            resolver,
            entry,
            structs,
            layouts,
            items,
        })
    }

    /// Resolves a type written in a file of `module` to the type it names.
    fn resolve(&self, module: ModuleId, ty: &ast::TypeExpr) -> SemanticResult<Type> {
        let resolved = self.structs.resolve(&self.resolver, module, ty)?;
        size::check_written(&self.layouts, ty, &resolved)?;
        Ok(resolved)
    }

    /// What `name`, used at `span` in a file of `module`, denotes.
    fn lookup(&self, module: ModuleId, name: &str, span: Span) -> SemanticResult<Option<Decl>> {
        self.resolver.lookup(module, name, span)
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
    /// The module of its file, whose names it uses.
    module: ModuleId,
    return_ty: Type,
    /// The bindings of the named results, in order.
    named_returns: Vec<BindingId>,
    bindings: IndexVec<BindingId, thir::Binding>,
    scopes: Scopes,
    loops: Vec<LoopFrame>,
    /// The types of the bases of the `[]` being checked, innermost last,
    /// with their lengths: what `last` is the last index of.
    lasts: Vec<LastOf>,
    /// The loop variables that hold a copy of an array's element.
    element_copies: std::collections::BTreeSet<BindingId>,
    /// Whether an overload candidate is being tried: a string literal then
    /// fits `str` whatever its bytes, so that their validity never picks a
    /// candidate.
    speculating: bool,
    /// Whether the indices of an index list are being checked: `last` in
    /// them reads the length of their base again, see [`LastOf::Length`].
    index_list: bool,
    /// Whether the place being checked is the operand of an `@`: a range is
    /// then a slice, which only runs up. Not so for a range the operand
    /// goes through, as in `@a[i to j][0]`.
    slicing: bool,
    /// The parts of the arguments of the calls being resolved that have a
    /// type of their own, typed once: by the address of their syntax, and
    /// whether they were checked as a place (the operand of `@`).
    typed_once: std::collections::HashMap<(usize, bool), crate::middle::thir::Expr>,
}

impl<'g, 'a> FnCtxt<'g, 'a> {
    fn new(globals: &'g GlobalCtxt<'a>, def_id: DefId) -> Self {
        Self {
            globals,
            def_id,
            module: globals.items[def_id].module,
            return_ty: globals.signatures[def_id].return_ty.clone(),
            named_returns: Vec::new(),
            bindings: IndexVec::new(),
            scopes: Scopes::default(),
            loops: Vec::new(),
            lasts: Vec::new(),
            element_copies: std::collections::BTreeSet::new(),
            speculating: false,
            index_list: false,
            slicing: false,
            typed_once: std::collections::HashMap::new(),
        }
    }

    fn target(&self) -> &TargetSpec {
        self.globals.target
    }

    /// Resolves a type written in the function's file.
    fn resolve_ty(&self, ty: &ast::TypeExpr) -> SemanticResult<Type> {
        self.globals.resolve(self.module, ty)
    }

    /// What `name`, used at `span` in the function's file, denotes.
    fn lookup(&self, name: &str, span: Span) -> SemanticResult<Option<Decl>> {
        self.globals.lookup(self.module, name, span)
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
            params.push(self.declare_named(name, ty.clone(), BindingKind::Param, span)?);
        }
        for (param, ty) in function.params.iter().zip(param_tys) {
            params.push(self.declare(param, ty.clone(), BindingKind::Param)?);
        }
        let results = function.returns.iter().zip(&signature.results);
        for (result, ty) in results.filter(|(r, _)| r.name.is_some()) {
            let id = self.declare(result, ty.clone(), BindingKind::NamedReturn)?;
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
            is_exported: globals.exported.contains(&self.def_id),
            span: function.span,
        })
    }

    /// Creates a binding for `binding`, whose resolved type is `ty`, and
    /// brings it into scope.
    fn declare(
        &mut self,
        binding: &ast::Binding,
        ty: Type,
        kind: BindingKind,
    ) -> SemanticResult<BindingId> {
        let id = self.declare_named(binding.name.clone(), ty, kind, binding.span)?;
        if kind == BindingKind::Local {
            self.bindings[id].mutability = binding.mutability;
        }
        Ok(id)
    }

    /// Creates a binding called `name`, if it has a name, and brings it
    /// into scope.
    fn declare_named(
        &mut self,
        name: Option<String>,
        ty: Type,
        kind: BindingKind,
        span: Span,
    ) -> SemanticResult<BindingId> {
        if let Some(name) = &name {
            resolve::check_not_root(name, span)?;
        }
        // A name bound to a module in this file is a path's start: no
        // variable can take it.
        if let Some(name) = &name
            && let Some(first_span) = self.globals.resolver.module_binding(self.module, name)
        {
            return Err(SemanticError::VariableShadowsModule {
                name: name.clone(),
                first_span,
                span,
            });
        }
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
        Ok(id)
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
