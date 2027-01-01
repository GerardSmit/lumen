//! The lexer. Pascal Script is case-insensitive; names keep their spelling.

use lumen_common::scan::{ascii_identifier_prefix, WordCache};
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
                lumen_common::keyword!(word, $($word => Kw::$variant),*)
            }

            /// Case-fold only as much as can be a keyword, leaving the spelling in the source.
            fn from_source(word: &str) -> Option<Kw> {
                const LONGEST: usize = {
                    let mut n = 0;
                    $(if $word.len() > n { n = $word.len(); })*
                    n
                };
                if word.len() > LONGEST {
                    return None;
                }
                if !word.bytes().any(|b| b.is_ascii_uppercase()) {
                    return Self::from_word(word);
                }
                let mut buf = [0; LONGEST];
                let lower = &mut buf[..word.len()];
                lower.copy_from_slice(word.as_bytes());
                lower.make_ascii_lowercase();
                Self::from_word(std::str::from_utf8(lower).ok()?)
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

struct Lexer<'a> {
    src: &'a str,
    // Source offsets are bytes. Columns count Unicode scalar values.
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
    let mut out = Vec::with_capacity(lumen_common::scan::token_capacity(src.len()));
    let pos = tokens_of(src, file, pre, &mut out, &mut WordCache::default())?;
    out.push(Token { kind: Tok::Eof, pos });
    Ok(out)
}

