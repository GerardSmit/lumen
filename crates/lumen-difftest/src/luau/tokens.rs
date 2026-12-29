//! Splitting a source into tokens and putting tokens together again.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenKind {
    Space,
    Comment,
    Name,
    Number,
    Str,
    Op,
}

/// The length of the long bracket (`[==[ ... ]==]`) that `s` starts with, if it does.
fn long_bracket(s: &[u8]) -> Option<usize> {
    if s.first() != Some(&b'[') {
        return None;
    }
    let level = s[1..].iter().take_while(|&&c| c == b'=').count();
    if s.get(level + 1) != Some(&b'[') {
        return None;
    }
    let mut close = vec![b'='; level + 2];
    close[0] = b']';
    close[level + 1] = b']';
    let body = level + 2;
    Some(s[body..].windows(close.len()).position(|w| w == close).map_or(s.len(), |at| body + at + close.len()))
}

/// The length of the quoted or interpolated string that `s` starts with.
fn quoted(s: &[u8]) -> usize {
    let quote = s[0];
    let mut depth = 0;
    let mut at = 1;
    while at < s.len() {
        match s[at] {
            b'\\' => at += 1,
            b'{' if quote == b'`' => depth += 1,
            b'}' if quote == b'`' && depth > 0 => depth -= 1,
            b'"' | b'\'' | b'`' if depth > 0 => at += quoted(&s[at..]) - 1,
            c if c == quote => return at + 1,
            b'\n' if depth == 0 => return at,
            _ => {}
        }
        at += 1;
    }
    s.len()
}

pub fn tokens(src: &str) -> Vec<(TokenKind, &str)> {
    const OPS: [&str; 21] = [
        "...", "..=", "//=", "==", "~=", "<=", ">=", "..", "//", "<<", ">>", "::", "->", "+=", "-=", "*=", "/=", "%=",
        "^=", "&&", "||",
    ];
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let s = &bytes[at..];
        let c = s[0];
        let count = |f: fn(u8) -> bool| s.iter().take_while(|&&c| f(c)).count();
        let (kind, len) = if c.is_ascii_whitespace() {
            (TokenKind::Space, count(|c| c.is_ascii_whitespace()))
        } else if s.starts_with(b"--") {
            let len = long_bracket(&s[2..]).map_or_else(|| count(|c| c != b'\n'), |n| n + 2);
            (TokenKind::Comment, len)
        } else if c.is_ascii_alphabetic() || c == b'_' {
            (TokenKind::Name, count(|c| c.is_ascii_alphanumeric() || c == b'_'))
        } else if c.is_ascii_digit() || (c == b'.' && s.get(1).is_some_and(u8::is_ascii_digit)) {
            let hex = s.starts_with(b"0x") || s.starts_with(b"0X");
            let mut len = 1;
            while let Some(&d) = s.get(len) {
                let exponent = match hex {
                    true => matches!(s[len - 1], b'p' | b'P'),
                    false => matches!(s[len - 1], b'e' | b'E'),
                };
                if d.is_ascii_alphanumeric() || d == b'_' || d == b'.' || (exponent && matches!(d, b'+' | b'-')) {
                    len += 1;
                } else {
                    break;
                }
            }
            (TokenKind::Number, len)
        } else if matches!(c, b'"' | b'\'' | b'`') {
            (TokenKind::Str, quoted(s))
        } else if let Some(len) = long_bracket(s) {
            (TokenKind::Str, len)
        } else if let Some(op) = OPS.iter().find(|op| s.starts_with(op.as_bytes())) {
            (TokenKind::Op, op.len())
        } else {
            (TokenKind::Op, src[at..].chars().next().map_or(1, char::len_utf8))
        };
        out.push((kind, &src[at..at + len]));
        at += len;
    }
    out
}

#[derive(Clone)]
pub struct Token {
    pub text: String,
    /// Whether a new line began before it, which decides how some sources are read.
    pub newline: bool,
}

/// The tokens of `source` without space and comments.
pub fn split(source: &str) -> Vec<Token> {
    let mut found = Vec::new();
    let mut newline = false;
    for (kind, text) in tokens(source) {
        match kind {
            TokenKind::Space => newline |= text.contains('\n'),
            TokenKind::Comment => {}
            _ => found.push(Token { text: text.to_string(), newline: std::mem::take(&mut newline) }),
        }
    }
    found
}

/// The tokens with a space or a new line between each two, so that none run together.
pub fn join(tokens: &[Token]) -> String {
    let mut out = String::new();
    for (i, token) in tokens.iter().enumerate() {
        if i > 0 {
            out.push(if token.newline { '\n' } else { ' ' });
        }
        out.push_str(&token.text);
    }
    out
}
