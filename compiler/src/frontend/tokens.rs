use crate::error::{LexError, ParseError, ParseResult};
pub use crate::source::Span;
use logos::Logos;
use num_bigint::BigInt;

impl TokenKind {
    /// Returns `true` for all assignment operator tokens (`=`, `+=`, `-=`, …).
    pub fn is_assign_op(self) -> bool {
        matches!(
            self,
            TokenKind::Eq
                | TokenKind::PlusEq
                | TokenKind::PlusPercentEq
                | TokenKind::MinusPercentEq
                | TokenKind::StarPercentEq
                | TokenKind::MinusEq
                | TokenKind::StarEq
                | TokenKind::SlashEq
                | TokenKind::PercentEq
                | TokenKind::AmpersandEq
                | TokenKind::PipeEq
                | TokenKind::CaretEq
                | TokenKind::LShiftEq
                | TokenKind::RShiftEq
                | TokenKind::PowEq
                | TokenKind::PlusPlus
                | TokenKind::MinusMinus
        )
    }
}

impl TokenKind {
    /// The spelling of a keyword, `None` for any other token. A keyword
    /// can still name a field or a method: after `.`, and where a struct
    /// or an `impl` declares one.
    pub fn keyword(self) -> Option<&'static str> {
        Some(match self {
            TokenKind::Fn => "fn",
            TokenKind::Extern => "extern",
            TokenKind::Import => "import",
            TokenKind::Export => "export",
            TokenKind::Pub => "pub",
            TokenKind::Return => "return",
            TokenKind::If => "if",
            TokenKind::Unless => "unless",
            TokenKind::Else => "else",
            TokenKind::While => "while",
            TokenKind::Until => "until",
            TokenKind::Loop => "loop",
            TokenKind::For => "for",
            TokenKind::In => "in",
            TokenKind::To => "to",
            TokenKind::By => "by",
            TokenKind::With => "with",
            TokenKind::Where => "where",
            TokenKind::Repeat => "repeat",
            TokenKind::Break => "break",
            TokenKind::Continue => "continue",
            TokenKind::Do => "do",
            TokenKind::Let => "let",
            TokenKind::Var => "var",
            TokenKind::Mut => "mut",
            TokenKind::And => "and",
            TokenKind::Or => "or",
            TokenKind::Xor => "xor",
            TokenKind::Not => "not",
            TokenKind::As => "as",
            TokenKind::Struct => "struct",
            TokenKind::Impl => "impl",
            TokenKind::SelfValue => "self",
            TokenKind::True => "true",
            TokenKind::False => "false",
            TokenKind::Last => "last",
            _ => return None,
        })
    }
}

