//! Textual dumps of THIR, used by snapshot tests and debugging.
//!
//! Statements are printed one per line and expressions inline, in a syntax
//! close to the source but with everything type checking decided spelled
//! out: bindings print as `name@id`, literals carry their type, implicit
//! conversions appear as `as` casts, and reference reads appear as `(*r)`.

use std::fmt::{self, Write};

use crate::middle::ids::{BindingId, DefId};
use crate::middle::ops::IndirectionKind;
use crate::types::Type;

use super::{
    Block, ConditionPlacement, Expr, ExprKind, Function, Literal, LoopCondition, RangeEnd, Stmt,
    StmtKind, ThirProgram,
};

const INDENT: &str = "    ";

/// Writes every function of `program`, separated by blank lines.
pub fn write_thir_program(program: &ThirProgram, out: &mut dyn Write) -> fmt::Result {
    for (index, (def_id, _)) in program.functions.iter_enumerated().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        write_function(program, def_id, out)?;
    }
    Ok(())
}

/// Writes the function `def_id` of `program`.
pub fn write_function(program: &ThirProgram, def_id: DefId, out: &mut dyn Write) -> fmt::Result {
    let Some(function) = program.functions.get(def_id) else {
        return writeln!(out, "// unknown function {def_id}");
    };
    let mut printer = Printer {
        program,
        function,
        out,
        depth: 0,
    };
    printer.function(def_id)
}

/// Renders the whole program as a string.
pub fn thir_program_to_string(program: &ThirProgram) -> String {
    let mut out = String::new();
    // Formatting into a `String` cannot fail.
    let _ = write_thir_program(program, &mut out);
    out
}

struct Printer<'a> {
    program: &'a ThirProgram,
    function: &'a Function,
    out: &'a mut dyn Write,
    depth: usize,
}

