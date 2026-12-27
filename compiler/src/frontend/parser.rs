use crate::error::{ParseError, ParseResult, TypeError};
use crate::frontend::ast::{
    Attribute, BinOp, Binding, Comprehension, ComprehensionHeader, Export, Expr, ExprKind,
    FieldDecl, ForClause, ForHeader, ForIterable, Function, Ident, ImplBlock, ImplMember, Import,
    ImportKind, ImportedName, IncDecOp, Label, LoopCondition, MethodCall, ModulePath, NamedArg,
    Pattern, Program, PropertyDecl, RangeExpr, RangeStep, Receiver, Stmt, StmtKind, StructDecl,
    TypeExpr, TypeExprKind, UnaryOp,
};
use crate::frontend::precedence::{AS_BP, OpInfo, PLACE_PREFIX_BP, infix_info};
use crate::frontend::tokens::{Span, Token, TokenKind};
use crate::types::{Mutability, Type};

/// The error for a loop used as a value, or a value after `break`.
const LOOP_VALUE: &str =
    "loops don't produce values; assign a variable or return from a helper function";

/// A simple statement's trailing `if c` or `unless c`.
struct TrailingCondition {
    inverted: bool,
    condition: Expr,
    /// End of the statement the condition guards.
    guarded_end: usize,
}

/// An expression that may end with a statement's trailing condition.
struct Guarded {
    expr: Expr,
    trailing: Option<TrailingCondition>,
    /// Whether `expr` is a conditional expression `a if c else b` written
    /// without parentheses.
    bare_ternary: bool,
}

/// A statement-level list of expressions, `a, b, ..`.
struct ExprList {
    /// The single expression, or a [`ExprKind::Tuple`] of several.
    expr: Expr,
    trailing: Option<TrailingCondition>,
    /// Whether the list had more than one element.
    is_list: bool,
}

/// How the names of one `let` list get their types, as seen so far.
struct ListTypes {
    /// The type of the first pattern, if it declares a variable: the type
    /// later lone names share.
    first: Option<TypeExpr>,
    /// Whether a later name took the type of the first.
    shared: bool,
    /// Whether a later name has a type of its own.
    own: bool,
}

impl ListTypes {
    /// The state after `first`, the first pattern of a list.
    fn new(first: &Pattern) -> Self {
        Self {
            first: match first {
                Pattern::Binding(binding) => Some(binding.ty.clone()),
                Pattern::Tuple(..) | Pattern::Wildcard(_) => None,
            },
            shared: false,
            own: false,
        }
    }
}

pub struct Parser<'a> {
    tokens: &'a [Token],
    position: usize,
    /// Where the file starts in its source map: the end of input of a file
    /// without tokens.
    base: usize,
}

impl<'a> Parser<'a> {
    pub fn new(tokens: &'a [Token]) -> Self {
        Self::with_base(tokens, 0)
    }

    /// A parser for the tokens of a file whose first byte is at offset
    /// `base` of its source map.
    pub fn with_base(tokens: &'a [Token], base: usize) -> Self {
        Self {
            tokens,
            position: 0,
            base,
        }
    }

    fn eof_span(&self) -> Span {
        let end = self.tokens.last().map_or(self.base, |t| t.span.end);
        Span::new(end, end)
    }

