//! The GDScript tokenizer. Indentation is not turned into INDENT / DEDENT tokens: every token
//! records whether it starts a logical line and that line's indentation, and the parser decides
//! what a line break means (ignored inside brackets, a block boundary elsewhere, a lambda body
//! inside brackets). Errors become [`Tok::Error`] tokens at their position, so the parser reports
//! the first problem in source order, as Godot's tokenizer does.

use lumen_common::scan::{ascii_identifier_prefix, prefix_until, quoted_prefix, WordCache};
use std::rc::Rc;

// Keep the public enum concrete, including variant imports. Parsing can
// allocate names and literals directly in the representation the AST keeps.
macro_rules! token_kind {
    ($vis:vis enum $name:ident $(<$s:ident>)?, $text:ty) => {
        #[derive(Clone, Debug, PartialEq)]
        $vis enum $name $(<$s>)? {
            Ident($text),
            Int(i64),
            Float(f64),
            Str($text),
            StrName($text),
            NodePath($text),
            Annotation($text),
            Kw(Kw),
            P(P),
            /// A VCS conflict marker line (`<<<<<<<`, `=======`, `>>>>>>>`).
            VcsMarker,
            Error(String),
            Eof,
        }

        impl $(<$s>)? $name $(<$s>)? {
            /// How Godot names a token in "found X instead" messages.
            pub fn describe(&self) -> String {
                match self {
                    Self::Ident(_) => "Identifier".into(),
                    Self::Int(_) | Self::Float(_) | Self::Str(_) | Self::StrName(_) | Self::NodePath(_) => "Literal".into(),
                    Self::Annotation(_) => "Annotation".into(),
                    Self::Kw(k) => k.name().into(),
                    Self::P(p) => p.text().into(),
                    Self::VcsMarker => "VCS conflict marker".into(),
                    Self::Error(_) => "Error".into(),
                    Self::Eof => "End of file".into(),
                }
            }
        }
    };
}

token_kind!(pub enum Tok, String);
token_kind!(pub(crate) enum Kind<S>, S);

pub(crate) type Shared = Kind<Rc<str>>;

trait Stored: From<Kind<Self::Text>> {
    type Text: for<'a> From<&'a str> + From<String>;
    type Names: Default;

    fn name(names: &mut Self::Names, rest: &[u8], text: &str) -> Self::Text;
}

impl Stored for Shared {
    type Text = Rc<str>;
    type Names = WordCache<Rc<str>>;

    #[inline(always)]
    fn name(names: &mut Self::Names, rest: &[u8], text: &str) -> Self::Text {
        names.classify(rest, text.len(), || text.into())
    }
}

impl Stored for Tok {
    type Text = String;
    type Names = ();

    #[inline(always)]
    fn name(_: &mut (), _: &[u8], text: &str) -> String {
        text.into()
    }
}

