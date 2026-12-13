//! The GDScript tokenizer. Indentation is not turned into INDENT / DEDENT tokens: every token
//! records whether it starts a logical line and that line's indentation, and the parser decides
//! what a line break means (ignored inside brackets, a block boundary elsewhere, a lambda body
//! inside brackets). Errors become [`Tok::Error`] tokens at their position, so the parser reports
//! the first problem in source order, as Godot's tokenizer does.

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    StrName(String),
    NodePath(String),
    Annotation(String),
    Kw(Kw),
    P(P),
    /// A VCS conflict marker line (`<<<<<<<`, `=======`, `>>>>>>>`).
    VcsMarker,
    Error(String),
    Eof,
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

pub const KEYWORDS: &[(&str, Kw)] = &[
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
];

impl Kw {
    pub fn name(self) -> &'static str {
        KEYWORDS.iter().find(|(_, k)| *k == self).map_or("?", |(n, _)| n)
    }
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

impl Tok {
    /// How Godot names a token in "found X instead" messages.
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(_) => "Identifier".into(),
            Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::StrName(_) | Tok::NodePath(_) => "Literal".into(),
            Tok::Annotation(_) => "Annotation".into(),
            Tok::Kw(k) => k.name().into(),
            Tok::P(p) => p.text().into(),
            Tok::VcsMarker => "VCS conflict marker".into(),
            Tok::Error(_) => "Error".into(),
            Tok::Eof => "End of file".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    pub col: u32,
    /// The first token of a logical line (not after a `\` continuation).
    pub line_start: bool,
    /// The indentation width of the line the token is on.
    pub indent: u32,
}

pub fn tokenize(src: &str) -> Vec<Token> {
    let mut lx = Lexer {
        s: src.as_bytes(),
        src,
        i: 0,
        line: 1,
        line_begin: 0,
        out: Vec::new(),
        indent_char: None,
        cur_indent: 0,
        at_line_start: true,
        continued: false,
        depth: 0,
        parens: Vec::new(),
    };
    lx.run();
    let line = lx.line;
    lx.out.push(Token { tok: Tok::Eof, line, col: 1, line_start: true, indent: 0 });
    lx.out
}

struct Lexer<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
    line: u32,
    line_begin: usize,
    out: Vec<Token>,
    indent_char: Option<u8>,
    cur_indent: u32,
    at_line_start: bool,
    continued: bool,
    depth: i32,
    parens: Vec<u8>,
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

