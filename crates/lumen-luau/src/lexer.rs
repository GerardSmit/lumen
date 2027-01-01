//! Luau tokens: Lua 5.1's lexical grammar plus `//`, compound assignment, `::`, `->`, `?`, `|`,
//! `&`, `@` attributes, `0b` literals, `_` digit separators, `\u{..}` escapes and interpolated
//! strings (`` `a {b} c` ``).
//!
//! A lexical error is a token, so that the parser reports the errors in the order of the source.

use lumen_common::scan::{ascii_identifier_prefix, prefix_until, quoted_prefix};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(Rc<str>),
    Num(f64),
    /// Text that begins as a number and is none.
    BadNum,
    /// A character that begins no token.
    Char(u8),
    /// Text that cannot be read; the last token before [`Tok::Eof`].
    Broken(Broken),
    Str(Rc<[u8]>),
    /// `` `text{ `` (the text before the first expression of an interpolated string).
    InterpBegin(Rc<[u8]>),
    /// `` }text{ ``
    InterpMid(Rc<[u8]>),
    /// `` }text` ``
    InterpEnd(Rc<[u8]>),
    /// An interpolated string with no expressions.
    InterpSimple(Rc<[u8]>),
    /// `@name`; the name is empty when none follows the `@`.
    Attr(Rc<str>),
    /// `@[`
    AttrOpen,
    // keywords
    And,
    Break,
    Do,
    Else,
    Elseif,
    End,
    False,
    For,
    Function,
    If,
    In,
    Local,
    Nil,
    Not,
    Or,
    Repeat,
    Return,
    Then,
    True,
    Until,
    While,
    // symbols
    Plus,
    Minus,
    Star,
    Slash,
    DSlash,
    Percent,
    Caret,
    Hash,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Assign,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Colon,
    DColon,
    Comma,
    Dot,
    Concat,
    Dots,
    Arrow,
    Question,
    Pipe,
    Amp,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    DSlashEq,
    PercentEq,
    CaretEq,
    ConcatEq,
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Broken {
    /// A string with no end.
    String,
    /// What follows the `}` of an interpolated string, with no end.
    InterpTail,
    Comment,
    /// `{{` in an interpolated string.
    DoubleBrace,
    /// A character beyond ASCII, or `None` for bytes that are no UTF-8.
    Unicode(Option<u32>),
}

impl Tok {
    pub fn text(&self) -> &'static str {
        match self {
            Tok::Plus => "+",
            Tok::Minus => "-",
            Tok::Star => "*",
            Tok::Slash => "/",
            Tok::DSlash => "//",
            Tok::Percent => "%",
            Tok::Caret => "^",
            Tok::Hash => "#",
            Tok::Eq => "==",
            Tok::Ne => "~=",
            Tok::Lt => "<",
            Tok::Le => "<=",
            Tok::Gt => ">",
            Tok::Ge => ">=",
            Tok::Assign => "=",
            Tok::LParen => "(",
            Tok::RParen => ")",
            Tok::LBrace => "{",
            Tok::RBrace => "}",
            Tok::LBracket => "[",
            Tok::RBracket => "]",
            Tok::Semi => ";",
            Tok::Colon => ":",
            Tok::DColon => "::",
            Tok::Comma => ",",
            Tok::Dot => ".",
            Tok::Concat => "..",
            Tok::Dots => "...",
            Tok::Arrow => "->",
            Tok::Question => "?",
            Tok::Pipe => "|",
            Tok::Amp => "&",
            Tok::PlusEq => "+=",
            Tok::MinusEq => "-=",
            Tok::StarEq => "*=",
            Tok::SlashEq => "/=",
            Tok::DSlashEq => "//=",
            Tok::PercentEq => "%=",
            Tok::CaretEq => "^=",
            Tok::ConcatEq => "..=",
            Tok::AttrOpen => "@[",
            _ => self.keyword_text(),
        }
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    /// The byte in its line it starts at, from 1.
    pub col: u32,
    /// Where it starts and ends in the source.
    pub at: usize,
    pub end: usize,
    /// A string with an escape sequence that means nothing.
    pub bad: bool,
}

