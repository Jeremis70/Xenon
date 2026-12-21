# Text

`str` is text: a view of bytes that are always valid UTF-8, like a `[]u8`
that cannot break a character. String literals write it.

```xe
//# from std import print;
let str greeting = "héllo, wörld";
let usize bytes = greeting.length;     // 14: `é` and `ö` take two bytes each
let str first = @greeting[0 until 6];  // "héllo"
print(first);
```

## String literals

A literal is written between double quotes. Its type comes from where it
goes, as an integer literal's does:

- `str`, its default type: the text, checked to be valid UTF-8.
- `[]u8`: the same bytes, any bytes, as a read-only slice.
- `[N]u8`: a copy of the bytes into an array of exactly `N` of them,
  which can then change without touching the literal.

```xe
let str text = "abc";
let []u8 raw = "\xFF\x00";         // not UTF-8: fine for bytes
var [4]u8 tag = "RIFF";            // a copy
tag[0] = 0;
```

```xe fails
let str bad = "\xFF";   // error: a `str` must be valid UTF-8, and this literal is not (byte `\xFF`); give it the type `[]u8` to hold bytes; as an argument, pass a variable such as `let []u8 b = "...";`
```

A literal is static data, stored once in the program: a `str` or `[]u8`
of a literal can be returned from any function. A `[]mut u8` of a literal
is an error, since the literal cannot change.

When overloads differ by `str` and `[]u8` (or arrays of them), a string
literal takes its default type: `print("hi")` calls `print(str)`. With
several literal arguments, the chosen function must give every one of them
`str`; a call that would give one `str` and another `[]u8` is ambiguous.
See [Overloading](functions.md#overloading).

### Escapes

| Escape | Meaning |
| --- | --- |
| `\n` `\t` `\r` `\0` | line feed, tab, carriage return, zero byte |
| `\\` `\"` | a backslash, a double quote |
| `\xHH` | the byte `HH`, two hexadecimal digits |
| `\u{H...}` | the character `H...`, one to six hexadecimal digits; not a surrogate, at most `10FFFF` |
| `\{` | a brace |

Any other escape is an error that lists these. A bare `{` is reserved for
interpolation later: write `\{`. A literal cannot span lines: a line break
inside one is an error suggesting `\n`, and a literal without its closing
quote is reported at the end of the line it starts on.

Source files are UTF-8 themselves; a file that is not is refused when it
is loaded. A byte order mark at the very start of a file, which some
editors write, is skipped; anywhere else it is an ordinary character, kept
inside a literal and refused outside one.

## The UTF-8 guarantee

Every `str` holds valid UTF-8, and every operation keeps it so:

- A `str` literal is checked when it is compiled.
- A range of a `str`, `@s[i until j]`, cuts only between characters. A
  constant cut inside a character of a known literal is a compile error;
  any other is checked when the program runs.
- Bytes become text only through a literal: there is no conversion from
  `[]u8` to `str` yet.

```xe
let str s = "déjà";
let str d = @s[0 until 3];   // "dé": `é` is bytes 1 and 2
let str a = @s[3 to last];   // "jà"
```

## Using text

- `.length` is the number of bytes, a `usize`; `.pointer` is a `*u8` to
  the first. Neither can be assigned.
- `.bytes()` is the same bytes as a `[]u8`, for anything byte by byte:
  `s.bytes()[0]`, `for u8 b in s.bytes()`, or `s.bytes()[last to 0]`.
- `==` and `!=` compare two `str`s byte by byte. There is no ordering and
  no `+`.

What would read a byte as if it were a character is refused, with a hint:

```xe fails
let str s = "abc";
let u8 b = s[0];   // error: a `str` cannot be indexed: a byte may be part of a character; read its bytes with `.bytes()[i]`
```

```xe fails
let str s = "abc";
for u8 b in s { }   // error: a `str` is not a sequence of bytes; loop over its `.bytes()`
```

A `str` and a `[]u8` do not compare: compare `s.bytes()` with the bytes.
A range place of a `str` (`s[last to 0]` without `@`) is an error, since
reversing its bytes would break its characters.

`str` cannot appear in an `extern fn` signature: pass `s.pointer` and
`s.length` as separate arguments.

## Printing

std's `print(str text)` writes the text and a line feed to standard output,
next to `print(i128)`. On Windows, a console gets the text as UTF-16
through `WriteConsoleW`, so accents and other characters show as written;
a file or a pipe gets the UTF-8 bytes unchanged.

```xe
//# from std import print;
print("déjà vu");
print(42);
```

Not yet: characters (`char`), owned and growable text (`String`),
interpolation, and raw string literals.