impl Printer<'_> {
    fn function(&mut self, def_id: DefId) -> fmt::Result {
        let function = self.function;
        let entry = if self.program.entry == Some(def_id) {
            "#[entry] "
        } else {
            ""
        };
        write!(
            self.out,
            "// THIR for `{}` ({def_id})\n{entry}fn {}(",
            function.name, function.name
        )?;
        for (index, &param) in function.params.iter().enumerate() {
            if index > 0 {
                self.out.write_str(", ")?;
            }
            self.binding(param)?;
            write!(self.out, ": {}", function.bindings[param].ty)?;
        }
        write!(self.out, ") -> {}", function.return_ty)?;
        for (index, &named) in function.named_returns.iter().enumerate() {
            self.out.write_str(if index == 0 { " " } else { ", " })?;
            self.binding(named)?;
        }
        self.out.write_str(" ")?;
        self.block(&function.body)?;
        writeln!(self.out)
    }

    fn block(&mut self, block: &Block) -> fmt::Result {
        writeln!(self.out, "{{")?;
        self.depth += 1;
        for stmt in &block.stmts {
            self.stmt(stmt)?;
        }
        self.depth -= 1;
        self.indent()?;
        self.out.write_str("}")
    }

    fn stmt(&mut self, stmt: &Stmt) -> fmt::Result {
        self.indent()?;
        match &stmt.kind {
            StmtKind::Let { binding, init } => {
                self.out.write_str("let ")?;
                self.binding(*binding)?;
                write!(self.out, ": {}", self.function.bindings[*binding].ty)?;
                if let Some(init) = init {
                    self.out.write_str(" = ")?;
                    self.expr(init)?;
                }
            }
            StmtKind::Expr(expr) => self.expr(expr)?,
            StmtKind::Assign { place, value } => {
                self.expr(place)?;
                self.out.write_str(" = ")?;
                self.expr(value)?;
            }
            StmtKind::CopyElements { dst, src, overlap } => {
                self.expr(dst)?;
                self.out.write_str(" = ")?;
                self.expr(src)?;
                write!(self.out, " [copy, overlap {overlap:?}]")?;
            }
            StmtKind::CompoundAssign { op, place, value } => {
                self.expr(place)?;
                write!(self.out, " {}= ", op.name())?;
                self.expr(value)?;
            }
            StmtKind::Return(value) => {
                self.out.write_str("return ")?;
                self.expr(value)?;
            }
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.out.write_str("if ")?;
                self.expr(condition)?;
                self.out.write_str(" ")?;
                self.block(then_block)?;
                if let Some(else_block) = else_block {
                    self.out.write_str(" else ")?;
                    self.block(else_block)?;
                }
                return writeln!(self.out);
            }
            StmtKind::Loop {
                label,
                condition,
                increment,
                body,
            } => {
                self.loop_stmt(label.as_deref(), condition.as_deref(), body)?;
                if let Some(increment) = increment {
                    self.out.write_str(" step ")?;
                    self.block(increment)?;
                }
                return writeln!(self.out);
            }
            StmtKind::Element { index, value } => {
                self.out.write_str("element[")?;
                self.binding(*index)?;
                self.out.write_str("] = ")?;
                self.expr(value)?;
            }
            StmtKind::Break(label) => {
                self.out.write_str("break")?;
                if let Some(label) = label {
                    write!(self.out, " {label}")?;
                }
            }
            StmtKind::Continue(label) => {
                self.out.write_str("continue")?;
                if let Some(label) = label {
                    write!(self.out, " {label}")?;
                }
            }
        }
        writeln!(self.out, ";")
    }

    fn expr(&mut self, expr: &Expr) -> fmt::Result {
        match &expr.kind {
            ExprKind::Literal(literal) => match literal {
                Literal::Bool(value) => write!(self.out, "{value}"),
                Literal::Int(value) => write!(self.out, "{value}_{}", expr.ty),
                Literal::Float(value) => write!(self.out, "{value:?}_{}", expr.ty),
                Literal::Address(value) => write!(self.out, "(@{value:#x} as {})", expr.ty),
                Literal::Bytes(bytes) => {
                    write!(
                        self.out,
                        "({:?} as {})",
                        String::from_utf8_lossy(bytes),
                        expr.ty
                    )
                }
            },
            ExprKind::Binding(binding) => self.binding(*binding),
            ExprKind::Deref(operand) => {
                self.out.write_str("(*")?;
                self.expr(operand)?;
                self.out.write_str(")")
            }
            ExprKind::Field { base, index } => {
                self.expr(base)?;
                write!(self.out, ".{index}")
            }
            ExprKind::Index { base, index } => {
                self.expr(base)?;
                self.out.write_str("[")?;
                self.expr(index)?;
                self.out.write_str("]")
            }
            ExprKind::Walk {
                hull,
                step,
                descending,
                ..
            } => {
                self.out
                    .write_str(if *descending { "down(" } else { "up(" })?;
                self.expr(hull)?;
                if let Some(step) = step {
                    self.out.write_str(" by ")?;
                    self.expr(step)?;
                }
                self.out.write_str(")")
            }
            ExprKind::Range {
                base, start, end, ..
            } => {
                self.expr(base)?;
                self.out.write_str("[")?;
                self.expr(start)?;
                match end {
                    RangeEnd::Exclusive(end) => {
                        self.out.write_str(" until ")?;
                        self.expr(end)?;
                    }
                    RangeEnd::Inclusive(end) => {
                        self.out.write_str(" to ")?;
                        self.expr(end)?;
                    }
                    RangeEnd::Length => self.out.write_str(" to last")?,
                }
                self.out.write_str("]")
            }
            ExprKind::LastIndex { .. } => self.out.write_str("last"),
            ExprKind::ArrayLength { length, .. } => write!(self.out, "{length}_{}", expr.ty),
            ExprKind::Struct { fields } => {
                let def = match &expr.ty {
                    Type::Struct(struct_ty) => self.program.structs.get(struct_ty.id),
                    _ => None,
                };
                write!(self.out, "{}(", expr.ty)?;
                for (position, (index, value)) in fields.iter().enumerate() {
                    if position > 0 {
                        self.out.write_str(", ")?;
                    }
                    match def.and_then(|def| def.fields.get(*index as usize)) {
                        Some(field) => write!(self.out, "{} = ", field.name)?,
                        None => write!(self.out, ".{index} = ")?,
                    }
                    self.expr(value)?;
                }
                self.out.write_str(")")
            }
            ExprKind::Repeat { value } => {
                self.out.write_str("[")?;
                self.expr(value)?;
                match &expr.ty {
                    Type::Array(_, len) => write!(self.out, " repeat {len}]"),
                    _ => self.out.write_str(" repeat ?]"),
                }
            }
            ExprKind::Comprehension(block) => {
                self.out.write_str("array ")?;
                self.block(block)
            }
            ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
                let array = matches!(expr.kind, ExprKind::Array(_));
                self.out.write_str(if array { "[" } else { "(" })?;
                for (index, elem) in elems.iter().enumerate() {
                    if index > 0 {
                        self.out.write_str(", ")?;
                    }
                    self.expr(elem)?;
                }
                self.out.write_str(if array {
                    "]"
                } else if elems.len() == 1 {
                    ",)"
                } else {
                    ")"
                })
            }
            ExprKind::AddressOf { kind, place, .. } => {
                self.out.write_str(match kind {
                    IndirectionKind::Pointer => "&raw ",
                    IndirectionKind::Reference => "&",
                })?;
                if expr.ty.indirect_mutability().is_some_and(|m| m.is_mut()) {
                    self.out.write_str("mut ")?;
                }
                self.expr(place)
            }
            ExprKind::Unary { op, operand } => {
                write!(self.out, "{}(", op.name())?;
                self.expr(operand)?;
                self.out.write_str(")")
            }
            ExprKind::Binary { op, lhs, rhs } => {
                write!(self.out, "{}(", op.name())?;
                self.expr(lhs)?;
                self.out.write_str(", ")?;
                self.expr(rhs)?;
                self.out.write_str(")")
            }
            ExprKind::Logical { op, lhs, rhs } => {
                write!(self.out, "Logical{}(", op.name())?;
                self.expr(lhs)?;
                self.out.write_str(", ")?;
                self.expr(rhs)?;
                self.out.write_str(")")
            }
            ExprKind::Cast { kind, operand } => {
                self.out.write_str("(")?;
                self.expr(operand)?;
                write!(self.out, " as {} [{kind:?}])", expr.ty)
            }
            ExprKind::Call { callee, args } => {
                let name = self
                    .program
                    .functions
                    .get(*callee)
                    .map_or_else(|| callee.to_string(), |f| f.name.clone());
                write!(self.out, "{name}(")?;
                for (index, arg) in args.iter().enumerate() {
                    if index > 0 {
                        self.out.write_str(", ")?;
                    }
                    self.expr(arg)?;
                }
                self.out.write_str(")")
            }
            ExprKind::If {
                condition,
                then_expr,
                else_expr,
            } => {
                self.out.write_str("(if ")?;
                self.expr(condition)?;
                self.out.write_str(" { ")?;
                self.expr(then_expr)?;
                self.out.write_str(" } else { ")?;
                self.expr(else_expr)?;
                self.out.write_str(" })")
            }
        }
    }

    fn loop_stmt(
        &mut self,
        label: Option<&str>,
        condition: Option<&LoopCondition>,
        body: &Block,
    ) -> fmt::Result {
        if let Some(label) = label {
            write!(self.out, "{label}: ")?;
        }
        match condition {
            Some(condition) if condition.placement == ConditionPlacement::Before => {
                self.out.write_str(keyword(condition))?;
                self.out.write_str(" ")?;
                self.expr(&condition.expr)?;
                self.out.write_str(" ")?;
                self.block(body)
            }
            Some(condition) => {
                self.out.write_str("do ")?;
                self.block(body)?;
                write!(self.out, " {} ", keyword(condition))?;
                self.expr(&condition.expr)
            }
            None => {
                self.out.write_str("loop ")?;
                self.block(body)
            }
        }
    }

    fn binding(&mut self, binding: BindingId) -> fmt::Result {
        let name = self
            .function
            .bindings
            .get(binding)
            .and_then(|data| data.name.as_deref())
            .unwrap_or("_");
        write!(self.out, "{name}@{binding}")
    }

    fn indent(&mut self) -> fmt::Result {
        for _ in 0..self.depth {
            self.out.write_str(INDENT)?;
        }
        Ok(())
    }
}

fn keyword(condition: &LoopCondition) -> &'static str {
    if condition.continue_if {
        "while"
    } else {
        "until"
    }
}