impl From<Kind<String>> for Tok {
    #[inline(always)]
    fn from(kind: Kind<String>) -> Self {
        match kind {
            Kind::Ident(s) => Self::Ident(s),
            Kind::Int(n) => Self::Int(n),
            Kind::Float(f) => Self::Float(f),
            Kind::Str(s) => Self::Str(s),
            Kind::StrName(s) => Self::StrName(s),
            Kind::NodePath(s) => Self::NodePath(s),
            Kind::Annotation(s) => Self::Annotation(s),
            Kind::Kw(k) => Self::Kw(k),
            Kind::P(p) => Self::P(p),
            Kind::VcsMarker => Self::VcsMarker,
            Kind::Error(s) => Self::Error(s),
            Kind::Eof => Self::Eof,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kw {
    If,
    Elif,
    Else,
    For,
    While,
    Break,
    Continue,
    Pass,
    Return,
    Match,
    When,
    Class,
    ClassName,
    Extends,
    Is,
    In,
    As,
    SelfKw,
    Super,
    Signal,
    Func,
    Static,
    Const,
    Enum,
    Var,
    Breakpoint,
    Preload,
    Await,
    Yield,
    Assert,
    Void,
    True,
    False,
    Null,
    Not,
    And,
    Or,
    Pi,
    Tau,
    Inf,
    Nan,
    Namespace,
    Trait,
}

// Generate both directions and the public list from the same spellings.
macro_rules! keyword_names {
    ($(($name:literal, $kw:path)),* $(,)?) => {
        pub const KEYWORDS: &[(&str, Kw)] = &[$(($name, $kw)),*];

        impl Kw {
            #[inline(always)]
            fn from_word(word: &str) -> Option<Self> {
                lumen_common::keyword!(word, $($name => $kw),*)
            }

            pub fn name(self) -> &'static str {
                match self {
                    $($kw => $name,)*
                    Self::Pi | Self::Tau | Self::Inf | Self::Nan => "?",
                }
            }
        }
    };
}

keyword_names! {
    ("if", Kw::If),
    ("elif", Kw::Elif),
    ("else", Kw::Else),
    ("for", Kw::For),
    ("while", Kw::While),
    ("break", Kw::Break),
    ("continue", Kw::Continue),
    ("pass", Kw::Pass),
    ("return", Kw::Return),
    ("match", Kw::Match),
    ("when", Kw::When),
    ("class", Kw::Class),
    ("class_name", Kw::ClassName),
    ("extends", Kw::Extends),
    ("is", Kw::Is),
    ("in", Kw::In),
    ("as", Kw::As),
    ("self", Kw::SelfKw),
    ("super", Kw::Super),
    ("signal", Kw::Signal),
    ("func", Kw::Func),
    ("static", Kw::Static),
    ("const", Kw::Const),
    ("enum", Kw::Enum),
    ("var", Kw::Var),
    ("breakpoint", Kw::Breakpoint),
    ("preload", Kw::Preload),
    ("await", Kw::Await),
    ("yield", Kw::Yield),
    ("assert", Kw::Assert),
    ("void", Kw::Void),
    ("true", Kw::True),
    ("false", Kw::False),
    ("null", Kw::Null),
    ("not", Kw::Not),
    ("and", Kw::And),
    ("or", Kw::Or),
    ("namespace", Kw::Namespace),
    ("trait", Kw::Trait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum P {
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semicolon,
    Period,
    PeriodPeriod,
    PeriodPeriodPeriod,
    Colon,
    ColonEq,
    Arrow,
    Dollar,
    Question,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    Shl,
    Shr,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    Tilde,
    Bang,
    Eq,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    PlusEq,
    MinusEq,
    StarEq,
    StarStarEq,
    SlashEq,
    PercentEq,
    ShlEq,
    ShrEq,
    AmpEq,
    PipeEq,
    CaretEq,
    Backtick,
}

impl P {
    pub fn text(self) -> &'static str {
        use P::*;
        match self {
            LParen => "(",
            RParen => ")",
            LBracket => "[",
            RBracket => "]",
            LBrace => "{",
            RBrace => "}",
            Comma => ",",
            Semicolon => ";",
            Period => ".",
            PeriodPeriod => "..",
            PeriodPeriodPeriod => "...",
            Colon => ":",
            ColonEq => ":=",
            Arrow => "->",
            Dollar => "$",
            Question => "?",
            Plus => "+",
            Minus => "-",
            Star => "*",
            StarStar => "**",
            Slash => "/",
            Percent => "%",
            Shl => "<<",
            Shr => ">>",
            Amp => "&",
            AmpAmp => "&&",
            Pipe => "|",
            PipePipe => "||",
            Caret => "^",
            Tilde => "~",
            Bang => "!",
            Eq => "=",
            EqEq => "==",
            Ne => "!=",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            PlusEq => "+=",
            MinusEq => "-=",
            StarEq => "*=",
            StarStarEq => "**=",
            SlashEq => "/=",
            PercentEq => "%=",
            ShlEq => "<<=",
            ShrEq => ">>=",
            AmpEq => "&=",
            PipeEq => "|=",
            CaretEq => "^=",
            Backtick => "`",
        }
    }
}

pub(crate) mod storage {
    #[derive(Clone, Debug)]
    pub struct Token<K> {
        pub tok: K,
        pub line: u32,
        pub col: u32,
        /// The first token of a logical line (not after a `\` continuation).
        pub line_start: bool,
        /// The indentation width of the line the token is on.
        pub indent: u32,
    }
}

pub type Token = storage::Token<Tok>;
pub(crate) type ParserToken = storage::Token<Shared>;

pub fn tokenize(src: &str) -> Vec<Token> {
    scan(src).out
}

pub(crate) fn parser_tokens(src: &str) -> Vec<ParserToken> {
    scan(src).out
}

/// A standalone parse may finish at EOF with a pending backslash. An
/// embedded declaration cannot, since it would join the following line.
#[cfg(feature = "incremental")]
pub(crate) fn indexed_tokens(src: &str) -> (Vec<ParserToken>, Option<u8>, bool) {
    let lx = scan::<Shared>(src);
    let closed = !lx.continued && lx.depth == 0 && lx.parens.is_empty();
    (lx.out, lx.indent_char, closed)
}

fn scan<K: Stored>(src: &str) -> Lexer<'_, K> {
    let mut lx = Lexer::<K> {
        s: src.as_bytes(),
        src,
        i: 0,
        line: 1,
        column_at: 0,
        column: 1,
        ascii: src.is_ascii(),
        out: Vec::with_capacity(lumen_common::scan::token_capacity(src.len())),
        names: K::Names::default(),
        indent_char: None,
        cur_indent: 0,
        at_line_start: true,
        continued: false,
        depth: 0,
        parens: Vec::new(),
    };
    lx.run();
    let line = lx.line;
    lx.out.push(storage::Token { tok: K::from(Kind::Eof), line, col: 1, line_start: true, indent: 0 });
    lx
}

struct Lexer<'a, K: Stored> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
    line: u32,
    // Character column at a byte offset on this physical line.
    column_at: usize,
    column: usize,
    ascii: bool,
    out: Vec<storage::Token<K>>,
    // Parser and editor tokens can share immutable names with the AST.
    // Public tokens own their strings and need no spelling table.
    names: K::Names,
    indent_char: Option<u8>,
    cur_indent: u32,
    at_line_start: bool,
    continued: bool,
    depth: i32,
    parens: Vec<u8>,
}

#[inline]
fn name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric() || (c as u32 >= 0x300 && !c.is_whitespace() && !c.is_ascii())
}

