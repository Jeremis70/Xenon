use crate::error::{LexError, LexResult};
use crate::frontend::tokens::{Token, tokenize};

pub fn lex(input: &str) -> LexResult<Vec<Token>> {
    tokenize(input).map_err(|span| LexError { span })
}

/// Lexes `input`, the text of a file whose first byte is at offset `base`
/// of its source map: every span is shifted by `base`.
pub fn lex_at(input: &str, base: usize) -> LexResult<Vec<Token>> {
    let shift =
        |span: crate::source::Span| crate::source::Span::new(span.start + base, span.end + base);
    let mut tokens = lex(input).map_err(|error| LexError {
        span: shift(error.span),
    })?;
    for token in &mut tokens {
        token.span = shift(token.span);
    }
    Ok(tokens)
}
