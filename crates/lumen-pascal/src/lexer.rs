//! The lexer. Pascal Script is case-insensitive; names keep their spelling.

use std::collections::HashSet;
use std::rc::Rc;

use crate::ast::Pos;
use crate::error::CompileError;
use crate::source::{Directive, Files, Preprocessor};

macro_rules! keywords {
    ($($variant:ident => $word:literal),* $(,)?) => {
        /// A reserved word.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Kw {
            $($variant),*
        }

        impl Kw {
            /// The keyword for a lower-case word.
            pub fn from_word(word: &str) -> Option<Kw> {
                match word {
                    $($word => Some(Kw::$variant),)*
                    _ => None,
                }
            }

            /// The lower-case spelling.
            pub fn name(self) -> &'static str {
                match self {
                    $(Kw::$variant => $word),*
                }
            }
        }
    };
}

keywords! {
    And => "and",
    Array => "array",
    As => "as",
    Begin => "begin",
    Case => "case",
    Const => "const",
    Div => "div",
    Do => "do",
    Downto => "downto",
    Else => "else",
    End => "end",
    Except => "except",
    Exit => "exit",
    External => "external",
    Finalization => "finalization",
    Finally => "finally",
    For => "for",
    Forward => "forward",
    Function => "function",
    Goto => "goto",
    If => "if",
    Implementation => "implementation",
    In => "in",
    Initialization => "initialization",
    Interface => "interface",
    Is => "is",
    Label => "label",
    Mod => "mod",
    Nil => "nil",
    Not => "not",
    Of => "of",
    Or => "or",
    Out => "out",
    Procedure => "procedure",
    Program => "program",
    Record => "record",
    Repeat => "repeat",
    Set => "set",
    Shl => "shl",
    Shr => "shr",
    Then => "then",
    To => "to",
    Try => "try",
    Type => "type",
    Unit => "unit",
    Until => "until",
    Uses => "uses",
    Var => "var",
    While => "while",
    With => "with",
    Xor => "xor",
    Class => "class",
    Constructor => "constructor",
    Destructor => "destructor",
    Export => "export",
    Inherited => "inherited",
    Override => "override",
    Private => "private",
    Property => "property",
    Protected => "protected",
    Public => "public",
    Published => "published",
    Virtual => "virtual",
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(Rc<str>),
    Kw(Kw),
    Int(i64),
    Real(f64),
    /// A string literal as UTF-16 units; adjacent pieces and `#n` codes are already joined.
    Str(Vec<u16>),
    Plus,
    Minus,
    Star,
    Slash,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Assign,
    LParen,
    RParen,
    LBrack,
    RBrack,
    Dot,
    DotDot,
    Comma,
    Semi,
    Colon,
    Caret,
    At,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Tok,
    pub pos: Pos,
}

struct Lexer {
    chars: Vec<char>,
    i: usize,
    line: u32,
    col: u32,
    file: u16,
}

/// Splits source text without include files into tokens; the last one is always `Tok::Eof`. A
/// reserved word right after a `.` is a plain name.
pub fn tokenize(src: &str) -> Result<Vec<Token>, CompileError> {
    tokenize_file(src, 0, &mut Preprocessor { files: &mut Files::default(), include: None, defines: HashSet::new() })
}

/// [`tokenize`] for the file numbered `file`.
pub fn tokenize_file(src: &str, file: u16, pre: &mut Preprocessor<'_>) -> Result<Vec<Token>, CompileError> {
    let mut out = Vec::new();
    let pos = tokens_of(src, file, pre, &mut out)?;
    out.push(Token { kind: Tok::Eof, pos });
    Ok(out)
}