impl From<std::ops::Range<usize>> for Span {
    fn from(r: std::ops::Range<usize>) -> Self {
        Self {
            start: r.start,
            end: r.end,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    // Keywords
    Fn,
    Extern,
    Import,
    Export,
    Pub,
    Return,
    If,
    Unless,
    Else,
    While,
    Until,
    Loop,
    For,
    In,
    To,
    By,
    With,
    Where,
    Repeat,
    Break,
    Continue,
    Do,
    Let,
    Var,
    Mut,
    And,
    Or,
    Xor,
    Not,
    As,
    Struct,
    Impl,
    /// The keyword `self`.
    SelfValue,
    True,
    False,
    Last,
    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Colon,
    Period,
    Hash,
    /// `_`: the discard pattern. Longer names such as `_x` are identifiers.
    Underscore,
    // Multi-char operators
    /// `+%`, wrapping.
    PlusPercent,
    /// `+%=`
    PlusPercentEq,
    /// `-%`, wrapping.
    MinusPercent,
    /// `-%=`
    MinusPercentEq,
    /// `*%`, wrapping.
    StarPercent,
    /// `*%=`
    StarPercentEq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    AmpersandEq,
    PipeEq,
    CaretEq,
    LShiftEq,
    RShiftEq,
    PowEq,
    PercentEq,
    PlusPlus,
    MinusMinus,

    Arrow,
    EqEq,
    NotEq,
    LtEq,
    GtEq,
    LShift,
    RShift,
    Pow,
    // Single-char operators
    Eq,
    Lt,
    Gt,
    Plus,
    Minus,
    Star,
    Slash,
    Tilde,
    Ampersand,
    Pipe,
    Caret,
    At,
    Percent,
    // Value-bearing
    Ident,
    Int,
    Float,
    Str,
}

impl AsRef<[TokenKind]> for TokenKind {
    fn as_ref(&self) -> &[TokenKind] {
        std::slice::from_ref(self)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenValue {
    Ident(String),
    Int(BigInt),
    /// A float literal's value and its source text. The parser reads the
    /// text where `t.0.1` puts two tuple indices into one float token.
    Float {
        value: f64,
        text: String,
    },
    /// A string literal's bytes, escapes decoded.
    Str(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub value: Option<TokenValue>,
    pub span: Span,
}

impl Token {
    pub fn ident_value(&self) -> ParseResult<&str> {
        match &self.value {
            Some(TokenValue::Ident(s)) => Ok(s.as_str()),
            _ => Err(ParseError::new("expected identifier value", self.span)),
        }
    }

    pub fn int_value(&self) -> ParseResult<&BigInt> {
        match &self.value {
            Some(TokenValue::Int(v)) => Ok(v),
            _ => Err(ParseError::new("expected integer value", self.span)),
        }
    }

    pub fn float_value(&self) -> ParseResult<f64> {
        match &self.value {
            Some(TokenValue::Float { value, .. }) => Ok(*value),
            _ => Err(ParseError::new("expected float value", self.span)),
        }
    }

    /// The source text of a float literal, as in `1.5e3`.
    pub fn float_text(&self) -> ParseResult<&str> {
        match &self.value {
            Some(TokenValue::Float { text, .. }) => Ok(text),
            _ => Err(ParseError::new("expected float value", self.span)),
        }
    }

    pub fn str_value(&self) -> ParseResult<&[u8]> {
        match &self.value {
            Some(TokenValue::Str(bytes)) => Ok(bytes),
            _ => Err(ParseError::new("expected string value", self.span)),
        }
    }
}

#[derive(Logos, Debug, Clone, PartialEq)]
#[logos(skip r"[ \t\r\n\f]+")]
enum RawKind {
    // ---------- Keywords ----------
    #[token("fn")]
    Fn,
    #[token("extern")]
    Extern,
    #[token("import")]
    Import,
    #[token("export")]
    Export,
    #[token("pub")]
    Pub,
    #[token("return")]
    Return,
    #[token("true")]
    True,
    #[token("false")]
    False,
    #[token("if")]
    If,
    #[token("unless")]
    Unless,
    #[token("else")]
    Else,
    #[token("loop")]
    Loop,
    #[token("while")]
    While,
    #[token("until")]
    Until,
    #[token("for")]
    For,
    #[token("in")]
    In,
    #[token("to")]
    To,
    #[token("by")]
    By,
    #[token("with")]
    With,
    #[token("where")]
    Where,
    #[token("repeat")]
    Repeat,
    #[token("break")]
    Break,
    #[token("continue")]
    Continue,
    #[token("do")]
    Do,
    #[token("let")]
    Let,
    #[token("var")]
    Var,
    #[token("mut")]
    Mut,
    #[token("and")]
    And,
    #[token("or")]
    Or,
    #[token("xor")]
    Xor,
    #[token("not")]
    Not,
    #[token("as")]
    As,
    #[token("struct")]
    Struct,
    #[token("impl")]
    Impl,
    #[token("self")]
    SelfValue,
    #[token("last")]
    Last,

    // ---------- Float literals (before plain integer regex) ----------
    // A float needs digits before its `.`: `.5` is not a float, so that
    // `t.5` lexes as `Period Int`. An exponent needs digits after the `.`:
    // `0.e1` is the float `0.` and the name `e1`, so that `t.0.e1` reads a
    // member.
    #[regex(r"[0-9]+\.(?:[0-9]+(?:[eE][+-]?[0-9]+)?)?", parse_float)]
    FloatLit((f64, String)),

    // ---------- Delimiters ----------
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("[")]
    LBracket,
    #[token("]")]
    RBracket,

    #[token(",")]
    Comma,
    #[token(";")]
    Semicolon,
    #[token(":")]
    Colon,
    #[token(".")]
    Period,
    #[token("#")]
    Hash,

    // ---------- Multi-char operators (put before single-char) ----------
    #[token("+%")]
    PlusPercent,
    #[token("+%=")]
    PlusPercentEq,
    #[token("-%")]
    MinusPercent,
    #[token("-%=")]
    MinusPercentEq,
    #[token("*%")]
    StarPercent,
    #[token("*%=")]
    StarPercentEq,
    /// `+|` and `+?`, their `-` and `*` forms, and the assignments: kept
    /// for the saturating and overflow-reporting operators.
    #[regex(r"[+*\-][|?]=?")]
    ReservedOp,
    #[token("<<=")]
    LShiftEq,
    #[token(">>=")]
    RShiftEq,
    #[token("++")]
    PlusPlus,
    #[token("--")]
    MinusMinus,
    #[token("+=")]
    PlusEq,
    #[token("-=")]
    MinusEq,
    #[token("*=")]
    StarEq,
    #[token("/=")]
    SlashEq,
    #[token("&=")]
    AmpersandEq,
    #[token("|=")]
    PipeEq,
    #[token("^=")]
    CaretEq,
    #[token("%=")]
    PercentEq,
    #[token("**=")]
    PowEq,

    #[token("->")]
    Arrow,

    #[token("==")]
    EqEq,
    #[token("!=")]
    NotEq,
    #[token("<=")]
    LtEq,
    #[token(">=")]
    GtEq,

    #[token("<<")]
    LShift,
    #[token(">>")]
    RShift,
    #[token("**")]
    Pow,
    // ---------- Single-char operators ----------
    #[token("=")]
    Eq,
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,

    #[token("+")]
    Plus,
    #[token("-")]
    Minus,
    #[token("*")]
    Star,
    #[token("/")]
    Slash,
    #[token("%")]
    Percent,
    #[token("~")]
    Tilde,
    #[token("&")]
    Ampersand,
    #[token("|")]
    Pipe,
    #[token("^")]
    Caret,
    #[token("@")]
    At,
    // ---------- Literals ----------
    // Integer: decimal, hex (0x), binary (0b), octal (0o)
    #[regex(r"0[xX][0-9a-fA-F]+|0[bB][01]+|0[oO][0-7]+|[0-9]+", parse_int)]
    Int(BigInt),

    /// The opening quote of a string literal, which `tokenize` scans.
    #[token("\"")]
    Quote,

    // ---------- Identifiers ----------
    // A literal token outranks the identifier regex on the same input.
    #[token("_", priority = 3)]
    Underscore,

    // Ident: letter/_ then letters/digits/_
    // Put AFTER keywords so keywords match first.
    #[regex(r"[A-Za-z_][A-Za-z0-9_]*", |lex| lex.slice().to_string())]
    Ident(String),

    // ---------- Comments ----------
    // Line comment: skip
    #[regex(r"//[^\n]*", logos::skip, allow_greedy = true)]
    LineComment,
}

fn parse_float(lex: &mut logos::Lexer<RawKind>) -> Option<(f64, String)> {
    let text = lex.slice();
    Some((text.parse().ok()?, text.to_owned()))
}

fn parse_int(lex: &mut logos::Lexer<RawKind>) -> Option<BigInt> {
    let s = lex.slice();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        BigInt::parse_bytes(hex.as_bytes(), 16)
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        BigInt::parse_bytes(bin.as_bytes(), 2)
    } else if let Some(oct) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
        BigInt::parse_bytes(oct.as_bytes(), 8)
    } else {
        BigInt::parse_bytes(s.as_bytes(), 10)
    }
}

fn into_token_parts(raw: RawKind) -> (TokenKind, Option<TokenValue>) {
    match raw {
        RawKind::Fn => (TokenKind::Fn, None),
        RawKind::Import => (TokenKind::Import, None),
        RawKind::Export => (TokenKind::Export, None),
        RawKind::Pub => (TokenKind::Pub, None),
        RawKind::Extern => (TokenKind::Extern, None),
        RawKind::Return => (TokenKind::Return, None),
        RawKind::If => (TokenKind::If, None),
        RawKind::Unless => (TokenKind::Unless, None),
        RawKind::Else => (TokenKind::Else, None),
        RawKind::While => (TokenKind::While, None),
        RawKind::Until => (TokenKind::Until, None),
        RawKind::Loop => (TokenKind::Loop, None),
        RawKind::For => (TokenKind::For, None),
        RawKind::In => (TokenKind::In, None),
        RawKind::To => (TokenKind::To, None),
        RawKind::By => (TokenKind::By, None),
        RawKind::With => (TokenKind::With, None),
        RawKind::Where => (TokenKind::Where, None),
        RawKind::Repeat => (TokenKind::Repeat, None),
        RawKind::Break => (TokenKind::Break, None),
        RawKind::Continue => (TokenKind::Continue, None),
        RawKind::Do => (TokenKind::Do, None),
        RawKind::Let => (TokenKind::Let, None),
        RawKind::Var => (TokenKind::Var, None),
        RawKind::Mut => (TokenKind::Mut, None),
        RawKind::And => (TokenKind::And, None),
        RawKind::Or => (TokenKind::Or, None),
        RawKind::Xor => (TokenKind::Xor, None),
        RawKind::Not => (TokenKind::Not, None),
        RawKind::As => (TokenKind::As, None),
        RawKind::Struct => (TokenKind::Struct, None),
        RawKind::Impl => (TokenKind::Impl, None),
        RawKind::SelfValue => (TokenKind::SelfValue, None),
        RawKind::Last => (TokenKind::Last, None),
        RawKind::True => (TokenKind::True, None),
        RawKind::False => (TokenKind::False, None),
        RawKind::FloatLit((value, text)) => {
            (TokenKind::Float, Some(TokenValue::Float { value, text }))
        }
        RawKind::LParen => (TokenKind::LParen, None),
        RawKind::RParen => (TokenKind::RParen, None),
        RawKind::LBrace => (TokenKind::LBrace, None),
        RawKind::RBrace => (TokenKind::RBrace, None),
        RawKind::LBracket => (TokenKind::LBracket, None),
        RawKind::RBracket => (TokenKind::RBracket, None),
        RawKind::Comma => (TokenKind::Comma, None),
        RawKind::Semicolon => (TokenKind::Semicolon, None),
        RawKind::Colon => (TokenKind::Colon, None),
        RawKind::Period => (TokenKind::Period, None),
        RawKind::Hash => (TokenKind::Hash, None),
        RawKind::Underscore => (TokenKind::Underscore, None),
        RawKind::PlusPercent => (TokenKind::PlusPercent, None),
        RawKind::PlusPercentEq => (TokenKind::PlusPercentEq, None),
        RawKind::MinusPercent => (TokenKind::MinusPercent, None),
        RawKind::MinusPercentEq => (TokenKind::MinusPercentEq, None),
        RawKind::StarPercent => (TokenKind::StarPercent, None),
        RawKind::StarPercentEq => (TokenKind::StarPercentEq, None),
        RawKind::PlusEq => (TokenKind::PlusEq, None),
        RawKind::MinusEq => (TokenKind::MinusEq, None),
        RawKind::StarEq => (TokenKind::StarEq, None),
        RawKind::SlashEq => (TokenKind::SlashEq, None),
        RawKind::AmpersandEq => (TokenKind::AmpersandEq, None),
        RawKind::PipeEq => (TokenKind::PipeEq, None),
        RawKind::CaretEq => (TokenKind::CaretEq, None),
        RawKind::LShiftEq => (TokenKind::LShiftEq, None),
        RawKind::RShiftEq => (TokenKind::RShiftEq, None),
        RawKind::PercentEq => (TokenKind::PercentEq, None),

        RawKind::PlusPlus => (TokenKind::PlusPlus, None),
        RawKind::MinusMinus => (TokenKind::MinusMinus, None),
        RawKind::Arrow => (TokenKind::Arrow, None),
        RawKind::EqEq => (TokenKind::EqEq, None),
        RawKind::NotEq => (TokenKind::NotEq, None),
        RawKind::LtEq => (TokenKind::LtEq, None),
        RawKind::GtEq => (TokenKind::GtEq, None),
        RawKind::LShift => (TokenKind::LShift, None),
        RawKind::RShift => (TokenKind::RShift, None),
        RawKind::Pow => (TokenKind::Pow, None),
        RawKind::PowEq => (TokenKind::PowEq, None),
        RawKind::Eq => (TokenKind::Eq, None),
        RawKind::Lt => (TokenKind::Lt, None),
        RawKind::Gt => (TokenKind::Gt, None),
        RawKind::Plus => (TokenKind::Plus, None),
        RawKind::Minus => (TokenKind::Minus, None),
        RawKind::Star => (TokenKind::Star, None),
        RawKind::Slash => (TokenKind::Slash, None),
        RawKind::Tilde => (TokenKind::Tilde, None),
        RawKind::Ampersand => (TokenKind::Ampersand, None),
        RawKind::Pipe => (TokenKind::Pipe, None),
        RawKind::Caret => (TokenKind::Caret, None),
        RawKind::Percent => (TokenKind::Percent, None),
        RawKind::At => (TokenKind::At, None),
        RawKind::Ident(s) => (TokenKind::Ident, Some(TokenValue::Ident(s))),
        RawKind::Int(v) => (TokenKind::Int, Some(TokenValue::Int(v))),
        RawKind::Quote => unreachable!("string literals are scanned by `tokenize`"),
        RawKind::ReservedOp => unreachable!("`tokenize` refuses reserved operators"),
        RawKind::LineComment => unreachable!("line comments are skipped by Logos"),
    }
}

pub fn tokenize(input: &str) -> Result<Vec<Token>, LexError> {
    let mut tokens = Vec::new();
    let mut lexer = RawKind::lexer(input);

    while let Some(raw_res) = lexer.next() {
        match raw_res {
            Ok(RawKind::Quote) => {
                let open = lexer.span().start;
                let (bytes, end) = super::strings::scan(input, open)?;
                lexer.bump(end - lexer.span().end);
                tokens.push(Token {
                    kind: TokenKind::Str,
                    value: Some(TokenValue::Str(bytes)),
                    span: Span::new(open, end),
                });
            }
            Ok(RawKind::ReservedOp) => {
                let op = lexer.slice();
                let result = if op.contains('|') {
                    "it will saturate, giving the closest value of the type"
                } else {
                    "it will give the wrapped result and a `bool`, whether it overflowed"
                };
                return Err(LexError::new(
                    format!("`{op}` is not supported yet: {result}"),
                    lexer.span().into(),
                ));
            }
            Ok(raw) => {
                let (kind, value) = into_token_parts(raw);
                tokens.push(Token {
                    kind,
                    value,
                    span: lexer.span().into(),
                });
            }
            Err(_) => return Err(LexError::new("invalid token", lexer.span().into())),
        }
    }

    Ok(tokens)
}