    fn error(&self, message: impl Into<String>) -> ParseError {
        let span = self
            .peek()
            .map(|t| t.span)
            .unwrap_or_else(|| self.eof_span());
        ParseError::new(message, span)
    }

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.position)
    }

    /// Whether the next token is `kind`.
    fn at(&self, kind: TokenKind) -> bool {
        self.peek().is_some_and(|t| t.kind == kind)
    }

    /// Consumes the next token if it is `kind`.
    fn eat(&mut self, kind: TokenKind) -> bool {
        let found = self.at(kind);
        if found {
            self.position += 1;
        }
        found
    }

    fn advance(&mut self) -> Option<&'a Token> {
        if self.position < self.tokens.len() {
            let idx = self.position;
            self.position += 1;
            Some(&self.tokens[idx])
        } else {
            None
        }
    }

    /// Returns the span of the most recently consumed token.
    fn prev_span(&self) -> Span {
        if self.position > 0 {
            self.tokens[self.position - 1].span
        } else {
            Span::ZERO
        }
    }

    /// Creates a span from `start` to the end of the most recently consumed token.
    fn span_since(&self, start: usize) -> Span {
        Span {
            start,
            end: self.prev_span().end,
        }
    }

    fn expect(&mut self, kinds: impl AsRef<[TokenKind]>) -> ParseResult<&'a Token> {
        let kinds = kinds.as_ref();
        let description = if kinds.len() == 1 {
            format!("{:?}", kinds[0])
        } else {
            format!("one of {:?}", kinds)
        };
        match self.peek() {
            Some(t) if kinds.contains(&t.kind) => {
                self.advance();
                Ok(t)
            }
            Some(t) => Err(ParseError::new(
                format!("Expected {}, found {:?}", description, t.kind),
                t.span,
            )),
            None => Err(self.error(format!("Expected {}, found end of input", description))),
        }
    }

    pub fn parse_program(&mut self) -> ParseResult<Program> {
        let mut program = Program::default();
        // Where the first declaration other than an import starts.
        let mut first_declaration: Option<Span> = None;
        while let Some(token) = self.peek() {
            if self.at(TokenKind::Import) || self.at_from() {
                let import = self.parse_import()?;
                if first_declaration.is_some() {
                    return Err(ParseError::new(
                        "imports must come before every other declaration of the file",
                        import.span,
                    ));
                }
                program.imports.push(import);
                continue;
            }
            first_declaration.get_or_insert(token.span);
            if self.at(TokenKind::Export) {
                program.exports.extend(self.parse_export()?);
                continue;
            }
            if self.at(TokenKind::Let) || self.at(TokenKind::Var) {
                return Err(self.error(
                    "module-level `let` and `var` (globals) are not supported yet; \
                     declare the variable inside a function",
                ));
            }
            let attributes = self.parse_attributes()?;
            let pub_span = self.at(TokenKind::Pub).then(|| self.peek_span());
            let is_pub = self.eat(TokenKind::Pub);
            if !attributes.is_empty() && !self.at(TokenKind::Fn) {
                let span = attributes.last().unwrap().span;
                return Err(ParseError::new(
                    "attributes must be followed by a function definition",
                    span,
                ));
            }
            if let Some(pub_span) = pub_span {
                let misplaced = if self.at(TokenKind::Impl) {
                    Some("`pub` goes on the members of an `impl`, not on the `impl` itself")
                } else if self.at(TokenKind::Import) || self.at_from() {
                    Some("an import cannot be `pub`: it only names something in its own file")
                } else if self.at(TokenKind::Export) {
                    Some("an `export` line is already public: remove the `pub`")
                } else {
                    None
                };
                if let Some(message) = misplaced {
                    return Err(ParseError::new(message, pub_span));
                }
            }
            if self.at(TokenKind::Struct) {
                let mut decl = self.parse_struct()?;
                decl.is_pub = is_pub;
                program.structs.push(decl);
            } else if self.at(TokenKind::Impl) {
                program.impls.push(self.parse_impl()?);
            } else if self.eat(TokenKind::Extern) {
                if !attributes.is_empty() {
                    return Err(ParseError::new(
                        "attributes cannot be applied to an extern declaration",
                        attributes[0].span,
                    ));
                }
                let mut function = self.parse_function(Vec::new(), false, true)?;
                function.is_pub = is_pub;
                program.functions.push(function);
            } else {
                let mut function = self.parse_function(attributes, false, false)?;
                function.is_pub = is_pub;
                program.functions.push(function);
            }
        }
        Ok(program)
    }

    /// The span of the next token, or of the end of input.
    fn peek_span(&self) -> Span {
        self.peek()
            .map_or_else(|| self.eof_span(), |token| token.span)
    }

    /// Whether the next token is the `from` that starts an import. `from`
    /// is a keyword only there, so it can still name a field or variable:
    /// no declaration starts with a name.
    fn at_from(&self) -> bool {
        self.peek()
            .is_some_and(|t| t.kind == TokenKind::Ident && t.ident_value().ok() == Some("from"))
    }

    /// The name of a member at the next token, if there is one: a name, or
    /// a keyword, which can name a field or a method.
    fn peek_member_name(&self) -> Option<Ident> {
        let token = self.peek()?;
        let name = match token.kind {
            TokenKind::Ident => token.ident_value().ok()?,
            kind => kind.keyword()?,
        };
        Some(Ident {
            name: name.to_owned(),
            span: token.span,
        })
    }

    /// Parses the name of a member, for `what` in the error if there is
    /// none: a name or a keyword.
    fn parse_member_name(&mut self, what: &str) -> ParseResult<Ident> {
        match self.peek_member_name() {
            Some(name) => {
                self.advance();
                Ok(name)
            }
            None => self.parse_ident(what),
        }
    }

    /// Parses a name, for `what` in the error if there is none.
    fn parse_ident(&mut self, what: &str) -> ParseResult<Ident> {
        match self.peek() {
            Some(token) if token.kind == TokenKind::Ident => {
                self.advance();
                Ok(Ident {
                    name: token.ident_value()?.to_owned(),
                    span: token.span,
                })
            }
            Some(token) => Err(ParseError::new(
                format!("expected {what}, found {:?}", token.kind),
                token.span,
            )),
            None => Err(self.error(format!("expected {what}, found end of input"))),
        }
    }

    /// Parses a module path, `net.http`.
    fn parse_module_path(&mut self) -> ParseResult<ModulePath> {
        let mut segments = vec![self.parse_ident("a module name")?];
        while self.eat(TokenKind::Period) {
            segments.push(self.parse_ident("a module name after `.`")?);
        }
        let span = segments[0]
            .span
            .to(segments.last().expect("one segment").span);
        Ok(ModulePath { segments, span })
    }

    /// Parses `as <name>` if it comes next.
    fn parse_alias(&mut self) -> ParseResult<Option<Ident>> {
        if self.eat(TokenKind::As) {
            return self.parse_ident("a name after `as`").map(Some);
        }
        Ok(None)
    }

    /// Parses `import <path> [as <name>];` or
    /// `from <path> import <name> [as <name>], ..;` or `from <path> import *;`.
    ///
    /// An import ends at its `;`, so a list may span lines, and may end
    /// with a comma.
    fn parse_import(&mut self) -> ParseResult<Import> {
        let start = self.peek().expect("an import starts here").span.start;
        if self.eat(TokenKind::Import) {
            let path = self.parse_module_path()?;
            let alias = self.parse_alias()?;
            self.expect_semicolon_after(alias.as_ref().unwrap_or(path.segments.last().unwrap()))?;
            return Ok(Import {
                path,
                kind: ImportKind::Module { alias },
                span: self.span_since(start),
            });
        }
        self.advance(); // `from`
        let path = self.parse_module_path()?;
        self.expect(TokenKind::Import)?;
        if let Some(star) = self.peek().filter(|t| t.kind == TokenKind::Star) {
            self.advance();
            if self.at(TokenKind::Comma) {
                return Err(self.error(
                    "`*` imports every name already: it cannot be listed with other names",
                ));
            }
            self.expect(TokenKind::Semicolon)?;
            return Ok(Import {
                path,
                kind: ImportKind::Glob(star.span),
                span: self.span_since(start),
            });
        }
        let mut names = Vec::new();
        loop {
            if self.at(TokenKind::Star) {
                return Err(self.error(
                    "`*` imports every name already: it cannot be listed with other names",
                ));
            }
            let name = self.parse_ident("a name to import")?;
            let alias = self.parse_alias()?;
            let last = alias.clone().unwrap_or_else(|| name.clone());
            names.push(ImportedName { name, alias });
            if self.eat(TokenKind::Semicolon) {
                break;
            }
            if !self.eat(TokenKind::Comma) {
                return Err(self.after_error(&last));
            }
            // A trailing comma before the `;`.
            if self.eat(TokenKind::Semicolon) {
                break;
            }
        }
        Ok(Import {
            path,
            kind: ImportKind::Names(names),
            span: self.span_since(start),
        })
    }

    /// The error for a list item not followed by `,` or `;`. It points
    /// just after the item, where the separator is missing, rather than at
    /// whatever the next line starts with.
    fn after_error(&self, last: &Ident) -> ParseError {
        ParseError::new(
            format!("expected `,` or `;` after `{}`", last.name),
            Span::new(last.span.end, last.span.end),
        )
    }

    /// Expects the `;` that ends a declaration after `last`.
    fn expect_semicolon_after(&mut self, last: &Ident) -> ParseResult<()> {
        if self.eat(TokenKind::Semicolon) {
            return Ok(());
        }
        Err(ParseError::new(
            format!("expected `;` after `{}`", last.name),
            Span::new(last.span.end, last.span.end),
        ))
    }

    /// Parses `export <name> [as <name>], ... from <path>;`: one
    /// [`Export`] per name. Like an import list, the list may span lines
    /// and end with a comma before `from`.
    fn parse_export(&mut self) -> ParseResult<Vec<Export>> {
        let start = self.expect(TokenKind::Export)?.span.start;
        let mut names = Vec::new();
        loop {
            if self.at(TokenKind::Star) {
                return Err(self.error("there is no `export *`: export each name"));
            }
            let name = self.parse_ident("a name to export")?;
            let alias = self.parse_alias()?;
            let last = alias.clone().unwrap_or_else(|| name.clone());
            names.push((name, alias));
            if self.at_from() {
                break;
            }
            if !self.eat(TokenKind::Comma) {
                return Err(ParseError::new(
                    format!("expected `,` or `from` after `{}`", last.name),
                    Span::new(last.span.end, last.span.end),
                ));
            }
            // A trailing comma before `from`.
            if self.at_from() {
                break;
            }
        }
        self.advance();
        let from = self.parse_module_path()?;
        self.expect_semicolon_after(from.segments.last().expect("one segment"))?;
        let span = self.span_since(start);
        Ok(names
            .into_iter()
            .map(|(name, alias)| Export {
                name,
                alias,
                from: from.clone(),
                span,
            })
            .collect())
    }

    /// Parses `impl <name> { <functions> }`.
    fn parse_impl(&mut self) -> ParseResult<ImplBlock> {
        let start = self.expect(TokenKind::Impl)?.span.start;
        let target_token = self.expect(TokenKind::Ident)?;
        if self.at(TokenKind::Period) {
            return Err(ParseError::new(
                "an `impl` must be in the module of its type: name the type without a path",
                target_token.span,
            ));
        }
        self.expect(TokenKind::LBrace)?;
        let mut members = Vec::new();
        while !self.at(TokenKind::RBrace) {
            let is_pub = self.eat(TokenKind::Pub);
            members.push(if self.at(TokenKind::Fn) {
                let mut function = self.parse_function(Vec::new(), true, false)?;
                function.is_pub = is_pub;
                ImplMember::Function(function)
            } else {
                let mut property = self.parse_property()?;
                property.is_pub = is_pub;
                ImplMember::Property(property)
            });
        }
        self.expect(TokenKind::RBrace)?;
        Ok(ImplBlock {
            target: target_token.ident_value()?.to_string(),
            target_span: target_token.span,
            members,
            span: self.span_since(start),
        })
    }

    /// Parses `struct <name> { <type> <name>; .. }`.
    fn parse_struct(&mut self) -> ParseResult<StructDecl> {
        let start = self.expect(TokenKind::Struct)?.span.start;
        let name_token = self.expect(TokenKind::Ident)?;
        self.expect(TokenKind::LBrace)?;
        let mut fields = Vec::new();
        while !self.at(TokenKind::RBrace) {
            let is_pub = self.eat(TokenKind::Pub);
            let binding = self.parse_member_binding()?;
            self.expect(TokenKind::Semicolon)?;
            fields.push(FieldDecl {
                ty: binding.ty,
                name: binding.name.unwrap_or_default(),
                is_pub,
                span: binding.span,
            });
        }
        self.expect(TokenKind::RBrace)?;
        Ok(StructDecl {
            name: name_token.ident_value()?.to_string(),
            name_span: name_token.span,
            fields,
            is_pub: false,
            span: self.span_since(start),
        })
    }

    fn parse_attributes(&mut self) -> ParseResult<Vec<Attribute>> {
        let mut attrs = Vec::new();
        while self.at(TokenKind::Hash) {
            let hash_token = self.expect(TokenKind::Hash)?;
            let start = hash_token.span.start;
            self.expect(TokenKind::LBracket)?;
            let name_token = self.expect(TokenKind::Ident)?;
            let name = name_token.ident_value()?.to_string();
            self.expect(TokenKind::RBracket)?;
            attrs.push(Attribute {
                name,
                span: self.span_since(start),
            });
        }
        Ok(attrs)
    }

    /// Parses the property `<type> <name> { <body> }`.
    fn parse_property(&mut self) -> ParseResult<PropertyDecl> {
        let binding = self.parse_member_binding()?;
        let name_span = self.prev_span();
        let body = self.parse_block()?;
        Ok(PropertyDecl {
            ty: binding.ty,
            name: binding.name.unwrap_or_default(),
            name_span,
            body,
            is_pub: false,
            span: self.span_since(binding.span.start),
        })
    }

    /// Parses a function. `in_impl` allows a `self` or `&self` receiver as
    /// its first parameter.
    fn parse_function(
        &mut self,
        attributes: Vec<Attribute>,
        in_impl: bool,
        is_extern: bool,
    ) -> ParseResult<Function> {
        let fn_token = self.expect(TokenKind::Fn)?;
        let start = fn_token.span.start;
        // A method may take a keyword's name: it is only ever called
        // after `.`.
        let name = if in_impl {
            self.parse_member_name("a function name")?.name
        } else {
            self.expect(TokenKind::Ident)?.ident_value()?.to_string()
        };

        self.expect(TokenKind::LParen)?;
        let receiver = if in_impl {
            self.parse_receiver()?
        } else {
            None
        };
        let params = self.parse_params(receiver.is_some(), is_extern)?;
        self.expect(TokenKind::RParen)?;

        // Without `->`, the function returns `()`.
        let returns = if self.eat(TokenKind::Arrow) {
            self.parse_return_list()?
        } else {
            Vec::new()
        };

        let body = if is_extern {
            self.expect(TokenKind::Semicolon)?;
            Vec::new()
        } else {
            self.parse_block()?
        };

        Ok(Function {
            name,
            params,
            returns,
            body,
            is_extern,
            is_pub: false,
            attributes,
            receiver,
            span: self.span_since(start),
        })
    }

    /// Parses the `self` or `&self` that may start the parameters of a
    /// method.
    fn parse_receiver(&mut self) -> ParseResult<Option<Receiver>> {
        let Some(first) = self.peek() else {
            return Ok(None);
        };
        if first.kind == TokenKind::Ampersand && self.self_after_ampersand() {
            self.advance();
            let mutability = self.parse_mutability();
            let self_token = self.expect(TokenKind::SelfValue)?;
            return Ok(Some(Receiver::Reference(
                mutability,
                first.span.to(self_token.span),
            )));
        }
        if self.eat(TokenKind::SelfValue) {
            return Ok(Some(Receiver::Value(first.span)));
        }
        Ok(None)
    }

    /// Whether the `&` at the current position starts `&self` or
    /// `&mut self`.
    fn self_after_ampersand(&self) -> bool {
        let offset = if self.nth_is(1, TokenKind::Mut) { 2 } else { 1 };
        self.nth_is(offset, TokenKind::SelfValue)
    }

    fn parse_type(&mut self) -> ParseResult<TypeExpr> {
        let token = self.peek().ok_or_else(|| self.error("expected type"))?;
        let start = token.span.start;
        let kind = match token.kind {
            TokenKind::LBracket if self.nth_is(1, TokenKind::RBracket) => {
                self.advance();
                self.advance();
                let mutability = self.parse_mutability();
                TypeExprKind::Slice(Box::new(self.parse_type()?), mutability)
            }
            TokenKind::LBracket => {
                self.advance();
                let length = self.expect(TokenKind::Int)?;
                let length = u32::try_from(length.int_value()?).map_err(|_| {
                    ParseError::new(
                        "array length must be an integer from 0 to 4294967295",
                        length.span,
                    )
                })?;
                self.expect(TokenKind::RBracket)?;
                TypeExprKind::Array(Box::new(self.parse_type()?), length)
            }
            TokenKind::Star => {
                self.advance();
                let mutability = self.parse_mutability();
                TypeExprKind::Pointer(Box::new(self.parse_type()?), mutability)
            }
            TokenKind::Pow => {
                // `**T` lexes as one token: a pointer to a pointer. A `mut`
                // after it belongs to the second `*`, the one right before
                // it: `**mut T` is a `*` to a `*mut T`.
                self.advance();
                let mutability = self.parse_mutability();
                let inner = self.parse_type()?;
                let inner = TypeExpr {
                    span: self.span_since(start + 1),
                    kind: TypeExprKind::Pointer(Box::new(inner), mutability),
                };
                TypeExprKind::Pointer(Box::new(inner), Mutability::Not)
            }
            TokenKind::Ampersand => {
                self.advance();
                let mutability = self.parse_mutability();
                TypeExprKind::Reference(Box::new(self.parse_type()?), mutability)
            }
            TokenKind::Mut => {
                return Err(ParseError::new(
                    "`mut` goes after the `&` or `*` it modifies: write `&mut T` or `*mut T`",
                    token.span,
                ));
            }
            TokenKind::LParen => {
                // `()` is unit, `(T)` is `T`, `(T,)` and `(T, U, ..)` are tuples.
                self.advance();
                if self.eat(TokenKind::RParen) {
                    TypeExprKind::Tuple(Vec::new())
                } else {
                    let first = self.parse_type()?;
                    if self.eat(TokenKind::RParen) {
                        return Ok(first);
                    }
                    self.expect([TokenKind::Comma, TokenKind::RParen])?;
                    let mut elems = vec![first];
                    while !self.at(TokenKind::RParen) {
                        elems.push(self.parse_type()?);
                        if !self.eat(TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(TokenKind::RParen)?;
                    TypeExprKind::Tuple(elems)
                }
            }
            TokenKind::Ident => {
                let token = self.expect(TokenKind::Ident)?;
                let name = token.ident_value()?;
                // `i32.Rect` is a path whatever its first name spells.
                let dotted = self.at(TokenKind::Period) && self.nth_is(1, TokenKind::Ident);
                match name.parse::<Type>() {
                    Ok(ty) if !dotted => TypeExprKind::Primitive(ty),
                    // `geo.Rect`: a type named through modules. Whether
                    // the program defines it is for the type checker.
                    _ if dotted => {
                        let mut segments = vec![name.to_owned()];
                        while self.at(TokenKind::Period) && self.nth_is(1, TokenKind::Ident) {
                            self.advance();
                            let segment = self.expect(TokenKind::Ident)?;
                            segments.push(segment.ident_value()?.to_owned());
                        }
                        TypeExprKind::Path(segments)
                    }
                    Ok(_) => unreachable!("an undotted built-in type is primitive"),
                    Err(TypeError::Unknown(_)) => TypeExprKind::Named(name.to_owned()),
                    Err(error) => return Err(ParseError::new(error.to_string(), token.span)),
                }
            }
            _ => {
                return Err(ParseError::new(
                    format!("expected type, found {:?}", token.kind),
                    token.span,
                ));
            }
        };
        Ok(TypeExpr {
            kind,
            span: self.span_since(start),
        })
    }

    /// Parses the `mut` that may follow a `&` or `*`.
    fn parse_mutability(&mut self) -> Mutability {
        if self.eat(TokenKind::Mut) {
            Mutability::Mut
        } else {
            Mutability::Not
        }
    }

    fn parse_expression(&mut self) -> ParseResult<Expr> {
        match self.parse_guarded_expression()? {
            (expr, None) => Ok(expr),
            (_, Some(_)) => Err(self.error("expected `else` to complete the `if` expression")),
        }
    }

    /// Parses an expression that may end with a simple statement's trailing
    /// `if c` (an `if` without `else`), returned alongside it.
    ///
    /// An `if c` is first read as a trailing condition and becomes a ternary
    /// once `else` follows, so every condition is parsed exactly once.
    fn parse_guarded_expression(&mut self) -> ParseResult<(Expr, Option<TrailingCondition>)> {
        let guarded = self.parse_guarded()?;
        Ok((guarded.expr, guarded.trailing))
    }

    /// [`Self::parse_guarded_expression`], also reporting whether the
    /// expression is an unparenthesized conditional expression.
    fn parse_guarded(&mut self) -> ParseResult<Guarded> {
        let then_branch = self.parse_expr(0)?;
        if !self.at(TokenKind::If) {
            return Ok(Guarded {
                expr: then_branch,
                trailing: None,
                bare_ternary: false,
            });
        }
        let trailing = self
            .parse_trailing_condition()?
            .expect("an `if` starts a trailing condition");
        if !self.eat(TokenKind::Else) {
            return Ok(Guarded {
                expr: then_branch,
                trailing: Some(trailing),
                bare_ternary: false,
            });
        }
        // Right-associative: `a if b else c if d else e` nests in the else
        // branch, which also carries a trailing condition up to the statement.
        let (else_branch, trailing_after) = self.parse_guarded_expression()?;
        let ternary = Expr {
            span: Span {
                start: then_branch.span.start,
                end: else_branch.span.end,
            },
            kind: ExprKind::IfElse {
                condition: Box::new(trailing.condition),
                then_branch: Box::new(then_branch),
                else_branch: Box::new(else_branch),
            },
        };
        Ok(Guarded {
            expr: ternary,
            trailing: trailing_after,
            bare_ternary: true,
        })
    }

    /// Parses a statement-level list `a, b, ..` of guarded expressions.
    ///
    /// Several elements form a [`ExprKind::Tuple`]. A trailing `if c`
    /// without `else` guards the whole statement, so it may only follow the
    /// last element. A conditional expression inside a list must be
    /// parenthesized: `return a, b if c else d;` would read as returning
    /// the pair only if `c`. A one-element tuple needs parentheses, `(x,)`.
    fn parse_expr_list(&mut self) -> ParseResult<ExprList> {
        let mut items = Vec::new();
        let mut bare_ternary = None;
        let trailing = loop {
            let item = self.parse_guarded()?;
            if item.bare_ternary {
                bare_ternary.get_or_insert(item.expr.span);
            }
            items.push(item.expr);
            if let Some(trailing) = item.trailing {
                if self.at(TokenKind::Comma) {
                    return Err(self.error(
                        "a trailing `if` or `unless` must end the statement; \
                         parenthesize a conditional expression in a list",
                    ));
                }
                break Some(trailing);
            }
            if !self.eat(TokenKind::Comma) {
                break None;
            }
            if self.at_statement_end() || self.at(TokenKind::Eq) {
                return Err(ParseError::new(
                    "trailing comma: a one-element tuple needs parentheses, as in `(x,)`",
                    self.prev_span(),
                ));
            }
        };
        if items.len() == 1 {
            let expr = items.pop().expect("one item");
            return Ok(ExprList {
                expr,
                trailing,
                is_list: false,
            });
        }
        if let Some(span) = bare_ternary {
            return Err(ParseError::new(
                "parenthesize the conditional expression in this list, \
                 as in `a, (b if c else d)`",
                span,
            ));
        }
        let span = items[0].span.to(items[items.len() - 1].span);
        Ok(ExprList {
            expr: Expr {
                kind: ExprKind::Tuple(items),
                span,
            },
            trailing,
            is_list: true,
        })
    }

    /// Parses `if c` or `unless c` when next.
    fn parse_trailing_condition(&mut self) -> ParseResult<Option<TrailingCondition>> {
        let inverted = match self.peek() {
            Some(t) if t.kind == TokenKind::If => false,
            Some(t) if t.kind == TokenKind::Unless => true,
            _ => return Ok(None),
        };
        let guarded_end = self.prev_span().end;
        self.advance();
        Ok(Some(TrailingCondition {
            inverted,
            condition: self.parse_expression()?,
            guarded_end,
        }))
    }

    fn parse_statement(&mut self) -> ParseResult<Stmt> {
        let first = self
            .peek()
            .ok_or_else(|| self.error("expected statement"))?;
        let start = first.span.start;
        match first.kind {
            TokenKind::Let | TokenKind::Var => {
                self.advance();
                let mutability = match first.kind {
                    TokenKind::Var => Mutability::Mut,
                    _ => Mutability::Not,
                };
                self.parse_var_decl(mutability, start)
            }
            TokenKind::If | TokenKind::Unless => {
                self.advance();
                self.parse_if(first.kind == TokenKind::Unless, start)
            }
            TokenKind::Ident if self.nth_is(1, TokenKind::Colon) => {
                self.advance();
                self.advance();
                let label = Label {
                    name: first.ident_value()?.to_owned(),
                    span: first.span,
                };
                self.parse_loop_statement(Some(label), start)
            }
            TokenKind::Loop
            | TokenKind::While
            | TokenKind::Do
            | TokenKind::Until
            | TokenKind::For
            | TokenKind::Repeat => self.parse_loop_statement(None, start),
            TokenKind::Return
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::Ident
            | TokenKind::SelfValue
            | TokenKind::Underscore
            | TokenKind::LBracket
            | TokenKind::LParen
            | TokenKind::Star
            | TokenKind::Pow => self.parse_simple_statement(start),
            TokenKind::Import => Err(self.error("imports must be at the top of the file")),
            TokenKind::Pub => {
                Err(self.error("`pub` applies to declarations of a file, not to statements"))
            }
            _ => Err(self.error("expected statement")),
        }
    }

    /// Parses a `;`-terminated statement that may carry a trailing
    /// condition: `return x if c;` is `if c { return x; }` and
    /// `x++ unless done;` is `unless done { x++; }`.
    fn parse_simple_statement(&mut self, start: usize) -> ParseResult<Stmt> {
        let (mut kind, trailing) = self.parse_simple_statement_kind()?;
        let trailing = match trailing {
            Some(trailing) => Some(trailing),
            None => self.parse_trailing_condition()?,
        };
        if let Some(trailing) = trailing {
            kind = StmtKind::If {
                inverted: trailing.inverted,
                condition: Box::new(trailing.condition),
                then_branch: vec![Stmt {
                    kind,
                    span: Span {
                        start,
                        end: trailing.guarded_end,
                    },
                }],
                else_branch: None,
            };
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(Stmt {
            kind,
            span: self.span_since(start),
        })
    }

    /// Parses a simple statement up to its `;`, along with a trailing `if c`
    /// that ended one of its expressions.
    fn parse_simple_statement_kind(
        &mut self,
    ) -> ParseResult<(StmtKind, Option<TrailingCondition>)> {
        if self.eat(TokenKind::Return) {
            if self.at_statement_end() {
                return Ok((StmtKind::Return(None), None));
            }
            let list = self.parse_expr_list()?;
            return Ok((StmtKind::Return(Some(Box::new(list.expr))), list.trailing));
        }
        if self.eat(TokenKind::Break) {
            return Ok((StmtKind::Break(self.parse_jump_label("break")?), None));
        }
        if self.eat(TokenKind::Continue) {
            return Ok((StmtKind::Continue(self.parse_jump_label("continue")?), None));
        }

        let ExprList {
            expr,
            trailing,
            is_list,
        } = self.parse_expr_list()?;
        match self.peek() {
            Some(t) if trailing.is_none() && t.kind == TokenKind::Eq => {
                if !expr.is_assign_target() {
                    return Err(ParseError::new(
                        "invalid assignment target: expected a variable, a dereference, \
                         a tuple element, `_`, or a list of those",
                        expr.span,
                    ));
                }
                self.advance();
                self.parse_var_assign(expr, &t.kind)
            }
            Some(t) if trailing.is_none() && t.kind.is_assign_op() => {
                if !expr.is_place() {
                    let message = if matches!(expr.kind, ExprKind::Tuple(_)) {
                        "compound assignment needs a single place, not a list"
                    } else {
                        "invalid assignment target: expected a variable or a dereference"
                    };
                    return Err(ParseError::new(message, expr.span));
                }
                self.advance();
                self.parse_var_assign(expr, &t.kind)
            }
            _ if is_list => Err(ParseError::new(
                "a list of values is only allowed in `return`, `let`, and assignments",
                expr.span,
            )),
            // Expression statement (e.g. a function call).
            _ => Ok((StmtKind::Expr(Box::new(expr)), trailing)),
        }
    }

    /// Parses the optional label after `break` or `continue`.
    ///
    /// Loops produce no value, so anything else after `break` is an error.
    fn parse_jump_label(&mut self, keyword: &str) -> ParseResult<Option<Label>> {
        if self.at_statement_end() {
            return Ok(None);
        }
        if let Some(token) = self.peek().filter(|t| t.kind == TokenKind::Ident) {
            let ends = self.tokens.get(self.position + 1).is_none_or(|t| {
                matches!(
                    t.kind,
                    TokenKind::Semicolon | TokenKind::If | TokenKind::Unless
                )
            });
            if ends {
                self.advance();
                return Ok(Some(Label {
                    name: token.ident_value()?.to_owned(),
                    span: token.span,
                }));
            }
        }
        if keyword == "break" {
            let (value, _) = self.parse_guarded_expression()?;
            return Err(ParseError::new(LOOP_VALUE, value.span));
        }
        Err(self.error(format!("expected a loop label or `;` after `{keyword}`")))
    }

    /// Whether the simple statement being parsed has no more operands:
    /// next is its `;` or a trailing condition.
    fn at_statement_end(&self) -> bool {
        self.peek().is_none_or(|t| {
            matches!(
                t.kind,
                TokenKind::Semicolon | TokenKind::If | TokenKind::Unless
            )
        })
    }

    /// The error for a binding that has the type `ty` but no name.
    ///
    /// A lone name parses as a type, since any name may be one: in
    /// `let x = 5;` it is the type that is missing, not the name.
    fn missing_binding_name(&self, ty: &TypeExpr) -> ParseError {
        if self.at(TokenKind::SelfValue) {
            return self.error("`self` is a keyword and cannot name a variable");
        }
        if self.at(TokenKind::Last) {
            return self.error(
                "`last` is a keyword: inside `[]` it means the last index; choose another name",
            );
        }
        if let Some(keyword) = self.peek().and_then(|t| t.kind.keyword()) {
            return self.error(format!(
                "`{keyword}` is a keyword and cannot name a variable"
            ));
        }
        match &ty.kind {
            TypeExprKind::Named(name) => {
                ParseError::new(format!("expected a type before `{name}`"), ty.span)
            }
            TypeExprKind::Path(segments) => ParseError::new(
                format!("expected a type before `{}`", segments.join(".")),
                ty.span,
            ),
            _ => self.error(format!("expected a variable name after the type `{ty}`")),
        }
    }

    /// Parses `<type> <name>` declaring a field or a property, whose name
    /// may be a keyword.
    fn parse_member_binding(&mut self) -> ParseResult<Binding> {
        let start = self.peek().map(|t| t.span.start).unwrap_or(0);
        let ty = self.parse_type()?;
        let Some(name) = self.peek_member_name() else {
            return Err(self.missing_binding_name(&ty));
        };
        self.advance();
        Ok(Binding {
            name: Some(name.name),
            ty,
            default: None,
            mutability: Mutability::Not,
            span: Span {
                start,
                end: name.span.end,
            },
        })
    }

    fn parse_typed_binding(&mut self) -> ParseResult<Binding> {
        let start = self.peek().map(|t| t.span.start).unwrap_or(0);
        let ty = self.parse_type()?;
        let Some(name_token) = self.peek().filter(|t| t.kind == TokenKind::Ident) else {
            return Err(self.missing_binding_name(&ty));
        };
        self.advance();
        let name = name_token.ident_value()?.to_string();
        Ok(Binding {
            name: Some(name),
            ty,
            default: None,
            mutability: Mutability::Not,
            span: Span {
                start,
                end: name_token.span.end,
            },
        })
    }

    /// Whether the token `offset` places ahead is `kind`.
    fn nth_is(&self, offset: usize, kind: TokenKind) -> bool {
        self.tokens
            .get(self.position + offset)
            .is_some_and(|t| t.kind == kind)
    }

    /// Parses what follows `for` up to the body:
    /// `[type] name in iterable [with [type] name | where condition]..`.
    fn parse_for_header(&mut self) -> ParseResult<ForHeader> {
        // A name directly followed by `in` has no type of its own.
        let untyped = (self.at(TokenKind::Ident) || self.at(TokenKind::Underscore))
            && self.nth_is(1, TokenKind::In);
        let ty = if untyped {
            None
        } else {
            Some(self.parse_type()?)
        };
        let name_token = self.expect([TokenKind::Ident, TokenKind::Underscore])?;
        let name = match name_token.kind {
            TokenKind::Ident => Some(name_token.ident_value()?.to_owned()),
            _ => None,
        };
        self.expect(TokenKind::In)?;

        let first = self.parse_expression()?;
        let iterable = if self.at(TokenKind::To) || self.at(TokenKind::Until) {
            let inclusive = self.advance().is_some_and(|t| t.kind == TokenKind::To);
            let end = self.parse_expression()?;
            let step = if self.eat(TokenKind::By) {
                Some(self.parse_range_step()?)
            } else {
                None
            };
            ForIterable::Range(RangeExpr {
                start: Box::new(first),
                end: Box::new(end),
                inclusive,
                step,
            })
        } else {
            ForIterable::Value(Box::new(first))
        };

        let mut clauses = Vec::new();
        loop {
            if self.eat(TokenKind::Where) {
                clauses.push(ForClause::Where(self.parse_expression()?));
            } else if self.eat(TokenKind::While) {
                clauses.push(ForClause::While(self.parse_expression()?));
            } else if self.eat(TokenKind::With) {
                // A name not followed by another name has no type.
                let untyped = self.at(TokenKind::Ident) && !self.nth_is(1, TokenKind::Ident);
                let ty = if untyped {
                    None
                } else {
                    Some(self.parse_type()?)
                };
                let name_token = self.expect(TokenKind::Ident)?;
                clauses.push(ForClause::With {
                    ty,
                    name: name_token.ident_value()?.to_owned(),
                    span: name_token.span,
                });
            } else {
                break;
            }
        }
        Ok(ForHeader {
            ty,
            name,
            name_span: name_token.span,
            iterable,
            clauses,
        })
    }

    /// Parses the literal after `by`: an integer, optionally negated.
    fn parse_range_step(&mut self) -> ParseResult<RangeStep> {
        const EXPECTED: &str = "expected an integer literal after `by`";
        let start = self.peek().map_or(self.eof_span().start, |t| t.span.start);
        let negative = self.eat(TokenKind::Minus);
        match self.peek() {
            Some(token) if token.kind == TokenKind::Int => {
                self.advance();
                Ok(RangeStep {
                    magnitude: token.int_value()?.clone(),
                    negative,
                    span: self.span_since(start),
                })
            }
            _ => Err(self.error(EXPECTED)),
        }
    }

    /// Parses a loop statement, after its label if it has one.
    fn parse_loop_statement(&mut self, label: Option<Label>, start: usize) -> ParseResult<Stmt> {
        let token = self
            .advance()
            .ok_or_else(|| self.error("expected a loop"))?;
        let kind = match token.kind {
            TokenKind::Loop => StmtKind::Loop {
                label,
                condition: None,
                body: self.parse_block()?,
            },
            TokenKind::While | TokenKind::Until => {
                let condition = Box::new(self.parse_expression()?);
                StmtKind::Loop {
                    label,
                    condition: Some(LoopCondition {
                        post: false,
                        inverted: token.kind == TokenKind::Until,
                        condition,
                    }),
                    body: self.parse_block()?,
                }
            }
            TokenKind::Do => {
                let body = self.parse_block()?;
                let inverted =
                    self.expect([TokenKind::While, TokenKind::Until])?.kind == TokenKind::Until;
                let condition = Box::new(self.parse_expression()?);
                StmtKind::Loop {
                    label,
                    condition: Some(LoopCondition {
                        post: true,
                        inverted,
                        condition,
                    }),
                    body,
                }
            }
            TokenKind::For => {
                let header = self.parse_for_header()?;
                let body = self.parse_block()?;
                StmtKind::For {
                    label,
                    header,
                    body,
                }
            }
            TokenKind::Repeat => {
                let count = Box::new(self.parse_expression()?);
                let body = self.parse_block()?;
                StmtKind::Repeat { label, count, body }
            }
            _ => {
                let name = label.map(|label| label.name).unwrap_or_default();
                return Err(ParseError::new(
                    format!(
                        "only loops can be labeled: expected `loop`, `while`, `until`, \
                         `do`, `for` or `repeat` after `{name}:`"
                    ),
                    token.span,
                ));
            }
        };
        Ok(Stmt {
            kind,
            span: self.span_since(start),
        })
    }

    /// Parses the rest of `if c { .. }` with an optional `else` / `else if`
    /// chain, or of `unless c { .. }` (`inverted`), which takes no `else`.
    fn parse_if(&mut self, inverted: bool, start: usize) -> ParseResult<Stmt> {
        let condition = Box::new(self.parse_expression()?);
        let then_branch = self.parse_block()?;
        let else_branch = match self.peek() {
            Some(t) if t.kind == TokenKind::Else => {
                if inverted {
                    return Err(ParseError::new(
                        "`unless` cannot have an `else` branch",
                        t.span,
                    ));
                }
                self.advance();
                Some(self.parse_else()?)
            }
            _ => None,
        };

        Ok(Stmt {
            kind: StmtKind::If {
                inverted,
                condition,
                then_branch,
                else_branch,
            },
            span: self.span_since(start),
        })
    }

    /// Parses what follows `else`: a block or a chained `if`.
    fn parse_else(&mut self) -> ParseResult<Vec<Stmt>> {
        match self.peek() {
            Some(t) if t.kind == TokenKind::If => {
                self.advance();
                Ok(vec![self.parse_if(false, t.span.start)?])
            }
            _ => self.parse_block(),
        }
    }

    /// Parses a `let` or `var` declaration after its keyword. Without an
    /// initializer the declaration is deferred: `let i32 x;`, or a flat
    /// list `let i32 a, i32 b;`.
    fn parse_var_decl(&mut self, mutability: Mutability, start: usize) -> ParseResult<Stmt> {
        if mutability == Mutability::Not
            && let Some(token) = self.peek().filter(|t| t.kind == TokenKind::Mut)
        {
            return Err(ParseError::new(
                "Xenon has no `let mut`: declare a variable that can change with `var`",
                token.span,
            ));
        }
        let mut pattern = self.parse_pattern_list()?;
        set_mutability(&mut pattern, mutability);
        let init = if self.eat(TokenKind::Semicolon) {
            check_deferred_pattern(&pattern)?;
            None
        } else {
            self.expect([TokenKind::Eq, TokenKind::Semicolon])?;
            let init = self.parse_expr_list()?;
            if init.trailing.is_some() {
                return Err(self.error("expected `else` to complete the `if` expression"));
            }
            self.expect(TokenKind::Semicolon)?;
            Some(Box::new(init.expr))
        };
        let kind = match pattern {
            Pattern::Binding(mut binding) => {
                binding.default = init;
                StmtKind::VarDecl(binding)
            }
            pattern => StmtKind::Destructure { pattern, init },
        };
        Ok(Stmt {
            kind,
            span: self.span_since(start),
        })
    }

    /// Parses the patterns of a `let`: one pattern, or a bare list
    /// `p1, p2, ..` that destructures a tuple.
    fn parse_pattern_list(&mut self) -> ParseResult<Pattern> {
        let first = self.parse_pattern()?;
        if !self.at(TokenKind::Comma) {
            return Ok(first);
        }
        let start = first.span().start;
        let mut types = ListTypes::new(&first);
        let mut items = vec![first];
        while self.eat(TokenKind::Comma) {
            if self.at(TokenKind::Eq) || self.at(TokenKind::Semicolon) {
                return Err(ParseError::new(
                    "trailing comma: a one-element pattern needs parentheses, as in `(i32 x,)`",
                    self.prev_span(),
                ));
            }
            items.push(self.parse_list_pattern(&mut types)?);
        }
        Ok(Pattern::Tuple(items, self.span_since(start)))
    }

    /// Parses a pattern of a list after its first: any pattern, or a lone
    /// name that takes the type of the first, as `b` does in
    /// `let i32 a, b = 0, 1;`.
    ///
    /// A list goes one way or the other: every name has its own type, or
    /// only the first one does. `_` and nested patterns fit both.
    fn parse_list_pattern(&mut self, types: &mut ListTypes) -> ParseResult<Pattern> {
        const MIXED: &str = "either every name has its own type, or only the first one does \
                             and the others share it";
        // A name directly followed by what ends a pattern has no type of
        // its own. Anywhere else a lone name would be read as a type.
        let lone_name = self.peek().filter(|t| {
            t.kind == TokenKind::Ident
                && self.tokens.get(self.position + 1).is_none_or(|next| {
                    matches!(
                        next.kind,
                        TokenKind::Comma | TokenKind::Eq | TokenKind::RParen | TokenKind::Semicolon
                    )
                })
        });
        let Some(name_token) = lone_name else {
            let pattern = self.parse_pattern()?;
            if let Pattern::Binding(binding) = &pattern {
                if types.shared {
                    return Err(ParseError::new(MIXED, binding.span));
                }
                types.own = true;
            }
            return Ok(pattern);
        };
        let name = name_token.ident_value()?;
        // Without a typed first name there is no type to share.
        let Some(ty) = &types.first else {
            return Err(ParseError::new(
                format!("expected a type before `{name}`"),
                name_token.span,
            ));
        };
        if types.own {
            return Err(ParseError::new(MIXED, name_token.span));
        }
        types.shared = true;
        self.advance();
        Ok(Pattern::Binding(Binding {
            name: Some(name.to_string()),
            ty: ty.clone(),
            default: None,
            mutability: Mutability::Not,
            span: name_token.span,
        }))
    }

    /// Parses one pattern: `_`, `<type> <name>`, or `( patterns )`.
    ///
    /// After `(`, the input is either a tuple type, as in
    /// `(i32, i32) pair`, or a nested pattern, as in `(i32 a, i32 b)`. A
    /// type is tried first; if it parses, the parser commits to a binding
    /// of that type. Otherwise the attempt is discarded without a trace
    /// and the input is parsed as a nested pattern, whose error, if any, is
    /// the one reported.
    fn parse_pattern(&mut self) -> ParseResult<Pattern> {
        let token = self
            .peek()
            .ok_or_else(|| self.error("expected a pattern"))?;
        match token.kind {
            TokenKind::Underscore => {
                self.advance();
                Ok(Pattern::Wildcard(token.span))
            }
            TokenKind::LParen => {
                let saved = self.position;
                match self.parse_type() {
                    Ok(ty) => {
                        let Some(name_token) = self.peek().filter(|t| t.kind == TokenKind::Ident)
                        else {
                            return Err(self.missing_binding_name(&ty));
                        };
                        self.advance();
                        Ok(Pattern::Binding(Binding {
                            name: Some(name_token.ident_value()?.to_string()),
                            ty,
                            default: None,
                            mutability: Mutability::Not,
                            span: token.span.to(name_token.span),
                        }))
                    }
                    Err(_) => {
                        self.position = saved;
                        self.parse_paren_pattern()
                    }
                }
            }
            _ => Ok(Pattern::Binding(self.parse_typed_binding()?)),
        }
    }

    /// Parses `( p )`, which is `p`, or `( p, .. )`, a tuple pattern.
    fn parse_paren_pattern(&mut self) -> ParseResult<Pattern> {
        let start = self.expect(TokenKind::LParen)?.span.start;
        if self.at(TokenKind::RParen) {
            return Err(self.error("expected a pattern: `()` has no values to bind"));
        }
        let first = self.parse_pattern()?;
        if self.eat(TokenKind::RParen) {
            return Ok(first);
        }
        self.expect([TokenKind::Comma, TokenKind::RParen])?;
        let mut types = ListTypes::new(&first);
        let mut items = vec![first];
        while !self.at(TokenKind::RParen) {
            items.push(self.parse_list_pattern(&mut types)?);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(Pattern::Tuple(items, self.span_since(start)))
    }

    /// Parses the results after `->`: `T`, `T name`, or a comma-separated
    /// list of either. Every result must be named, or none.
    fn parse_return_list(&mut self) -> ParseResult<Vec<Binding>> {
        let mut returns = vec![self.parse_return_type()?];
        while self.eat(TokenKind::Comma) {
            returns.push(self.parse_return_type()?);
        }
        let named = returns[0].name.is_some();
        if let Some(mixed) = returns.iter().find(|r| r.name.is_some() != named) {
            return Err(ParseError::new(
                "name every result or none of them",
                mixed.span,
            ));
        }
        Ok(returns)
    }

    fn parse_return_type(&mut self) -> ParseResult<Binding> {
        let start = self.peek().map(|t| t.span.start).unwrap_or(0);
        let ty = self.parse_type()?;
        if self.at(TokenKind::SelfValue) {
            return Err(self.missing_binding_name(&ty));
        }
        Ok(match self.peek() {
            Some(t) if t.kind == TokenKind::Ident => {
                let name_token = self.expect(TokenKind::Ident)?;
                let name = name_token.ident_value()?.to_string();
                Binding {
                    name: Some(name),
                    ty,
                    default: None,
                    mutability: Mutability::Not,
                    span: Span {
                        start,
                        end: name_token.span.end,
                    },
                }
            }
            _ => Binding {
                name: None,
                ty,
                default: None,
                mutability: Mutability::Not,
                span: self.span_since(start),
            },
        })
    }

    /// Parses the parameters up to the `)`. `after_receiver` tells that a
    /// receiver was parsed, so the first parameter follows a comma.
    fn parse_params(&mut self, after_receiver: bool, is_extern: bool) -> ParseResult<Vec<Binding>> {
        let mut params = Vec::new();
        loop {
            match self.peek() {
                Some(t) if t.kind == TokenKind::RParen => break,
                None => break,
                _ => {}
            }
            if after_receiver || !params.is_empty() {
                self.expect(TokenKind::Comma)?;
            }
            if is_extern && self.at_ellipsis() {
                return Err(self.error("C variadic functions aren't supported yet"));
            }
            // A receiver was already taken where one is allowed.
            let is_self = self.at(TokenKind::SelfValue)
                || (self.at(TokenKind::Ampersand) && self.self_after_ampersand());
            if is_self {
                return Err(self.error("`self` is only allowed as the first parameter of a method"));
            }
            params.push(self.parse_typed_binding()?);
        }
        Ok(params)
    }

    fn at_ellipsis(&self) -> bool {
        self.nth_is(0, TokenKind::Period)
            && self.nth_is(1, TokenKind::Period)
            && self.nth_is(2, TokenKind::Period)
    }

    /// Parses the remainder of an assignment statement whose target has
    /// already been parsed as a place expression.
    ///
    /// No desugaring happens here: `x += e` and `x++` keep their own AST
    /// nodes so the tree mirrors the source.
    fn parse_var_assign(
        &mut self,
        target: Expr,
        kind: &TokenKind,
    ) -> ParseResult<(StmtKind, Option<TrailingCondition>)> {
        let target = Box::new(target);
        if let Some(op) = IncDecOp::from_token(kind) {
            return Ok((StmtKind::IncDec { target, op }, None));
        }
        let ExprList {
            expr: value,
            trailing,
            is_list,
        } = self.parse_expr_list()?;
        let value = Box::new(value);
        let kind = match BinOp::from_compound_assign_token(kind) {
            Some(_) if is_list => {
                return Err(ParseError::new(
                    "compound assignment takes a single value, not a list",
                    value.span,
                ));
            }
            Some(op) => StmtKind::CompoundAssign { target, op, value },
            None => StmtKind::Assign { target, value },
        };
        Ok((kind, trailing))
    }

    fn parse_expr(&mut self, min_bp: u8) -> ParseResult<Expr> {
        let token = self
            .advance()
            .ok_or_else(|| self.error("expected expression, found end of input"))?;
        let mut left = self.nud(token)?;

        while let Some(t) = self.peek() {
            if t.kind == TokenKind::LBracket {
                self.advance();
                let indices = self.parse_index_elements()?;
                if indices.is_empty() {
                    return Err(self.error("indexing requires at least one index"));
                }
                left = Expr {
                    span: self.span_since(left.span.start),
                    kind: ExprKind::Index {
                        base: Box::new(left),
                        indices,
                    },
                };
                continue;
            }
            // `.N` binds tighter than every prefix and infix operator.
            if t.kind == TokenKind::Period {
                self.advance();
                left = self.parse_field(left)?;
                continue;
            }
            if t.kind == TokenKind::As {
                if AS_BP < min_bp {
                    break;
                }
                self.advance();
                let ty = self.parse_type()?;
                left = Expr {
                    span: self.span_since(left.span.start),
                    kind: ExprKind::Cast {
                        operand: Box::new(left),
                        ty,
                    },
                };
                continue;
            }
            let Some(info) = infix_info(&t.kind) else {
                break;
            };
            if info.left_bp < min_bp {
                break;
            }
            self.advance();
            left = self.led(left, info)?;
        }

        Ok(left)
    }

    /// Null-denotation: handles tokens that start an expression
    /// (literals, identifiers, unary operators, grouped parentheses).
    fn nud(&mut self, token: &'a Token) -> ParseResult<Expr> {
        let start = token.span.start;
        match token.kind {
            TokenKind::LBracket => Ok(Expr {
                kind: self.parse_array()?,
                span: self.span_since(start),
            }),
            TokenKind::Minus | TokenKind::Not | TokenKind::Tilde => {
                let op = UnaryOp::from_token(&token.kind)
                    .ok_or_else(|| self.error(format!("not a unary operator: {:?}", token.kind)))?;
                let bp = op.precedence();
                let operand = self.parse_expr(bp)?;
                Ok(Expr {
                    span: Span {
                        start,
                        end: operand.span.end,
                    },
                    kind: ExprKind::UnaryOp {
                        op,
                        operand: Box::new(operand),
                    },
                })
            }
            TokenKind::Star => {
                // Prefix `*` is dereference. Infix `*` (multiplication) is
                // handled in `led`, so the Pratt split disambiguates them.
                let operand = self.parse_expr(PLACE_PREFIX_BP)?;
                Ok(Expr {
                    span: Span {
                        start,
                        end: operand.span.end,
                    },
                    kind: ExprKind::Deref(Box::new(operand)),
                })
            }
            TokenKind::Pow => {
                // Prefix `**` is two dereferences; the lexer reads `**` as
                // one token because infix `**` is the power operator.
                let operand = self.parse_expr(PLACE_PREFIX_BP)?;
                let end = operand.span.end;
                let inner = Expr {
                    span: Span {
                        start: start + 1,
                        end,
                    },
                    kind: ExprKind::Deref(Box::new(operand)),
                };
                Ok(Expr {
                    span: Span { start, end },
                    kind: ExprKind::Deref(Box::new(inner)),
                })
            }
            TokenKind::At => {
                // `@<int literal>` is an address literal; `@<place>` is
                // address-of. The expected type decides whether address-of
                // yields a pointer or a reference (resolved during validation).
                if let Some(t) = self.peek()
                    && t.kind == TokenKind::Int
                {
                    let literal = self.expect(TokenKind::Int)?;
                    return Ok(Expr {
                        kind: ExprKind::Address(literal.int_value()?.clone()),
                        span: Span {
                            start,
                            end: literal.span.end,
                        },
                    });
                }
                let operand = self.parse_expr(PLACE_PREFIX_BP)?;
                if !operand.is_place() {
                    return Err(ParseError::new(
                        "`@` expects an addressable location",
                        operand.span,
                    ));
                }
                Ok(Expr {
                    span: Span {
                        start,
                        end: operand.span.end,
                    },
                    kind: ExprKind::AddressOf(Box::new(operand)),
                })
            }
            TokenKind::Int => Ok(Expr {
                kind: ExprKind::Int(token.int_value()?.clone()),
                span: token.span,
            }),
            TokenKind::Float => Ok(Expr {
                kind: ExprKind::Float(token.float_value()?),
                span: token.span,
            }),
            TokenKind::Str => Ok(Expr {
                kind: ExprKind::Str(token.str_value()?.to_vec()),
                span: token.span,
            }),
            TokenKind::True => Ok(Expr {
                kind: ExprKind::Bool(true),
                span: token.span,
            }),
            TokenKind::False => Ok(Expr {
                kind: ExprKind::Bool(false),
                span: token.span,
            }),
            TokenKind::Last => Ok(Expr {
                kind: ExprKind::Last,
                span: token.span,
            }),
            // `self` is the receiver of the method being defined: a
            // variable the user cannot declare.
            TokenKind::SelfValue => Ok(Expr {
                kind: ExprKind::Ident("self".to_owned()),
                span: token.span,
            }),
            TokenKind::Ident => {
                let name = token.ident_value()?.to_string();
                if self.at(TokenKind::LParen) {
                    self.parse_call(name, start)
                } else {
                    Ok(Expr {
                        kind: ExprKind::Ident(name),
                        span: token.span,
                    })
                }
            }
            TokenKind::LParen => {
                // `()` is unit, `(e)` is `e`, `(e,)` and `(e, f, ..)` are tuples.
                if self.eat(TokenKind::RParen) {
                    return Ok(Expr {
                        kind: ExprKind::Tuple(Vec::new()),
                        span: self.span_since(start),
                    });
                }
                let first = self.parse_expression()?;
                if self.eat(TokenKind::RParen) {
                    // `(net).tcp` is not the path `net.tcp`.
                    let kind = if first.path_segments().is_some() {
                        ExprKind::Group(Box::new(first))
                    } else {
                        first.kind
                    };
                    return Ok(Expr {
                        kind,
                        span: self.span_since(start),
                    });
                }
                self.expect([TokenKind::Comma, TokenKind::RParen])?;
                let mut elems = vec![first];
                while !self.at(TokenKind::RParen) {
                    elems.push(self.parse_expression()?);
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen)?;
                Ok(Expr {
                    kind: ExprKind::Tuple(elems),
                    span: self.span_since(start),
                })
            }
            TokenKind::Underscore => Ok(Expr {
                kind: ExprKind::Wildcard,
                span: token.span,
            }),
            TokenKind::Loop
            | TokenKind::While
            | TokenKind::Until
            | TokenKind::Do
            | TokenKind::For
            | TokenKind::Repeat => Err(ParseError::new(LOOP_VALUE, token.span)),
            _ => Err(ParseError::new(
                format!("Expected expression, found {:?}", token.kind),
                token.span,
            )),
        }
    }

    /// Parses the indices of `base[..]` after its `[`: expressions, each
    /// of which may be a range `i until j`, `i to j` or `i to last`, with
    /// an optional `by` step.
    fn parse_index_elements(&mut self) -> ParseResult<Vec<Expr>> {
        let mut elems = Vec::new();
        while !self.at(TokenKind::RBracket) {
            let start = self.peek_span().start;
            let first = self.parse_expression()?;
            if self.at(TokenKind::To) || self.at(TokenKind::Until) {
                let inclusive = self.advance().is_some_and(|t| t.kind == TokenKind::To);
                let end = self.parse_expression()?;
                let step = if self.eat(TokenKind::By) {
                    Some(self.parse_range_step()?)
                } else {
                    None
                };
                elems.push(Expr {
                    kind: ExprKind::Range(Box::new(RangeExpr {
                        start: Box::new(first),
                        end: Box::new(end),
                        inclusive,
                        step,
                    })),
                    span: self.span_since(start),
                });
            } else {
                elems.push(first);
            }
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBracket)?;
        Ok(elems)
    }

    /// Parses an array after its `[`: its elements, or one value and what
    /// says how many times it is evaluated, `repeat count` or a `for`.
    fn parse_array(&mut self) -> ParseResult<ExprKind> {
        let mut elems = Vec::new();
        while !self.at(TokenKind::RBracket) {
            let elem = self.parse_expression()?;
            if elems.is_empty() {
                let header = if self.eat(TokenKind::Repeat) {
                    Some(ComprehensionHeader::Repeat(self.parse_expression()?))
                } else if self.eat(TokenKind::For) {
                    Some(ComprehensionHeader::For(self.parse_for_header()?))
                } else {
                    None
                };
                if let Some(header) = header {
                    self.expect(TokenKind::RBracket)?;
                    let value = elem;
                    return Ok(ExprKind::Comprehension(Box::new(Comprehension {
                        value,
                        header,
                    })));
                }
            }
            elems.push(elem);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBracket)?;
        Ok(ExprKind::Array(elems))
    }

    /// Parses what follows the `.` of `base.name` or `base.N`: a member
    /// name or a tuple index.
    ///
    /// The lexer knows nothing about tuple indices: like any number, it
    /// reads the `0.1` of `t.0.1` as one float. Only here, where an index
    /// is expected, is that float taken apart into the indices `0` and `1`.
    /// An index is plain decimal digits without a leading zero, so
    /// `t.0x1`, `t.01`, `t.1e3`, and `t.1i32` are rejected.
    fn parse_field(&mut self, base: Expr) -> ParseResult<Expr> {
        let token = match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::Int | TokenKind::Float) => t,
            Some(t) if t.kind == TokenKind::Ident || t.kind.keyword().is_some() => {
                let member = self.peek_member_name().expect("a name or a keyword");
                self.advance();
                if self.at(TokenKind::LParen) {
                    let (args, named) = self.parse_args()?;
                    // `geo.Rect(width = 1)` builds a struct named through
                    // a module; only a path of names can name one.
                    if !named.is_empty() && base.path_segments().is_none() {
                        return Err(ParseError::new(
                            "named arguments are only allowed when building a struct",
                            named[0].name_span,
                        ));
                    }
                    return Ok(Expr {
                        span: self.span_since(base.span.start),
                        kind: ExprKind::MethodCall(Box::new(MethodCall {
                            receiver: base,
                            name: member.name,
                            name_span: member.span,
                            args,
                            named,
                        })),
                    });
                }
                return Ok(Expr {
                    span: base.span.to(member.span),
                    kind: ExprKind::Member {
                        base: Box::new(base),
                        name: member.name,
                        name_span: member.span,
                    },
                });
            }
            _ => return Err(self.error("expected a member name or a tuple index after `.`")),
        };
        self.advance();
        let expr = if token.kind == TokenKind::Int {
            // A plain decimal index is exactly the decimal rendering of its
            // value: `0x1` and `01` also mean 1, but their text is longer.
            let value = token.int_value()?;
            if value.to_string().len() != token.span.end - token.span.start {
                return Err(invalid_tuple_index(token.span));
            }
            field(
                base,
                tuple_index(&value.to_string(), token.span)?,
                token.span,
            )
        } else {
            let text = token.float_text()?;
            let Some((first, second)) = text.split_once('.').filter(|_| !text.contains(['e', 'E']))
            else {
                return Err(invalid_tuple_index(token.span));
            };
            let first_span = Span {
                start: token.span.start,
                end: token.span.start + first.len(),
            };
            let base = field(base, tuple_index(first, first_span)?, first_span);
            if second.is_empty() {
                // `t.0.` with the next index after a space or a comment.
                return self.parse_field(base);
            }
            let second_span = Span {
                start: first_span.end + 1,
                end: token.span.end,
            };
            field(base, tuple_index(second, second_span)?, second_span)
        };
        // A name or number glued to the index, as in `t.1i32` or `t.1e3`.
        if let Some(next) = self.peek()
            && next.span.start == token.span.end
            && matches!(
                next.kind,
                TokenKind::Ident | TokenKind::Int | TokenKind::Float | TokenKind::Underscore
            )
        {
            return Err(invalid_tuple_index(token.span.to(next.span)));
        }
        Ok(expr)
    }

    /// Left-denotation: continues `left` with a binary infix operator.
    fn led(&mut self, left: Expr, info: OpInfo) -> ParseResult<Expr> {
        let right = self.parse_expr(info.right_bp)?;
        Ok(Expr {
            span: Span {
                start: left.span.start,
                end: right.span.end,
            },
            kind: ExprKind::BinOp {
                lhs: Box::new(left),
                op: info.op,
                rhs: Box::new(right),
            },
        })
    }

    /// Parses the arguments of the call `name(..)`: all positional, or all
    /// named as in `Rect(width = 1, height = 2)`.
    fn parse_call(&mut self, name: String, start: usize) -> ParseResult<Expr> {
        let (args, named) = self.parse_args()?;
        let kind = if named.is_empty() {
            ExprKind::Call { name, args }
        } else {
            ExprKind::NamedCall { name, args: named }
        };
        Ok(Expr {
            kind,
            span: self.span_since(start),
        })
    }

    /// Parses `( arguments )`: one of the two lists is empty.
    fn parse_args(&mut self) -> ParseResult<(Vec<Expr>, Vec<NamedArg>)> {
        self.expect(TokenKind::LParen)?;
        let mut args = Vec::new();
        let mut named = Vec::new();
        loop {
            if self.at(TokenKind::RParen) {
                break;
            }
            if !(args.is_empty() && named.is_empty()) {
                self.expect(TokenKind::Comma)?;
            }
            // Assignment is no expression, so `name =` can only name an
            // argument.
            // A field may take a keyword's name.
            let name_token = self.peek_member_name().filter(|_| {
                self.tokens
                    .get(self.position + 1)
                    .is_some_and(|next| next.kind == TokenKind::Eq)
            });
            let mixed = match name_token {
                Some(_) => !args.is_empty(),
                None => !named.is_empty(),
            };
            if mixed {
                return Err(self.error("named and positional arguments cannot be mixed"));
            }
            match name_token {
                Some(name_token) => {
                    self.advance();
                    self.expect(TokenKind::Eq)?;
                    named.push(NamedArg {
                        name: name_token.name,
                        name_span: name_token.span,
                        value: self.parse_expression()?,
                    });
                }
                None => args.push(self.parse_expression()?),
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok((args, named))
    }

    /// Parses `{ stmts }`.
    fn parse_block(&mut self) -> ParseResult<Vec<Stmt>> {
        self.expect(TokenKind::LBrace)?;
        let body = self.parse_body()?;
        self.expect(TokenKind::RBrace)?;
        Ok(body)
    }

    fn parse_body(&mut self) -> ParseResult<Vec<Stmt>> {
        let mut stmts = Vec::new();
        while let Some(token) = self.peek() {
            if token.kind == TokenKind::RBrace {
                break;
            }
            stmts.push(self.parse_statement()?);
        }
        Ok(stmts)
    }
}

/// `base.index`, spanning from `base` to the index.
fn field(base: Expr, index: u32, index_span: Span) -> Expr {
    Expr {
        span: base.span.to(index_span),
        kind: ExprKind::Field {
            base: Box::new(base),
            index,
        },
    }
}

/// The tuple index written `text`: `0`, or decimal digits without a
/// leading zero.
fn tuple_index(text: &str, span: Span) -> ParseResult<u32> {
    let plain = !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    if !plain {
        return Err(invalid_tuple_index(span));
    }
    text.parse()
        .map_err(|_| ParseError::new("tuple index is too large", span))
}

fn invalid_tuple_index(span: Span) -> ParseError {
    ParseError::new(
        "invalid tuple index: expected plain decimal digits without a leading zero",
        span,
    )
}

/// Gives every binding of a declaration's pattern the mutability of its
/// keyword: `let` or `var`.
fn set_mutability(pattern: &mut Pattern, mutability: Mutability) {
    match pattern {
        Pattern::Binding(binding) => binding.mutability = mutability,
        Pattern::Tuple(items, _) => {
            for item in items {
                set_mutability(item, mutability);
            }
        }
        Pattern::Wildcard(_) => {}
    }
}

/// Rejects a deferred declaration that is not a list of names: without a
/// value there is nothing for `_` to ignore or for a nested pattern to
/// destructure.
fn check_deferred_pattern(pattern: &Pattern) -> ParseResult<()> {
    let items = match pattern {
        Pattern::Binding(_) => return Ok(()),
        Pattern::Tuple(items, _) => items,
        Pattern::Wildcard(span) => {
            return Err(ParseError::new(
                "a declaration without a value needs a name, not `_`",
                *span,
            ));
        }
    };
    for item in items {
        match item {
            Pattern::Binding(_) => {}
            Pattern::Wildcard(span) => {
                return Err(ParseError::new(
                    "a declaration without a value needs a name, not `_`",
                    *span,
                ));
            }
            Pattern::Tuple(_, span) => {
                return Err(ParseError::new(
                    "a declaration without a value lists names: there is no value to destructure",
                    *span,
                ));
            }
        }
    }
    Ok(())
}
