//! Byte-offset tokenizer for TypeScript and JavaScript source.
//!
//! Offsets are UTF-8 byte offsets into the source, which is what the engine's
//! `FnSource::Range` records. `>` is always its own token: the parser composes `>=`, `>>`,
//! `>>=`, `>>>` and `>>>=` from adjacent tokens, so closing a type-argument list never has to
//! split a token.

use super::{Diagnostic, LineIndex};
use crate::lexer::{numeric_digits, regex_close, template_delimiter};
use crate::spelling::dispatch::*;
use crate::token::Punct;
use lumen_common::float::{exact_u32, text::radix_prefixed};
use lumen_common::scan::{ascii_identifier_prefix, decimal_prefix, quoted_prefix};
use std::borrow::Cow;

// Keep Tok a concrete enum, including variant imports and constructors
// without a type annotation. Only the parser borrows the input.
macro_rules! token_kind {
    ($vis:vis enum $name:ident $(<$s:lifetime>)?, $text:ty, $punct:ty, $spelling:path) => {
        #[derive(Debug, Clone, PartialEq)]
        $vis enum $name $(<$s>)? {
            /// Identifiers and keywords alike (the parser decides by context).
            Ident($text),
            /// `#name`, stored with the leading `#`.
            Private($text),
            Str($text),
            Num(f64),
            BigInt($text),
            /// One template chunk. A template without substitutions is both head and tail.
            Template { cooked: $text, head: bool, tail: bool },
            Regex,
            Punct($punct),
            Eof,
        }

        impl $(<$s>)? Context for $name $(<$s>)? {
            fn previous(&self) -> Previous<'_> {
                match self {
                    Self::Ident(s) => Previous::Word(s),
                    Self::Punct(p) => Previous::Punct($spelling(*p)),
                    Self::Template { head, tail, .. } => Previous::Template(*head, *tail),
                    _ => Previous::Other,
                }
            }
        }
    };
}

// The public token exposes spellings. Keep the scanned operator kind for parsing.
token_kind!(pub enum Tok, String, &'static str, core::convert::identity);
token_kind!(pub(super) enum View<'s>, Cow<'s, str>, Punct, Punct::as_str);

// Only these facts about already emitted tokens affect lexing.
pub(super) enum Previous<'a> {
    Word(&'a str),
    Punct(&'static str),
    Template(bool, bool),
    Other,
}

pub(super) trait Context {
    fn previous(&self) -> Previous<'_>;
}

impl From<View<'_>> for Tok {
    #[inline]
    fn from(token: View<'_>) -> Tok {
        match token {
            View::Ident(s) => Tok::Ident(s.into_owned()),
            View::Private(s) => Tok::Private(s.into_owned()),
            View::Str(s) => Tok::Str(s.into_owned()),
            View::Num(n) => Tok::Num(n),
            View::BigInt(s) => Tok::BigInt(s.into_owned()),
            View::Template { cooked, head, tail } => Tok::Template { cooked: cooked.into_owned(), head, tail },
            View::Regex => Tok::Regex,
            View::Punct(p) => Tok::Punct(p.as_str()),
            View::Eof => Tok::Eof,
        }
    }
}

pub(super) mod storage {
    #[derive(Debug, Clone)]
    pub struct Token<K> {
        pub tok: K,
        pub start: u32,
        pub end: u32,
        /// A line terminator occurs between the previous token and this one.
        pub nl_before: bool,
    }

    pub struct Lexed<K> {
        pub tokens: Vec<Token<K>>,
        pub comments: Vec<super::Comment>,
    }
}

pub type Token = storage::Token<Tok>;
pub type Lexed = storage::Lexed<Tok>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comment {
    pub start: u32,
    pub end: u32,
    pub block: bool,
}

impl Comment {
    /// `/** ... */` (but not `/**/`).
    pub fn is_jsdoc(&self, src: &str) -> bool {
        self.block
            && src.as_bytes().get(self.start as usize + 2) == Some(&b'*')
            && self.end - self.start > 4
    }
}

/// Keywords after which a `/` starts a regular expression rather than a division.
const REGEX_AFTER_WORD: &[&str] = &[
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
    "extends",
];

#[derive(Clone, Copy, PartialEq)]
enum Brace {
    Block,
    Template,
}

/// Store source coordinates, lexical kind and one data word in the parser's
/// token vector. Names and plain strings are slices of the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Ident,
    Private,
    Str,
    /// An exact unsigned integer fits in the slot itself. Only other
    /// numbers need an index into the floating-point table.
    Num { inline: bool },
    BigInt,
    Template { head: bool, tail: bool },
    Regex,
    Punct(Punct),
    Eof,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Compact {
    pub start: u32,
    pub end: u32,
    slot: u32,
    pub tok: Kind,
    pub nl_before: bool,
}

const _: () = assert!(std::mem::size_of::<Compact>() == 16);

#[derive(Default)]
pub(super) struct Literals {
    numbers: Vec<f64>,
    decoded: Vec<String>,
}

impl Literals {
    /// Zero means the whole undelimited source span. An escape can produce
    /// no text (line continuation), leaving a borrowed suffix instead.
    #[inline]
    fn text_slot(&mut self, value: Cow<'_, str>, width: usize, end: usize) -> u32 {
        // Source locations are u32 throughout the public AST. Never reconstruct
        // text using truncated coordinates if a file extends past that range.
        if end <= u32::MAX as usize && matches!(&value, Cow::Borrowed(s) if s.len() == width) {
            return 0;
        }
        self.decoded.push(value.into_owned());
        self.decoded.len() as u32
    }
}

impl Compact {
    /// Keyword probes compare bytes. Construct a checked string slice only when
    /// the parser needs a name, a literal or a diagnostic.
    #[inline(always)]
    pub(super) fn ident_bytes<'a>(&self, src: &'a str, values: &'a Literals) -> &'a [u8] {
        debug_assert_eq!(self.tok, Kind::Ident);
        if self.slot == 0 {
            &src.as_bytes()[self.start as usize..self.end as usize]
        } else {
            values.decoded[self.slot as usize - 1].as_bytes()
        }
    }

    #[inline(always)]
    pub(super) fn text<'a>(&self, src: &'a str, values: &'a Literals) -> &'a str {
        if self.slot != 0 {
            return &values.decoded[self.slot as usize - 1];
        }
        let (start, end) = (self.start as usize, self.end as usize);
        match self.tok {
            Kind::Ident | Kind::Private | Kind::BigInt => &src[start..end],
            Kind::Str | Kind::Template { tail: true, .. } => &src[start + 1..end - 1],
            Kind::Template { tail: false, .. } => &src[start + 1..end - 2],
            _ => unreachable!("not a text token"),
        }
    }

    pub(super) fn number(&self, values: &Literals) -> f64 {
        match self.tok {
            Kind::Num { inline: true } => f64::from(self.slot),
            Kind::Num { inline: false } => values.numbers[self.slot as usize],
            _ => unreachable!("not a numeric token"),
        }
    }
}

/// One lexer emits either the public tokens or the compact parser stream.
pub(super) trait Stored<'s>: Sized {
    type Values: Default;
    fn store(tok: View<'s>, start: usize, end: usize, nl: bool, values: &mut Self::Values) -> Self;
    /// Store a plain identifier by its range alone when possible. The
    /// public token stream still needs the actual string.
    #[inline]
    fn source_name(_start: usize, _end: usize, _nl: bool, _private: bool) -> Option<Self> {
        None
    }
    fn site(&self) -> (u32, bool);
    fn previous<'a>(&'a self, src: &'a str, values: &'a Self::Values) -> Previous<'a>;
    fn replace_values(
        _kept: &[Self], _values: &mut Self::Values, _suffix: &mut [Self], _new: Self::Values,
    ) {}
}