/// Appends the tokens of a file and of those it includes; returns the position of its end.
fn tokens_of(src: &str, file: u16, pre: &mut Preprocessor<'_>, out: &mut Vec<Token>) -> Result<Pos, CompileError> {
    let mut lx = Lexer { chars: src.chars().collect(), i: 0, line: 1, col: 1, file };
    // The open `IFDEF`s, and whether their `ELSE` was seen.
    let mut open: Vec<(Pos, bool)> = Vec::new();
    loop {
        if let Some((at, text)) = lx.skip_trivia()? {
            match Directive::parse(&text) {
                Directive::Define(s) => {
                    pre.defines.insert(s);
                }
                Directive::Undef(s) => {
                    pre.defines.remove(&s);
                }
                Directive::If(s, want) => {
                    if pre.defines.contains(&s) == want {
                        open.push((at, false));
                    } else if lx.skip_branch(at, true)? {
                        open.push((at, true));
                    }
                }
                Directive::Else => match open.pop() {
                    Some((start, false)) => {
                        lx.skip_branch(start, false)?;
                    }
                    _ => return Err(CompileError::new(at, "{$ELSE} without {$IFDEF}")),
                },
                Directive::EndIf => {
                    if open.pop().is_none() {
                        return Err(CompileError::new(at, "{$ENDIF} without {$IFDEF}"));
                    }
                }
                Directive::Include(name) => {
                    let (text, file) = pre.include(&name, at)?;
                    tokens_of(&text, file, pre, out)?;
                }
                Directive::Unsupported(word) => {
                    return Err(CompileError::new(at, format!("{{${word}}} is not supported")));
                }
                Directive::Other => {}
            }
            continue;
        }
        let pos = lx.pos();
        let Some(c) = lx.peek() else {
            return match open.pop() {
                Some((start, _)) => Err(CompileError::new(start, "{$ENDIF} expected")),
                None => Ok(pos),
            };
        };
        let after_dot = matches!(out.last(), Some(Token { kind: Tok::Dot, .. }));
        let kind = if c.is_alphabetic() || c == '_' {
            let word = lx.word();
            match Kw::from_word(&word.to_ascii_lowercase()) {
                Some(kw) if !after_dot => Tok::Kw(kw),
                _ => Tok::Ident(word.into()),
            }
        } else if c.is_ascii_digit() {
            lx.number(pos)?
        } else if c == '$' {
            lx.bump();
            Tok::Int(lx.hex_value(pos)? as i64)
        } else if c == '\'' || c == '#' {
            lx.string(pos)?
        } else {
            lx.symbol(pos)?
        };
        out.push(Token { kind, pos });
    }
}