impl Token {
    /// Diagnostics show source spelling, with literal delimiters removed.
    /// Derive the range here instead of storing a second span in every token.
    fn text_range(&self, src: &[u8]) -> (usize, usize) {
        match self.tok {
            Tok::Num(_) | Tok::BadNum => (self.at, self.end),
            Tok::Attr(_) => (self.at + 1, self.end),
            Tok::Str(_) if src[self.at] == b'[' => {
                let width = 2 + src[self.at + 1..self.end].iter().take_while(|&&b| b == b'=').count();
                (self.at + width, self.end - width)
            }
            Tok::Str(_) | Tok::InterpSimple(_) | Tok::InterpBegin(_) | Tok::InterpMid(_) | Tok::InterpEnd(_) => {
                (self.at + 1, self.end - 1)
            }
            _ => (self.at, self.at),
        }
    }

    /// How the token reads in a syntax error (`'end'`, `<eof>`, `"abc"`).
    pub fn describe(&self, src: &[u8]) -> String {
        let (start, end) = self.text_range(src);
        let text = String::from_utf8_lossy(&src[start..end]);
        match &self.tok {
            Tok::Name(n) => format!("'{n}'"),
            Tok::Num(_) | Tok::BadNum | Tok::Attr(_) => format!("'{text}'"),
            Tok::Str(_) => format!("\"{text}\""),
            Tok::InterpSimple(_) => format!("`{text}`"),
            Tok::InterpBegin(_) => format!("`{text}{{"),
            Tok::InterpMid(_) => format!("}}{text}{{"),
            Tok::InterpEnd(_) => format!("}}{text}`"),
            Tok::Char(c) => format!("'{}'", *c as char),
            Tok::Broken(b) => match b {
                Broken::String | Broken::InterpTail => "malformed string".into(),
                Broken::Comment => "unfinished comment".into(),
                Broken::DoubleBrace => "'{{', which is invalid (did you mean '\\{'?)".into(),
                Broken::Unicode(Some(c)) => format!("Unicode character U+{c:x}"),
                Broken::Unicode(None) => "invalid UTF-8 sequence".into(),
            },
            Tok::Eof => "<eof>".into(),
            t => format!("'{}'", t.text()),
        }
    }
}

pub struct Lexer<'a> {
    src: &'a [u8],
    // A source may contain arbitrary bytes in strings and comments. On
    // valid UTF-8, validate once and borrow every ASCII word directly.
    utf8: Option<&'a str>,
    pos: usize,
    line: u32,
    line_start: usize,
    /// One entry per open interpolated string: the `{}` depth inside its current expression.
    interp: Vec<u32>,
    words: lumen_common::scan::WordCache<Result<Rc<str>, Keyword>>,
    /// Read what Lua 5.2 reads differently from Luau.
    lua: bool,
    bad: bool,
}

// The word cache only ever holds a name or a keyword. Keep the latter
// Copy, so a cache hit need not clone a general token with string payloads.
macro_rules! keywords {
    ($($text:literal => $kind:ident),+ $(,)?) => {
        #[derive(Clone, Copy)]
        enum Keyword { $($kind),+ }

        impl Keyword {
            fn read(s: &str) -> Option<Self> {
                lumen_common::keyword!(s, $($text => Self::$kind),+)
            }

            #[inline]
            fn token(self) -> Tok {
                match self { $(Self::$kind => Tok::$kind),+ }
            }
        }

        impl Tok {
            fn keyword_text(&self) -> &'static str {
                match self { $(Tok::$kind => $text,)+ _ => "?" }
            }
        }
    };
}

keywords! {
    "and" => And, "break" => Break, "do" => Do, "else" => Else, "elseif" => Elseif,
    "end" => End, "false" => False, "for" => For, "function" => Function, "if" => If,
    "in" => In, "local" => Local, "nil" => Nil, "not" => Not, "or" => Or, "repeat" => Repeat,
    "return" => Return, "then" => Then, "true" => True, "until" => Until, "while" => While,
}

/// `src` without the line that names the program to run it with. Only what runs files skips it.
pub fn skip_shebang(src: &[u8]) -> &[u8] {
    if !src.starts_with(b"#!") {
        return src;
    }
    &src[lumen_common::search::memchr(b'\n', src).unwrap_or(src.len())..]
}