impl<'s, K: Context + From<View<'s>>> Stored<'s> for storage::Token<K> {
    type Values = ();

    #[inline]
    fn store(tok: View<'s>, start: usize, end: usize, nl: bool, _: &mut ()) -> Self {
        Self { tok: tok.into(), start: start as u32, end: end as u32, nl_before: nl }
    }

    fn site(&self) -> (u32, bool) {
        (self.start, self.nl_before)
    }

    fn previous<'a>(&'a self, _: &'a str, _: &'a ()) -> Previous<'a> {
        self.tok.previous()
    }
}

impl<'s> Stored<'s> for Compact {
    type Values = Literals;

    #[inline(always)]
    fn store(tok: View<'s>, start: usize, end: usize, nl: bool, values: &mut Literals) -> Self {
        let width = end - start;
        let (tok, slot) = match tok {
            View::Ident(s) => (Kind::Ident, values.text_slot(s, width, end)),
            View::Private(s) => (Kind::Private, values.text_slot(s, width, end)),
            View::BigInt(s) => (Kind::BigInt, values.text_slot(s, width, end)),
            View::Str(s) => (Kind::Str, values.text_slot(s, width - 2, end)),
            View::Template { cooked, head, tail } => (
                Kind::Template { head, tail },
                values.text_slot(cooked, width - if tail { 2 } else { 3 }, end),
            ),
            // A leading minus, including that of -0, is a separate token.
            View::Num(n) => match exact_u32(n) {
                Some(i) => (Kind::Num { inline: true }, i),
                None => {
                    let slot = values.numbers.len() as u32;
                    values.numbers.push(n);
                    (Kind::Num { inline: false }, slot)
                }
            },
            View::Regex => (Kind::Regex, 0),
            View::Punct(p) => (Kind::Punct(p), 0),
            View::Eof => (Kind::Eof, 0),
        };
        Self { start: start as u32, end: end as u32, slot, tok, nl_before: nl }
    }

    #[inline]
    fn source_name(start: usize, end: usize, nl: bool, private: bool) -> Option<Self> {
        (end <= u32::MAX as usize).then_some(Self {
            start: start as u32, end: end as u32, slot: 0,
            tok: if private { Kind::Private } else { Kind::Ident },
            nl_before: nl,
        })
    }

    fn site(&self) -> (u32, bool) {
        (self.start, self.nl_before)
    }

    fn previous<'a>(&'a self, src: &'a str, values: &'a Literals) -> Previous<'a> {
        match self.tok {
            Kind::Ident => Previous::Word(self.text(src, values)),
            Kind::Punct(p) => Previous::Punct(p.as_str()),
            Kind::Template { head, tail } => Previous::Template(head, tail),
            _ => Previous::Other,
        }
    }

    fn replace_values(
        kept: &[Self], values: &mut Literals, suffix: &mut [Self], new: Literals,
    ) {
        // Slots are appended in token order. Keep any literal before the
        // slash, including ones in a surrounding template or function.
        if !values.numbers.is_empty() {
            let last = kept.iter().rev().find(|t| matches!(t.tok, Kind::Num { inline: false }));
            values.numbers.truncate(last.map_or(0, |t| t.slot as usize + 1));
        }
        if !values.decoded.is_empty() {
            let last = kept.iter().rev().find(|t| !matches!(t.tok, Kind::Num { .. }) && t.slot != 0);
            values.decoded.truncate(last.map_or(0, |t| t.slot as usize));
        }
        if values.numbers.is_empty() && values.decoded.is_empty() {
            *values = new;
            return;
        }
        if new.numbers.is_empty() && new.decoded.is_empty() {
            return;
        }
        for t in suffix {
            match t.tok {
                Kind::Num { inline: true } => {}
                Kind::Num { inline: false } => t.slot += values.numbers.len() as u32,
                _ if t.slot != 0 => t.slot += values.decoded.len() as u32,
                _ => {}
            }
        }
        values.numbers.extend(new.numbers);
        values.decoded.extend(new.decoded);
    }
}