impl Lexer {
    fn pos(&self) -> Pos {
        Pos { line: self.line, col: self.col, file: self.file }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.chars.get(self.i + n).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.i).copied()?;
        self.i += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Skips spaces and comments; stops after a directive (`{$..}`), giving its text.
    fn skip_trivia(&mut self) -> Result<Option<(Pos, String)>, CompileError> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('{') => {
                    if let Some(d) = self.comment(1, "}")? {
                        return Ok(Some(d));
                    }
                }
                Some('(') if self.peek_at(1) == Some('*') => {
                    if let Some(d) = self.comment(2, "*)")? {
                        return Ok(Some(d));
                    }
                }
                Some('/') if self.peek_at(1) == Some('/') => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.bump();
                    }
                }
                _ => return Ok(None),
            }
        }
    }

    /// A comment that `open` characters start and `close` ends; its text when it is a directive.
    fn comment(&mut self, open: usize, close: &str) -> Result<Option<(Pos, String)>, CompileError> {
        let start = self.pos();
        for _ in 0..open {
            self.bump();
        }
        let from = self.i;
        while !close.chars().enumerate().all(|(k, c)| self.peek_at(k) == Some(c)) {
            if self.bump().is_none() {
                return Err(CompileError::new(start, "comment not terminated"));
            }
        }
        let directive = self.chars[from..self.i].strip_prefix(&['$']).map(|text| (start, text.iter().collect()));
        for _ in close.chars() {
            self.bump();
        }
        Ok(directive)
    }

    /// Skips the branch not taken of the `IFDEF` at `start`, up to its `ENDIF` or (with
    /// `or_else`) its `ELSE`; returns whether it was the latter.
    fn skip_branch(&mut self, start: Pos, or_else: bool) -> Result<bool, CompileError> {
        let mut nested = 0;
        loop {
            if let Some((_, text)) = self.skip_trivia()? {
                match Directive::parse(&text) {
                    Directive::If(..) => nested += 1,
                    Directive::Unsupported(word) if word != "ELSEIF" => nested += 1,
                    Directive::Else if nested == 0 && or_else => return Ok(true),
                    Directive::EndIf if nested == 0 => return Ok(false),
                    Directive::EndIf => nested -= 1,
                    _ => {}
                }
                continue;
            }
            match self.bump() {
                // A string may hold what looks like a comment.
                Some('\'') => {
                    while self.peek().is_some_and(|c| c != '\n') && self.bump() != Some('\'') {}
                }
                Some(_) => {}
                None => return Err(CompileError::new(start, "{$ENDIF} expected")),
            }
        }
    }

    fn word(&mut self) -> String {
        let mut word = String::new();
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' {
                word.push(c);
                self.bump();
            } else {
                break;
            }
        }
        word
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
        }
    }

    fn number(&mut self, pos: Pos) -> Result<Tok, CompileError> {
        let start = self.i;
        self.digits();
        let mut real = false;
        if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            real = true;
            self.bump();
            self.digits();
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let skip = if matches!(self.peek_at(1), Some('+' | '-')) { 2 } else { 1 };
            if self.peek_at(skip).is_some_and(|c| c.is_ascii_digit()) {
                real = true;
                for _ in 0..skip {
                    self.bump();
                }
                self.digits();
            }
        }
        let text: String = self.chars[start..self.i].iter().collect();
        if real {
            text.parse::<f64>().map(Tok::Real).map_err(|_| CompileError::new(pos, "invalid number"))
        } else {
            text.parse::<u64>()
                .map(|v| Tok::Int(v as i64))
                .map_err(|_| CompileError::new(pos, "integer constant too large"))
        }
    }

    /// The digits after a `$`.
    fn hex_value(&mut self, pos: Pos) -> Result<u64, CompileError> {
        let mut value: u64 = 0;
        let mut any = false;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(16)) {
            value = value
                .checked_mul(16)
                .and_then(|v| v.checked_add(u64::from(d)))
                .ok_or_else(|| CompileError::new(pos, "integer constant too large"))?;
            any = true;
            self.bump();
        }
        if any {
            Ok(value)
        } else {
            Err(CompileError::new(pos, "invalid hexadecimal number"))
        }
    }

    /// The code after a `#`.
    fn char_code(&mut self, pos: Pos) -> Result<u32, CompileError> {
        let value = if self.eat('$') {
            self.hex_value(pos)?
        } else {
            let mut value: u64 = 0;
            let mut any = false;
            while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                value = value.saturating_mul(10).saturating_add(u64::from(d));
                any = true;
                self.bump();
            }
            if !any {
                return Err(CompileError::new(pos, "invalid character constant"));
            }
            value
        };
        if value > 0x10FFFF {
            return Err(CompileError::new(pos, "character constant out of range"));
        }
        Ok(value as u32)
    }

    fn string(&mut self, pos: Pos) -> Result<Tok, CompileError> {
        let mut units: Vec<u16> = Vec::new();
        let mut buf = [0u16; 2];
        loop {
            match self.peek() {
                Some('\'') => {
                    self.bump();
                    loop {
                        match self.bump() {
                            None | Some('\n') => return Err(CompileError::new(pos, "string not terminated")),
                            Some('\'') => {
                                if self.eat('\'') {
                                    units.push(u16::from(b'\''));
                                } else {
                                    break;
                                }
                            }
                            Some(c) => units.extend_from_slice(c.encode_utf16(&mut buf)),
                        }
                    }
                }
                Some('#') => {
                    let code_pos = self.pos();
                    self.bump();
                    let code = self.char_code(code_pos)?;
                    if code <= 0xFFFF {
                        units.push(code as u16);
                    } else if let Some(c) = char::from_u32(code) {
                        units.extend_from_slice(c.encode_utf16(&mut buf));
                    } else {
                        return Err(CompileError::new(code_pos, "character constant out of range"));
                    }
                }
                _ => break,
            }
        }
        Ok(Tok::Str(units))
    }

    fn symbol(&mut self, pos: Pos) -> Result<Tok, CompileError> {
        let c = self.bump().unwrap_or('\0');
        Ok(match c {
            '+' => Tok::Plus,
            '-' => Tok::Minus,
            '*' => Tok::Star,
            '/' => Tok::Slash,
            '=' => Tok::Eq,
            '<' => {
                if self.eat('>') {
                    Tok::Ne
                } else if self.eat('=') {
                    Tok::Le
                } else {
                    Tok::Lt
                }
            }
            '>' => {
                if self.eat('=') {
                    Tok::Ge
                } else {
                    Tok::Gt
                }
            }
            ':' => {
                if self.eat('=') {
                    Tok::Assign
                } else {
                    Tok::Colon
                }
            }
            '.' => {
                if self.eat('.') {
                    Tok::DotDot
                } else {
                    Tok::Dot
                }
            }
            '(' => Tok::LParen,
            ')' => Tok::RParen,
            '[' => Tok::LBrack,
            ']' => Tok::RBrack,
            ',' => Tok::Comma,
            ';' => Tok::Semi,
            '^' => Tok::Caret,
            '@' => Tok::At,
            other => return Err(CompileError::new(pos, format!("invalid character '{other}'"))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        tokenize(src).unwrap().into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn keywords_ignore_case_and_member_names() {
        let k = kinds("BeGin a.End");
        assert_eq!(k[0], Tok::Kw(Kw::Begin));
        assert_eq!(k[1], Tok::Ident("a".into()));
        assert_eq!(k[3], Tok::Ident("End".into()));
    }

    #[test]
    fn strings_join_and_combine() {
        let k = kinds("'it''s'#13#10'x' #$41 #$D83D#$DE00");
        let joined: Vec<u16> = "it's\r\nx".encode_utf16().collect();
        assert_eq!(k[0], Tok::Str(joined));
        assert_eq!(k[1], Tok::Str(vec![0x41]));
        assert_eq!(k[2], Tok::Str(vec![0xD83D, 0xDE00]));
    }

    #[test]
    fn numbers_and_ranges() {
        let k = kinds("1..5 $FF 1.5e-3 18446744073709551615");
        assert_eq!(k[..6], [Tok::Int(1), Tok::DotDot, Tok::Int(5), Tok::Int(255), Tok::Real(0.0015), Tok::Int(-1)]);
        assert!(tokenize("18446744073709551616").is_err());
    }

    #[test]
    fn comments_positions_and_errors() {
        let toks = tokenize("{$mode x}\n(* b *) // c\n x").unwrap();
        assert_eq!(toks[0].pos, Pos { line: 3, col: 2, file: 0 });
        assert!(tokenize("{ x").is_err());
        assert!(tokenize("'abc").is_err());
    }

    #[test]
    fn conditions_choose_the_tokens() {
        let k = |s: &str| kinds(s).iter().filter_map(|t| if let Tok::Int(n) = t { Some(*n) } else { None }).collect::<Vec<_>>();
        assert_eq!(k("{$DEFINE a} {$IFDEF A} 1 {$ELSE} 2 {$ENDIF} 3"), [1, 3]);
        assert_eq!(k("{$IFDEF A} 1 '{$ELSE}' {$IFDEF B} 5 {$ELSE} 6 {$ENDIF} {$ELSE} 2 {$ENDIF} 3"), [2, 3]);
        assert_eq!(k("(*$IFNDEF A*) 1 {$DEFINE A} {$ENDIF} {$IFNDEF A} 2 {$ENDIF} {.$IFDEF X} {$I+} {$UNDEF A}{$IFDEF A} 4 {$ENDIF}"), [1]);
        for bad in ["{$IFDEF A}", "{$DEFINE A}{$IFDEF A} x", "{$ENDIF}", "{$ELSE}", "{$IF 1} {$ENDIF}", "{$I none.inc}"] {
            assert!(tokenize(bad).is_err(), "{bad}");
        }
    }
}
