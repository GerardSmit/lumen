//! Luau tokens: Lua 5.1's lexical grammar plus `//`, compound assignment, `::`, `->`, `?`, `|`,
//! `&`, `@` attributes, `0b` literals, `_` digit separators, `\u{..}` escapes and interpolated
//! strings (`` `a {b} c` ``).
//!
//! A lexical error is a token, so that the parser reports the errors in the order of the source.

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
            Tok::And => "and",
            Tok::Break => "break",
            Tok::Do => "do",
            Tok::Else => "else",
            Tok::Elseif => "elseif",
            Tok::End => "end",
            Tok::False => "false",
            Tok::For => "for",
            Tok::Function => "function",
            Tok::If => "if",
            Tok::In => "in",
            Tok::Local => "local",
            Tok::Nil => "nil",
            Tok::Not => "not",
            Tok::Or => "or",
            Tok::Repeat => "repeat",
            Tok::Return => "return",
            Tok::Then => "then",
            Tok::True => "true",
            Tok::Until => "until",
            Tok::While => "while",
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
            _ => "?",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    /// The byte in its line it starts at, from 1.
    pub col: u32,
    /// Where it starts and ends in the source.
    pub at: usize,
    pub end: usize,
    /// The part of the source that an error message shows.
    text: (usize, usize),
    /// A string with an escape sequence that means nothing.
    pub bad: bool,
}

impl Token {
    /// How the token reads in a syntax error (`'end'`, `<eof>`, `"abc"`).
    pub fn describe(&self, src: &[u8]) -> String {
        let text = String::from_utf8_lossy(&src[self.text.0..self.text.1]);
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
    pos: usize,
    line: u32,
    line_start: usize,
    /// One entry per open interpolated string: the `{}` depth inside its current expression.
    interp: Vec<u32>,
    /// Read what Lua 5.2 reads differently from Luau.
    lua: bool,
    text: (usize, usize),
    bad: bool,
}

fn keyword(s: &str) -> Option<Tok> {
    Some(match s {
        "and" => Tok::And,
        "break" => Tok::Break,
        "do" => Tok::Do,
        "else" => Tok::Else,
        "elseif" => Tok::Elseif,
        "end" => Tok::End,
        "false" => Tok::False,
        "for" => Tok::For,
        "function" => Tok::Function,
        "if" => Tok::If,
        "in" => Tok::In,
        "local" => Tok::Local,
        "nil" => Tok::Nil,
        "not" => Tok::Not,
        "or" => Tok::Or,
        "repeat" => Tok::Repeat,
        "return" => Tok::Return,
        "then" => Tok::Then,
        "true" => Tok::True,
        "until" => Tok::Until,
        "while" => Tok::While,
        _ => return None,
    })
}

/// `src` without the line that names the program to run it with. Only what runs files skips it.
pub fn skip_shebang(src: &[u8]) -> &[u8] {
    if !src.starts_with(b"#!") {
        return src;
    }
    &src[src.iter().position(|&c| c == b'\n').unwrap_or(src.len())..]
}

/// The tokens of `src`, ending with [`Tok::Eof`]. `lua`: see [`Lexer::lua`].
pub fn tokenize(src: &[u8], lua: bool) -> Vec<Token> {
    let mut lx = Lexer { src, pos: 0, line: 1, line_start: 0, interp: Vec::new(), lua, text: (0, 0), bad: false };
    let mut out = Vec::new();
    loop {
        let t = lx.next();
        match t.tok {
            Tok::Eof => {
                out.push(t);
                return out;
            }
            Tok::Broken(_) => {
                let eof = Token { tok: Tok::Eof, at: t.end, text: (t.end, t.end), bad: false, ..t.clone() };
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
                                return Some(Token { tok, line, col, at, end: self.pos, text: (at, at), bad: false });
                            }
                            continue;
                        }
                    }
                    while !self.at_end() && !matches!(self.src[self.pos], b'\n' | b'\r') {
                        self.pos += 1;
                    }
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
    fn long_string(&mut self, level: usize) -> Option<Vec<u8>> {
        self.pos += level + 2;
        let text = self.pos;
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
        let mut out = Vec::new();
        loop {
            if self.at_end() {
                return None;
            }
            let c = self.src[self.pos];
            if c == b']' {
                let mut i = 1;
                while self.peek(i) == b'=' {
                    i += 1;
                }
                if i - 1 == level && self.peek(i) == b']' {
                    self.text = (text, self.pos);
                    self.pos += i + 1;
                    return Some(out);
                }
            }
            if c == b'\n' {
                self.newline();
            }
            if !(c == b'\r' && self.peek(1) == b'\n') {
                out.push(c);
            }
            self.pos += 1;
        }
    }

    fn next(&mut self) -> Token {
        if let Some(broken) = self.skip_ws() {
            return broken;
        }
        let (at, line, col) = (self.pos, self.line, self.column());
        self.text = (at, at);
        self.bad = false;
        let tok = self.scan();
        let text = match tok {
            Tok::Num(_) | Tok::BadNum => (at, self.pos),
            _ => self.text,
        };
        Token { tok, line, col, at, end: self.pos, text, bad: self.bad }
    }

    fn scan(&mut self) -> Tok {
        if self.at_end() {
            return Tok::Eof;
        }
        let c = self.peek(0);
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = self.pos;
            while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
                self.pos += 1;
            }
            let word = std::str::from_utf8(&self.src[s..self.pos]).unwrap_or("");
            return keyword(word).unwrap_or_else(|| Tok::Name(word.into()));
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
                    return match self.long_string(level) {
                        Some(text) => Tok::Str(text.into()),
                        None => Tok::Broken(Broken::String),
                    };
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
                        while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
                            self.pos += 1;
                        }
                    }
                    self.text = (s, self.pos);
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
        let text: String = self.src[s..self.pos].iter().filter(|&&b| b != b'_').map(|&b| b as char).collect();
        match self.number_value(&text) {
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
        let start = self.pos;
        let mut out = Vec::new();
        loop {
            let c = self.peek(0);
            if self.at_end() || c == b'\n' || c == b'\r' {
                return Tok::Broken(Broken::String);
            }
            self.pos += 1;
            if c == q {
                self.text = (start, self.pos - 1);
                return Tok::Str(out.into());
            }
            if c == b'\\' {
                self.bad |= !self.escape(&mut out);
            } else {
                out.push(c);
            }
        }
    }

    /// The text of an interpolated string up to its next `{` or closing `` ` ``; `first`: just
    /// after the opening backquote.
    fn interp_part(&mut self, first: bool) -> Tok {
        let start = self.pos;
        let mut out = Vec::new();
        loop {
            let c = self.peek(0);
            if self.at_end() || c == b'\n' || c == b'\r' {
                return Tok::Broken(if first { Broken::String } else { Broken::InterpTail });
            }
            self.pos += 1;
            match c {
                b'`' => {
                    self.text = (start, self.pos - 1);
                    return if first { Tok::InterpSimple(out.into()) } else { Tok::InterpEnd(out.into()) };
                }
                b'{' => {
                    if self.peek(0) == b'{' {
                        self.pos += 1;
                        return Tok::Broken(Broken::DoubleBrace);
                    }
                    self.text = (start, self.pos - 1);
                    self.interp.push(0);
                    return if first { Tok::InterpBegin(out.into()) } else { Tok::InterpMid(out.into()) };
                }
                b'\\' => self.bad |= !self.escape(&mut out),
                _ => out.push(c),
            }
        }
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