pub fn lex(src: &str) -> Result<Lexed, Diagnostic> {
    lex_as(src)
}

pub(super) fn lex_as<'s, K: Context + From<View<'s>>>(src: &'s str) -> Result<storage::Lexed<K>, Diagnostic> {
    let (tokens, comments) = lex_tokens::<storage::Token<K>>(src, &mut ())?;
    Ok(storage::Lexed { tokens, comments })
}

pub(super) fn lex_tokens<'s, T: Stored<'s>>(
    src: &'s str,
    values: &mut T::Values,
) -> Result<(Vec<T>, Vec<Comment>), Diagnostic> {
    Lexer {
        src,
        values,
        b: src.as_bytes(),
        i: 0,
        // Keep initial storage bounded for inputs dominated by comments or literals.
        tokens: Vec::with_capacity(lumen_common::scan::token_capacity(src.len())),
        comments: Vec::new(),
        braces: Vec::new(),
        nl: false,
        force: None,
    }
    .run()
}

/// Re-tokenizes `src` from the token at index `at` onward, deciding whether a `/` there starts
/// a regular expression (`regex`) the way the parser's grammar position says, rather than by
/// the lexer's previous-token heuristic. Tokens before `at` (and their comments) are kept.
pub fn relex(src: &str, lexed: &mut Lexed, at: usize, regex: bool) -> Result<(), Diagnostic> {
    relex_as(src, lexed, at, regex)
}

pub(super) fn relex_as<'s, K: Context + From<View<'s>>>(
    src: &'s str,
    lexed: &mut storage::Lexed<K>,
    at: usize,
    regex: bool,
) -> Result<(), Diagnostic> {
    relex_tokens(src, &mut lexed.tokens, &mut lexed.comments, &mut (), at, regex)
}

pub(super) fn relex_tokens<'s, T: Stored<'s>>(
    src: &'s str,
    tokens: &mut Vec<T>,
    comments: &mut Vec<Comment>,
    values: &mut T::Values,
    at: usize,
    regex: bool,
) -> Result<(), Diagnostic> {
    let Some(tok) = tokens.get(at) else {
        return Ok(());
    };
    let (offset, nl) = tok.site();
    let start = offset as usize;
    let mut braces = Vec::new();
    for t in &tokens[..at] {
        match t.previous(src, values) {
            Previous::Punct("{") => braces.push(Brace::Block),
            Previous::Punct("}") => {
                braces.pop();
            }
            Previous::Template(head, tail) => {
                if !head {
                    braces.pop();
                }
                if !tail {
                    braces.push(Brace::Template);
                }
            }
            _ => {}
        }
    }
    // A speculative parse can abandon this interpretation of the slash.
    // Replace the suffix and its literals only after it has lexed successfully.
    let mut new = T::Values::default();
    let (mut suffix, notes) = Lexer::<T> {
        src,
        values: &mut new,
        b: src.as_bytes(),
        i: start,
        tokens: Vec::new(),
        comments: Vec::new(),
        braces,
        nl,
        force: Some(regex),
    }
    .run()?;
    tokens.truncate(at);
    T::replace_values(tokens, values, &mut suffix, new);
    tokens.extend(suffix);
    comments.retain(|c| (c.start as usize) < start);
    comments.extend(notes);
    Ok(())
}

struct Lexer<'s, 'a, T: Stored<'s>> {
    src: &'s str,
    b: &'s [u8],
    i: usize,
    tokens: Vec<T>,
    values: &'a mut T::Values,
    comments: Vec<Comment>,
    braces: Vec<Brace>,
    nl: bool,
    /// For the first token of a [`relex`]: whether a `/` starts a regular expression.
    force: Option<bool>,
}

pub fn is_id_start(c: char) -> bool {
    c == '_' || c == '$' || c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphabetic())
}

pub fn is_id_part(c: char) -> bool {
    is_id_start(c)
        || c.is_ascii_digit()
        || c == '\u{200c}'
        || c == '\u{200d}'
        || (!c.is_ascii() && c.is_alphanumeric())
}