/// The tokens of `src`, ending with [`Tok::Eof`]. `lua`: see [`Lexer::lua`].
pub fn tokenize(src: &[u8], lua: bool) -> Vec<Token> {
    let mut lx = Lexer {
        src,
        utf8: lumen_common::utf::from_utf8(src).ok(),
        pos: 0,
        line: 1,
        line_start: 0,
        interp: Vec::new(),
        words: Default::default(),
        lua,
        bad: false,
    };
    let mut out = Vec::with_capacity(lumen_common::scan::token_capacity(src.len()));
    loop {
        let t = lx.next();
        match t.tok {
            Tok::Eof => {
                out.push(t);
                return out;
            }
            Tok::Broken(_) => {
                let eof = Token { tok: Tok::Eof, at: t.end, end: t.end, line: t.line, col: t.col, bad: false };
                out.push(t);
                out.push(eof);
                return out;
            }
            _ => out.push(t),
        }
    }
}

impl<'a> Lexer<'a> {
    fn peek(&self, off: usize) -> u8 {
        self.src.get(self.pos + off).copied().unwrap_or(0)
    }

    /// Luau takes a NUL byte for the end of the source.
    fn at_end(&self) -> bool {
        self.pos >= self.src.len() || (!self.lua && self.src[self.pos] == 0)
    }

    fn newline(&mut self) {
        self.line += 1;
        self.line_start = self.pos + 1;
    }

    /// Skips spaces and comments; a comment with no end is returned as its token.
    fn skip_ws(&mut self) -> Option<Token> {
        loop {
            let c = self.peek(0);
            match c {
                b'\n' => {
                    self.newline();
                    self.pos += 1;
                }
                b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
                b'-' if self.peek(1) == b'-' => {
                    let (at, line, col) = (self.pos, self.line, self.column());
                    self.pos += 2;
                    if self.peek(0) == b'[' {
                        if let Some(level) = self.long_bracket_level() {
                            if self.long_string(level).is_none() {
                                let tok = Tok::Broken(Broken::Comment);
                                return Some(Token { tok, line, col, at, end: self.pos, bad: false });
                            }
                            continue;
                        }
                    }
                    let rest = &self.src[self.pos..];
                    let end = if self.lua {
                        lumen_common::search::memchr2(b'\n', b'\r', rest)
                    } else {
                        lumen_common::search::memchr3(b'\n', b'\r', 0, rest)
                    };
                    self.pos += end.unwrap_or(rest.len());
                }
                _ => return None,
            }
        }
    }

    fn column(&self) -> u32 {
        (self.pos - self.line_start) as u32 + 1
    }

    /// At `[`: the level of a long bracket `[==[` (without consuming), or `None`.
    fn long_bracket_level(&self) -> Option<usize> {
        let mut i = 1;
        while self.peek(i) == b'=' {
            i += 1;
        }
        (self.peek(i) == b'[').then_some(i - 1)
    }