/// Letters of other scripts that look like ASCII letters, for the keyword look-alike check.
fn confusable(c: char) -> Option<char> {
    Some(match c {
        'а' => 'a',
        'е' => 'e',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'у' => 'y',
        'х' => 'x',
        'і' => 'i',
        'ѕ' => 's',
        'ј' => 'j',
        'ԁ' => 'd',
        'ɡ' => 'g',
        'һ' => 'h',
        'ӏ' => 'l',
        'ո' => 'n',
        'ս' => 'u',
        'ν' => 'v',
        'ω' => 'w',
        'Α' => 'A',
        'Β' => 'B',
        'Ε' => 'E',
        'Ι' => 'I',
        'Κ' => 'K',
        'Μ' => 'M',
        'Ν' => 'N',
        'Ο' => 'O',
        'Ρ' => 'P',
        'Τ' => 'T',
        'Χ' => 'X',
        'А' => 'A',
        'В' => 'B',
        'Е' => 'E',
        'К' => 'K',
        'М' => 'M',
        'Н' => 'H',
        'О' => 'O',
        'Р' => 'P',
        'С' => 'C',
        'Т' => 'T',
        'Х' => 'X',
        _ => return None,
    })
}

impl<'a, K: Stored> Lexer<'a, K> {
    fn peek(&self, k: usize) -> u8 {
        self.s.get(self.i + k).copied().unwrap_or(0)
    }

    // Only non-ASCII files need character counts. Keep this out of the
    // per-token path, and count only the gap since the last token.
    #[inline(never)]
    fn unicode_column(&mut self, at: usize) -> u32 {
        self.column += self.src[self.column_at..at].chars().count();
        self.column_at = at;
        self.column as u32
    }

    // Inline at each producer so a known token kind can be stored
    // directly in either the public or the parser token.
    #[inline(always)]
    fn push(&mut self, tok: Kind<K::Text>, start: usize, line: u32) {
        let line_start = self.at_line_start && !self.continued;
        let col = if line != self.line {
            // A multiline string has already reset the physical line.
            1
        } else if self.ascii {
            // One byte per character, including tabs. column_at stays
            // at the physical line start between newlines.
            (start - self.column_at + 1) as u32
        } else {
            self.unicode_column(start)
        };
        self.out.push(storage::Token { tok: K::from(tok), line, col, line_start, indent: self.cur_indent });
        self.at_line_start = false;
        self.continued = false;
    }

    fn newline(&mut self) {
        self.line += 1;
        self.column_at = self.i;
        self.column = 1;
    }

    fn skip_line(&mut self) {
        self.i += prefix_until(&self.s[self.i..], |b| (b == b'\n') | (b == 0));
    }

    /// Reads the indentation of the line starting at `self.i`; skips blank and comment-only lines.
    fn indentation(&mut self) {
        loop {
            let begin = self.i;
            while matches!(self.peek(0), b' ' | b'\t') {
                self.i += 1;
            }
            let width = (self.i - begin) as u32;
            match self.peek(0) {
                b'\r' if self.peek(1) == b'\n' => {
                    self.i += 2;
                    self.newline();
                    continue;
                }
                b'\n' => {
                    self.i += 1;
                    self.newline();
                    continue;
                }
                b'#' => {
                    self.skip_line();
                    continue;
                }
                0 => return,
                _ => {}
            }
            if self.continued {
                return;
            }
            // Indentation characters must be consistent through the file (only checked outside
            // brackets, where indentation matters).
            if self.depth == 0 {
                for &c in &self.s[begin..self.i] {
                    match self.indent_char {
                        None => self.indent_char = Some(c),
                        Some(ic) if ic != c => {
                            let msg = if c == b'\t' {
                                "Used tab character for indentation instead of space as used before in the file."
                            } else {
                                "Used space character for indentation instead of tab as used before in the file."
                            };
                            let line = self.line;
                            self.out.push(storage::Token {
                                tok: K::from(Kind::Error(msg.into())),
                                line,
                                col: 1,
                                line_start: true,
                                indent: width,
                            });
                            break;
                        }
                        _ => {}
                    }
                }
            }
            self.cur_indent = width;
            self.at_line_start = true;
            return;
        }
    }

    fn run(&mut self) {
        self.indentation();
        while self.i < self.s.len() {
            let c = self.peek(0);
            match c {
                b' ' | b'\t' => self.i += 1,
                b'\r' if self.peek(1) == b'\n' => {
                    self.i += 2;
                    self.newline();
                    self.indentation();
                }
                b'\n' | b'\r' => {
                    self.i += 1;
                    self.newline();
                    self.indentation();
                }
                b'#' => {
                    self.skip_line();
                }
                b'\\' => {
                    let mut j = self.i + 1;
                    while matches!(self.s.get(j), Some(b' ' | b'\t' | b'\r')) {
                        j += 1;
                    }
                    if matches!(self.s.get(j), Some(b'\n') | None) {
                        self.i = (j + 1).min(self.s.len());
                        self.newline();
                        self.continued = true;
                        self.indentation();
                    } else {
                        let (l, st) = (self.line, self.i);
                        self.i += 1;
                        self.push(Kind::Error("Expected new line after \"\\\".".into()), st, l);
                    }
                }
                b'"' | b'\'' => self.string(None),
                b'0'..=b'9' => self.number(),
                b'.' if self.peek(1).is_ascii_digit() => self.number(),
                b'@' => {
                    let (l, st) = (self.line, self.i);
                    self.i += 1;
                    // An annotation may be empty, in particular before a digit.
                    let name = if name_start(self.peek(0)) { self.ident_text() } else { "" };
                    let name = K::name(&mut self.names, &self.s[st + 1..], name);
                    self.push(Kind::Annotation(name), st, l);
                }
                _ if name_start(c) => self.ident(c),
                _ => self.punct(),
            }
        }
    }