/// Appends the tokens of a file and of those it includes; returns the position of its end.
fn tokens_of(
    src: &str,
    file: u16,
    pre: &mut Preprocessor<'_>,
    out: &mut Vec<Token>,
    words: &mut WordCache<Result<Rc<str>, Kw>>,
) -> Result<Pos, CompileError> {
    let mut lx = Lexer { src, i: 0, line: 1, col: 1, file };
    // The open `IFDEF`s, and whether their `ELSE` was seen.
    let mut open: Vec<(Pos, bool)> = Vec::new();
    loop {
        if let Some((at, text)) = lx.skip_trivia()? {
            match Directive::parse(text) {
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
                    tokens_of(&text, file, pre, out, words)?;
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
        let kind = if c.is_alphabetic() || c == '_' {
            let rest = &src.as_bytes()[lx.i..];
            let word = lx.word();
            // Only the spelling is shared across files. Apply the member
            // rule to the expanded token stream, even across an include.
            let classified = words.classify(rest, word.len(), || match Kw::from_source(word) {
                Some(kw) => Err(kw),
                None => Ok(word.into()),
            });
            match classified {
                Ok(name) => Tok::Ident(name),
                Err(_) if matches!(out.last(), Some(Token { kind: Tok::Dot, .. })) => Tok::Ident(word.into()),
                Err(kw) => Tok::Kw(kw),
            }
        } else if c.is_ascii_digit() {
            lx.number(pos)?
        } else if c == '$' {
            lx.advance_ascii(1);
            Tok::Int(lx.hex_value(pos)? as i64)
        } else if c == '\'' || c == '#' {
            lx.string(pos)?
        } else {
            lx.symbol(c, pos)?
        };
        out.push(Token { kind, pos });
    }
}

impl<'a> Lexer<'a> {
    fn pos(&self) -> Pos {
        Pos { line: self.line, col: self.col, file: self.file }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.i..]
    }

    fn peek(&self) -> Option<char> {
        let b = self.byte(0)?;
        if b.is_ascii() { Some(char::from(b)) } else { self.rest().chars().next() }
    }

    fn byte(&self, n: usize) -> Option<u8> {
        self.src.as_bytes().get(self.i + n).copied()
    }

    /// Advance over known ASCII bytes without a line break.
    fn advance_ascii(&mut self, n: usize) {
        self.i += n;
        self.col += n as u32;
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn eat_ascii(&mut self, c: u8) -> bool {
        if self.byte(0) == Some(c) {
            self.advance_ascii(1);
            true
        } else {
            false
        }
    }

    /// Skips spaces and comments; stops after a directive (`{$..}`), giving its text.
    #[inline(always)]
    fn skip_trivia(&mut self) -> Result<Option<(Pos, &'a str)>, CompileError> {
        loop {
            match self.byte(0) {
                Some(b' ' | b'\t' | b'\r' | 0x0b | 0x0c) => self.advance_ascii(1),
                Some(b'\n') => {
                    self.i += 1;
                    self.line += 1;
                    self.col = 1;
                }
                Some(0x80..) if self.peek().is_some_and(char::is_whitespace) => {
                    self.bump();
                }
                Some(b'{') => {
                    if let Some(d) = self.comment(1, "}")? {
                        return Ok(Some(d));
                    }
                }
                Some(b'(') if self.byte(1) == Some(b'*') => {
                    if let Some(d) = self.comment(2, "*)")? {
                        return Ok(Some(d));
                    }
                }
                Some(b'/') if self.byte(1) == Some(b'/') => self.line_comment(),
                _ => return Ok(None),
            }
        }
    }

    #[inline(never)]
    fn line_comment(&mut self) {
        let rest = self.rest();
        let n = lumen_common::search::memchr(b'\n', rest.as_bytes()).unwrap_or(rest.len());
        self.i += n;
        self.col += rest[..n].chars().count() as u32;
    }

    /// A comment that `open` characters start and `close` ends; its text when it is a directive.
    fn comment(&mut self, open: usize, close: &str) -> Result<Option<(Pos, &'a str)>, CompileError> {
        let start = self.pos();
        self.advance_ascii(open);
        let Some((body, _)) = self.rest().split_once(close) else {
            return Err(CompileError::new(start, "comment not terminated"));
        };
        let mut tail = body;
        while let Some((_, rest)) = tail.split_once('\n') {
            self.line += 1;
            self.col = 1;
            tail = rest;
        }
        self.i += body.len();
        self.col += tail.chars().count() as u32;
        let directive = body.strip_prefix('$').map(|text| (start, text));
        self.advance_ascii(close.len());
        Ok(directive)
    }

    /// Skips the branch not taken of the `IFDEF` at `start`, up to its `ENDIF` or (with
    /// `or_else`) its `ELSE`; returns whether it was the latter.
    fn skip_branch(&mut self, start: Pos, or_else: bool) -> Result<bool, CompileError> {
        let mut nested = 0;
        loop {
            if let Some((_, text)) = self.skip_trivia()? {
                match Directive::parse(text) {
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

    fn word(&mut self) -> &'a str {
        let start = self.i;
        loop {
            self.advance_ascii(ascii_identifier_prefix::<false>(self.rest().as_bytes()));
            if self.byte(0).is_none_or(|b| b.is_ascii()) || !self.peek().is_some_and(char::is_alphanumeric) {
                break;
            }
            self.bump();
        }
        &self.src[start..self.i]
    }

    fn digits(&mut self) {
        let n = self.rest().bytes().take_while(u8::is_ascii_digit).count();
        self.advance_ascii(n);
    }

    fn number(&mut self, pos: Pos) -> Result<Tok, CompileError> {
        if let Some((len, value)) = lumen_common::scan::plain_decimal_integer(self.rest().as_bytes()) {
            self.advance_ascii(len);
            return Ok(Tok::Int(value));
        }
        let start = self.i;
        self.digits();
        let mut real = false;
        if self.byte(0) == Some(b'.') && self.byte(1).is_some_and(|c| c.is_ascii_digit()) {
            real = true;
            self.bump();
            self.digits();
        }
        if matches!(self.byte(0), Some(b'e' | b'E')) {
            let skip = if matches!(self.byte(1), Some(b'+' | b'-')) { 2 } else { 1 };
            if self.byte(skip).is_some_and(|c| c.is_ascii_digit()) {
                real = true;
                self.advance_ascii(skip);
                self.digits();
            }
        }
        let text = &self.src[start..self.i];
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
        let value = if self.eat_ascii(b'$') {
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
                    self.advance_ascii(1);
                    loop {
                        let rest = self.rest();
                        let Some(len) = lumen_common::search::memchr2(b'\'', b'\n', rest.as_bytes()) else {
                            return Err(CompileError::new(pos, "string not terminated"));
                        };
                        if rest.as_bytes()[len] == b'\n' {
                            return Err(CompileError::new(pos, "string not terminated"));
                        }
                        let text = &rest[..len];
                        if text.is_ascii() {
                            units.extend(text.bytes().map(u16::from));
                            self.advance_ascii(len + 1);
                        } else {
                            units.extend(text.encode_utf16());
                            self.i += len + 1;
                            self.col += text.chars().count() as u32 + 1;
                        }
                        if !self.eat_ascii(b'\'') {
                            break;
                        }
                        units.push(u16::from(b'\''));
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

    fn symbol(&mut self, c: char, pos: Pos) -> Result<Tok, CompileError> {
        // Trivia has already consumed every newline.
        self.i += c.len_utf8();
        self.col += 1;
        Ok(match c {
            '+' => Tok::Plus,
            '-' => Tok::Minus,
            '*' => Tok::Star,
            '/' => Tok::Slash,
            '=' => Tok::Eq,
            '<' => {
                if self.eat_ascii(b'>') {
                    Tok::Ne
                } else if self.eat_ascii(b'=') {
                    Tok::Le
                } else {
                    Tok::Lt
                }
            }
            '>' => {
                if self.eat_ascii(b'=') {
                    Tok::Ge
                } else {
                    Tok::Gt
                }
            }
            ':' => {
                if self.eat_ascii(b'=') {
                    Tok::Assign
                } else {
                    Tok::Colon
                }
            }
            '.' => {
                if self.eat_ascii(b'.') {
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
    fn slash_and_parentheses_next_to_comments_keep_their_operators() {
        let source = "a/(b (* inside *)/ c)// λ\r\n\t / (* fine *)\u{2003}d";
        let t = tokenize(source).unwrap();
        assert_eq!(t[1].kind, Tok::Slash);
        assert_eq!(t[2].kind, Tok::LParen);
        assert_eq!(t[4].kind, Tok::Slash);
        assert_eq!(t[6].kind, Tok::RParen);
        assert_eq!(t[7].kind, Tok::Slash);
        assert_eq!((t[7].pos.line, t[7].pos.col), (2, 3));
        assert_eq!(t[8].kind, Tok::Ident("d".into()));
        let t = tokenize("// 🙂").unwrap();
        assert_eq!(t[0].pos.col, 5);
    }

    #[test]
    fn keywords_ignore_case_and_member_names() {
        let k = kinds("BeGin a.End");
        assert_eq!(k[0], Tok::Kw(Kw::Begin));
        assert_eq!(k[1], Tok::Ident("a".into()));
        assert_eq!(k[3], Tok::Ident("End".into()));
    }

    #[test]
    fn included_members_share_spelling_and_keep_their_own_positions() {
        let mut loader: crate::source::Loader = Box::new(|_| Some("CaféMember EnD . EnD\n.".into()));
        let mut files = Files::default();
        let mut pre = Preprocessor { files: &mut files, include: Some(&mut loader), defines: HashSet::new() };
        let src = format!("CaféMember.{{$i fields}}EnD EnD. End {}", " ".repeat(4096));
        let t = tokenize_file(&src, 0, &mut pre).unwrap();
        let (Tok::Ident(a), Tok::Ident(b)) = (&t[0].kind, &t[2].kind) else { panic!() };
        assert!(Rc::ptr_eq(a, b));
        assert_eq!(t[2].pos, Pos { file: 1, line: 1, col: 1 });
        assert_eq!(t[3].kind, Tok::Kw(Kw::End));
        assert_eq!(t[5].kind, Tok::Ident("EnD".into()));
        assert_eq!(t[6].pos, Pos { file: 1, line: 2, col: 1 });
        assert_eq!(t[7].kind, Tok::Ident("EnD".into()));
        assert_eq!(t[7].pos, Pos { file: 0, line: 1, col: 23 });
        assert_eq!(t[8].kind, Tok::Kw(Kw::End));
        assert_eq!(t[10].kind, Tok::Ident("End".into()));
    }

    #[test]
    fn unicode_names_and_comments_keep_character_columns() {
        let t = tokenize("(*🙂*) Café_λ2.End\r\n  Élève_1 := 2.5e+4..7").unwrap();
        assert_eq!(t[0].kind, Tok::Ident("Café_λ2".into()));
        assert_eq!(t[0].pos, Pos { line: 1, col: 7, file: 0 });
        assert_eq!(t[2].kind, Tok::Ident("End".into()));
        assert_eq!(t[2].pos.col, 15);
        assert_eq!(t[3].kind, Tok::Ident("Élève_1".into()));
        assert_eq!(t[5].kind, Tok::Real(25000.0));
        assert_eq!(t[5].pos, Pos { line: 2, col: 14, file: 0 });
        assert_eq!(t[6].kind, Tok::DotDot);
        assert_eq!(t[6].pos.col, 20);
        assert_eq!(t[8].pos.col, 23);
        assert_eq!(tokenize("λ 🙂").unwrap_err().pos.col, 3);
    }

    #[test]
    fn mixed_trivia_preserves_unicode_positions_and_directives() {
        let src = "\u{b}\u{a0}{α\r\nβ} (*γ\nδ*) // text\n\tEnd //λ";
        let t = tokenize(src).unwrap();
        assert_eq!(t[0].kind, Tok::Kw(Kw::End));
        assert_eq!(t[0].pos, Pos { line: 4, col: 2, file: 0 });
        assert_eq!(t[1].pos, Pos { line: 4, col: 9, file: 0 });
        let src = format!("End . End . BeGin BeGin {{quoted}} {}", "x ".repeat(1200));
        assert_eq!(kinds(&src)[..6], [
            Tok::Kw(Kw::End), Tok::Dot, Tok::Ident("End".into()),
            Tok::Dot, Tok::Ident("BeGin".into()), Tok::Kw(Kw::Begin),
        ]);
    }

    #[test]
    fn directives_and_long_names_keep_their_spelling() {
        let k = kinds("{$DEFINE α}(*$IFDEF α*)INITIALIZATION iMplementation_0123456789λ1{$ELSE}0{$ENDIF} 1e+α");
        assert_eq!(k, [
            Tok::Kw(Kw::Initialization), Tok::Ident("iMplementation_0123456789λ1".into()),
            Tok::Int(1), Tok::Ident("e".into()), Tok::Plus, Tok::Ident("α".into()), Tok::Eof,
        ]);
    }

    #[test]
    fn quoted_runs_keep_code_units_and_character_columns() {
        let text = "'aλ🙂''β'#13'0123456789abcdef'";
        let tokens = tokenize(&format!("{text} + x")).unwrap();
        assert_eq!(tokens[0].kind, Tok::Str("aλ🙂'β\r0123456789abcdef".encode_utf16().collect()));
        assert_eq!(tokens[1].pos.col, text.chars().count() as u32 + 2);
        let err = tokenize("x := 'aλ🙂\nb'").unwrap_err();
        assert_eq!(err.pos, Pos { line: 1, col: 6, file: 0 });
        assert_eq!(err.message, "string not terminated");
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
    fn plain_decimal_integers_preserve_columns_and_base() {
        let t = tokenize("0012+345 01e2").unwrap();
        assert_eq!(t[0].kind, Tok::Int(12));
        assert_eq!(t[2].kind, Tok::Int(345));
        assert_eq!((t[2].pos.col, t[3].pos.col), (6, 10));
        assert_eq!(t[3].kind, Tok::Real(100.0));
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
