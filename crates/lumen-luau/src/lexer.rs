//! Luau tokens: Lua 5.1's lexical grammar plus `//`, compound assignment, `::`, `->`, `?`, `|`,
//! `&`, `@` attributes, `0b` literals, `_` digit separators, `\u{..}` escapes and interpolated
//! strings (`` `a {b} c` ``).

use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(Rc<str>),
    Num(f64),
    Str(Rc<[u8]>),
    /// `` `text{ `` (the text before the first expression of an interpolated string).
    InterpBegin(Rc<[u8]>),
    /// `` }text{ ``
    InterpMid(Rc<[u8]>),
    /// `` }text` ``
    InterpEnd(Rc<[u8]>),
    /// An interpolated string with no expressions.
    InterpSimple(Rc<[u8]>),
    /// `@name`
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

impl Tok {
    /// How the token reads in a syntax error (`'end'`, `<eof>`, `identifier`).
    pub fn describe(&self) -> String {
        match self {
            Tok::Name(n) => format!("'{n}'"),
            Tok::Num(_) => "number".into(),
            Tok::Str(_) | Tok::InterpSimple(_) => "string".into(),
            Tok::InterpBegin(_) | Tok::InterpMid(_) | Tok::InterpEnd(_) => "interpolated string".into(),
            Tok::Attr(a) => format!("'@{a}'"),
            Tok::Eof => "<eof>".into(),
            t => format!("'{}'", t.text()),
        }
    }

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
}

#[derive(Debug, Clone)]
pub struct LexError {
    pub line: u32,
    pub msg: String,
}

pub struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    /// One entry per open interpolated string: the `{}` depth inside its current expression.
    interp: Vec<u32>,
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

pub fn tokenize(src: &[u8]) -> Result<Vec<Token>, LexError> {
    let mut lx = Lexer { src, pos: 0, line: 1, interp: Vec::new() };
    // A shebang line is skipped, as `luau` does.
    if src.starts_with(b"#!") {
        while lx.pos < src.len() && src[lx.pos] != b'\n' {
            lx.pos += 1;
        }
    }
    let mut out = Vec::new();
    loop {
        let t = lx.next()?;
        let eof = t.tok == Tok::Eof;
        out.push(t);
        if eof {
            return Ok(out);
        }
    }
}

impl<'a> Lexer<'a> {
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, LexError> {
        Err(LexError { line: self.line, msg: msg.into() })
    }

    fn peek(&self, off: usize) -> u8 {
        self.src.get(self.pos + off).copied().unwrap_or(0)
    }

    fn skip_ws(&mut self) -> Result<(), LexError> {
        loop {
            let c = self.peek(0);
            match c {
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
                b'-' if self.peek(1) == b'-' => {
                    self.pos += 2;
                    if self.peek(0) == b'[' {
                        if let Some(level) = self.long_bracket_level() {
                            self.long_string(level)?;
                            continue;
                        }
                    }
                    while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    /// At `[`: the level of a long bracket `[==[` (without consuming), or `None`.
    fn long_bracket_level(&self) -> Option<usize> {
        let mut i = 1;
        while self.peek(i) == b'=' {
            i += 1;
        }
        (self.peek(i) == b'[').then_some(i - 1)
    }

    fn long_string(&mut self, level: usize) -> Result<Vec<u8>, LexError> {
        let start_line = self.line;
        self.pos += level + 2;
        // A newline right after the opening bracket is skipped.
        if self.peek(0) == b'\r' {
            self.pos += 1;
            if self.peek(0) == b'\n' {
                self.pos += 1;
            }
            self.line += 1;
        } else if self.peek(0) == b'\n' {
            self.pos += 1;
            if self.peek(0) == b'\r' {
                self.pos += 1;
            }
            self.line += 1;
        }
        let mut out = Vec::new();
        loop {
            if self.pos >= self.src.len() {
                self.line = start_line;
                return self.err("Unfinished long string");
            }
            let c = self.src[self.pos];
            if c == b']' {
                let mut i = 1;
                while self.peek(i) == b'=' {
                    i += 1;
                }
                if i - 1 == level && self.peek(i) == b']' {
                    self.pos += i + 1;
                    return Ok(out);
                }
            }
            if c == b'\n' {
                self.line += 1;
            }
            out.push(c);
            self.pos += 1;
        }
    }

    fn next(&mut self) -> Result<Token, LexError> {
        self.skip_ws()?;
        let line = self.line;
        let t = self.scan()?;
        Ok(Token { tok: t, line })
    }

    fn scan(&mut self) -> Result<Tok, LexError> {
        let c = self.peek(0);
        if self.pos >= self.src.len() {
            return Ok(Tok::Eof);
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = self.pos;
            while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
                self.pos += 1;
            }
            let word = std::str::from_utf8(&self.src[s..self.pos]).unwrap_or("");
            return Ok(keyword(word).unwrap_or_else(|| Tok::Name(word.into())));
        }
        if c.is_ascii_digit() || (c == b'.' && self.peek(1).is_ascii_digit()) {
            return self.number();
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
        Ok(match c {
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
            b'~' => {
                if self.peek(0) == b'=' {
                    self.pos += 1;
                    Tok::Ne
                } else {
                    return self.err("Unexpected character '~'");
                }
            }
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
                    return Ok(Tok::Str(self.long_string(level)?.into()));
                }
                self.pos += 1;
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
                    while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
                        self.pos += 1;
                    }
                    if s == self.pos {
                        return self.err("Attribute name is missing");
                    }
                    Tok::Attr(std::str::from_utf8(&self.src[s..self.pos]).unwrap_or("").into())
                }
            }
            b'"' | b'\'' => Tok::Str(self.quoted(c)?.into()),
            b'`' => return self.interp_part(true),
            _ => {
                if c >= 0x80 {
                    return self.err("Unexpected Unicode character: U+");
                }
                return self.err(format!("Unexpected character '{}'", c as char));
            }
        })
    }