    // The caller has already ruled out an initial digit. Include the
    // first byte in the same vector scan as the rest of the ASCII run.
    #[inline(always)]
    fn ident_text(&mut self) -> &'a str {
        let start = self.i;
        self.i += ascii_identifier_prefix::<false>(&self.s[start..]);
        if self.peek(0) >= 0x80 {
            self.unicode_tail(start);
        }
        &self.src[start..self.i]
    }

    #[inline(never)]
    fn unicode_tail(&mut self, start: usize) {
        while self.peek(0) >= 0x80 {
            let ch = self.src[self.i..].chars().next().unwrap();
            let valid = if self.i == start { is_ident_start(ch) } else { is_ident_char(ch) };
            if !valid {
                break;
            }
            self.i += ch.len_utf8();
            self.i += ascii_identifier_prefix::<false>(&self.s[self.i..]);
        }
    }

    #[inline]
    fn ident(&mut self, first: u8) {
        let (l, st) = (self.line, self.i);
        // String prefixes: r"raw", &"name" handled in punct, ^"path" in punct.
        if first == b'r' && matches!(self.peek(1), b'"' | b'\'') {
            self.i += 1;
            self.string_at(st, None, true);
            return;
        }
        let name = self.ident_text();
        let tok = if name.is_empty() || (!self.ascii && !name.is_ascii()) {
            self.unicode_name(st, name)
        } else if let Some(kw) = Kw::from_word(name) {
            Kind::Kw(kw)
        } else {
            Kind::Ident(K::name(&mut self.names, &self.s[st..], name))
        };
        self.push(tok, st, l);
    }

    #[inline(never)]
    fn unicode_name(&mut self, st: usize, name: &'a str) -> Kind<K::Text> {
        if name.is_empty() {
            let ch = self.src[self.i..].chars().next().unwrap();
            self.i += ch.len_utf8();
            return Kind::Error(format!("Invalid character \"{ch}\"."));
        }
        // All keywords are ASCII. A single unmapped non-ASCII character
        // rules out a look-alike without allocating a temporary string.
        if name.chars().all(|c| c.is_ascii() || confusable(c).is_some()) {
            let mapped: String = name.chars().map(|c| confusable(c).unwrap_or(c)).collect();
            if Kw::from_word(&mapped).is_some() {
                return Kind::Error(format!(
                    "Identifier \"{name}\" is visually similar to the GDScript keyword \"{mapped}\" and thus not allowed."
                ));
            }
        }
        Kind::Ident(K::name(&mut self.names, &self.s[st..], name))
    }

    fn number(&mut self) {
        let (l, st) = (self.line, self.i);
        let s = self.s;
        if let Some((len, value)) = lumen_common::scan::plain_decimal_integer(&s[st..]) {
            self.i += len;
            self.push(Kind::Int(value), st, l);
            return;
        }
        let mut err: Option<&str> = None;
        let mut separators = false;
        let mut digits = |lx: &mut Self, ok: &dyn Fn(u8) -> bool, err: &mut Option<&str>| {
            let mut prev_us = false;
            while lx.i < s.len() && (ok(s[lx.i]) || s[lx.i] == b'_') {
                if s[lx.i] == b'_' {
                    if prev_us && err.is_none() {
                        *err = Some("Multiple underscores cannot be adjacent in a numeric literal.");
                    }
                    prev_us = true;
                    separators = true;
                } else {
                    prev_us = false;
                }
                lx.i += 1;
            }
        };
        // Reuse the spelling unless separators need removing. The float
        // parser accepts omitted leading/trailing zeros and either exponent case.
        let spelling = |text: &'a str, separators| {
            if separators {
                std::borrow::Cow::Owned(text.replace('_', ""))
            } else {
                std::borrow::Cow::Borrowed(text)
            }
        };
        if self.peek(0) == b'0' && matches!(self.peek(1), b'x' | b'X') {
            self.i += 2;
            digits(self, &|c: u8| c.is_ascii_hexdigit(), &mut err);
            let text = spelling(&self.src[st + 2..self.i], separators);
            let v = u64::from_str_radix(&text, 16).map(|v| v as i64);
            let tok = match (err, v) {
                (Some(e), _) => Kind::Error(e.into()),
                (_, Ok(v)) => Kind::Int(v),
                _ => Kind::Error("Invalid hexadecimal digit in numeric literal.".into()),
            };
            self.push(tok, st, l);
            return;
        }
        if self.peek(0) == b'0' && matches!(self.peek(1), b'b' | b'B') {
            self.i += 2;
            digits(self, &|c: u8| c == b'0' || c == b'1', &mut err);
            let text = spelling(&self.src[st + 2..self.i], separators);
            let v = u64::from_str_radix(&text, 2).map(|v| v as i64);
            let tok = match (err, v) {
                (Some(e), _) => Kind::Error(e.into()),
                (_, Ok(v)) => Kind::Int(v),
                _ => Kind::Error("Invalid binary digit in numeric literal.".into()),
            };
            self.push(tok, st, l);
            return;
        }
        let mut float = false;
        digits(self, &|c: u8| c.is_ascii_digit(), &mut err);
        if self.peek(0) == b'.' && self.peek(1) != b'.' && !(self.peek(1).is_ascii_alphabetic() && !matches!(self.peek(1), b'e' | b'E')) {
            float = true;
            self.i += 1;
            if self.peek(0) == b'_' {
                err.get_or_insert("Unexpected underscore after decimal point.");
            }
            digits(self, &|c: u8| c.is_ascii_digit(), &mut err);
        }
        if matches!(self.peek(0), b'e' | b'E')
            && (self.peek(1).is_ascii_digit() || (matches!(self.peek(1), b'+' | b'-') && self.peek(2).is_ascii_digit()))
        {
            float = true;
            self.i += 1;
            if matches!(self.peek(0), b'+' | b'-') {
                self.i += 1;
            }
            digits(self, &|c: u8| c.is_ascii_digit(), &mut err);
        }
        if let Some(e) = err {
            self.push(Kind::Error(e.into()), st, l);
            return;
        }
        let text = spelling(&self.src[st..self.i], separators);
        let tok = if float {
            Kind::Float(text.parse().unwrap_or(0.0))
        } else {
            match text.parse::<i64>() {
                Ok(v) => Kind::Int(v),
                Err(_) => Kind::Float(text.parse().unwrap_or(f64::INFINITY)),
            }
        };
        self.push(tok, st, l);
    }

    fn string(&mut self, kind: Option<u8>) {
        let st = self.i;
        self.string_at(st, kind, false);
    }

    /// A string literal at `self.i` (the quote); `kind` is `&` / `^` for StringName / NodePath.
    fn string_at(&mut self, st: usize, kind: Option<u8>, raw: bool) {
        let l = self.line;
        let q = self.peek(0);
        let triple = self.peek(1) == q && self.peek(2) == q;
        self.i += if triple { 3 } else { 1 };
        let body = self.i;
        let mut out = String::new();
        let mut err: Option<String> = None;
        let text: K::Text = loop {
            let from = self.i;
            self.i += quoted_prefix(&self.s[from..], q, false);
            if self.i == self.s.len() {
                self.push(Kind::Error("Unterminated string.".into()), st, l);
                return;
            }
            let run = &self.src[from..self.i];
            let c = self.peek(0);
            if c == q && (!triple || (self.peek(1) == q && self.peek(2) == q)) {
                self.i += if triple { 3 } else { 1 };
                if from == body {
                    break run.into();
                }
                out.push_str(run);
                break out.into();
            }
            out.push_str(run);
            if c == b'\n' {
                if !triple && !raw {
                    self.push(Kind::Error("Unterminated string.".into()), st, l);
                    return;
                }
                out.push('\n');
                self.i += 1;
                self.newline();
                continue;
            }
            if c == b'\\' {
                if raw {
                    // Raw strings keep the backslash; it still protects a quote from ending the string.
                    let n = self.peek(1);
                    out.push('\\');
                    self.i += 1;
                    if n == q || n == b'\\' {
                        out.push(n as char);
                        self.i += 1;
                    }
                    continue;
                }
                self.i += 1;
                let Some(&e) = self.s.get(self.i) else { continue };
                self.i += 1;
                match e {
                    b'n' => out.push('\n'),
                    b't' => out.push('\t'),
                    b'r' => out.push('\r'),
                    b'a' => out.push('\x07'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'v' => out.push('\x0b'),
                    b'"' => out.push('"'),
                    b'\'' => out.push('\''),
                    b'\\' => out.push('\\'),
                    b'\n' => self.newline(),
                    b'\r' if self.peek(0) == b'\n' => {
                        self.i += 1;
                        self.newline();
                    }
                    b'u' | b'U' => {
                        let n = if e == b'u' { 4 } else { 6 };
                        let hex: String = self.src[self.i..].chars().take(n).collect();
                        if hex.len() != n || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                            err.get_or_insert_with(|| "Invalid hexadecimal sequence.".into());
                        } else {
                            self.i += n;
                            let v = u32::from_str_radix(&hex, 16).unwrap_or(0xfffd);
                            // A UTF-16 surrogate pair spelled as two `\u` escapes.
                            if (0xd800..0xdc00).contains(&v) && self.peek(0) == b'\\' && self.peek(1) == b'u' {
                                let lo: String = self.src[self.i + 2..].chars().take(4).collect();
                                if let Ok(lo) = u32::from_str_radix(&lo, 16) {
                                    if (0xdc00..0xe000).contains(&lo) {
                                        self.i += 6;
                                        let cp = 0x10000 + ((v - 0xd800) << 10) + (lo - 0xdc00);
                                        out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                                        continue;
                                    }
                                }
                            }
                            out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                        }
                    }
                    _ => {
                        // Start the next run after the whole invalid escape.
                        while !self.src.is_char_boundary(self.i) {
                            self.i += 1;
                        }
                        err.get_or_insert_with(|| "Invalid escape in string.".into());
                    }
                }
                continue;
            }
            // A literal CR or a quote inside a triple-quoted string.
            out.push(c as char);
            self.i += 1;
        };
        if let Some(e) = err {
            self.push(Kind::Error(e), st, l);
            return;
        }
        let tok = match kind {
            Some(b'&') => Kind::StrName(text),
            Some(b'^') => Kind::NodePath(text),
            _ => Kind::Str(text),
        };
        self.push(tok, st, l);
    }

    fn punct(&mut self) {
        let (l, st) = (self.line, self.i);
        let c = self.peek(0);
        let c1 = self.peek(1);
        let c2 = self.peek(2);
        // VCS conflict markers at the start of a line.
        if self.at_line_start && matches!(c, b'<' | b'=' | b'>') && self.s[self.i..].starts_with(&[c; 7]) {
            self.skip_line();
            self.push(Kind::VcsMarker, st, l);
            return;
        }
        if (c == b'&' || c == b'^') && matches!(c1, b'"' | b'\'') {
            self.i += 1;
            self.string_at(st, Some(c), false);
            return;
        }
        use P::*;
        let (p, n) = match (c, c1, c2) {
            (b'*', b'*', b'=') => (StarStarEq, 3),
            (b'<', b'<', b'=') => (ShlEq, 3),
            (b'>', b'>', b'=') => (ShrEq, 3),
            (b'.', b'.', b'.') => (PeriodPeriodPeriod, 3),
            (b'*', b'*', _) => (StarStar, 2),
            (b'<', b'<', _) => (Shl, 2),
            (b'>', b'>', _) => (Shr, 2),
            (b'&', b'&', _) => (AmpAmp, 2),
            (b'|', b'|', _) => (PipePipe, 2),
            (b'=', b'=', _) => (EqEq, 2),
            (b'!', b'=', _) => (Ne, 2),
            (b'<', b'=', _) => (Le, 2),
            (b'>', b'=', _) => (Ge, 2),
            (b'+', b'=', _) => (PlusEq, 2),
            (b'-', b'=', _) => (MinusEq, 2),
            (b'*', b'=', _) => (StarEq, 2),
            (b'/', b'=', _) => (SlashEq, 2),
            (b'%', b'=', _) => (PercentEq, 2),
            (b'&', b'=', _) => (AmpEq, 2),
            (b'|', b'=', _) => (PipeEq, 2),
            (b'^', b'=', _) => (CaretEq, 2),
            (b':', b'=', _) => (ColonEq, 2),
            (b'-', b'>', _) => (Arrow, 2),
            (b'.', b'.', _) => (PeriodPeriod, 2),
            (b'(', _, _) => (LParen, 1),
            (b')', _, _) => (RParen, 1),
            (b'[', _, _) => (LBracket, 1),
            (b']', _, _) => (RBracket, 1),
            (b'{', _, _) => (LBrace, 1),
            (b'}', _, _) => (RBrace, 1),
            (b',', _, _) => (Comma, 1),
            (b';', _, _) => (Semicolon, 1),
            (b'.', _, _) => (Period, 1),
            (b':', _, _) => (Colon, 1),
            (b'$', _, _) => (Dollar, 1),
            (b'?', _, _) => (Question, 1),
            (b'+', _, _) => (Plus, 1),
            (b'-', _, _) => (Minus, 1),
            (b'*', _, _) => (Star, 1),
            (b'/', _, _) => (Slash, 1),
            (b'%', _, _) => (Percent, 1),
            (b'&', _, _) => (Amp, 1),
            (b'|', _, _) => (Pipe, 1),
            (b'^', _, _) => (Caret, 1),
            (b'~', _, _) => (Tilde, 1),
            (b'!', _, _) => (Bang, 1),
            (b'=', _, _) => (Eq, 1),
            (b'<', _, _) => (Lt, 1),
            (b'>', _, _) => (Gt, 1),
            (b'`', _, _) => (Backtick, 1),
            _ => {
                let ch = self.src[self.i..].chars().next().unwrap_or('\0');
                self.i += ch.len_utf8().max(1);
                self.push(Kind::Error(format!("Invalid character \"{ch}\".")), st, l);
                return;
            }
        };
        self.i += n;
        match p {
            LParen | LBracket | LBrace => {
                self.depth += 1;
                self.parens.push(c);
            }
            RParen | RBracket | RBrace => {
                self.depth -= 1;
                let want = match c {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                // As Godot's `pop_paren`: the opening is popped before it is compared.
                let actual = self.parens.pop();
                if actual != Some(want) {
                    let msg = match self.parens.last() {
                        None => format!("Closing \"{}\" doesn't have an opening counterpart.", c as char),
                        Some(&o) => {
                            self.parens.pop();
                            format!("Closing \"{}\" doesn't match the opening \"{}\".", c as char, o as char)
                        }
                    };
                    self.push(Kind::Error(msg), st, l);
                    return;
                }
            }
            _ => {}
        }
        self.push(Kind::P(p), st, l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_and_shared_tokens_keep_the_same_text_and_locations() {
        use Tok::*;
        let end = Eof;
        let src = "@export var π = &\"plain\"\n\tname += ^\"foo\\tbar\"\n\tvar s = \"\"\"α\nβ\"\"\"\n\t]";
        let public = tokenize(src);
        let shared = parser_tokens(src);
        assert_eq!(public.last().unwrap().tok, end);
        assert_eq!(public[0].tok, Annotation("export".into()));
        assert_eq!(public[2].tok, Ident("π".into()));
        assert_eq!(public[4].tok, StrName("plain".into()));
        assert_eq!(public[7].tok, NodePath("foo\tbar".into()));
        assert_eq!(public[11].tok, Str("α\nβ".into()));
        assert!(matches!(public[12].tok, Error(_)));
        assert_eq!(format!("{public:?}"), format!("{shared:?}"));
    }

    #[test]
    fn shared_spellings_keep_annotation_and_identifier_rules() {
        let src = format!("@tile_name tile_name\n@var var\n@іf іf\nλfoo λfoo\nr r\"raw\" #{}", "x".repeat(4096));
        let tokens = parser_tokens(&src);
        assert_eq!(format!("{tokens:?}"), format!("{:?}", tokenize(&src)));
        let (Kind::Annotation(a), Kind::Ident(b)) = (&tokens[0].tok, &tokens[1].tok) else { panic!() };
        assert!(Rc::ptr_eq(a, b));
        assert_eq!(tokens[2].tok, Kind::Annotation("var".into()));
        assert_eq!(tokens[3].tok, Kind::Kw(Kw::Var));
        // The Cyrillic і is valid in an annotation, but makes a keyword look-alike here.
        assert_eq!(tokens[4].tok, Kind::Annotation("іf".into()));
        assert!(matches!(&tokens[5].tok, Kind::Error(m) if m.contains("visually similar")));
        assert_eq!((tokens[5].line, tokens[5].col), (3, 5));
        let (Kind::Ident(a), Kind::Ident(b)) = (&tokens[6].tok, &tokens[7].tok) else { panic!() };
        assert!(Rc::ptr_eq(a, b));
        assert_eq!((tokens[7].line, tokens[7].col), (4, 6));
        assert_eq!(tokens[8].tok, Kind::Ident("r".into()));
        assert_eq!(tokens[9].tok, Kind::Str("raw".into()));
    }

    #[test]
    fn ascii_columns_match_unicode_columns_across_physical_line_changes() {
        let source = "\tvar x = \"\"\"a\r\nbb\"\"\" + a\\\r\n   + b\n\t@flag ) # end";
        let unicode = format!("{source} λ");
        let ascii = tokenize(source);
        let mixed = tokenize(&unicode);
        let parser = parser_tokens(source);
        assert_eq!(format!("{ascii:?}"), format!("{mixed:?}"));
        assert_eq!(format!("{ascii:?}"), format!("{parser:?}"));
        assert_eq!((ascii[3].line, ascii[3].col), (1, 1));
        assert_eq!((ascii[4].line, ascii[4].col), (2, 7));
        assert_eq!((ascii[6].line, ascii[6].col, ascii[6].indent), (3, 4, 1));
        assert!(!ascii[6].line_start);
        assert_eq!((ascii[8].line, ascii[8].col), (4, 2));
        assert!(ascii[8].line_start);
        assert!(matches!(ascii[9].tok, Tok::Error(_)));
        assert_eq!(ascii[9].col, 8);
    }

    #[test]
    fn byte_columns_and_character_columns_agree_for_ascii_prefixes() {
        let ascii = tokenize("name\t= val # long comment 0123456789012345\n\targ = id42\n");
        let mixed = tokenize("name\t= val # long comment 0123456789012345\n\targ = id42\nπ5α = other");
        for (a, m) in ascii.iter().zip(&mixed).take(ascii.len() - 1) {
            assert_eq!((&a.tok, a.line, a.col), (&m.tok, m.line, m.col));
        }
        assert!(matches!(&mixed[6].tok, Tok::Ident(s) if s == "π5α"));
        assert_eq!((mixed[7].line, mixed[7].col), (3, 5));
        assert_eq!((ascii[5].line, ascii[5].col), (2, 8));
    }

    #[test]
    fn numeric_spelling_preserves_fractions_bases_and_invalid_separators() {
        let t = tokenize(".75 2. 4.E-1 1_2.5e+0_2 0xF_F 0B10_1 2._1 0xf__f 3.λ");
        assert_eq!(t[0].tok, Tok::Float(0.75));
        assert_eq!(t[1].tok, Tok::Float(2.0));
        assert_eq!(t[2].tok, Tok::Float(0.4));
        assert_eq!(t[3].tok, Tok::Float(1250.0));
        assert_eq!(t[4].tok, Tok::Int(255));
        assert_eq!(t[5].tok, Tok::Int(5));
        assert!(matches!(t[6].tok, Tok::Error(ref msg) if msg.starts_with("Unexpected underscore")));
        assert!(matches!(t[7].tok, Tok::Error(ref msg) if msg.starts_with("Multiple underscores")));
        assert_eq!(t[8].tok, Tok::Float(3.0));
        assert_eq!(t[9].tok, Tok::Ident("λ".into()));
    }

    #[test]
    fn plain_decimal_integers_keep_ranges_separators_and_large_values() {
        let t = tokenize("123..4 0b11 2.5e2 1_000 42__5 9223372036854775807");
        assert_eq!(t[0].tok, Tok::Int(123));
        assert_eq!(t[1].tok, Tok::P(P::PeriodPeriod));
        assert_eq!(t[2].tok, Tok::Int(4));
        assert_eq!(t[3].tok, Tok::Int(3));
        assert_eq!(t[4].tok, Tok::Float(250.0));
        assert_eq!(t[5].tok, Tok::Int(1000));
        assert!(matches!(t[6].tok, Tok::Error(_)));
        assert_eq!(t[7].tok, Tok::Int(i64::MAX));
    }

    #[test]
    fn keyword_spellings_are_case_sensitive_and_leave_constants_as_names() {
        for &(name, kw) in KEYWORDS {
            assert_eq!(Kw::from_word(name), Some(kw));
            assert_eq!(kw.name(), name);
        }
        for name in ["PI", "TAU", "INF", "NAN", "Var", "class_name_extra"] {
            assert_eq!(tokenize(name)[0].tok, Tok::Ident(name.into()));
        }
    }

    #[test]
    fn character_columns_include_tabs_and_reset_after_comments_and_errors() {
        let t = tokenize("# αβ\r\n  var αβ = \"é🙂\" # λ\r\n\tλ = )");
        assert_eq!((t[0].line, t[0].col, t[0].indent), (2, 3, 2));
        assert_eq!((t[1].col, t[2].col, t[3].col), (7, 10, 12));
        assert!(matches!(t[4].tok, Tok::Error(_))); // mixed indentation
        assert_eq!((t[4].line, t[4].col), (3, 1));
        assert_eq!((t[5].col, t[6].col, t[7].col), (2, 4, 6));
        assert!(matches!(t[7].tok, Tok::Error(_))); // unmatched closing parenthesis
    }

    #[test]
    fn string_runs_keep_triple_quotes_raw_escapes_and_nul() {
        let t = tokenize("\"\"\"é\"\"β\r\nz\"\"\" r'α\\'β' &\"k\0x\" ^'p\\nq'");
        assert_eq!(t[0].tok, Tok::Str("é\"\"β\r\nz".into()));
        assert_eq!(t[1].tok, Tok::Str("α\\'β".into()));
        assert_eq!(t[2].tok, Tok::StrName("k\0x".into()));
        assert_eq!(t[3].tok, Tok::NodePath("p\nq".into()));
        for bad in ["'trailing\\", "'invalid\\ω'", "'a\nb'"] {
            assert!(matches!(tokenize(bad)[0].tok, Tok::Error(_)));
        }
    }

    #[test]
    fn columns_after_multiline_strings_and_continuations_use_the_physical_line() {
        let t = tokenize("\tα = \"\"\"a\n🙂\"\"\" + β\n\tz = 1 \\\n  + 2");
        assert_eq!(t[2].tok, Tok::Str("a\n🙂".into()));
        assert_eq!((t[2].line, t[2].col), (1, 1));
        assert_eq!((t[3].line, t[3].col, t[4].col), (2, 6, 8));
        assert_eq!((t[5].line, t[5].col), (3, 2));
        assert_eq!((t[8].line, t[8].col, t[8].indent), (4, 3, 1));
        assert!(!t[8].line_start);
    }

    #[test]
    fn identifier_boundaries_keep_unicode_tails_and_annotation_rules() {
        for n in [0, 1, 13, 14, 15, 16, 29, 30, 31, 32] {
            let stem = format!("x{}", "9".repeat(n));
            let src = format!("{stem}λx_y {stem} @1 @{stem}ζ if ifα r'raw' @🙂 @");
            let t = tokenize(&src);
            assert_eq!(t[0].tok, Tok::Ident(format!("{stem}λx_y")));
            assert_eq!(t[1].tok, Tok::Ident(stem.clone()));
            assert_eq!(t[2].tok, Tok::Annotation(String::new()));
            assert_eq!(t[3].tok, Tok::Int(1));
            assert_eq!(t[4].tok, Tok::Annotation(format!("{stem}ζ")));
            assert_eq!(t[5].tok, Tok::Kw(Kw::If));
            assert_eq!(t[6].tok, Tok::Ident("ifα".into()));
            assert_eq!(t[7].tok, Tok::Str("raw".into()));
            assert_eq!(t[8].tok, Tok::Annotation(String::new()));
            assert_eq!(t[9].tok, Tok::Error("Invalid character \"🙂\".".into()));
            assert_eq!(t[10].tok, Tok::Annotation(String::new()));
            assert_eq!(t[11].tok, Tok::Eof);
            assert_eq!(format!("{t:?}"), format!("{:?}", parser_tokens(&src)));
        }
    }

    #[test]
    fn identifier_runs_keep_annotation_starts_and_keyword_checks() {
        let tokens = tokenize("@1 @hello_0123456789λ var a123456789012345_λ9 pаss");
        assert_eq!(tokens[0].tok, Tok::Annotation(String::new()));
        assert_eq!(tokens[1].tok, Tok::Int(1));
        assert_eq!(tokens[2].tok, Tok::Annotation("hello_0123456789λ".into()));
        assert_eq!(tokens[3].tok, Tok::Kw(Kw::Var));
        assert_eq!(tokens[4].tok, Tok::Ident("a123456789012345_λ9".into()));
        assert!(matches!(&tokens[5].tok, Tok::Error(s) if s.contains("visually similar")));
    }
}