impl Lexer<'_> {
    fn peek(&self, k: usize) -> u8 {
        self.s.get(self.i + k).copied().unwrap_or(0)
    }

    fn col(&self, at: usize) -> u32 {
        (self.src[self.line_begin..at].chars().count() + 1) as u32
    }

    fn push(&mut self, tok: Tok, start: usize, line: u32) {
        let line_start = self.at_line_start && !self.continued;
        let col = if line == self.line { self.col(start) } else { 1 };
        self.out.push(Token { tok, line, col, line_start, indent: self.cur_indent });
        self.at_line_start = false;
        self.continued = false;
    }

    fn newline(&mut self) {
        self.line += 1;
        self.line_begin = self.i;
    }

    /// Reads the indentation of the line starting at `self.i`; skips blank and comment-only lines.
    fn indentation(&mut self) {
        loop {
            let begin = self.i;
            let mut width = 0u32;
            let mut chars: Vec<u8> = Vec::new();
            while matches!(self.peek(0), b' ' | b'\t') {
                chars.push(self.peek(0));
                width += 1;
                self.i += 1;
            }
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
                    while !matches!(self.peek(0), b'\n' | 0) {
                        self.i += 1;
                    }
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
                for &c in &chars {
                    match self.indent_char {
                        None => self.indent_char = Some(c),
                        Some(ic) if ic != c => {
                            let msg = if c == b'\t' {
                                "Used tab character for indentation instead of space as used before in the file."
                            } else {
                                "Used space character for indentation instead of tab as used before in the file."
                            };
                            let line = self.line;
                            self.out.push(Token {
                                tok: Tok::Error(msg.into()),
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
            let _ = begin;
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
                    while !matches!(self.peek(0), b'\n' | 0) {
                        self.i += 1;
                    }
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
                        self.push(Tok::Error("Expected new line after \"\\\".".into()), st, l);
                    }
                }
                b'"' | b'\'' => self.string(None),
                b'0'..=b'9' => self.number(),
                b'.' if self.peek(1).is_ascii_digit() => self.number(),
                b'@' => {
                    let (l, st) = (self.line, self.i);
                    self.i += 1;
                    let name = self.ident_text();
                    self.push(Tok::Annotation(name), st, l);
                }
                _ if c >= 0x80 || c.is_ascii_alphabetic() || c == b'_' => self.ident(),
                _ => self.punct(),
            }
        }
    }

    fn ident_text(&mut self) -> String {
        let start = self.i;
        let mut first = true;
        for ch in self.src[self.i..].chars() {
            if (first && is_ident_start(ch)) || (!first && is_ident_char(ch)) {
                self.i += ch.len_utf8();
                first = false;
            } else {
                break;
            }
        }
        self.src[start..self.i].to_string()
    }

    fn ident(&mut self) {
        let (l, st) = (self.line, self.i);
        // String prefixes: r"raw", &"name" handled in punct, ^"path" in punct.
        if self.peek(0) == b'r' && matches!(self.peek(1), b'"' | b'\'') {
            self.i += 1;
            self.string_at(st, None, true);
            return;
        }
        let name = self.ident_text();
        if name.is_empty() {
            let ch = self.src[self.i..].chars().next().unwrap_or('\0');
            self.i += ch.len_utf8().max(1);
            self.push(Tok::Error(format!("Invalid character \"{ch}\".")), st, l);
            return;
        }
        if let Some(&(_, kw)) = KEYWORDS.iter().find(|(n, _)| *n == name) {
            self.push(Tok::Kw(kw), st, l);
            return;
        }
        if !name.is_ascii() {
            let mapped: String = name.chars().map(|c| confusable(c).unwrap_or(c)).collect();
            if mapped != name {
                if let Some((kw, _)) = KEYWORDS.iter().find(|(n, _)| *n == mapped) {
                    self.push(
                        Tok::Error(format!(
                            "Identifier \"{name}\" is visually similar to the GDScript keyword \"{kw}\" and thus not allowed."
                        )),
                        st,
                        l,
                    );
                    return;
                }
            }
        }
        self.push(Tok::Ident(name), st, l);
    }

    fn number(&mut self) {
        let (l, st) = (self.line, self.i);
        let s = self.s;
        let mut text = String::new();
        let mut err: Option<&str> = None;
        let digits = |lx: &mut Self, text: &mut String, ok: &dyn Fn(u8) -> bool, err: &mut Option<&str>| {
            let mut prev_us = false;
            while lx.i < s.len() && (ok(s[lx.i]) || s[lx.i] == b'_') {
                if s[lx.i] == b'_' {
                    if prev_us && err.is_none() {
                        *err = Some("Multiple underscores cannot be adjacent in a numeric literal.");
                    }
                    prev_us = true;
                } else {
                    prev_us = false;
                    text.push(s[lx.i] as char);
                }
                lx.i += 1;
            }
        };
        if self.peek(0) == b'0' && matches!(self.peek(1), b'x' | b'X') {
            self.i += 2;
            digits(self, &mut text, &|c: u8| c.is_ascii_hexdigit(), &mut err);
            let v = u64::from_str_radix(&text, 16).map(|v| v as i64);
            let tok = match (err, v) {
                (Some(e), _) => Tok::Error(e.into()),
                (_, Ok(v)) => Tok::Int(v),
                _ => Tok::Error("Invalid hexadecimal digit in numeric literal.".into()),
            };
            self.push(tok, st, l);
            return;
        }
        if self.peek(0) == b'0' && matches!(self.peek(1), b'b' | b'B') {
            self.i += 2;
            digits(self, &mut text, &|c: u8| c == b'0' || c == b'1', &mut err);
            let v = u64::from_str_radix(&text, 2).map(|v| v as i64);
            let tok = match (err, v) {
                (Some(e), _) => Tok::Error(e.into()),
                (_, Ok(v)) => Tok::Int(v),
                _ => Tok::Error("Invalid binary digit in numeric literal.".into()),
            };
            self.push(tok, st, l);
            return;
        }
        let mut float = false;
        digits(self, &mut text, &|c: u8| c.is_ascii_digit(), &mut err);
        if self.peek(0) == b'.' && self.peek(1) != b'.' && !(self.peek(1).is_ascii_alphabetic() && !matches!(self.peek(1), b'e' | b'E')) {
            float = true;
            self.i += 1;
            text.push('.');
            if self.peek(0) == b'_' {
                err.get_or_insert("Unexpected underscore after decimal point.");
            }
            digits(self, &mut text, &|c: u8| c.is_ascii_digit(), &mut err);
        }
        if matches!(self.peek(0), b'e' | b'E')
            && (self.peek(1).is_ascii_digit() || (matches!(self.peek(1), b'+' | b'-') && self.peek(2).is_ascii_digit()))
        {
            float = true;
            text.push('e');
            self.i += 1;
            if matches!(self.peek(0), b'+' | b'-') {
                text.push(self.peek(0) as char);
                self.i += 1;
            }
            digits(self, &mut text, &|c: u8| c.is_ascii_digit(), &mut err);
        }
        if let Some(e) = err {
            self.push(Tok::Error(e.into()), st, l);
            return;
        }
        let tok = if float {
            let t = if text.starts_with('.') { format!("0{text}") } else { text.clone() };
            let t = if t.ends_with('.') { format!("{t}0") } else { t };
            Tok::Float(t.replace(".e", ".0e").parse().unwrap_or(0.0))
        } else {
            match text.parse::<i64>() {
                Ok(v) => Tok::Int(v),
                Err(_) => Tok::Float(text.parse().unwrap_or(f64::INFINITY)),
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
        let mut out = String::new();
        let mut err: Option<String> = None;
        loop {
            if self.i >= self.s.len() {
                self.push(Tok::Error("Unterminated string.".into()), st, l);
                return;
            }
            let c = self.peek(0);
            if c == q && (!triple || (self.peek(1) == q && self.peek(2) == q)) {
                self.i += if triple { 3 } else { 1 };
                break;
            }
            if c == b'\n' {
                if !triple && !raw {
                    self.push(Tok::Error("Unterminated string.".into()), st, l);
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
                let e = self.peek(0);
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
                        err.get_or_insert_with(|| "Invalid escape in string.".into());
                    }
                }
                continue;
            }
            let ch = self.src[self.i..].chars().next().unwrap_or('\0');
            out.push(ch);
            self.i += ch.len_utf8().max(1);
        }
        if let Some(e) = err {
            self.push(Tok::Error(e), st, l);
            return;
        }
        let tok = match kind {
            Some(b'&') => Tok::StrName(out),
            Some(b'^') => Tok::NodePath(out),
            _ => Tok::Str(out),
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
            while !matches!(self.peek(0), b'\n' | 0) {
                self.i += 1;
            }
            self.push(Tok::VcsMarker, st, l);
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
                self.push(Tok::Error(format!("Invalid character \"{ch}\".")), st, l);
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
                    self.push(Tok::Error(msg), st, l);
                    return;
                }
            }
            _ => {}
        }
        self.push(Tok::P(p), st, l);
    }
}