    /// The content of the long bracket at the cursor, or `None` when it has no end.
    fn long_string(&mut self, level: usize) -> Option<&'a [u8]> {
        self.pos += level + 2;
        // A newline right after the opening bracket is skipped.
        let skipped = match (self.peek(0), self.peek(1)) {
            (b'\r', b'\n') | (b'\n', _) => true,
            (b'\r', _) => self.lua,
            _ => false,
        };
        if skipped {
            if self.peek(0) == b'\r' && self.peek(1) == b'\n' {
                self.pos += 1;
            }
            self.newline();
            self.pos += 1;
            if self.lua && self.src[self.pos - 1] == b'\n' && self.peek(0) == b'\r' {
                self.pos += 1;
            }
        }
        let start = self.pos;
        loop {
            let rest = &self.src[self.pos..];
            let next = if self.lua {
                lumen_common::search::memchr2(b']', b'\n', rest)
            } else {
                lumen_common::search::memchr3(b']', b'\n', 0, rest)
            };
            self.pos += next.unwrap_or(rest.len());
            if self.at_end() {
                return None;
            }
            if self.src[self.pos] == b'\n' {
                self.newline();
                self.pos += 1;
                continue;
            }
            let mut i = 1;
            while self.peek(i) == b'=' {
                i += 1;
            }
            if i - 1 == level && self.peek(i) == b']' {
                let body = &self.src[start..self.pos];
                self.pos += i + 1;
                return Some(body);
            }
            self.pos += i;
        }
    }

    /// Comments do not need the text. Only a literal with CRLF needs a
    /// normalized buffer, and its diagnostic still uses the original bytes.
    fn long_literal(&mut self, level: usize) -> Tok {
        let Some(body) = self.long_string(level) else { return Tok::Broken(Broken::String) };
        if !body.contains(&b'\r') {
            return Tok::Str(body.into());
        }
        let mut out = Vec::with_capacity(body.len());
        for (i, &c) in body.iter().enumerate() {
            if c != b'\r' || body.get(i + 1) != Some(&b'\n') {
                out.push(c);
            }
        }
        Tok::Str(out.into())
    }

    fn next(&mut self) -> Token {
        if let Some(broken) = self.skip_ws() {
            return broken;
        }
        let (at, line, col) = (self.pos, self.line, self.column());
        self.bad = false;
        let tok = self.scan();
        Token { tok, line, col, at, end: self.pos, bad: self.bad }
    }

    fn scan(&mut self) -> Tok {
        if self.at_end() {
            return Tok::Eof;
        }
        let c = self.peek(0);
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = self.pos;
            self.pos += 1 + ascii_identifier_prefix::<false>(&self.src[s + 1..]);
            let spelling = &self.src[s..self.pos];
            let classified = self.words.classify(&self.src[s..], spelling.len(), || {
                let word = match self.utf8 {
                    Some(src) => &src[s..self.pos],
                    None => std::str::from_utf8(spelling).unwrap_or(""),
                };
                match Keyword::read(word) {
                    Some(k) => Err(k),
                    None => Ok(word.into()),
                }
            });
            return match classified {
                Ok(name) => Tok::Name(name),
                Err(keyword) => keyword.token(),
            };
        }
        if c.is_ascii_digit() || (c == b'.' && self.peek(1).is_ascii_digit()) {
            return self.number();
        }
        if c >= 0x80 {
            return self.unicode();
        }
        self.pos += 1;
        let two = |lx: &mut Self, next: u8, yes: Tok, no: Tok| {
            if lx.peek(0) == next {
                lx.pos += 1;
                yes
            } else {
                no
            }
        };
        match c {
            b'+' => two(self, b'=', Tok::PlusEq, Tok::Plus),
            b'-' => {
                if self.peek(0) == b'>' {
                    self.pos += 1;
                    Tok::Arrow
                } else {
                    two(self, b'=', Tok::MinusEq, Tok::Minus)
                }
            }
            b'*' => two(self, b'=', Tok::StarEq, Tok::Star),
            b'/' => {
                if self.peek(0) == b'/' {
                    self.pos += 1;
                    two(self, b'=', Tok::DSlashEq, Tok::DSlash)
                } else {
                    two(self, b'=', Tok::SlashEq, Tok::Slash)
                }
            }
            b'%' => two(self, b'=', Tok::PercentEq, Tok::Percent),
            b'^' => two(self, b'=', Tok::CaretEq, Tok::Caret),
            b'#' => Tok::Hash,
            b'=' => two(self, b'=', Tok::Eq, Tok::Assign),
            b'~' => two(self, b'=', Tok::Ne, Tok::Char(b'~')),
            b'<' => two(self, b'=', Tok::Le, Tok::Lt),
            b'>' => two(self, b'=', Tok::Ge, Tok::Gt),
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => {
                if let Some(d) = self.interp.last_mut() {
                    *d += 1;
                }
                Tok::LBrace
            }
            b'}' => {
                match self.interp.last_mut() {
                    Some(0) => {
                        self.interp.pop();
                        return self.interp_part(false);
                    }
                    Some(d) => *d -= 1,
                    None => {}
                }
                Tok::RBrace
            }
            b'[' => {
                self.pos -= 1;
                if let Some(level) = self.long_bracket_level() {
                    return self.long_literal(level);
                }
                self.pos += 1;
                // `[=` with no second `[`.
                if self.peek(0) == b'=' {
                    return Tok::Broken(Broken::String);
                }
                Tok::LBracket
            }
            b']' => Tok::RBracket,
            b';' => Tok::Semi,
            b':' => two(self, b':', Tok::DColon, Tok::Colon),
            b',' => Tok::Comma,
            b'.' => {
                if self.peek(0) == b'.' {
                    self.pos += 1;
                    if self.peek(0) == b'.' {
                        self.pos += 1;
                        Tok::Dots
                    } else {
                        two(self, b'=', Tok::ConcatEq, Tok::Concat)
                    }
                } else {
                    Tok::Dot
                }
            }
            b'?' => Tok::Question,
            b'|' => Tok::Pipe,
            b'&' => Tok::Amp,
            b'@' => {
                if self.peek(0) == b'[' {
                    self.pos += 1;
                    Tok::AttrOpen
                } else {
                    let s = self.pos;
                    if self.peek(0).is_ascii_alphabetic() || self.peek(0) == b'_' {
                        self.pos += 1 + ascii_identifier_prefix::<false>(&self.src[s + 1..]);
                    }
                    Tok::Attr(std::str::from_utf8(&self.src[s..self.pos]).unwrap_or("").into())
                }
            }
            b'"' | b'\'' => self.quoted(c),
            b'`' => self.interp_part(true),
            _ => Tok::Char(c),
        }
    }

    fn unicode(&mut self) -> Tok {
        let first = self.peek(0);
        let (size, bits) = match first {
            0xc0..=0xdf => (2, first & 0x1f),
            0xe0..=0xef => (3, first & 0x0f),
            0xf0..=0xf7 => (4, first & 0x07),
            _ => (1, 0),
        };
        self.pos += 1;
        if size == 1 {
            return Tok::Broken(Broken::Unicode(None));
        }
        let mut code = u32::from(bits);
        for _ in 1..size {
            if self.peek(0) & 0xc0 != 0x80 {
                return Tok::Broken(Broken::Unicode(None));
            }
            code = (code << 6) | u32::from(self.peek(0) & 0x3f);
            self.pos += 1;
        }
        Tok::Broken(Broken::Unicode(Some(code)))
    }

    fn number(&mut self) -> Tok {
        let s = self.pos;
        if let Some((len, value)) = lumen_common::scan::plain_decimal_integer(&self.src[s..]) {
            self.pos += len;
            return Tok::Num(value as f64);
        }
        let part = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        // Hexadecimal floats are numbers here, though not in Luau.
        let radix = self.peek(1) | 0x20;
        if self.lua {
            self.lua_numeral();
        } else if self.peek(0) == b'0' && radix == b'x' {
            self.pos += 2;
            while part(self.peek(0)) || self.peek(0) == b'.' {
                self.pos += 1;
                if self.src[self.pos - 1] | 0x20 == b'p' && matches!(self.peek(0), b'+' | b'-') {
                    self.pos += 1;
                }
            }
        } else {
            while self.peek(0).is_ascii_digit() || self.peek(0) == b'_' || self.peek(0) == b'.' {
                self.pos += 1;
            }
            if self.peek(0) | 0x20 == b'e' {
                self.pos += 1;
                if matches!(self.peek(0), b'+' | b'-') {
                    self.pos += 1;
                }
            }
            while part(self.peek(0)) {
                self.pos += 1;
            }
        }
        let mut text = std::str::from_utf8(&self.src[s..self.pos]).unwrap_or("");
        let digits;
        if text.contains('_') {
            digits = text.replace('_', "");
            text = &digits;
        }
        match self.number_value(text) {
            Some(v) => Tok::Num(v),
            None => Tok::BadNum,
        }
    }

    /// Lua 5.2 takes only hexadecimal digits, `.` and an exponent into a number, so `6_` is `6` and
    /// a name.
    fn lua_numeral(&mut self) {
        let hex = self.peek(0) == b'0' && self.peek(1) | 0x20 == b'x';
        let exponent = if hex { b'p' } else { b'e' };
        self.pos += if hex { 2 } else { 1 };
        loop {
            if self.peek(0) | 0x20 == exponent {
                self.pos += 1;
                if matches!(self.peek(0), b'+' | b'-') {
                    self.pos += 1;
                }
            }
            if !(self.peek(0).is_ascii_hexdigit() || self.peek(0) == b'.') {
                break;
            }
            self.pos += 1;
        }
    }

    /// The value of a number with its `_` separators taken out.
    fn number_value(&self, text: &str) -> Option<f64> {
        let radix = match text.as_bytes() {
            [b'0', b'x' | b'X', _, ..] => 16,
            [b'0', b'b' | b'B', _, ..] if self.lua => return None,
            [b'0', b'b' | b'B', _, ..] => 2,
            _ => return text.parse().ok(),
        };
        let digits = &text[2..];
        if radix == 16 && digits.contains(['.', 'p', 'P']) {
            return crate::number::str_to_number(text.as_bytes());
        }
        // Too many digits give the largest 64 bit number, as C's `strtoull` does.
        let value = digits.chars().try_fold(0u64, |v, d| {
            Some(v.saturating_mul(u64::from(radix)).saturating_add(u64::from(d.to_digit(radix)?)))
        })?;
        Some(value as f64)
    }

    /// An escape sequence after `\`, appended to `out`; `false` when it means nothing.
    fn escape(&mut self, out: &mut Vec<u8>) -> bool {
        if self.at_end() {
            return true;
        }
        let c = self.peek(0);
        self.pos += 1;
        match c {
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(11),
            b'\n' => {
                self.pos -= 1;
                self.newline();
                self.pos += 1;
                out.push(b'\n');
            }
            b'\r' => {
                out.push(b'\n');
                if self.peek(0) == b'\n' {
                    self.newline();
                    self.pos += 1;
                }
            }
            b'z' => loop {
                match self.peek(0) {
                    b'\n' => {
                        self.newline();
                        self.pos += 1;
                    }
                    b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
                    _ => break,
                }
            },
            b'x' => {
                let h = |b: u8| (b as char).to_digit(16);
                let (Some(a), Some(b)) = (h(self.peek(0)), h(self.peek(1))) else { return false };
                out.push((a * 16 + b) as u8);
                self.pos += 2;
            }
            b'u' => {
                if self.peek(0) != b'{' {
                    return false;
                }
                self.pos += 1;
                let mut v: u32 = 0;
                let mut n = 0;
                while let Some(d) = (self.peek(0) as char).to_digit(16) {
                    v = v.saturating_mul(16).saturating_add(d);
                    self.pos += 1;
                    n += 1;
                }
                if n == 0 || n > 15 || self.peek(0) != b'}' || v > 0x10FFFF {
                    return false;
                }
                self.pos += 1;
                push_utf8(out, v);
            }
            b'0'..=b'9' => {
                let mut v = (c - b'0') as u32;
                for _ in 0..2 {
                    if self.peek(0).is_ascii_digit() {
                        v = v * 10 + (self.peek(0) - b'0') as u32;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if v > 255 {
                    return false;
                }
                out.push(v as u8);
            }
            b'\\' | b'"' | b'\'' => out.push(c),
            // Luau takes any other escaped character for itself.
            _ => {
                out.push(c);
                return !self.lua;
            }
        }
        true
    }

    fn quoted(&mut self, q: u8) -> Tok {
        match self.quoted_part(q) {
            Some((text, _)) => Tok::Str(text),
            None => Tok::Broken(Broken::String),
        }
    }

    /// The text up to the closing quote or the start of an interpolation.
    /// Without escapes, allocate just the immutable bytes the tree keeps.
    #[inline]
    fn quoted_part(&mut self, q: u8) -> Option<(Rc<[u8]>, u8)> {
        let mut out = Vec::new();
        loop {
            let from = self.pos;
            let rest = &self.src[from..];
            self.pos += if q == b'`' {
                prefix_until(rest, |b| {
                    (b == b'`') | (b == b'{') | (b == b'\\') | (b == b'\n') | (b == b'\r') | (!self.lua & (b == 0))
                })
            } else {
                quoted_prefix(rest, q, !self.lua)
            };
            let text = &self.src[from..self.pos];
            match self.peek(0) {
                c if c == q || (q == b'`' && c == b'{') => {
                    self.pos += 1;
                    if out.is_empty() {
                        return Some((text.into(), c));
                    }
                    out.extend_from_slice(text);
                    return Some((out.into(), c));
                }
                b'\\' => {
                    out.extend_from_slice(text);
                    self.pos += 1;
                    self.bad |= !self.escape(&mut out);
                }
                _ => return None,
            }
        }
    }

    fn interp_part(&mut self, first: bool) -> Tok {
        let Some((text, end)) = self.quoted_part(b'`') else {
            return Tok::Broken(if first { Broken::String } else { Broken::InterpTail });
        };
        if end == b'`' {
            return if first { Tok::InterpSimple(text) } else { Tok::InterpEnd(text) };
        }
        if self.peek(0) == b'{' {
            self.pos += 1;
            return Tok::Broken(Broken::DoubleBrace);
        }
        self.interp.push(0);
        if first { Tok::InterpBegin(text) } else { Tok::InterpMid(text) }
    }
}

pub fn push_utf8(out: &mut Vec<u8>, v: u32) {
    // Luau encodes surrogate halves as plain 3-byte sequences, like Lua 5.3.
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x800 {
        out.push(0xC0 | (v >> 6) as u8);
        out.push(0x80 | (v & 0x3F) as u8);
    } else if v < 0x10000 {
        out.push(0xE0 | (v >> 12) as u8);
        out.push(0x80 | ((v >> 6) & 0x3F) as u8);
        out.push(0x80 | (v & 0x3F) as u8);
    } else {
        out.push(0xF0 | (v >> 18) as u8);
        out.push(0x80 | ((v >> 12) & 0x3F) as u8);
        out.push(0x80 | ((v >> 6) & 0x3F) as u8);
        out.push(0x80 | (v & 0x3F) as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_spans_use_raw_literal_delimiters() {
        let src = b"--[==[discard\n]=]more]==]\n[=[\r\none\r\ntwo ]==]three]=] @tag 'a\\nb' `left{x}mid{y}right`";
        let t = tokenize(src, false);
        assert_eq!((t[0].line, t[0].col), (3, 1));
        assert_eq!(t[0].tok, Tok::Str(Rc::from(&b"one\ntwo ]==]three"[..])));
        assert_eq!(t[0].describe(src), "\"\r\none\r\ntwo ]==]three\"");
        assert_eq!(t[1].describe(src), "'tag'");
        assert_eq!(t[2].describe(src), "\"a\\nb\"");
        assert_eq!(t[3].describe(src), "`left{");
        assert_eq!(t[5].describe(src), "}mid{");
        assert_eq!(t[7].describe(src), "}right`");
        assert_eq!(t[7].line, 5);
    }

    #[test]
    fn long_and_interpolated_runs_keep_byte_grammar() {
        let src = b"[=[a\0b]=] `left\\n{word}right\xff`";
        let luau = tokenize(src, false);
        assert_eq!(luau[0].tok, Tok::Broken(Broken::String));
        assert_eq!(luau[0].end, 4);
        let lua = tokenize(src, true);
        assert_eq!(lua[0].tok, Tok::Str(Rc::from(&b"a\0b"[..])));
        assert_eq!(lua[1].tok, Tok::InterpBegin(Rc::from(&b"left\n"[..])));
        assert_eq!(lua[2].tok, Tok::Name("word".into()));
        assert_eq!(lua[3].tok, Tok::InterpEnd(Rc::from(&b"right\xff"[..])));
        assert_eq!(tokenize(b"`a{{b`", false)[0].tok, Tok::Broken(Broken::DoubleBrace));
        assert_eq!(tokenize(b"--[=[unfinished", false)[0].tok, Tok::Broken(Broken::Comment));
    }

    #[test]
    fn comments_stop_at_line_end_or_luau_nul() {
        let src = b"-- comment\0more\r\nname -- text\rnext";
        let luau = tokenize(src, false);
        assert_eq!((luau.len(), luau[0].at), (1, 10));
        let lua = tokenize(src, true);
        assert_eq!(lua[0].tok, Tok::Name("name".into()));
        assert_eq!((lua[0].line, lua[0].col), (2, 1));
        assert_eq!(lua[1].tok, Tok::Name("next".into()));
        assert_eq!((lua[1].line, lua[1].col), (2, 14));
    }

    #[test]
    fn quoted_runs_preserve_bytes_and_source_termination() {
        let source = b"'a\0b'";
        let luau = tokenize(source, false);
        assert_eq!(luau[0].tok, Tok::Broken(Broken::String));
        assert_eq!(luau[0].end, 2);
        let lua = tokenize(source, true);
        assert_eq!(lua[0].tok, Tok::Str(Rc::from(&b"a\0b"[..])));
        let src = b"'\\z    tail' '\xff\\n\\'xyz' '\\0x'";
        let tokens = tokenize(src, false);
        assert_eq!(tokens[0].tok, Tok::Str(Rc::from(&b"tail"[..])));
        assert_eq!(tokens[1].tok, Tok::Str(Rc::from(&b"\xff\n'xyz"[..])));
        assert_eq!(tokens[2].tok, Tok::Str(Rc::from(&b"\0x"[..])));
        assert_eq!(tokens[0].text_range(src), (1, 11));
    }

    #[test]
    fn plain_decimal_integers_keep_the_two_numeral_grammars() {
        for lua in [false, true] {
            let src = b"42+0007 0x10 1e-2 6_7";
            let t = tokenize(src, lua);
            assert_eq!(t[0].tok, Tok::Num(42.0));
            assert_eq!(t[0].text_range(src), (0, 2));
            assert_eq!(t[2].tok, Tok::Num(7.0));
            assert_eq!(t[3].tok, Tok::Num(16.0));
            assert_eq!(t[4].tok, Tok::Num(0.01));
            assert_eq!(t[5].tok, Tok::Num(if lua { 6.0 } else { 67.0 }));
            if lua {
                assert_eq!(t[6].tok, Tok::Name("_7".into()));
            }
        }
        assert_eq!(tokenize(b"42bad", false)[0].tok, Tok::BadNum);
    }

    #[test]
    fn byte_strings_and_comments_do_not_require_valid_utf8() {
        for lua in [false, true] {
            for n in [15, 16, 31, 32, 63, 64, 4096] {
                let mut src = b"#!".to_vec();
                src.extend(std::iter::repeat_n(b' ', n));
                src.extend_from_slice(b"\nlocal x = '\xff' -- \xfe\nreturn x");
                let tokens = tokenize(skip_shebang(&src), lua);
                assert_eq!(tokens[0].tok, Tok::Local);
                assert_eq!(tokens[1].tok, Tok::Name("x".into()));
                assert_eq!(tokens[4].tok, Tok::Return);
                assert_eq!(tokens[5].tok, tokens[1].tok);
                assert_eq!(tokens[5].line, 3);
            }
        }
    }

    #[test]
    fn cached_words_keep_keyword_spelling_and_contextual_names() {
        let words = "and break do else elseif end false for function if in local nil not or repeat return then true until while";
        let names = ["do_", "continue", "goto", "And", "type", "local0", "and"];
        let source = format!("{words} {}\n", names.join(" ")).repeat(32);
        for lua in [false, true] {
            let tokens = tokenize(source.as_bytes(), lua);
            let mut it = tokens.iter();
            for _ in 0..32 {
                for word in words.split_ascii_whitespace() {
                    let token = it.next().unwrap();
                    assert_eq!(token.tok.text(), word);
                    assert_eq!(token.describe(source.as_bytes()), format!("'{word}'"));
                }
                for name in names {
                    let tok = &it.next().unwrap().tok;
                    if name == "and" {
                        assert_eq!(tok, &Tok::And);
                    } else {
                        assert_eq!(tok, &Tok::Name(name.into()));
                    }
                }
            }
            assert_eq!(it.next().unwrap().tok, Tok::Eof);
            assert!(it.next().is_none());
        }
    }

    #[test]
    fn identifiers_and_attributes_stop_at_non_name_bytes() {
        let tokens = tokenize(b"@attribute_0123456789 @1 name_0123456789$\xff", false);
        assert_eq!(tokens[0].tok, Tok::Attr("attribute_0123456789".into()));
        assert_eq!(tokens[1].tok, Tok::Attr("".into()));
        assert_eq!(tokens[2].tok, Tok::Num(1.0));
        assert_eq!(tokens[3].tok, Tok::Name("name_0123456789".into()));
        assert_eq!(tokens[4].tok, Tok::Char(b'$'));
        assert_eq!(tokens[5].tok, Tok::Broken(Broken::Unicode(None)));
    }
}