    fn number(&mut self) -> Result<Tok, LexError> {
        let s = self.pos;
        let c1 = self.peek(1) | 0x20;
        if self.peek(0) == b'0' && (c1 == b'x' || c1 == b'b') {
            let radix = if c1 == b'x' { 16 } else { 2 };
            self.pos += 2;
            let ds = self.pos;
            while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' || self.peek(0) == b'.' {
                self.pos += 1;
            }
            // The sign of a hexadecimal float's exponent.
            if radix == 16 && self.pos > ds && self.src[self.pos - 1] | 0x20 == b'p' && matches!(self.peek(0), b'+' | b'-') {
                self.pos += 1;
                while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
                    self.pos += 1;
                }
            }
            let text: String = self.src[ds..self.pos].iter().filter(|&&b| b != b'_').map(|&b| b as char).collect();
            if radix == 16 && text.contains(['.', 'p', 'P']) {
                if let Some(v) = crate::number::str_to_number(format!("0x{text}").as_bytes()) {
                    return Ok(Tok::Num(v));
                }
            }
            return match u64::from_str_radix(&text, radix) {
                Ok(v) if !text.is_empty() => Ok(Tok::Num(v as f64)),
                _ => {
                    let raw = String::from_utf8_lossy(&self.src[s..self.pos]).into_owned();
                    self.err(format!("Malformed number '{raw}'"))
                }
            };
        }
        while self.peek(0).is_ascii_digit() || self.peek(0) == b'_' || self.peek(0) == b'.' {
            self.pos += 1;
        }
        if self.peek(0) | 0x20 == b'e' {
            self.pos += 1;
            if self.peek(0) == b'+' || self.peek(0) == b'-' {
                self.pos += 1;
            }
        }
        while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
            self.pos += 1;
        }
        let text: String = self.src[s..self.pos].iter().filter(|&&b| b != b'_').map(|&b| b as char).collect();
        match text.parse::<f64>() {
            Ok(v) if !text.ends_with('.') || text.len() > 1 => Ok(Tok::Num(v)),
            _ => match text.strip_suffix('.').and_then(|t| t.parse::<f64>().ok()) {
                Some(v) => Ok(Tok::Num(v)),
                None => {
                    let raw = String::from_utf8_lossy(&self.src[s..self.pos]).into_owned();
                    self.err(format!("Malformed number '{raw}'"))
                }
            },
        }
    }

    /// An escape sequence after `\`, appended to `out`.
    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), LexError> {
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
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'\'' => out.push(b'\''),
            b'`' => out.push(b'`'),
            b'{' => out.push(b'{'),
            b'\n' => {
                self.line += 1;
                out.push(b'\n');
            }
            b'\r' => {
                self.line += 1;
                out.push(b'\n');
                if self.peek(0) == b'\n' {
                    self.pos += 1;
                }
            }
            b'z' => loop {
                match self.peek(0) {
                    b'\n' => {
                        self.line += 1;
                        self.pos += 1;
                    }
                    b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
                    _ => break,
                }
            },
            b'x' => {
                let h = |b: u8| (b as char).to_digit(16);
                match (h(self.peek(0)), h(self.peek(1))) {
                    (Some(a), Some(b)) => {
                        out.push((a * 16 + b) as u8);
                        self.pos += 2;
                    }
                    _ => return self.err("Invalid hexadecimal escape sequence"),
                }
            }
            b'u' => {
                if self.peek(0) != b'{' {
                    return self.err("Invalid Unicode escape sequence");
                }
                self.pos += 1;
                let mut v: u32 = 0;
                let mut n = 0;
                while let Some(d) = (self.peek(0) as char).to_digit(16) {
                    v = v.saturating_mul(16).saturating_add(d);
                    self.pos += 1;
                    n += 1;
                }
                if n == 0 || self.peek(0) != b'}' || v > 0x10FFFF {
                    return self.err("Invalid Unicode escape sequence");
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
                    return self.err("Invalid escape sequence");
                }
                out.push(v as u8);
            }
            // Any other escaped character stands for itself (Luau's lexer).
            _ => out.push(c),
        }
        Ok(())
    }

    fn quoted(&mut self, q: u8) -> Result<Vec<u8>, LexError> {
        let mut out = Vec::new();
        loop {
            let c = self.peek(0);
            if self.pos >= self.src.len() || c == b'\n' || c == b'\r' {
                return self.err("Malformed string; did you forget to finish it?");
            }
            self.pos += 1;
            if c == q {
                return Ok(out);
            }
            if c == b'\\' {
                self.escape(&mut out)?;
            } else {
                out.push(c);
            }
        }
    }

    /// The text of an interpolated string up to its next `{` or closing `` ` ``; `first`: just
    /// after the opening backquote.
    fn interp_part(&mut self, first: bool) -> Result<Tok, LexError> {
        let mut out = Vec::new();
        loop {
            let c = self.peek(0);
            if self.pos >= self.src.len() || c == b'\n' || c == b'\r' {
                return self.err("Malformed interpolated string; did you forget to add a '`'?");
            }
            self.pos += 1;
            match c {
                b'`' => {
                    return Ok(if first { Tok::InterpSimple(out.into()) } else { Tok::InterpEnd(out.into()) });
                }
                b'{' => {
                    if self.peek(0) == b'{' {
                        return self.err("Double braces are not permitted within interpolated strings; did you mean '\\{'?");
                    }
                    self.interp.push(0);
                    return Ok(if first { Tok::InterpBegin(out.into()) } else { Tok::InterpMid(out.into()) });
                }
                b'\\' => self.escape(&mut out)?,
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