impl<'s, T: Stored<'s>> Lexer<'s, '_, T> {
    /// Plain text can stay a source slice. Escapes add the decoded prefix
    /// as we scan, so only the final unescaped run remains to append.
    fn text(mut decoded: String, run: &'s str) -> Cow<'s, str> {
        if decoded.is_empty() {
            Cow::Borrowed(run)
        } else {
            decoded.push_str(run);
            Cow::Owned(decoded)
        }
    }

    fn err(&self, at: usize, msg: impl Into<String>) -> Diagnostic {
        LineIndex::new(self.src).diagnostic(1127, msg, at as u32, at as u32 + 1)
    }

    fn ch(&self) -> Option<char> {
        self.src[self.i..].chars().next()
    }

    fn peek_byte(&self, k: usize) -> u8 {
        self.b.get(self.i + k).copied().unwrap_or(0)
    }

    #[inline(always)]
    fn push(&mut self, tok: View<'s>, start: usize) {
        self.tokens.push(T::store(tok, start, self.i, self.nl, self.values));
        self.nl = false;
    }

    fn regex_allowed(&mut self) -> bool {
        if let Some(f) = self.force.take() {
            return f;
        }
        match self.tokens.last().map(|t| t.previous(self.src, self.values)) {
            None => true,
            Some(Previous::Punct(p)) => !matches!(p, ")" | "]" | "}" | "++" | "--"),
            Some(Previous::Word(w)) => REGEX_AFTER_WORD.contains(&w),
            Some(Previous::Template(_, tail)) => !tail,
            Some(Previous::Other) => false,
        }
    }

    fn run(mut self) -> Result<(Vec<T>, Vec<Comment>), Diagnostic> {
        if self.i == 0 && self.src.starts_with("#!") {
            self.i = lumen_common::search::memchr(b'\n', self.b).unwrap_or(self.b.len());
        }
        while let Some(&byte) = self.b.get(self.i) {
            let start = self.i;
            match ASCII_CLASS[byte as usize] {
                CLASS_IDENT if byte != b'#' => self.ident(start, byte as char, false)?,
                CLASS_SPACE => {
                    self.i += 1;
                    while matches!(self.b.get(self.i), Some(b' ' | b'\t')) {
                        self.i += 1;
                    }
                    continue;
                }
                CLASS_NEWLINE => {
                    self.nl = true;
                    self.i += 1;
                    continue;
                }
                CLASS_PUNCT | CLASS_ANGLE => {
                    // In type position every '>' closes one list. The parser
                    // composes shifts and comparisons in operator position.
                    let p = if byte == b'>' {
                        Punct::Gt
                    } else if let Some(p) = SIMPLE[byte as usize] {
                        p
                    } else {
                        self.punct_at(start)?
                    };
                    self.i += p.len();
                    match p {
                        // Only braces inside a template can hide a substitution's
                        // closing brace. Outer blocks need no stack entries.
                        Punct::LBrace if !self.braces.is_empty() => self.braces.push(Brace::Block),
                        Punct::RBrace if self.braces.pop() == Some(Brace::Template) => {
                            self.template(start, false)?;
                            continue;
                        }
                        _ => {}
                    }
                    self.push(View::Punct(p), start);
                }
                CLASS_DOT if !self.peek_byte(1).is_ascii_digit() => {
                    let p = if self.peek_byte(1) == b'.' { self.punct_at(start)? } else { Punct::Dot };
                    self.i += p.len();
                    self.push(View::Punct(p), start);
                }
                CLASS_DIGIT | CLASS_DOT => {
                    let tok = self.number()?;
                    self.push(tok, start);
                }
                CLASS_QUOTE => {
                    let s = self.string(byte as char)?;
                    self.push(View::Str(s), start);
                }
                _ => self.other(start)?,
            }
            if self.b.get(self.i) == Some(&b' ') {
                self.i += 1;
            }
        }
        let end = self.b.len();
        self.push(View::Eof, end);
        Ok((self.tokens, self.comments))
    }

    #[inline]
    fn punct_at(&self, start: usize) -> Result<Punct, Diagnostic> {
        Punct::scan(&self.b[start..]).ok_or_else(|| {
            self.err(start, format!("Invalid character '{}'", self.b[start] as char))
        })
    }

    // Only the less common cases need character decoding, comment handling
    // or a decision about a slash in its surrounding grammar.
    fn other(&mut self, start: usize) -> Result<(), Diagnostic> {
        let c = self.ch().expect("at the start of a token");
        if c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}' {
            self.nl = true;
            self.i += c.len_utf8();
        } else if c.is_whitespace() || c == '\u{feff}' {
            self.i += c.len_utf8();
        } else if c == '/' && self.peek_byte(1) == b'/' {
            self.i = crate::lexer::line_comment_end(self.b, start);
            self.comments.push(Comment { start: start as u32, end: self.i as u32, block: false });
        } else if c == '/' && self.peek_byte(1) == b'*' {
            let Some((end, has_nl, _)) = crate::lexer::block_comment_end(self.b, start) else {
                return Err(self.err(start, "Unterminated comment"));
            };
            self.nl |= has_nl;
            self.i = end;
            self.comments.push(Comment { start: start as u32, end: end as u32, block: true });
        } else if c == '/' {
            if self.regex_allowed() && self.regex() {
                self.push(View::Regex, start);
            } else {
                let p = self.punct_at(start)?;
                self.i = start + p.len();
                self.push(View::Punct(p), start);
            }
        } else if c == '#' {
            self.i += 1;
            let Some(first) = self.ch().filter(|&ch| is_id_start(ch) || ch == '\\') else {
                return Err(self.err(self.i, "Identifier expected"));
            };
            self.ident(start, first, true)?;
        } else if c == '`' {
            self.i += 1;
            self.template(start, true)?;
        } else if c == '\\' || is_id_start(c) {
            self.ident(start, c, false)?;
        } else {
            return Err(self.err(start, format!("Invalid character '{c}'")));
        }
        Ok(())
    }

    /// The caller already checked the first character, including after a private '#'.
    #[inline(always)]
    fn ident(&mut self, from: usize, first: char, private: bool) -> Result<(), Diagnostic> {
        let name = if first != '\\' {
            self.i += first.len_utf8();
            self.i += ascii_identifier_prefix::<true>(&self.b[self.i..]);
            if matches!(self.peek_byte(0), b'\\' | 0x80..) {
                self.ident_tail(from)?
            } else if let Some(t) = T::source_name(from, self.i, self.nl, private) {
                self.tokens.push(t);
                self.nl = false;
                return Ok(());
            } else {
                Cow::Borrowed(&self.src[from..self.i])
            }
        } else {
            self.ident_tail(from)?
        };
        self.push(if private { View::Private(name) } else { View::Ident(name) }, from);
        Ok(())
    }

    fn ident_tail(&mut self, from: usize) -> Result<Cow<'s, str>, Diagnostic> {
        let mut segment = from;
        let mut name = String::new();
        while let Some(c) = self.ch() {
            if c == '\\' {
                let at = self.i;
                if self.peek_byte(1) != b'u' {
                    return Err(self.err(at, "Invalid escape in identifier"));
                }
                name.push_str(&self.src[segment..at]);
                self.i += 2;
                let ch = self
                    .unicode_escape()
                    .ok_or_else(|| self.err(at, "Invalid escape"))?;
                name.push(ch);
                segment = self.i;
            } else if is_id_part(c) {
                self.i += c.len_utf8();
            } else {
                break;
            }
            self.i += ascii_identifier_prefix::<true>(&self.b[self.i..]);
        }
        Ok(Self::text(name, &self.src[segment..self.i]))
    }

    /// After `\u`: `XXXX` or `{X...}`.
    fn unicode_escape(&mut self) -> Option<char> {
        if self.peek_byte(0) == b'{' {
            let close = self.src[self.i..].find('}')?;
            let v = u32::from_str_radix(&self.src[self.i + 1..self.i + close], 16).ok()?;
            self.i += close + 1;
            char::from_u32(v)
        } else {
            let hex = self.src.get(self.i..self.i + 4)?;
            let v = u32::from_str_radix(hex, 16).ok()?;
            self.i += 4;
            Some(char::from_u32(v).unwrap_or('\u{fffd}'))
        }
    }

    fn number(&mut self) -> Result<View<'s>, Diagnostic> {
        let start = self.i;
        let radix = radix_prefixed(&self.src[start..]).map_or(10, |(radix, _)| radix);
        let mut separated = false;
        if radix == 10 {
            let (len, small) = decimal_prefix(&self.b[start..]);
            self.i += len;
            match self.peek_byte(0) {
                b'_' => separated = numeric_digits(self.b, &mut self.i, 10),
                b'.' | b'e' | b'E' | b'n' => {}
                _ => {
                    if let Some(n) = small {
                        return Ok(View::Num(n as f64));
                    }
                }
            }
        } else {
            self.i += 2;
            while let Some(&c) = self.b.get(self.i) {
                if c == b'n' || !(c.is_ascii_alphanumeric() || c == b'_') {
                    break;
                }
                separated |= c == b'_';
                self.i += 1;
            }
        }
        if self.peek_byte(0) == b'n' {
            self.i += 1;
            return Ok(View::BigInt(self.src[start..self.i].into()));
        }
        let digits = if radix == 10 {
            if self.peek_byte(0) == b'.' {
                self.i += 1;
                separated |= numeric_digits(self.b, &mut self.i, 10);
            }
            if self.peek_byte(0) | 0x20 == b'e' {
                let offset = 1 + usize::from(matches!(self.peek_byte(1), b'+' | b'-'));
                if self.peek_byte(offset).is_ascii_digit() {
                    self.i += offset;
                    separated |= numeric_digits(self.b, &mut self.i, 10);
                }
            }
            start
        } else {
            start + 2
        };
        // Keep the original spelling (including separators) for BigInts.
        // For numbers this non-validating lexer accepts even adjacent
        // underscores. Only such separated spellings need temporary text.
        let raw = &self.src[digits..self.i];
        let cleaned;
        let text = if separated {
            cleaned = raw.replace('_', "");
            cleaned.as_str()
        } else {
            raw
        };
        if radix == 10 {
            return text.parse::<f64>()
                .map(View::Num)
                .map_err(|_| self.err(start, "Invalid numeric literal"));
        }
        if let Ok(n) = u64::from_str_radix(text, radix) {
            return Ok(View::Num(n as f64));
        }
        // Preserve the typed parser's rounding for literals wider than u64.
        let mut acc = 0f64;
        for d in text.chars() {
            let digit = d.to_digit(radix).ok_or_else(|| self.err(start, "Invalid numeric literal"))?;
            acc = acc * f64::from(radix) + f64::from(digit);
        }
        Ok(View::Num(acc))
    }

    /// Reads one escape after `\` into `out`; returns false at end of input.
    fn escape(&mut self, out: &mut String) -> bool {
        let Some(c) = self.ch() else { return false };
        self.i += c.len_utf8();
        match c {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'v' => out.push('\u{b}'),
            '0' if !self.peek_byte(0).is_ascii_digit() => out.push('\0'),
            'x' => {
                let v = self
                    .src
                    .get(self.i..self.i + 2)
                    .and_then(|h| u32::from_str_radix(h, 16).ok());
                if let Some(v) = v {
                    self.i += 2;
                    out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                }
            }
            'u' => {
                if let Some(ch) = self.unicode_escape() {
                    out.push(ch);
                }
            }
            '\r' => {
                if self.peek_byte(0) == b'\n' {
                    self.i += 1;
                }
            }
            '\n' | '\u{2028}' | '\u{2029}' => {}
            other => out.push(other),
        }
        true
    }

    fn string(&mut self, quote: char) -> Result<Cow<'s, str>, Diagnostic> {
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        loop {
            let from = self.i;
            self.i += quoted_prefix(&self.b[from..], quote as u8, false);
            let c = self.peek_byte(0);
            if c != quote as u8 && c != b'\\' {
                return Err(self.err(start, "Unterminated string literal"));
            }
            let run = &self.src[from..self.i];
            self.i += 1;
            if c == quote as u8 {
                return Ok(Self::text(out, run));
            }
            out.push_str(run);
            if !self.escape(&mut out) {
                return Err(self.err(start, "Unterminated string literal"));
            }
        }
    }

    /// Lexes a template chunk; the opening backtick or `}` has been consumed.
    fn template(&mut self, start: usize, head: bool) -> Result<(), Diagnostic> {
        let mut cooked = String::new();
        let mut segment = self.i;
        loop {
            let Some(end) = template_delimiter(self.b, self.i) else {
                return Err(self.err(start, "Unterminated template literal"));
            };
            self.i = end;
            let c = self.b[self.i];
            let run = &self.src[segment..self.i];
            self.i += 1;
            if c == b'\\' {
                cooked.push_str(run);
                if !self.escape(&mut cooked) {
                    return Err(self.err(start, "Unterminated template literal"));
                }
                segment = self.i;
                continue;
            }
            let tail = c == b'`';
            if !tail {
                self.i += 1; // opening brace
                self.braces.push(Brace::Template);
            }
            self.push(View::Template { cooked: Self::text(cooked, run), head, tail }, start);
            return Ok(());
        }
    }

    /// Lex a regular expression literal, keeping the cursor at the opening
    /// slash if no closing slash can be found on this line.
    fn regex(&mut self) -> bool {
        let Ok(close) = regex_close(self.b, self.i) else {
            return false;
        };
        self.i = close + 1;
        while let Some(c) = self.ch() {
            if !is_id_part(c) {
                break;
            }
            self.i += c.len_utf8();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_same_tokens(owned: &[Token], views: &[storage::Token<View<'_>>]) {
        assert_eq!(owned.len(), views.len());
        for (t, v) in owned.iter().zip(views) {
            assert_eq!(t.tok, Tok::from(v.tok.clone()));
            assert_eq!((t.start, t.end, t.nl_before), (v.start, v.end, v.nl_before));
        }
    }

    fn assert_compact(src: &str, owned: &Lexed, tokens: &[Compact], values: &Literals) {
        assert_eq!(tokens.len(), owned.tokens.len());
        for (t, o) in tokens.iter().zip(&owned.tokens) {
            assert_eq!((t.start, t.end, t.nl_before), (o.start, o.end, o.nl_before));
            let text = || t.text(src, values).to_owned();
            let tok = match t.tok {
                Kind::Ident => Tok::Ident(text()),
                Kind::Private => Tok::Private(text()),
                Kind::Str => Tok::Str(text()),
                Kind::BigInt => Tok::BigInt(text()),
                Kind::Num { .. } => Tok::Num(t.number(values)),
                Kind::Template { head, tail } => Tok::Template { head, tail, cooked: text() },
                Kind::Regex => Tok::Regex,
                Kind::Punct(p) => Tok::Punct(p.as_str()),
                Kind::Eof => Tok::Eof,
            };
            assert_eq!(tok, o.tok, "offset {}", t.start);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn compact_text_does_not_slice_at_truncated_offsets() {
        let start = u32::MAX as usize;
        let mut values = Literals::default();
        assert!(Compact::source_name(start, start + 2, false, false).is_none());
        let tok = Compact::store(View::Ident("λ".into()), start, start + 2, false, &mut values);
        assert_eq!(tok.text("", &values), "λ");
        assert_eq!(tok.ident_bytes("", &values), "λ".as_bytes());
        let tok = Compact::store(View::Str("x".into()), start + 1, start + 4, false, &mut values);
        assert_eq!(tok.text("", &values), "x");
    }

    #[test]
    fn compact_tokens_preserve_text_cooking_and_coordinates() {
        assert!(!std::mem::needs_drop::<Compact>());
        for src in [
            r#"name #λ \u0061bc #a\u0062 'x' "x\n" 12n 42.5 0xFFn"#,
            r#"`a\n${x}z${1}`; ``; `${x}`; "";"#,
            "'\\\nλ' `\\\r\n${x}\\\n`",
            r#"\u0072eturn /word+/i; f(1) / x;"#,
        ] {
            let owned = lex(src).unwrap();
            let mut values = Literals::default();
            let (tokens, comments) = lex_tokens::<Compact>(src, &mut values).unwrap();
            assert_compact(src, &owned, &tokens, &values);
            assert_eq!(comments, owned.comments);
        }
    }

    #[test]
    fn compact_relex_discards_only_the_suffix_literals() {
        for (src, stored) in [
            (r#"/*head*/ `a\n${f(1, '\u0061') /2 + "\u0062"/i.test(3)}b\t`"#, false),
            (r#"/*head*/ `a\n${f(1.5, '\u0061', 42) /2.5 + "\u0062"/i.test(3.5, 4294967295)}b\t`"#, true),
        ] {
            let mut owned = lex(src).unwrap();
            let mut values = Literals::default();
            let (mut tokens, mut comments) = lex_tokens::<Compact>(src, &mut values).unwrap();
            let slash = tokens.iter().position(|t| t.tok == Kind::Punct(Punct::Slash)).unwrap();
            for regex in [true, false] {
                relex(src, &mut owned, slash, regex).unwrap();
                relex_tokens(src, &mut tokens, &mut comments, &mut values, slash, regex).unwrap();
                assert_compact(src, &owned, &tokens, &values);
                assert_eq!(comments, owned.comments);
                let expected = if regex { 2 } else { 3 };
                assert_eq!(values.numbers.len(), if stored { expected } else { 0 });
                assert_eq!(values.decoded.len(), if regex { 3 } else { 4 });
            }
        }
    }

    #[test]
    fn numeric_spans_keep_rounding_suffixes_and_permissive_separators() {
        let src = "0 1__2 1. .5 1.E+2 1_0.2_5e-1 0Xff_ff 0b1_0 0o7 4294967295 4294967296 \
                   0x10000000000000000 1e309 9007199254740993 1_2n 0xF_Fn 1e+z";
        let owned = lex(src).unwrap();
        let mut values = Literals::default();
        let (tokens, _) = lex_tokens::<Compact>(src, &mut values).unwrap();
        assert_compact(src, &owned, &tokens, &values);
        for (i, n) in [
            0.0, 12.0, 1.0, 0.5, 100.0, 1.025, 65535.0, 2.0, 7.0,
            4294967295.0, 4294967296.0, 18446744073709551616.0, f64::INFINITY, 9007199254740992.0,
        ].into_iter().enumerate() {
            assert_eq!(owned.tokens[i].tok, Tok::Num(n));
        }
        assert_eq!(values.numbers.len(), 6);
        assert_eq!(owned.tokens[14].tok, Tok::BigInt("1_2n".into()));
        assert_eq!(owned.tokens[15].tok, Tok::BigInt("0xF_Fn".into()));
        assert_eq!(owned.tokens[16].tok, Tok::Num(1.0));
        assert_eq!(owned.tokens[17].tok, Tok::Ident("e".into()));
        for src in ["λ 0b102", "λ 0xFG", "λ 0o8"] {
            let err = lex(src).err().unwrap();
            assert_eq!(err.span.start, "λ ".len());
            assert_eq!(err.message, "Invalid numeric literal");
        }
    }

    #[test]
    fn regex_scanning_keeps_unicode_flags_classes_and_line_breaks() {
        let src = r"return /[a/b\]]λ\/π/giuλ; a / b;";
        let owned = lex(src).unwrap();
        assert_eq!(owned.tokens[1].tok, Tok::Regex);
        assert_eq!(owned.tokens[1].end as usize, src.find(';').unwrap());
        assert_eq!(owned.tokens[4].tok, Tok::Punct("/"));
        for line in ["\r", "\n", "\u{2028}", "\u{2029}"] {
            let src = format!("return /a{line}b/");
            let lexed = lex(&src).unwrap();
            assert_eq!(lexed.tokens[1].tok, Tok::Punct("/"));
            assert!(lexed.tokens[3].nl_before);
        }
    }

    #[test]
    fn plain_text_is_borrowed_and_escapes_are_decoded() {
        let src = r#"name #λ \u0061bc #a\u0062 'x' "x\n" 12n `x$y$${value}\u0061`"#;
        let result: storage::Lexed<View<'_>> = lex_as(src).unwrap();
        let t = &result.tokens;
        assert!(matches!(t[0].tok, View::Ident(Cow::Borrowed("name"))));
        assert!(matches!(t[1].tok, View::Private(Cow::Borrowed("#λ"))));
        assert!(matches!(&t[2].tok, View::Ident(Cow::Owned(n)) if n == "abc"));
        assert!(matches!(&t[3].tok, View::Private(Cow::Owned(n)) if n == "#ab"));
        assert!(matches!(t[4].tok, View::Str(Cow::Borrowed("x"))));
        assert!(matches!(&t[5].tok, View::Str(Cow::Owned(s)) if s == "x\n"));
        assert!(matches!(t[6].tok, View::BigInt(Cow::Borrowed("12n"))));
        assert!(matches!(t[7].tok, View::Template { cooked: Cow::Borrowed("x$y$"), head: true, tail: false }));
        assert!(matches!(&t[9].tok, View::Template { cooked: Cow::Owned(s), head: false, tail: true } if s == "a"));
        let owned = lex(&String::from(src)).unwrap();
        assert_same_tokens(&owned.tokens, t);
        use Tok::*;
        let end = Eof;
        assert_eq!(owned.tokens.last().unwrap().tok, end);
        let mut detached = Lexed { tokens: Vec::new(), comments: Vec::new() };
        detached.tokens.push(Token { tok: Ident("word".into()), start: 0, end: 4, nl_before: false });
        assert!(matches!(detached.tokens[0].tok, Ident(_)));
    }

    #[test]
    fn failed_relex_preserves_the_original_stream() {
        let src = r"/*head*/ of /\x/i; /*tail*/";
        let mut lexed = lex(src).unwrap();
        let original = format!("{:?}", lexed.tokens);
        let comments = lexed.comments.clone();
        let slash = lexed.tokens.iter().position(|t| t.tok == Tok::Regex).unwrap();
        let err = relex(src, &mut lexed, slash, false).unwrap_err();
        assert_eq!(err.span.start, src.find(r"\x").unwrap());
        assert_eq!(format!("{:?}", lexed.tokens), original);
        assert_eq!(lexed.comments, comments);
    }

    #[test]
    fn relex_keeps_template_stack_and_existing_comments_in_both_modes() {
        let src = "/*head*/ `a${f() /word/i.test(x)}b`";
        let mut owned = lex(src).unwrap();
        let mut view: storage::Lexed<View<'_>> = lex_as(src).unwrap();
        let slash = owned.tokens.iter().position(|t| t.tok == Tok::Punct("/")).unwrap();
        for regex in [true, false] {
            relex(src, &mut owned, slash, regex).unwrap();
            relex_as(src, &mut view, slash, regex).unwrap();
            assert_eq!(matches!(owned.tokens[slash].tok, Tok::Regex), regex);
            assert_same_tokens(&owned.tokens, &view.tokens);
            assert_eq!(owned.comments.len(), 1);
            assert_eq!(owned.comments, view.comments);
            assert!(view.tokens.iter().any(|t| matches!(t.tok, View::Template { tail: true, .. })));
        }
    }

    #[test]
    fn dispatch_preserves_operators_and_template_brace_depth() {
        for &op in crate::spelling::PUNCTUATORS {
            let src = format!("x {op} y");
            let lexed = lex(&src).unwrap();
            let tokens = &lexed.tokens;
            if op.starts_with('>') {
                for (i, c) in op.char_indices() {
                    assert_eq!(tokens[i + 1].tok, Tok::Punct(if c == '>' { ">" } else { "=" }));
                }
            } else {
                assert_eq!(tokens[1].tok, Tok::Punct(op));
            }
        }
        let src = "#!skip\r\n\t { \u{feff}#λ /*x*/ `a${{ k: `b${y}c` }.k}d` } \u{2029} /=";
        let lexed = lex(src).unwrap();
        let mut values = Literals::default();
        let (tokens, comments) = lex_tokens::<Compact>(src, &mut values).unwrap();
        assert_compact(src, &lexed, &tokens, &values);
        assert_eq!(comments, lexed.comments);
        assert!(tokens[0].nl_before);
        assert_eq!(lexed.tokens[1].tok, Tok::Private("#λ".into()));
        let tails: Vec<_> = lexed.tokens.iter().filter_map(|t| match &t.tok {
            Tok::Template { cooked, head: false, tail: true } => Some(cooked.as_str()),
            _ => None,
        }).collect();
        assert_eq!(tails, ["c", "d"]);
        let slash = &tokens[tokens.len() - 2];
        assert_eq!(slash.tok, Kind::Punct(Punct::DivAssign));
        assert!(slash.nl_before);
    }

    #[test]
    fn punctuation_splits_type_closers_and_conditional_decimals() {
        let tokens = lex("a?.5:b?.c; T<U<V>>>=x; y??=z").unwrap().tokens;
        let found: Vec<_> = tokens.iter().filter_map(|token| match token.tok {
            Tok::Punct(p) => Some(p),
            _ => None,
        }).collect();
        assert_eq!(found, ["?", ":", "?.", ";", "<", "<", ">", ">", ">", "=", ";", "??="]);
        assert_eq!(tokens[2].tok, Tok::Num(0.5));
    }

    #[test]
    fn identifier_boundaries_keep_unicode_escapes_and_private_names() {
        let src = concat!(
            "\u{feff}$_9\u{a0}fooλ9\u{200d}z\t", r"ab\u0063de #abλ #\u0065nd", "\r\nend",
        );
        let tokens = lex(src).unwrap().tokens;
        assert_eq!(tokens[0].tok, Tok::Ident("$_9".into()));
        assert_eq!(tokens[1].tok, Tok::Ident("fooλ9\u{200d}z".into()));
        assert_eq!(tokens[2].tok, Tok::Ident("abcde".into()));
        assert_eq!(tokens[3].tok, Tok::Private("#abλ".into()));
        assert_eq!(tokens[4].tok, Tok::Private("#end".into()));
        assert_eq!(tokens[5].tok, Tok::Ident("end".into()));
        assert!(tokens[5].nl_before);
        assert!(tokens[..5].iter().all(|t| !t.nl_before));
        assert_eq!(tokens[5].end as usize, src.len());
        for invalid in ["#", "#5", "# ", "#\\x", r"a\x"] {
            assert_eq!(lex(invalid).err().expect("invalid identifier").span.start, 1, "{invalid}");
        }
    }

    #[test]
    fn plain_decimal_integers_keep_suffixes_and_byte_offsets() {
        let t = lex("0012+34n 0x1f 2e-1 .5").unwrap().tokens;
        assert_eq!(t[0].tok, Tok::Num(12.0));
        assert_eq!((t[0].end, t[2].start), (4, 5));
        assert_eq!(t[2].tok, Tok::BigInt("34n".into()));
        assert_eq!(t[3].tok, Tok::Num(31.0));
        assert_eq!(t[4].tok, Tok::Num(0.2));
        assert_eq!(t[5].tok, Tok::Num(0.5));
    }

    #[test]
    fn source_names_keep_trivia_slashes_and_template_boundaries() {
        let src = concat!(
            "\u{feff}\x0b\x0c $a\t\u{a0}/= 4;\r\n",
            "return /* λ */ /[}]/i; // next\u{2028}",
            "`a${{ x: 42 }.x / 3}b` \u{2029}#λ"
        );
        let owned = lex(src).unwrap();
        let mut values = Literals::default();
        let (tokens, comments) = lex_tokens::<Compact>(src, &mut values).unwrap();
        assert_compact(src, &owned, &tokens, &values);
        assert_eq!(comments, owned.comments);
        assert_eq!(comments.len(), 2);
        let t = &owned.tokens;
        assert_eq!(t[0].tok, Tok::Ident("$a".into()));
        assert!(!t[0].nl_before);
        assert_eq!(t[1].tok, Tok::Punct("/="));
        assert!(t[4].nl_before);
        assert_eq!(t[5].tok, Tok::Regex);
        assert!(t[7].nl_before);
        assert!(matches!(t[7].tok, Tok::Template { head: true, tail: false, .. }));
        assert!(matches!(t[t.len() - 3].tok, Tok::Template { head: false, tail: true, .. }));
        assert_eq!(t[t.len() - 2].tok, Tok::Private("#λ".into()));
        assert!(t[t.len() - 2].nl_before);
        for bad in ["π \0", "π 🦀", "π \\x", "π /*"] {
            let err = lex(bad).err().unwrap();
            assert_eq!(err.span.start, "π ".len(), "{bad:?}");
        }
    }

    #[test]
    fn comments_keep_doc_ranges_and_line_separators() {
        let src = "x/** α→\u{2029} */y// →\u{2028}z";
        let lexed = lex(src).unwrap();
        let comments = &lexed.comments;
        assert_eq!(comments.len(), 2);
        assert!(comments[0].is_jsdoc(src));
        assert_eq!(comments[0].end, src.find('y').unwrap() as u32);
        assert_eq!(comments[1].end, src.find('\u{2028}').unwrap() as u32);
        assert!(lexed.tokens[1].nl_before && lexed.tokens[2].nl_before);
        assert!(lex("/* split * /").is_err());
    }

    #[test]
    fn string_runs_keep_unicode_nul_and_byte_offsets() {
        let src = "\"a\0λ\\\r\nb\\x63\\\"d\u{2028}\" next";
        let tokens = lex(src).unwrap().tokens;
        assert_eq!(tokens[0].tok, Tok::Str("a\0λbc\"d\u{2028}".into()));
        assert_eq!(tokens[0].end, src.find(' ').unwrap() as u32);
        assert_eq!(tokens[1].start, tokens[0].end + 1);
        for bad in ["'x\n'", "'x\r'", "'x\\", "'x"] {
            assert!(lex(bad).is_err());
        }
    }

    #[test]
    fn identifier_runs_keep_unicode_escapes_and_private_name_boundaries() {
        let src = r"#a123456789012345$λ\u0062.c$\u0030";
        let tokens = lex(src).unwrap().tokens;
        let dot = src.find('.').unwrap() as u32;
        assert_eq!(tokens[0].tok, Tok::Private("#a123456789012345$λb".into()));
        assert_eq!(tokens[0].end, dot);
        assert_eq!(tokens[1].tok, Tok::Punct("."));
        assert_eq!(tokens[2].tok, Tok::Ident("c$0".into()));
        assert_eq!((tokens[2].start, tokens[2].end), (dot + 1, src.len() as u32));
        assert!(lex("#1bad").is_err());
    }
}
