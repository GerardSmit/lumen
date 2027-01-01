//! Python tokenizer.
//!
//! Produces the token stream CPython's tokenizer would, minus comments and blank-line `NL`
//! tokens: names, keywords, operators, numbers, strings, and `INDENT`/`DEDENT`/`NEWLINE`
//! bookkeeping. Integer literals are converted to decimal digit strings, string literals are
//! decoded; f-strings are delimited here (PEP 701) and kept raw for the parser to split.
//!
//! [`tokenize_extra`] is the `tokenize` module's view of the same scan: every token with its
//! source text and end position, plus comments, `NL` and the PEP 701 f-string tokens.

// The path keeps the module resolvable when `build.rs` includes this file from the crate root.
#[path = "lexer/string.rs"]
pub(crate) mod string;

use std::borrow::Cow;
use std::rc::Rc;

use lumen_common::scan::{ascii_identifier_prefix, quoted_prefix};
use lumen_common::search::{memchr, memchr2, places};

use crate::ast::Ident;
use crate::parser::SyntaxError;
use crate::unicode::{is_xid_continue, is_xid_start, nfkc};
use string::{decode_bytes, decode_str, find_end, Quote, ScanErr};

const MAX_BRACKET_DEPTH: usize = 200;
const MAX_INDENT_DEPTH: usize = 100;
const TAB_SIZE: u32 = 8;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(Ident),
    /// A reserved word.
    Kw(&'static str),
    /// An operator or delimiter.
    Op(&'static str),
    /// Decimal digits of an integer literal.
    Int(Rc<str>),
    Float(f64),
    Imag(f64),
    Str(Rc<str>),
    Bytes(Rc<[u8]>),
    /// An f-string (or a t-string, PEP 750); `body` is the raw text between the quotes.
    FStr {
        body: Rc<[char]>,
        raw: bool,
        template: bool,
        line: u32,
        col: u32,
    },
    Newline,
    Indent,
    Dedent,
    EndMarker,
    /// The tokens below come from [`tokenize_extra`] only.
    Comment,
    Nl,
    FStart,
    FMiddle,
    FEnd,
    TStart,
    TMiddle,
    TEnd,
    /// A character that starts no token.
    Error,
}

/// A token of [`tokenize_extra`]: its source text and end position (`col` in characters).
#[derive(Clone, Debug, PartialEq)]
pub struct RawToken {
    pub tok: Tok,
    pub text: String,
    pub start: (u32, u32),
    pub end: (u32, u32),
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
    end_line: u32,
    end_col: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    pub col: u32,
}

const OPS: &[&str] = &[
    "**=", "//=", ">>=", "<<=", "...", "**", "//", ">>", "<<", "<=", ">=", "==", "!=", "->", "+=",
    "-=", "*=", "/=", "%=", "&=", "|=", "^=", "@=", ":=", "+", "-", "*", "/", "%", "@", "&", "|",
    "^", "~", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":", ".", ";", "=",
];

/// An f-string error message as a t-string reports it.
pub(crate) fn tstring_msg(msg: String, template: bool) -> String {
    match msg.strip_prefix("f-string") {
        Some(rest) if template => format!("t-string{rest}"),
        _ => msg,
    }
}

pub fn keyword(s: &str) -> Option<&'static str> {
    lumen_common::keyword!(s,
        "False" => "False", "None" => "None", "True" => "True", "and" => "and",
        "as" => "as", "assert" => "assert", "async" => "async", "await" => "await",
        "break" => "break", "class" => "class", "continue" => "continue", "def" => "def",
        "del" => "del", "elif" => "elif", "else" => "else", "except" => "except",
        "finally" => "finally", "for" => "for", "from" => "from", "global" => "global",
        "if" => "if", "import" => "import", "in" => "in", "is" => "is",
        "lambda" => "lambda", "nonlocal" => "nonlocal", "not" => "not", "or" => "or",
        "pass" => "pass", "raise" => "raise", "return" => "return", "try" => "try",
        "while" => "while", "with" => "with", "yield" => "yield",
    )
}

/// Converts digits in `radix` (2, 8 or 16; no separators) to a decimal digit string.
fn radix_to_decimal(digits: &str, radix: u64) -> String {
    if let Ok(value) = u64::from_str_radix(digits, radix as u32) {
        return value.to_string();
    }
    if digits.len() > 64 {
        if let Some(n) = lumen_common::bigint::BigInt::parse_radix(digits, radix as u32) {
            return n.to_string_radix(10);
        }
    }
    const BASE: u64 = 1_000_000_000;
    let mut limbs: Vec<u64> = vec![0];
    for d in digits.chars() {
        let mut carry = d.to_digit(16).unwrap_or(0) as u64;
        for limb in limbs.iter_mut() {
            let v = *limb * radix + carry;
            *limb = v % BASE;
            carry = v / BASE;
        }
        while carry > 0 {
            limbs.push(carry % BASE);
            carry /= BASE;
        }
    }
    let mut out = String::new();
    for (k, limb) in limbs.iter().rev().enumerate() {
        if k == 0 {
            out.push_str(&limb.to_string());
        } else {
            out.push_str(&format!("{limb:09}"));
        }
    }
    out
}

/// Both representations have one element per character, so offsets can
/// index either a borrowed ASCII file or an existing slice of scalars.
#[derive(Clone, Copy)]
pub(crate) enum CharacterSource<'a> {
    Ascii(&'a str),
    Chars(&'a [char]),
}

impl<'a> CharacterSource<'a> {
    fn from_text(text: &'a str, wide: &'a mut Vec<char>) -> Self {
        if text.is_ascii() {
            Self::Ascii(text)
        } else {
            wide.clear();
            wide.reserve(text.len());
            wide.extend(text.chars());
            Self::Chars(wide)
        }
    }

    fn len(self) -> usize {
        match self {
            Self::Ascii(s) => s.len(),
            Self::Chars(s) => s.len(),
        }
    }

    fn get(self, i: usize) -> Option<char> {
        match self {
            Self::Ascii(s) => s.as_bytes().get(i).copied().map(char::from),
            Self::Chars(s) => s.get(i).copied(),
        }
    }

    fn at(self, i: usize) -> char {
        match self {
            Self::Ascii(s) => char::from(s.as_bytes()[i]),
            Self::Chars(s) => s[i],
        }
    }

    fn slice(self, range: std::ops::Range<usize>) -> Self {
        match self {
            Self::Ascii(s) => Self::Ascii(&s[range]),
            Self::Chars(s) => Self::Chars(&s[range]),
        }
    }

    fn iter(self) -> impl Iterator<Item = char> + 'a {
        (0..self.len()).map(move |i| self.at(i))
    }

    fn text(self) -> String {
        match self {
            Self::Ascii(s) => s.to_owned(),
            Self::Chars(s) => s.iter().collect(),
        }
    }
}

pub fn tokenize(src: &str) -> Result<Vec<Token>, SyntaxError> {
    let text = source_text(src)?;
    Lexer::file(&text, &mut Vec::new()).run()
}

/// The `tokenize` module's tokens of `src` (CPython's tokenizer with `extra_tokens`), and the
/// error that stopped the scan, if any.
pub fn tokenize_extra(src: &str) -> (Vec<RawToken>, Option<SyntaxError>) {
    match source_text(src) {
        Ok(text) => Lexer::file(&text, &mut Vec::new()).run_extra(),
        Err(e) => (Vec::new(), Some(e)),
    }
}

/// The encoding a `coding[:=]` comment line declares (`^[ \t\f]*#.*?coding[:=][ \t]*([-\w.]+)`).
fn coding_cookie(line: &[u8]) -> Option<String> {
    let rest = line
        .iter()
        .position(|&b| !matches!(b, b' ' | b'\t' | b'\x0c'))
        .map(|i| &line[i..])?;
    if rest.first() != Some(&b'#') {
        return None;
    }
    let at = rest
        .windows(7)
        .position(|w| w.starts_with(b"coding") && matches!(w[6], b':' | b'='))?;
    let tail = &rest[at + 7..];
    let tail = &tail[tail
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(tail.len())..];
    let n = tail
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .count();
    (n > 0).then(|| String::from_utf8_lossy(&tail[..n]).into_owned())
}

