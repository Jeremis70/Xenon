//! String literals: from the opening quote to the closing one, escapes
//! decoded into bytes.
//!
//! A literal holds bytes, not text: `\xFF` is a byte, and whether the bytes
//! are valid UTF-8 matters only once the literal is typed (`str` must be,
//! `[]u8` need not).

use std::iter::Peekable;

use crate::error::LexError;
use crate::source::Span;

/// The escapes a literal may hold, as error messages list them.
const ESCAPES: &str = r#"`\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\xHH`, `\u{...}` and `\{`"#;

/// Scans the literal whose opening quote is at byte `open` of `input`.
/// Returns its bytes and the offset just past its closing quote.
pub(super) fn scan(input: &str, open: usize) -> Result<(Vec<u8>, usize), LexError> {
    let mut bytes = Vec::new();
    let mut chars = input[open + 1..]
        .char_indices()
        .map(|(at, c)| (open + 1 + at, c))
        .peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Ok((bytes, at + 1)),
            '\\' => escape(input, at, &mut chars, &mut bytes)?,
            '{' => {
                return Err(LexError::new(
                    "`{` is reserved in string literals; write `\\{` for a brace",
                    Span::new(at, at + 1),
                ));
            }
            '\n' | '\r' => return Err(line_break(input, open, at)),
            c => {
                let mut buffer = [0; 4];
                bytes.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    Err(unterminated(input, open))
}

/// The error for a line break at `at` inside the literal opened at `open`.
///
/// If the literal goes on to close the way a literal ends, before `;`, `,`,
/// `)`, `]`, `}` or the end of a line, it was meant to span lines. Otherwise
/// its closing quote is missing, and the next quote opens another literal.
fn line_break(input: &str, open: usize, at: usize) -> LexError {
    let rest = &input[at..];
    let mut escaped = false;
    let close = rest.char_indices().find(|&(_, c)| {
        let found = c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        found
    });
    let ends_like_a_literal = close.is_some_and(|(close, _)| {
        let after = rest[close + 1..].trim_start_matches([' ', '\t']);
        after.is_empty() || after.starts_with([';', ',', ')', ']', '}', '\n', '\r'])
    });
    if ends_like_a_literal {
        LexError::new(
            "a string literal cannot span lines; write `\\n` for a line break",
            Span::new(at, at + 1),
        )
    } else {
        unterminated(input, open)
    }
}

/// The error for a literal opened at `open` and never closed: at the end of
/// the line where it starts.
fn unterminated(input: &str, open: usize) -> LexError {
    let end = input[open..]
        .find(['\n', '\r'])
        .map_or(input.len(), |at| open + at);
    LexError::new(
        "unterminated string literal: add the closing `\"`",
        Span::new(end, end),
    )
}

/// Decodes the escape whose `\` is at `at`, pushing its bytes.
fn escape(
    input: &str,
    at: usize,
    chars: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    bytes: &mut Vec<u8>,
) -> Result<(), LexError> {
    let Some((_, c)) = chars.next() else {
        return Err(unterminated(input, at));
    };
    let byte = match c {
        'n' => b'\n',
        't' => b'\t',
        'r' => b'\r',
        '0' => 0,
        '\\' => b'\\',
        '"' => b'"',
        '{' => b'{',
        'x' => {
            // Only digits are taken: the closing quote stays a quote.
            let mut digits = String::new();
            while digits.len() < 2
                && let Some((_, c)) = chars.next_if(|(_, c)| c.is_ascii_hexdigit())
            {
                digits.push(c);
            }
            if digits.len() < 2 {
                return Err(LexError::new(
                    "`\\x` takes two hexadecimal digits, as in `\\x41`",
                    Span::new(at, at + 2 + digits.len()),
                ));
            }
            bytes.push(u8::from_str_radix(&digits, 16).expect("two hexadecimal digits"));
            return Ok(());
        }
        'u' => return unicode(at, chars, bytes),
        other => {
            let end = at + 1 + other.len_utf8();
            return Err(LexError::new(
                format!("unknown escape `\\{other}`; the escapes are {ESCAPES}"),
                Span::new(at, end),
            ));
        }
    };
    bytes.push(byte);
    Ok(())
}

/// Decodes `\u{...}`, whose `\` is at `at`: one to six hexadecimal digits
/// naming a Unicode scalar value, pushed as UTF-8.
fn unicode(
    at: usize,
    chars: &mut Peekable<impl Iterator<Item = (usize, char)>>,
    bytes: &mut Vec<u8>,
) -> Result<(), LexError> {
    let form = "`\\u` takes one to six hexadecimal digits in braces, as in `\\u{1F600}`";
    let mut end = at + 2;
    let mut digits = String::new();
    let mut opened = false;
    // Only the form's characters are taken: the closing quote stays a
    // quote.
    while let Some((offset, c)) = chars
        .next_if(|&(_, c)| c.is_ascii_hexdigit() || (c == '{' && !opened) || (c == '}' && opened))
    {
        end = offset + c.len_utf8();
        match c {
            '{' if !opened => opened = true,
            '}' if opened => {
                let span = Span::new(at, end);
                if digits.is_empty() || digits.len() > 6 {
                    return Err(LexError::new(form, span));
                }
                let value =
                    u32::from_str_radix(&digits, 16).map_err(|_| LexError::new(form, span))?;
                let Some(c) = char::from_u32(value) else {
                    let reason = if (0xD800..=0xDFFF).contains(&value) {
                        "a surrogate, which UTF-8 cannot hold"
                    } else {
                        "above the largest, `10FFFF`"
                    };
                    return Err(LexError::new(
                        format!("`\\u{{{digits}}}` is not a Unicode character: it is {reason}"),
                        span,
                    ));
                };
                let mut buffer = [0; 4];
                bytes.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
                return Ok(());
            }
            c if opened => digits.push(c),
            _ => return Err(LexError::new(form, Span::new(at, end))),
        }
    }
    Err(LexError::new(form, Span::new(at, end)))
}