/// The tokenizer's `get_normal_name`: UTF-8 and Latin-1 aliases spelled one way.
fn normal_encoding_name(enc: &str) -> String {
    let low: String = enc
        .chars()
        .take(12)
        .map(|c| {
            if c == '_' {
                '-'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let is = |name: &str| low == name || low.starts_with(&format!("{name}-"));
    if is("utf-8") {
        "utf-8".to_string()
    } else if is("latin-1") || is("iso-8859-1") || is("iso-latin-1") {
        "iso-8859-1".to_string()
    } else {
        enc.to_string()
    }
}

/// `^[ \t\f]*(?:[#\r\n]|$)`: only a comment or nothing.
fn is_blank_or_comment(line: &[u8]) -> bool {
    match line.iter().find(|&&b| !matches!(b, b' ' | b'\t' | b'\x0c')) {
        None => true,
        Some(b) => matches!(b, b'#' | b'\r'),
    }
}

/// PEP 263 applies to a byte source and to an editor buffer retaining
/// its BOM. A declared codec cannot override that UTF-8 signature.
pub(crate) fn source_encoding(body: &[u8], bom: bool) -> Result<String, String> {
    let line = |bytes: &[u8]| memchr2(b'\n', b'\r', bytes).unwrap_or(bytes.len());
    let (first, rest) = body.split_at(line(body));
    let cookie = coding_cookie(first).or_else(|| {
        if rest.is_empty() || !is_blank_or_comment(first) {
            return None;
        }
        let second = rest.strip_prefix(b"\r\n").unwrap_or(&rest[1..]);
        coding_cookie(&second[..line(second)])
    });
    let enc = cookie.map_or_else(|| "utf-8".to_string(), |c| normal_encoding_name(&c));
    if bom && enc != "utf-8" {
        return Err(format!("encoding problem: {enc} with BOM"));
    }
    Ok(enc)
}

/// Remove the byte order mark and normalize `\r\n` and `\r` to `\n` before
/// choosing the character representation.
fn source_text(src: &str) -> Result<Cow<'_, str>, SyntaxError> {
    let src = match src.strip_prefix('\u{feff}') {
        Some(text) => {
            source_encoding(text.as_bytes(), true).map_err(|msg| SyntaxError { msg, line: 1, col: 0 })?;
            text
        }
        None => src,
    };
    let text = if let Some(at) = memchr2(b'\r', 0, src.as_bytes()) {
        if memchr(0, &src.as_bytes()[at..]).is_some() {
            return Err(SyntaxError {
                msg: "source code string cannot contain null bytes".into(),
                line: 1,
                col: 0,
            });
        }
        let mut out = String::with_capacity(src.len());
        let mut rest = src;
        while let Some((line, tail)) = rest.split_once('\r') {
            out.push_str(line);
            out.push('\n');
            rest = tail.strip_prefix('\n').unwrap_or(tail);
        }
        out.push_str(rest);
        Cow::Owned(out)
    } else {
        Cow::Borrowed(src)
    };
    Ok(text)
}

/// Tokenizes an expression embedded in an f-string: newlines are insignificant and there is
/// no indentation.
pub(crate) fn tokenize_fragment(
    chars: &[char],
    line: u32,
    col: u32,
) -> Result<Vec<Token>, SyntaxError> {
    Lexer::new(CharacterSource::Chars(chars), None, line, col, true).run()
}

struct Lexer<'a> {
    src: CharacterSource<'a>,
    /// Full sources keep UTF-8 byte scans and the name cache even with
    /// non-ASCII text. Fragments already have a character slice.
    utf8: Option<&'a str>,
    /// The byte offset in utf8 is i + extra_bytes. Positions stay in characters.
    extra_bytes: usize,
    /// The caller sets one thread-local limit for the synchronous scan.
    digit_limit: usize,
    i: usize,
    line: u32,
    col: u32,
    toks: Vec<Token>,
    words: lumen_common::scan::WordCache<Result<Rc<str>, &'static str>>,
    indents: Vec<(u32, u32)>,
    brackets: Vec<(char, u32, u32)>,
    fragment: bool,
    /// [`tokenize_extra`]: keep comments, `NL` and f-string pieces, record spans, and leave
    /// literal validation to the parser.
    extra: bool,
    spans: Vec<Span>,
    line_starts: Vec<usize>,
    fdepth: u32,
    /// [`tokenize_extra`]: whether each open f-string is a t-string.
    tstack: Vec<bool>,
}

impl<'a> Lexer<'a> {
    fn file(text: &'a str, wide: &'a mut Vec<char>) -> Self {
        Self::new(CharacterSource::from_text(text, wide), Some(text), 1, 0, false)
    }

    fn new(
        src: CharacterSource<'a>,
        utf8: Option<&'a str>,
        line: u32,
        col: u32,
        fragment: bool,
    ) -> Self {
        Lexer {
            src,
            utf8,
            extra_bytes: 0,
            digit_limit: crate::limits::literal_digit_limit(),
            i: 0,
            line,
            col,
            toks: Vec::with_capacity(lumen_common::scan::token_capacity(src.len())),
            words: Default::default(),
            indents: vec![(0, 0)],
            brackets: Vec::new(),
            fragment,
            extra: false,
            spans: Vec::new(),
            line_starts: Vec::new(),
            fdepth: 0,
            tstack: Vec::new(),
        }
    }

    /// The index of `(line, col)`; past the end for positions after the last line.
    fn index_at(&self, line: u32, col: u32) -> usize {
        match self.line_starts.get(line as usize - 1) {
            Some(&s) => (s + col as usize).min(self.src.len()),
            None => self.src.len(),
        }
    }

    fn err<T>(&self, msg: impl Into<String>, line: u32, col: u32) -> Result<T, SyntaxError> {
        Err(SyntaxError {
            msg: msg.into(),
            line,
            col,
        })
    }

    fn peek(&self, k: usize) -> Option<char> {
        self.src.get(self.i + k)
    }

    fn rest(&self) -> Option<&'a str> {
        self.utf8.map(|src| &src[self.i + self.extra_bytes..])
    }

    /// A byte scan already measured the character count in an ASCII file.
    fn char_count(&self, text: &str) -> usize {
        match self.src {
            CharacterSource::Ascii(_) => text.len(),
            CharacterSource::Chars(_) => text.chars().count(),
        }
    }

    /// Consume a run known to contain no newline.
    fn skip_inline(&mut self, chars: usize, bytes: usize) {
        self.i += chars;
        self.col += chars as u32;
        self.extra_bytes += bytes - chars;
    }

    fn bump(&mut self) {
        let c = self.src.at(self.i);
        if !c.is_ascii() {
            self.extra_bytes += c.len_utf8() - 1;
        }
        if c == '\n' {
            self.line += 1;
            self.col = 0;
        } else {
            self.col += 1;
        }
        self.i += 1;
    }

    fn advance_to(&mut self, idx: usize) {
        if idx <= self.i {
            return;
        }
        // A delimited literal or debug expression may span several lines.
        // In ASCII only the line breaks affect the final position.
        if let CharacterSource::Ascii(text) = self.src {
            let mut start = self.i;
            for newline in places(b'\n', &text.as_bytes()[self.i..idx]) {
                self.line += 1;
                self.col = 0;
                start = self.i + newline + 1;
            }
            self.i = idx;
            self.col += (idx - start) as u32;
            return;
        }
        while self.i < idx {
            self.bump();
        }
    }

    #[inline]
    fn push(&mut self, tok: Tok, line: u32, col: u32) {
        if self.extra {
            self.push_span(&tok, line, col);
        }
        self.toks.push(Token { tok, line, col });
    }

    // Only the tokenize module needs source text and end positions.
    #[inline(never)]
    fn push_span(&mut self, tok: &Tok, line: u32, col: u32) {
        let span = match tok {
            Tok::Dedent | Tok::EndMarker => {
                let at = self.index_at(line, col);
                Span {
                    start: at,
                    end: at,
                    end_line: line,
                    end_col: col,
                }
            }
            Tok::Indent => Span {
                start: self.index_at(line, 0),
                end: self.i,
                end_line: self.line,
                end_col: self.col,
            },
            // CPython ends a newline token one column after its start, also at the end of
            // the input, where its text is empty.
            Tok::Newline | Tok::Nl => Span {
                start: self.index_at(line, col),
                end: self.i,
                end_line: line,
                end_col: col + 1,
            },
            _ => Span {
                start: self.index_at(line, col),
                end: self.i,
                end_line: self.line,
                end_col: self.col,
            },
        };
        self.spans.push(span);
    }

    fn run(mut self) -> Result<Vec<Token>, SyntaxError> {
        let start = !self.fragment;
        self.lex_until(self.src.len(), start)?;
        self.finish()
    }

    fn run_extra(mut self) -> (Vec<RawToken>, Option<SyntaxError>) {
        self.extra = true;
        self.line_starts.push(0);
        let src = self.src;
        match src {
            CharacterSource::Ascii(text) => {
                self.line_starts
                    .extend(places(b'\n', text.as_bytes()).map(|i| i + 1));
            }
            CharacterSource::Chars(chars) => {
                for (i, &c) in chars.iter().enumerate() {
                    if c == '\n' {
                        self.line_starts.push(i + 1);
                    }
                }
            }
        }
        let r = self
            .lex_until(src.len(), true)
            .and_then(|()| self.finish_extra());
        let toks = self
            .toks
            .into_iter()
            .zip(self.spans)
            .map(|(t, sp)| RawToken {
                text: src.slice(sp.start..sp.end).text(),
                start: (t.line, if t.tok == Tok::Indent { 0 } else { t.col }),
                end: (sp.end_line, sp.end_col),
                tok: t.tok,
            })
            .collect();
        (toks, r.err())
    }

    fn lex_until(&mut self, limit: usize, mut at_line_start: bool) -> Result<(), SyntaxError> {
        while self.i < limit {
            // Only a logical newline (or the start of a file) enables indentation.
            if at_line_start {
                if self.line_start()? {
                    continue;
                }
                at_line_start = false;
            }
            let mut c = self.src.at(self.i);
            if matches!(c, ' ' | '\t' | '\x0c') {
                // In a logical line, every whitespace character adds one
                // column. Do not consume a field delimiter at the scan limit.
                let mut end = self.i + 1;
                while end < limit && matches!(self.src.at(end), ' ' | '\t' | '\x0c') {
                    end += 1;
                }
                self.skip_inline(end - self.i, end - self.i);
                if end == limit {
                    break;
                }
                c = self.src.at(end);
            }
            match c {
                '#' => self.comment(),
                '\n' => {
                    let (line, col) = (self.line, self.col);
                    self.bump();
                    if self.brackets.is_empty() && !self.fragment {
                        self.push(Tok::Newline, line, col);
                        at_line_start = true;
                    } else if self.extra {
                        self.push(Tok::Nl, line, col);
                    }
                }
                '\\' => self.continuation()?,
                '0'..='9' => self.number()?,
                '.' if self.peek(1).is_some_and(|d| d.is_ascii_digit()) => self.number()?,
                '"' | '\'' => self.string(0, false, false, false, false)?,
                'a'..='z' | 'A'..='Z' | '_' => self.name()?,
                _ if c.is_ascii() || !is_xid_start(c) => self.operator(c)?,
                _ => self.name()?,
            }
        }
        Ok(())
    }

    fn comment(&mut self) {
        let (line, col, start) = (self.line, self.col, self.i);
        if let Some(rest) = self.rest() {
            let len = memchr(b'\n', rest.as_bytes()).unwrap_or(rest.len());
            self.skip_inline(self.char_count(&rest[..len]), len);
        } else {
            while self.i < self.src.len() && self.src.at(self.i) != '\n' {
                self.bump();
            }
        }
        if self.extra && self.i > start {
            self.push(Tok::Comment, line, col);
        }
    }

    /// The end of a [`tokenize_extra`] scan: CPython puts a missing `NEWLINE` on the last
    /// line and the closing `DEDENT`s and `ENDMARKER` at the start of the line after it.
    fn finish_extra(&mut self) -> Result<(), SyntaxError> {
        if !self.brackets.is_empty() {
            let line = if self.col == 0 {
                self.line.saturating_sub(1).max(1)
            } else {
                self.line
            };
            return self.err("unexpected EOF in multi-line statement", line, 0);
        }
        let (mut line, col) = (self.line, self.col);
        if !matches!(
            self.toks.last(),
            None | Some(Token {
                tok: Tok::Newline | Tok::Nl,
                ..
            })
        ) {
            self.push(Tok::Newline, line, col);
        }
        if col != 0 {
            line += 1;
        }
        while self.indents.len() > 1 {
            self.indents.pop();
            self.push(Tok::Dedent, line, 0);
        }
        self.push(Tok::EndMarker, line, 0);
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<Token>, SyntaxError> {
        if let Some(&(c, line, col)) = self.brackets.last() {
            return self.err(format!("'{c}' was never closed"), line, col);
        }
        let (line, col) = (self.line, self.col);
        if !self.fragment {
            if !matches!(
                self.toks.last(),
                None | Some(Token {
                    tok: Tok::Newline,
                    ..
                })
            ) {
                self.push(Tok::Newline, line, col);
            }
            while self.indents.len() > 1 {
                self.indents.pop();
                self.push(Tok::Dedent, line, col);
            }
        }
        self.push(Tok::EndMarker, line, col);
        Ok(self.toks)
    }

    fn eof_in_continuation(&self, line: u32, col: u32) -> Result<(), SyntaxError> {
        if self.extra {
            return self.err("unexpected EOF in multi-line statement", line, col + 1);
        }
        self.err("unexpected EOF while parsing", line, col)
    }

    fn continuation(&mut self) -> Result<(), SyntaxError> {
        let (line, col) = (self.line, self.col);
        match self.peek(1) {
            Some('\n') => {
                self.bump();
                self.bump();
                if self.i >= self.src.len() {
                    return self.eof_in_continuation(line, col);
                }
                Ok(())
            }
            None => self.eof_in_continuation(line, col),
            Some(_) => self.err(
                "unexpected character after line continuation character",
                line,
                col,
            ),
        }
    }

    /// Handles indentation at the start of a logical line. Returns true if the line was blank
    /// (and consumed), false if tokens follow.
    fn line_start(&mut self) -> Result<bool, SyntaxError> {
        let (mut col, mut alt) = (0u32, 0u32);
        let mut j = self.i;
        loop {
            match self.src.get(j) {
                Some(' ') => {
                    col += 1;
                    alt += 1;
                }
                Some('\t') => {
                    col = (col / TAB_SIZE + 1) * TAB_SIZE;
                    alt += 1;
                }
                Some('\x0c') => {
                    col = 0;
                    alt = 0;
                }
                _ => break,
            }
            j += 1;
        }
        self.skip_inline(j - self.i, j - self.i);
        match self.src.get(j) {
            None | Some('\n') | Some('#') => {
                self.comment();
                let (line, col) = (self.line, self.col);
                if self.i < self.src.len() {
                    self.bump();
                }
                if self.extra {
                    self.push(Tok::Nl, line, col);
                }
                return Ok(true);
            }
            Some('\\') if self.src.get(j + 1) == Some('\n') => return Ok(false),
            _ => {}
        }
        let (line, pos) = (self.line, self.col);
        let &(top, alt_top) = self.indents.last().unwrap_or(&(0, 0));
        let tab_err = |s: &Self| {
            s.err(
                "inconsistent use of tabs and spaces in indentation",
                line,
                pos,
            )
        };
        if col == top {
            if alt != alt_top {
                return tab_err(self);
            }
        } else if col > top {
            if alt <= alt_top {
                return tab_err(self);
            }
            if self.indents.len() >= MAX_INDENT_DEPTH {
                return self.err("too many levels of indentation", line, pos);
            }
            self.indents.push((col, alt));
            self.push(Tok::Indent, line, pos);
        } else {
            if self.extra && !self.indents.iter().any(|&(c, _)| c == col) {
                let eol = self
                    .src
                    .slice(self.i..self.src.len())
                    .iter()
                    .position(|c| c == '\n')
                    .unwrap_or(self.src.len() - self.i);
                return self.err("unindent does not match any outer indentation level", line, pos + eol as u32);
            }
            while self.indents.last().is_some_and(|&(c, _)| c > col) {
                self.indents.pop();
                self.push(Tok::Dedent, line, pos);
            }
            let &(top, alt_top) = self.indents.last().unwrap_or(&(0, 0));
            if top != col {
                return self.err(
                    "unindent does not match any outer indentation level",
                    line,
                    pos,
                );
            }
            if alt_top != alt {
                return tab_err(self);
            }
        }
        Ok(false)
    }

    /// Return character and byte lengths. Most words end before a plain
    /// ASCII delimiter. In that case the SIMD run gives both lengths.
    #[inline(always)]
    fn word(&self, start: usize) -> (usize, usize) {
        if let Some(src) = self.utf8 {
            // start is at the cursor or just after an ASCII numeric literal.
            let rest = &src.as_bytes()[start + self.extra_bytes..];
            let n = ascii_identifier_prefix::<false>(rest);
            if rest.get(n).is_none_or(u8::is_ascii) {
                return (n, n);
            }
            return self.word_tail(start, n);
        }
        self.word_tail(start, 0)
    }

    /// Fragments have only a character slice. For a Unicode continuation
    /// in a full source, resume at the first unclassified character.
    #[inline(never)]
    fn word_tail(&self, start: usize, mut chars: usize) -> (usize, usize) {
        let mut bytes = chars;
        if chars == 0 {
            // The caller already checked the first character as XID_Start.
            chars = 1;
            bytes = self.src.at(start).len_utf8();
        }
        for c in self.src.slice(start + chars..self.src.len()).iter() {
            if !is_xid_continue(c) {
                break;
            }
            chars += 1;
            bytes += c.len_utf8();
        }
        (chars, bytes)
    }

    #[inline(never)]
    fn classify_name(text: &str, chars: usize) -> Result<Ident, &'static str> {
        let normalized;
        let name = if text.len() == chars {
            text
        } else {
            normalized = nfkc(text);
            normalized.as_str()
        };
        match keyword(name) {
            Some(k) => Err(k),
            None => Ok(Rc::from(name)),
        }
    }

    #[inline(always)]
    fn name(&mut self) -> Result<(), SyntaxError> {
        let (chars, bytes) = self.word(self.i);
        let end = self.i + chars;
        if chars <= 2 && matches!(self.src.get(end), Some('"' | '\'')) {
            if let Some((bytes, raw, fmt, template)) = string::prefix_flags(self.src.slice(self.i..end)) {
                return self.string(chars, bytes, raw, fmt, template);
            }
        }
        let kind = if let Some(src) = self.utf8 {
            // Hits need only the raw bytes. Slice text and normalize on a
            // miss, preserving the original spelling as the cache key.
            let at = self.i + self.extra_bytes;
            self.words.classify(&src.as_bytes()[at..], bytes, || {
                Self::classify_name(&src[at..at + bytes], chars)
            })
        } else {
            let word = self.src.slice(self.i..end).text();
            Self::classify_name(&word, chars)
        };
        let col = self.col;
        self.skip_inline(chars, bytes);
        let tok = match kind {
            Ok(name) => Tok::Name(name),
            Err(kw) => Tok::Kw(kw),
        };
        self.push(tok, self.line, col);
        Ok(())
    }

    fn operator(&mut self, c: char) -> Result<(), SyntaxError> {
        let (line, col) = (self.line, self.col);
        static TABLE: lumen_common::scan::AsciiTokens<{ OPS.len() }> = lumen_common::scan::AsciiTokens::new(OPS);
        let index = match self.src {
            CharacterSource::Ascii(s) => TABLE.find(&s.as_bytes()[self.i..]),
            CharacterSource::Chars(s) => TABLE.find(&s[self.i..]),
        };
        let Some(op) = index.map(|index| OPS[index]) else {
            if self.extra {
                self.bump();
                self.push(Tok::Error, line, col);
                return Ok(());
            }
            let msg = if c.is_control() || !c.is_ascii() {
                format!("invalid character '{c}' (U+{:04X})", c as u32)
            } else {
                format!("invalid syntax: unexpected character '{c}'")
            };
            return self.err(msg, line, col);
        };
        self.skip_inline(op.len(), op.len());
        // Brackets are always single-character operators.
        match c {
            '(' | '[' | '{' => {
                if self.brackets.len() >= MAX_BRACKET_DEPTH {
                    return self.err("too many nested parentheses", line, col);
                }
                self.brackets.push((c, line, col));
            }
            ')' | ']' | '}' => {
                let Some((open, oline, _)) = self.brackets.pop() else {
                    if self.extra {
                        self.push(Tok::Op(op), line, col);
                        return Ok(());
                    }
                    return self.err(format!("unmatched '{c}'"), line, col);
                };
                let want = match open {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                };
                if want != c {
                    let mut msg = format!(
                        "closing parenthesis '{c}' does not match opening parenthesis '{open}'"
                    );
                    if oline != line {
                        msg.push_str(&format!(" on line {oline}"));
                    }
                    return self.err(msg, line, col);
                }
            }
            _ => {}
        }
        self.push(Tok::Op(op), line, col);
        Ok(())
    }

    fn string(
        &mut self,
        prefix: usize,
        bytes: bool,
        raw: bool,
        fmt: bool,
        template: bool,
    ) -> Result<(), SyntaxError> {
        if fmt && self.extra {
            return self.fstring_extra(prefix, raw, template);
        }
        let (line, col) = (self.line, self.col);
        self.skip_inline(prefix, prefix);
        let q = self.src.at(self.i);
        let triple = self.peek(1) == Some(q) && self.peek(2) == Some(q);
        let qlen = if triple { 3 } else { 1 };
        self.skip_inline(qlen, qlen);
        let (body_line, body_col) = (self.line, self.col);
        let start = self.i;
        let mut scan = start;
        if !fmt {
            if let Some(src) = self.rest() {
                let input = src.as_bytes();
                let mut len = quoted_prefix(input, q as u8, false);
                let mut lines = 0;
                let mut last_line = 0;
                if triple {
                    // Single quotes and line breaks inside a triple literal are text.
                    // An escape still needs the ordinary scanner and decoder.
                    while let Some(&next) = input.get(len) {
                        if next == b'\n' {
                            lines += 1;
                            last_line = len + 1;
                        } else if next != q as u8 || input[len..].starts_with(&[next; 3]) {
                            break;
                        }
                        len += 1;
                        len += quoted_prefix(&input[len..], q as u8, false);
                    }
                }
                let body = &src[..len];
                let chars = self.char_count(body);
                if input.get(len) == Some(&(q as u8)) && (!bytes || len == chars) {
                    let tok = if self.extra {
                        Tok::Str(Rc::from(""))
                    } else if bytes {
                        Tok::Bytes(Rc::from(body.as_bytes()))
                    } else {
                        Tok::Str(Rc::from(body))
                    };
                    if lines == 0 {
                        self.skip_inline(chars + qlen, len + qlen);
                    } else {
                        self.i += chars + qlen;
                        self.extra_bytes += len - chars;
                        self.line += lines;
                        self.col = (self.char_count(&body[last_line..]) + qlen) as u32;
                    }
                    self.push(tok, line, col);
                    return Ok(());
                }
                // Resume at the escape or line break. Decode from the original start.
                scan += chars;
            }
        }
        let end = match find_end(self.src, scan, Quote { ch: q, triple }, fmt, raw, 0) {
            Ok(e) => e,
            Err(ScanErr::Msg(m)) => return self.err(tstring_msg(m, template), line, col),
            Err(ScanErr::Unterminated) => {
                let what = if template { "t-string" } else { "string" };
                let msg = if triple {
                    let newlines = self
                        .src
                        .slice(start..self.src.len())
                        .iter()
                        .filter(|&c| c == '\n')
                        .count() as u32;
                    format!(
                        "unterminated triple-quoted {what} literal (detected at line {})",
                        self.line + newlines
                    )
                } else {
                    format!("unterminated {what} literal (detected at line {})", self.line)
                };
                return self.err(msg, line, col);
            }
        };
        let body = self.src.slice(start..end);
        let tok = if self.extra {
            Tok::Str(Rc::from(""))
        } else if fmt {
            Tok::FStr {
                body: match body {
                    CharacterSource::Ascii(s) => s.bytes().map(char::from).collect(),
                    CharacterSource::Chars(s) => Rc::from(s),
                },
                raw,
                template,
                line: body_line,
                col: body_col,
            }
        } else if bytes {
            match decode_bytes(body, raw) {
                Ok(b) => Tok::Bytes(Rc::from(b)),
                Err(m) => return self.err(m, line, col),
            }
        } else {
            match decode_str(body, raw) {
                Ok(s) => Tok::Str(Rc::from(s.as_str())),
                Err(m) => return self.err(m, line, col),
            }
        };
        self.advance_to(end + qlen);
        self.push(tok, line, col);
        Ok(())
    }

    fn ferr<T>(&self, msg: &str, line: u32, col: u32) -> Result<T, SyntaxError> {
        self.err(tstring_msg(msg.to_string(), self.tstack.last() == Some(&true)), line, col)
    }

    fn unterminated<T>(&self, q: Quote, line: u32, col: u32) -> Result<T, SyntaxError> {
        let kind = if self.tstack.last() == Some(&true) { 't' } else { 'f' };
        let triple = if q.triple { "triple-quoted " } else { "" };
        self.err(
            format!("unterminated {triple}{kind}-string literal (detected at line {})", self.line),
            line,
            col,
        )
    }

    /// An f-string as CPython's tokenizer splits it: `FSTRING_START`, literal text as
    /// `FSTRING_MIDDLE`, the replacement fields' tokens, `FSTRING_END`.
    fn fstring_extra(&mut self, prefix: usize, raw: bool, template: bool) -> Result<(), SyntaxError> {
        let (line, col) = (self.line, self.col);
        self.skip_inline(prefix, prefix);
        let ch = self.src.at(self.i);
        let triple = self.peek(1) == Some(ch) && self.peek(2) == Some(ch);
        let q = Quote { ch, triple };
        let qlen = if triple { 3 } else { 1 };
        self.skip_inline(qlen, qlen);
        self.push(if template { Tok::TStart } else { Tok::FStart }, line, col);
        // A spec counts towards find_end's zero-based recursion limit,
        // but only an actual f/t string occupies a tokenizer stack slot.
        if self.fdepth > string::MAX_FSTRING_DEPTH
            || self.tstack.len() >= string::MAX_FSTRING_DEPTH as usize
        {
            return self.err("too many nested f-strings", line, col);
        }
        self.fdepth += 1;
        self.tstack.push(template);
        self.fstring_text(q, raw, false, (line, col))?;
        self.tstack.pop();
        self.fdepth -= 1;
        let (l, c) = (self.line, self.col);
        self.skip_inline(qlen, qlen);
        self.push(if template { Tok::TEnd } else { Tok::FEnd }, l, c);
        Ok(())
    }

    /// Literal text up to the closing quote (or, in a format spec, up to its `}`), with the
    /// replacement fields in it. A doubled brace ends a `FSTRING_MIDDLE` after its first brace.
    fn fstring_text(
        &mut self,
        q: Quote,
        raw: bool,
        spec: bool,
        open: (u32, u32),
    ) -> Result<(), SyntaxError> {
        let mut chunk = (self.line, self.col, self.i);
        let mut after_field = false;
        loop {
            let Some(c) = self.peek(0) else {
                return self.unterminated(q, open.0, open.1);
            };
            match c {
                '\\' => match self.peek(1) {
                    None => return self.unterminated(q, open.0, open.1),
                    Some('{' | '}') => self.bump(),
                    Some('N') if !raw && self.peek(2) == Some('{') => {
                        while self.i < self.src.len()
                            && self.src.at(self.i) != '}'
                            && self.src.at(self.i) != '\n'
                        {
                            self.bump();
                        }
                        if self.i < self.src.len() {
                            self.bump();
                        }
                    }
                    Some(_) => {
                        self.bump();
                        self.bump();
                    }
                },
                '\n' if !q.triple => return self.unterminated(q, open.0, open.1),
                _ if c == q.ch
                    && (!q.triple || (self.peek(1) == Some(c) && self.peek(2) == Some(c))) =>
                {
                    if spec {
                        return self.ferr("f-string: expecting '}'", self.line, self.col);
                    }
                    self.fstring_middle(chunk, false);
                    return Ok(());
                }
                '{' | '}' if !spec && self.peek(1) == Some(c) => {
                    self.bump();
                    self.fstring_middle(chunk, false);
                    self.bump();
                    chunk = (self.line, self.col, self.i);
                }
                '{' => {
                    self.fstring_middle(chunk, false);
                    self.fstring_field(q, raw)?;
                    after_field = true;
                    chunk = (self.line, self.col, self.i);
                }
                '}' if spec => {
                    self.fstring_middle(chunk, after_field);
                    return Ok(());
                }
                '}' => {
                    self.fstring_middle(chunk, true);
                    return self.ferr("f-string: single '}' is not allowed", self.line, self.col);
                }
                _ => self.bump(),
            }
        }
    }

    fn fstring_middle(&mut self, (line, col, start): (u32, u32, usize), keep_empty: bool) {
        if self.i > start || keep_empty {
            let t = if self.tstack.last() == Some(&true) { Tok::TMiddle } else { Tok::FMiddle };
            self.push(t, line, col);
        }
    }

    /// A replacement field, from its `{` to its `}`.
    fn fstring_field(&mut self, q: Quote, raw: bool) -> Result<(), SyntaxError> {
        let (line, col) = (self.line, self.col);
        self.bump();
        self.push(Tok::Op("{"), line, col);
        // fstring_extra has counted this string. The shared scanner starts
        // its outermost string at depth zero and counts any quotes in the field.
        let depth = self.fdepth - 1;
        let (end, kind) = match string::scan_field_expr(self.src, self.i, depth, |_| {}) {
            Ok(r) => r,
            Err(ScanErr::Msg(m)) => return self.ferr(&m, line, col),
            Err(ScanErr::Unterminated) => return self.unterminated(q, line, col),
        };
        self.brackets.push(('{', line, col));
        self.lex_until(end, false)?;
        self.brackets.pop();
        if kind == string::FieldEnd::Debug {
            let (l, c) = (self.line, self.col);
            self.bump();
            self.push(Tok::Op("="), l, c);
            let next = string::skip_debug_ws(self.src, end, |_| {});
            self.advance_to(next);
        }
        if self.peek(0) == Some('!') {
            let (l, c) = (self.line, self.col);
            self.bump();
            self.push(Tok::Op("!"), l, c);
            if self.peek(0).is_some_and(is_xid_start) {
                self.name()?;
            }
        }
        if self.peek(0) == Some(':') {
            let (l, c) = (self.line, self.col);
            self.bump();
            self.push(Tok::Op(":"), l, c);
            // Match scan_spec when a field itself contains a specification.
            if depth >= string::MAX_FSTRING_DEPTH {
                return self.err("too many nested f-strings", line, col);
            }
            self.fdepth += 1;
            let result = self.fstring_text(q, raw, true, (line, col));
            self.fdepth -= 1;
            result?;
        }
        if self.peek(0) != Some('}') {
            return self.ferr("f-string: expecting '}'", self.line, self.col);
        }
        let (l, c) = (self.line, self.col);
        self.bump();
        self.push(Tok::Op("}"), l, c);
        Ok(())
    }

    /// Reads digits (with single `_` separators) valid in `radix` starting at `j`.
    fn digits(&self, mut j: usize, radix: u32) -> Result<usize, SyntaxError> {
        let is_digit = |c: Option<char>| c.is_some_and(|c| c.is_digit(radix));
        while is_digit(self.src.get(j)) {
            j += 1;
            if self.src.get(j) == Some('_') {
                if !is_digit(self.src.get(j + 1)) {
                    return self.err(
                        "invalid decimal literal",
                        self.line,
                        self.col + (j - self.i) as u32,
                    );
                }
                j += 1;
            }
        }
        Ok(j)
    }

    // All parts of a numeric token are ASCII. For a full source the
    // character offsets within it are also byte offsets. Only fragments
    // and literals with separators need a new string.
    fn digit_text(&self, start: usize, end: usize) -> Cow<'a, str> {
        if let Some(src) = self.utf8 {
            let text = &src[start + self.extra_bytes..end + self.extra_bytes];
            if !text.as_bytes().contains(&b'_') {
                return Cow::Borrowed(text);
            }
        }
        Cow::Owned(self.src.slice(start..end).iter().filter(|&c| c != '_').collect())
    }

    /// Decimal digits after any separators have been removed.
    fn decimal_integer(&self, text: &str) -> Result<Tok, SyntaxError> {
        if text.starts_with('0') && text.bytes().all(|b| b == b'0') {
            return Ok(Tok::Int(Rc::from("0")));
        }
        if self.extra {
            return Ok(Tok::Int(Rc::from("")));
        }
        if text.starts_with('0') {
            return self.err(
                "leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers",
                self.line,
                self.col,
            );
        }
        let limit = self.digit_limit;
        if lumen_common::bigint::digits_exceed(limit, text.len()) {
            let msg = crate::limits::digit_limit_message(limit, Some(text.len()));
            return self.err(
                format!("{msg} - Consider hexadecimal for huge integer literals to avoid decimal conversion limits."),
                self.line,
                self.col,
            );
        }
        Ok(Tok::Int(Rc::from(text)))
    }

    fn number(&mut self) -> Result<(), SyntaxError> {
        let (line, col) = (self.line, self.col);
        let start = self.i;
        if let Some(src) = self.rest() {
            // A Unicode suffix needs the same identifier check as an ASCII suffix.
            if let Some((len, _)) = lumen_common::scan::plain_decimal_integer(src.as_bytes())
                .filter(|&(len, _)| src.as_bytes().get(len).is_none_or(u8::is_ascii))
            {
                let tok = self.decimal_integer(&src[..len])?;
                self.skip_inline(len, len);
                self.push(tok, line, col);
                return Ok(());
            }
        }
        let c0 = self.src.at(start);
        let radix_kind = match (c0, self.peek(1)) {
            ('0', Some('x' | 'X')) => Some((16, "hexadecimal")),
            ('0', Some('o' | 'O')) => Some((8, "octal")),
            ('0', Some('b' | 'B')) => Some((2, "binary")),
            _ => None,
        };
        let tok;
        let mut j;
        if let Some((radix, name)) = radix_kind {
            j = start + 2;
            if self.src.get(j) == Some('_') {
                j += 1;
            }
            let first = j;
            j = self.digits(j, radix)?;
            if j == first {
                return self.err(format!("invalid {name} literal"), line, col);
            }
            if let Some(d) = self.src.get(j).filter(|c| c.is_ascii_digit()) {
                let at = if self.extra { col + (j - start) as u32 } else { col };
                return self.err(format!("invalid digit '{d}' in {name} literal"), line, at);
            }
            let digits = self.digit_text(first, j);
            tok = Tok::Int(Rc::from(radix_to_decimal(&digits, radix as u64).as_str()));
        } else {
            j = self.digits(start, 10)?;
            let mut is_float = false;
            if self.src.get(j) == Some('.') {
                is_float = true;
                j = self.digits(j + 1, 10)?;
            }
            if matches!(self.src.get(j), Some('e' | 'E')) {
                let sign = matches!(self.src.get(j + 1), Some('+' | '-'));
                let d = self.src.get(j + 1 + sign as usize);
                if d.is_some_and(|c| c.is_ascii_digit()) {
                    is_float = true;
                    j = self.digits(j + 1 + sign as usize, 10)?;
                }
            }
            let text = self.digit_text(start, j);
            if matches!(self.src.get(j), Some('j' | 'J')) {
                j += 1;
                let v: f64 = text.parse().unwrap_or(0.0);
                tok = Tok::Imag(v);
            } else if is_float {
                tok = Tok::Float(text.parse().unwrap_or(0.0));
            } else {
                tok = self.decimal_integer(&text)?;
            }
        }
        if !self.extra && self.src.get(j).is_some_and(is_xid_start) {
            // A suffix must be a keyword in its original spelling, before NFKC.
            let (chars, bytes) = self.word(j);
            let kw = if let Some(src) = self.utf8 {
                let at = j + self.extra_bytes;
                keyword(&src[at..at + bytes])
            } else {
                keyword(&self.src.slice(j..j + chars).text())
            };
            if kw.is_none() {
                return self.err("invalid decimal literal", line, col);
            }
        }
        self.skip_inline(j - start, j - start);
        self.push(tok, line, col);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> Vec<Tok> {
        tokenize(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    fn op(s: &'static str) -> Tok {
        Tok::Op(s)
    }

    fn name(s: &str) -> Tok {
        Tok::Name(Rc::from(s))
    }

    fn int(s: &str) -> Tok {
        Tok::Int(Rc::from(s))
    }

    fn err(src: &str) -> String {
        tokenize(src).unwrap_err().msg
    }

    #[test]
    fn simple_line() {
        assert_eq!(
            toks("x = 1\n"),
            vec![name("x"), op("="), int("1"), Tok::Newline, Tok::EndMarker]
        );
    }

    #[test]
    fn missing_trailing_newline() {
        assert_eq!(toks("x"), vec![name("x"), Tok::Newline, Tok::EndMarker]);
    }

    #[test]
    fn indent_dedent() {
        let t = toks("if x:\n    a\n    if y:\n        b\nc\n");
        let indents = t.iter().filter(|t| **t == Tok::Indent).count();
        let dedents = t.iter().filter(|t| **t == Tok::Dedent).count();
        assert_eq!((indents, dedents), (2, 2));
    }

    #[test]
    fn dedent_at_eof() {
        let t = toks("if x:\n    a");
        assert_eq!(
            &t[t.len() - 3..],
            &[Tok::Newline, Tok::Dedent, Tok::EndMarker]
        );
    }

    #[test]
    fn blank_and_comment_lines_ignored() {
        let t = toks("a\n\n   # hi\n\t\nb\n");
        assert_eq!(
            t,
            vec![
                name("a"),
                Tok::Newline,
                name("b"),
                Tok::Newline,
                Tok::EndMarker
            ]
        );
    }

    #[test]
    fn inconsistent_dedent() {
        assert_eq!(
            err("if x:\n        a\n    b\n"),
            "unindent does not match any outer indentation level"
        );
    }

    #[test]
    fn tabs_and_spaces() {
        assert!(tokenize("if x:\n\ta\n        b\n").is_err());
        assert!(tokenize("if x:\n\ta\n\tb\n").is_ok());
    }

    #[test]
    fn inline_spaces_keep_indents_continuations_and_field_limits() {
        let src = "if a:\n\tb = (\n      α\x0c  + \tβ\n\t)\n\tc = \\\n     a  \n";
        let tokens = tokenize(src).unwrap();
        assert_eq!(tokens.iter().filter(|t| t.tok == Tok::Indent).count(), 1);
        for (text, line, col) in [("α", 3, 6), ("β", 3, 13), ("c", 5, 1), ("a", 6, 5)] {
            assert!(tokens.contains(&Token { tok: name(text), line, col }));
        }
        let (raw, err) = tokenize_extra("t'{π   !s:>4}' + f'{ x  = }'");
        assert!(err.is_none());
        for (text, col) in [("!", 7), ("s", 8), (":", 9), ("x", 21), ("=", 24)] {
            assert!(raw.iter().any(|t| t.text == text && t.start == (1, col)));
        }
        let fragment: Vec<_> = "  \t\x0c ".chars().collect();
        let tokens = tokenize_fragment(&fragment, 9, 2).unwrap();
        assert_eq!(tokens, [Token { tok: Tok::EndMarker, line: 9, col: 7 }]);
    }

    #[test]
    fn implicit_joining() {
        assert_eq!(
            toks("f(a,\n  b)\n"),
            vec![
                name("f"),
                op("("),
                name("a"),
                op(","),
                name("b"),
                op(")"),
                Tok::Newline,
                Tok::EndMarker
            ]
        );
    }

    #[test]
    fn backslash_continuation() {
        assert_eq!(
            toks("a = 1 + \\\n    2\n"),
            vec![
                name("a"),
                op("="),
                int("1"),
                op("+"),
                int("2"),
                Tok::Newline,
                Tok::EndMarker
            ]
        );
    }

    #[test]
    fn crlf() {
        assert_eq!(toks("a\r\nb\r\n"), toks("a\nb\n"));
    }

    #[test]
    fn normalized_ascii_borrows_the_file_without_expansion() {
        for src in ["", "a = 1\n", "\u{feff}# coding: utf-8\r\npass\r", "# \x7f"] {
            let text = source_text(src).unwrap();
            let mut wide = Vec::new();
            let input = CharacterSource::from_text(&text, &mut wide);
            let CharacterSource::Ascii(borrowed) = input else {
                panic!("expanded ASCII input {src:?}");
            };
            assert!(std::ptr::eq(borrowed, text.as_ref()));
            assert_eq!(wide.capacity(), 0);
        }
        for src in ["\u{80}", "π = 1", "x # 𐐀", "\u{feff}a\r\ne\u{301}"] {
            let text = source_text(src).unwrap();
            let mut wide = Vec::new();
            let input = CharacterSource::from_text(&text, &mut wide);
            assert!(matches!(input, CharacterSource::Chars(_)));
            assert_eq!(input.len(), text.chars().count());
            assert_eq!(input.text(), text.as_ref());
        }
    }

    #[test]
    fn ascii_and_character_scans_agree_on_tokens_spans_and_errors() {
        // Force the character representation without changing any source
        // positions. Compare partial editor output even on malformed input.
        let compare = |src: &str| {
            let chars: Vec<_> = src.chars().collect();
            let wide = || Lexer::new(CharacterSource::Chars(&chars), Some(src), 1, 0, false);
            let tokens = tokenize(src);
            let extra = tokenize_extra(src);
            assert_eq!(tokens, wide().run(), "{src:?}");
            assert_eq!(extra, wide().run_extra(), "{src:?}");
            (tokens, extra.1)
        };
        for src in [
            "",
            "if ok:\n\tvalue >>= 0x_1_f\n\treturn 1_2.3e+0_1j  # last",
            "r'\\r' b'\\x41\\101' '\\u03c0' '''one\ntwo''' + name\n",
            "f'''{value= # marker\n!r:{width}}''' + t\"{'x'!r:{size}}\"",
            "a = (1 +\n  2)  # note\nb = a ** 2\\\n  + 1\n",
        ] {
            let (tokens, err) = compare(src);
            assert!(tokens.is_ok(), "{src:?}: {tokens:?}");
            assert!(err.is_none(), "{src:?}: {err:?}");
        }
        for src in [
            "if ok:\n    x\n   y",
            "x = 0b102",
            "f'{(a]}'",
            "t'{x:{'",
            "b'\\x0'",
            "'\\u123'",
            "'''one\ntwo",
            "a\x7f",
        ] {
            assert!(compare(src).0.is_err(), "{src:?}");
        }
    }

    #[test]
    fn encoding_comments_cannot_override_a_utf8_signature() {
        for newline in ["\n", "\r", "\r\n"] {
            let hashbang = format!("#!python{newline}");
            for first in ["", hashbang.as_str()] {
                let src = format!("{first}# coding: latin-1{newline}x = 0");
                assert_eq!(source_encoding(src.as_bytes(), false).unwrap(), "iso-8859-1");
                let marked = format!("\u{feff}{src}");
                let err = tokenize(&marked).unwrap_err();
                assert_eq!(err.msg, "encoding problem: iso-8859-1 with BOM");
                assert_eq!(tokenize_extra(&marked).1.unwrap().msg, err.msg);
                assert!(tokenize(&marked.replace("latin-1", "Utf_8")).is_ok());
            }
        }
        assert!(tokenize("\u{feff}#coding: utf8\npass").is_err());
        assert!(tokenize("\u{feff}pass\n#coding: latin-1\n").is_ok());
        assert!(tokenize("\u{feff}#\n#\n#coding: latin-1\n").is_ok());
    }

    #[test]
    fn names_and_raw_spans_after_source_normalization() {
        let src = "if a_very_long_identifier_12:\n    yield Rf'{value!r}'\n";
        let expected = tokenize(src).unwrap();
        let (raw, err) = tokenize_extra(src);
        assert!(err.is_none());
        for newline in ["\n", "\r\n", "\r"] {
            let input = format!("\u{feff}{}", src.replace('\n', newline));
            assert_eq!(tokenize(&input).unwrap(), expected);
            let (tokens, err) = tokenize_extra(&input);
            assert!(err.is_none());
            assert_eq!(tokens, raw);
        }
        assert!(tokenize("valid\0name").is_err());
    }

    #[test]
    fn mixed_source_keeps_character_columns_and_utf8_spellings() {
        let src = "if e\u{301}:\n\t# 𐐀\n\tname = '🐍' + f'π{e\u{301}!r}' + 17\n\treturn name\n";
        let expected = tokenize(src).unwrap();
        assert_eq!(expected[1], Token { tok: name("é"), line: 1, col: 3 });
        assert!(expected.contains(&Token { tok: int("17"), line: 3, col: 27 }));
        assert!(expected.contains(&Token { tok: name("name"), line: 4, col: 8 }));
        let (raw, err) = tokenize_extra(src);
        assert!(err.is_none());
        let field = raw.iter().find(|t| t.start == (3, 18)).unwrap();
        assert_eq!(field.text, "e\u{301}");
        assert_eq!(field.end, (3, 20));
        assert_eq!(field.tok, name("é"));
        for newline in ["\r", "\r\n"] {
            let input = format!("\u{feff}{}", src.replace('\n', newline));
            assert_eq!(tokenize(&input).unwrap(), expected);
            assert_eq!(tokenize_extra(&input).0, raw);
        }
        assert!(tokenize("# 💡\r\nx\0y").is_err());
        assert!(tokenize("µ + 1λ").is_err());
        assert_eq!(toks("'α\\nβ' + text")[..3], [Tok::Str(Rc::from("α\nβ")), op("+"), name("text")]);
    }

    #[test]
    fn cached_names_preserve_unicode_boundaries_and_literal_prefixes() {
        let line = "if a_1 + e\u{301} + 𐐀id + ascii_12 + µ + a_1 + e\u{301}";
        let src = format!("{}\n", line).repeat(100);
        let all = tokenize(&src).unwrap();
        let fragment = tokenize_fragment(&line.chars().collect::<Vec<_>>(), 1, 0).unwrap();
        let n = fragment.len();
        for (i, row) in all[..all.len() - 1].chunks_exact(n).enumerate() {
            for (got, want) in row.iter().zip(&fragment[..n - 1]) {
                assert_eq!((&got.tok, got.line, got.col), (&want.tok, i as u32 + 1, want.col));
            }
            assert_eq!(row[n - 1].tok, Tok::Newline);
        }
        assert_eq!(all[3], Token { tok: name("é"), line: 1, col: 9 });
        assert_eq!(all[5], Token { tok: name("𐐀id"), line: 1, col: 14 });
        for src in ["R'\\n'", "f'{a}'", "Rt'{a}'", "bR'\\x11'", "u'µ'", "Ｆ'α'", "1if x else 0"] {
            let chars: Vec<_> = src.chars().collect();
            let fragment = tokenize_fragment(&chars, 1, 0).unwrap();
            let source = tokenize(src).unwrap();
            assert_eq!(source[..source.len() - 2], fragment[..fragment.len() - 1]);
        }
        let (raw, err) = tokenize_extra("a🐍b");
        assert!(err.is_none());
        assert_eq!(raw[0].text, "a");
        assert_eq!(raw[1].tok, Tok::Error);
        assert_eq!((raw[2].text.as_str(), raw[2].start), ("b", (1, 2)));
        let bad: Vec<_> = "1iｆ".chars().collect();
        assert!(tokenize_fragment(&bad, 2, 3).is_err());
    }

    #[test]
    fn identifier_spelling_and_fragment_columns() {
        let chars: Vec<_> = "x_1 + e\u{301} + µkg".chars().collect();
        let tokens = tokenize_fragment(&chars, 8, 7).unwrap();
        assert_eq!(tokens[0], Token { tok: name("x_1"), line: 8, col: 7 });
        assert_eq!(tokens[2], Token { tok: name("é"), line: 8, col: 13 });
        assert_eq!(tokens[4], Token { tok: name("μkg"), line: 8, col: 18 });
        assert_eq!(tokens[5], Token { tok: Tok::EndMarker, line: 8, col: 21 });
        // A compatibility character can normalize to a name but cannot introduce a literal.
        assert_eq!(toks("Ｆ'a'")[..2], [name("F"), Tok::Str(Rc::from("a"))]);
        assert_eq!(toks("1if x else 2")[1], Tok::Kw("if"));
        assert!(tokenize("1if_more").is_err());
        assert!(tokenize("1ｉｆ").is_err());
    }

    #[test]
    fn plain_decimal_integers_keep_conversion_limits_and_extra_token_spans() {
        let result = crate::limits::with_literal_digit_limit(3, || tokenize("1234"));
        assert!(result.unwrap_err().msg.contains("value has 4 digits"));
        let (tokens, error) = tokenize_extra("42 + 000 + 01");
        assert!(error.is_none());
        assert_eq!(tokens[0].tok, int(""));
        assert_eq!(tokens[0].text, "42");
        assert_eq!(tokens[2].tok, int("0"));
        assert_eq!(tokens[4].text, "01");
        assert_eq!((tokens[4].start, tokens[4].end), ((1, 11), (1, 13)));
    }

    #[test]
    fn numeric_runs_keep_fragment_values_and_character_offsets() {
        let src = "π + .25E+2J + 0x_1_f + 1_2.3_4e-0_1 + 1.E2 + 0b_1";
        let expected = toks(src);
        assert_eq!(expected[2], Tok::Imag(25.0));
        assert_eq!(expected[4], int("31"));
        assert_eq!(expected[6], Tok::Float(1.234));
        assert_eq!(expected[8], Tok::Float(100.0));
        assert_eq!(expected[10], int("1"));
        let chars: Vec<char> = src.chars().collect();
        let fragment = tokenize_fragment(&chars, 7, 9).unwrap();
        for (t, want) in fragment.iter().take(11).zip(&expected) {
            assert_eq!(t.tok, *want);
        }
        let e = tokenize("π + 1.2e+3_").unwrap_err();
        assert_eq!((e.line, e.col), (1, 10));
        let limited = crate::limits::with_literal_digit_limit(3, || tokenize("1_234"));
        assert!(limited.unwrap_err().msg.contains("value has 4 digits"));
        assert_eq!(toks("1_234")[0], int("1234"));
    }

    #[test]
    fn numbers() {
        assert_eq!(toks("0xff")[0], int("255"));
        assert_eq!(toks("0o17")[0], int("15"));
        assert_eq!(toks("0b1_01")[0], int("5"));
        assert_eq!(toks("1_000")[0], int("1000"));
        assert_eq!(toks("000")[0], int("0"));
        assert_eq!(toks("1.")[0], Tok::Float(1.0));
        assert_eq!(toks(".5")[0], Tok::Float(0.5));
        assert_eq!(toks("1e10")[0], Tok::Float(1e10));
        assert_eq!(toks("1_000.0")[0], Tok::Float(1000.0));
        assert_eq!(toks("3j")[0], Tok::Imag(3.0));
        assert_eq!(toks("1.5e3J")[0], Tok::Imag(1500.0));
        assert_eq!(toks("1if x else 2")[0], int("1"));
    }

    #[test]
    fn big_ints() {
        assert_eq!(
            toks("0xffffffffffffffffffffffffffffffffff")[0],
            int("87112285931760246646623899502532662132735")
        );
        assert_eq!(
            toks("123456789012345678901234567890")[0],
            int("123456789012345678901234567890")
        );
    }

    #[test]
    fn bad_numbers() {
        assert!(err("01").contains("leading zeros"));
        assert!(err("1_").contains("invalid decimal"));
        assert!(err("0x").contains("hexadecimal"));
        assert!(err("0b2").contains("binary"));
        assert!(err("1abc").contains("invalid decimal literal"));
    }

    #[test]
    fn multiline_literal_runs_keep_character_positions_and_errors() {
        let src = "x = \"\"\"α\"\nβ\"\"🐍\nζ\"\"\" + aα2β\n";
        let tokens = tokenize(src).unwrap();
        assert_eq!(tokens[2].tok, Tok::Str(Rc::from("α\"\nβ\"\"🐍\nζ")));
        assert_eq!(tokens[3], Token { tok: op("+"), line: 3, col: 5 });
        assert_eq!(tokens[4], Token { tok: name("aα2β"), line: 3, col: 7 });
        let (raw, error) = tokenize_extra(&src.replace('\n', "\r\n"));
        assert!(error.is_none());
        assert_eq!(raw[2].text, "\"\"\"α\"\nβ\"\"🐍\nζ\"\"\"");
        assert_eq!((raw[2].start, raw[2].end), ((1, 4), (3, 4)));
        assert_eq!(raw[4].text, "aα2β");
        assert_eq!(toks("b\"\"\"a\nb\"\"\"")[0], Tok::Bytes(Rc::from(&b"a\nb"[..])));
        assert!(err("b\"\"\"a\nβ\"\"\"").contains("ASCII"));
        assert!(err("\"\"\"a\nb\nc\"\"").contains("detected at line 3"));
        assert!(err("\"\"\"a\nb\\x0\"\"\"").contains("truncated"));
    }

    #[test]
    fn format_specifications_cannot_bypass_string_nesting_limits() {
        for prefix in ["f", "t"] {
            let source = |n: usize| {
                format!("{prefix}'{}1{}'", "{x:".repeat(n), "}".repeat(n))
            };
            let max = string::MAX_FSTRING_DEPTH as usize;
            let valid = source(max);
            assert!(tokenize(&valid).is_ok());
            assert!(tokenize_extra(&valid).1.is_none());
            let too_deep = source(max + 1);
            assert_eq!(err(&too_deep), "too many nested f-strings");
            let extra = tokenize_extra(&too_deep).1.unwrap();
            assert_eq!(extra.msg, "too many nested f-strings");
            assert_eq!((extra.line, extra.col), (1, 2 + max as u32 * 3));
        }
    }

    #[test]
    fn quoted_fields_count_the_same_depth_in_both_tokenizers() {
        let max = string::MAX_FSTRING_DEPTH as usize;
        for prefix in ["f", "t"] {
            let source = |n: usize| {
                format!("{prefix}'{}{}{}'", "{x:".repeat(n), r#"{"ok"}"#, "}".repeat(n))
            };
            let valid = source(max - 1);
            assert!(tokenize(&valid).is_ok());
            let (tokens, error) = tokenize_extra(&valid);
            assert!(error.is_none(), "{error:?}");
            assert!(tokens.iter().any(|t| t.text == r#""ok""#));
            let too_deep = source(max);
            assert_eq!(err(&too_deep), "too many nested f-strings");
            assert_eq!(tokenize_extra(&too_deep).1.unwrap().msg, "too many nested f-strings");
        }
    }

    #[test]
    fn nesting_format_specs_does_not_consume_string_stack_slots() {
        let max = string::MAX_FSTRING_DEPTH as usize;
        for prefix in ["f", "t"] {
            let outer = |n: usize| {
                format!("{prefix}'{}{}{}'", "{x:".repeat(n), r#"{f"ok"}"#, "}".repeat(n))
            };
            let valid = outer(max - 1);
            assert!(tokenize(&valid).is_ok());
            assert!(tokenize_extra(&valid).1.is_none());
            let too_deep = outer(max);
            assert_eq!(err(&too_deep), "too many nested f-strings");
            assert_eq!(tokenize_extra(&too_deep).1.unwrap().msg, "too many nested f-strings");

            let nested = |n: usize| format!("{}x{}", format!("{prefix}'{{").repeat(n), "}'".repeat(n));
            assert!(tokenize_extra(&nested(max)).1.is_none());
            assert_eq!(tokenize_extra(&nested(max + 1)).1.unwrap().msg, "too many nested f-strings");
        }
    }

    #[test]
    fn triple_quotes_in_full_sources_and_character_fragments_agree() {
        for src in [
            "\"\"\"one\"two\"\"three\nλ\"\"\" + next",
            "\"\"\"start\nescaped \\\"\"\" in body\nend\"\"\" + next",
            "r\"\"\"start\n\\nend\"\"\" + next",
            "f\"\"\"start\n{next!r}\"\"\" + next",
        ] {
            let full = tokenize(src).unwrap();
            let chars: Vec<_> = src.chars().collect();
            let fragment = tokenize_fragment(&chars, 1, 0).unwrap();
            assert_eq!(full[..3], fragment[..3], "{src}");
        }
    }

    #[test]
    fn strings() {
        assert_eq!(toks("'a\\nb'")[0], Tok::Str(Rc::from("a\nb")));
        assert_eq!(toks("r'a\\nb'")[0], Tok::Str(Rc::from("a\\nb")));
        assert_eq!(toks("b'\\x41\\101'")[0], Tok::Bytes(Rc::from(&b"AA"[..])));
        assert_eq!(toks("'''a\nb'''")[0], Tok::Str(Rc::from("a\nb")));
        assert_eq!(
            toks("'\\u00e9\\N{BULLET}'")[0],
            Tok::Str(Rc::from("\u{e9}\u{2022}"))
        );
        assert_eq!(toks("'\\q'")[0], Tok::Str(Rc::from("\\q")));
        assert_eq!(toks("Rb'\\n'")[0], Tok::Bytes(Rc::from(&b"\\n"[..])));
        assert_eq!(toks("''")[0], Tok::Str(Rc::from("")));
    }

    #[test]
    fn string_errors() {
        assert!(err("'abc").contains("unterminated string literal"));
        assert!(err("'''abc").contains("unterminated triple-quoted"));
        assert!(err("b'\u{e9}'").contains("ASCII"));
        assert!(err("'\\x4'").contains("truncated"));
    }

    #[test]
    fn replacement_fields_use_exact_literal_prefixes() {
        for src in [
            r#"f'{t"{d["]"]}"}' + 1"#,
            r#"t'{RT"{d["]"]}"}' + 1"#,
            r#"f'{1 if"}" else 0}' + 1"#,
        ] {
            // A re-used quote in a nested template must leave the bracket
            // inside its string. The keyword "if" is not a string prefix.
            let t = toks(src);
            assert!(matches!(t[0], Tok::FStr { .. }));
            assert_eq!(t[1], op("+"));
            assert!(tokenize_extra(src).1.is_none());
        }
    }

    #[test]
    fn fstring_nested_quotes() {
        let t = toks("f\"{d[\"a\"]}\" + 1");
        assert!(matches!(t[0], Tok::FStr { .. }));
        assert_eq!(t[1], op("+"));
    }

    #[test]
    fn deep_nesting() {
        let src = "(".repeat(10_000);
        assert!(err(&src).contains("too many nested parentheses"));
    }

    #[test]
    fn bracket_mismatch() {
        assert!(err("(]").contains("does not match"));
        assert!(err(")").contains("unmatched"));
        assert!(err("(1").contains("was never closed"));
    }

    #[test]
    fn operator_prefixes_keep_the_longest_match_and_columns() {
        let tokens = tokenize("value **= 2 // 1 >> 3\n...").unwrap();
        let found: Vec<_> = tokens.iter().filter_map(|t| match t.tok {
            Tok::Op(text) => Some((text, t.line, t.col)),
            _ => None,
        }).collect();
        assert_eq!(found, [("**=", 1, 6), ("//", 1, 12), (">>", 1, 17), ("...", 2, 0)]);
    }

    #[test]
    fn operators() {
        assert_eq!(toks("a **= b // c")[1], op("**="));
        assert_eq!(toks("a := b")[1], op(":="));
        assert_eq!(toks("...")[0], op("..."));
        assert_eq!(toks("a->b")[1], op("->"));
    }

    #[test]
    fn unicode_identifiers() {
        assert_eq!(toks("caf\u{e9} = 1")[0], name("caf\u{e9}"));
    }
}
