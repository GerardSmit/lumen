//! Lua patterns (Lua 5.1 / Luau `string.find`, `match`, `gmatch`, `gsub`): the matcher over
//! byte strings, with Luau's error messages. Character classes are the C locale's.
//!
//! A [`Matcher`] holds the source, the pattern (without a leading `^` anchor, which callers
//! strip) and the capture state of one match attempt; [`Matcher::reset`] clears the captures
//! before each attempt.

use alloc::{format, string::{String, ToString}, vec::Vec};

/// Captures a pattern may open (Luau's `LUA_MAXCAPTURES`).
pub const MAX_CAPTURES: usize = 32;
/// Nesting of recursive match steps before "pattern too complex" (Luau's `LUAI_MAXCCALLS`).
pub const MAX_DEPTH: u32 = 200;

const ESC: u8 = b'%';
const SPECIALS: &[u8] = b"^$*+?.([%-";

const CAP_UNFINISHED: isize = -1;
const CAP_POSITION: isize = -2;

/// A pattern error, worded as Luau words it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatError(pub String);

impl PatError {
    fn new(msg: &str) -> PatError {
        PatError(msg.to_string())
    }
}

type R<T> = Result<T, PatError>;

/// One capture's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// The source bytes `start..end`.
    Str(usize, usize),
    /// A position capture `()`: the 0-based offset (Lua reports it 1-based).
    Position(usize),
}

#[derive(Clone, Copy)]
struct Cap {
    init: usize,
    len: isize,
}

/// Steps between two questions to a [`Watch`].
pub const STEPS: u32 = 1 << 12;

/// Whether a long match may go on. How long one takes grows far faster than its texts.
pub trait Watch {
    /// The matcher made `steps` more steps, of about one byte each. Matching fails when this is false.
    fn go_on(&mut self, steps: u32) -> bool;
}

/// A matcher that nothing stops.
impl Watch for () {
    #[inline(always)]
    fn go_on(&mut self, _: u32) -> bool {
        true
    }
}

/// The matcher state for one source and pattern.
pub struct Matcher<'a, W = ()> {
    src: &'a [u8],
    pat: &'a [u8],
    depth: u32,
    level: usize,
    caps: [Cap; MAX_CAPTURES],
    watch: W,
    /// Steps until the watch is asked.
    left: u32,
}

fn is_class(c: u8, cl: u8) -> bool {
    let res = match cl.to_ascii_lowercase() {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        b's' => matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'),
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        b'z' => c == 0,
        _ => return cl == c,
    };
    if cl.is_ascii_lowercase() {
        res
    } else {
        !res
    }
}

/// Whether `p` holds none of the characters that make a pattern special (`find` then searches
/// plainly).
pub fn no_specials(p: &[u8]) -> bool {
    !p.iter().any(|c| SPECIALS.contains(c))
}

/// Whether `p` can only match its own text (`gsub`'s literal fast path): no specials and no `)`.
pub fn is_literal(p: &[u8]) -> bool {
    !p.iter().any(|c| SPECIALS.contains(c) || *c == b')')
}

impl<'a> Matcher<'a> {
    pub fn new(src: &'a [u8], pat: &'a [u8]) -> Matcher<'a> {
        Matcher::watched(src, pat, ())
    }
}

impl<'a, W: Watch> Matcher<'a, W> {
    pub fn watched(src: &'a [u8], pat: &'a [u8], watch: W) -> Matcher<'a, W> {
        Matcher {
            src,
            pat,
            depth: MAX_DEPTH,
            level: 0,
            caps: [Cap { init: 0, len: 0 }; MAX_CAPTURES],
            watch,
            left: STEPS,
        }
    }

    pub fn watch(&mut self) -> &mut W {
        &mut self.watch
    }

    /// How many times `unit` steps there were that the watch was not told about. They count as told; what is
    /// left of them does not.
    pub fn untold(&mut self, unit: u32) -> u32 {
        let units = (STEPS - self.left) / unit;
        self.left += units * unit;
        units
    }

    /// Counts `steps` that somebody made with what was matched.
    #[inline(always)]
    pub fn step(&mut self, steps: usize) -> R<()> {
        if (steps as u64) < u64::from(self.left) {
            self.left -= steps as u32;
            return Ok(());
        }
        self.ask(steps)
    }

    #[cold]
    #[inline(never)]
    fn ask(&mut self, steps: usize) -> R<()> {
        let steps = self.untold(1).saturating_add(u32::try_from(steps).unwrap_or(u32::MAX));
        if self.watch.go_on(steps) { Ok(()) } else { Err(PatError::new("the match was stopped")) }
    }

    /// Clear the captures before a new match attempt.
    pub fn reset(&mut self) {
        self.level = 0;
        self.depth = MAX_DEPTH;
    }

    pub fn src(&self) -> &'a [u8] {
        self.src
    }

    /// Captures opened by the last successful match.
    pub fn level(&self) -> usize {
        self.level
    }

    #[inline]
    fn p(&self, i: usize) -> u8 {
        self.pat.get(i).copied().unwrap_or(0)
    }

    #[inline]
    fn s(&self, i: usize) -> u8 {
        self.src.get(i).copied().unwrap_or(0)
    }

    /// Try to match the pattern at source offset `s`; the end of the match on success.
    pub fn match_at(&mut self, s: usize) -> R<Option<usize>> {
        self.do_match(s, 0)
    }

    /// Capture `i` of the match `s..e` (Luau's `push_onecapture`): with no captures, capture 0
    /// is the whole match.
    pub fn capture(&self, i: usize, s: usize, e: usize) -> R<Capture> {
        if i >= self.level {
            if i == 0 {
                Ok(Capture::Str(s, e))
            } else {
                Err(PatError::new("invalid capture index"))
            }
        } else {
            let c = self.caps[i];
            match c.len {
                CAP_UNFINISHED => Err(PatError::new("unfinished capture")),
                CAP_POSITION => Ok(Capture::Position(c.init)),
                l => Ok(Capture::Str(c.init, c.init + l as usize)),
            }
        }
    }

    /// Every capture of the match `s..e` (the whole match when the pattern has none), or only
    /// the explicit captures when `whole` is false (`find`).
    pub fn captures(&self, s: usize, e: usize, whole: bool) -> R<Vec<Capture>> {
        self.each_capture(s, e, whole).collect()
    }

    /// [`Matcher::captures`] one by one.
    pub fn each_capture(&self, s: usize, e: usize, whole: bool) -> impl Iterator<Item = R<Capture>> + use<'_, 'a, W> {
        let n = if self.level == 0 && whole { 1 } else { self.level };
        (0..n).map(move |i| self.capture(i, s, e))
    }

    fn class_end(&self, mut p: usize) -> R<usize> {
        let c = self.p(p);
        p += 1;
        match c {
            ESC => {
                if p >= self.pat.len() {
                    return Err(PatError::new("malformed pattern (ends with '%')"));
                }
                Ok(p + 1)
            }
            b'[' => {
                if self.p(p) == b'^' {
                    p += 1;
                }
                loop {
                    if p >= self.pat.len() {
                        return Err(PatError::new("malformed pattern (missing ']')"));
                    }
                    let c = self.p(p);
                    p += 1;
                    if c == ESC && p < self.pat.len() {
                        p += 1;
                    }
                    if self.p(p) == b']' {
                        break;
                    }
                }
                Ok(p + 1)
            }
            _ => Ok(p),
        }
    }

    /// `p` is the `[`, `ec` the closing `]`.
    fn bracket_class(&self, c: u8, mut p: usize, ec: usize) -> bool {
        let mut sig = true;
        if self.p(p + 1) == b'^' {
            sig = false;
            p += 1;
        }
        loop {
            p += 1;
            if p >= ec {
                break;
            }
            if self.p(p) == ESC {
                p += 1;
                if is_class(c, self.p(p)) {
                    return sig;
                }
            } else if self.p(p + 1) == b'-' && p + 2 < ec {
                p += 2;
                if self.p(p - 2) <= c && c <= self.p(p) {
                    return sig;
                }
            } else if self.p(p) == c {
                return sig;
            }
        }
        !sig
    }

    fn single(&self, s: usize, p: usize, ep: usize) -> bool {
        if s >= self.src.len() {
            return false;
        }
        let c = self.src[s];
        match self.p(p) {
            b'.' => true,
            ESC => is_class(c, self.p(p + 1)),
            b'[' => self.bracket_class(c, p, ep - 1),
            pc => pc == c,
        }
    }

    fn balance(&mut self, s: usize, p: usize) -> R<Option<usize>> {
        if p + 1 >= self.pat.len() {
            return Err(PatError::new("malformed pattern (missing arguments to '%b')"));
        }
        if s >= self.src.len() || self.src[s] != self.p(p) {
            return Ok(None);
        }
        let (b, e) = (self.p(p), self.p(p + 1));
        let mut cont = 1;
        let from = s;
        let mut s = s + 1;
        while s < self.src.len() {
            let c = self.src[s];
            if c == e {
                cont -= 1;
                if cont == 0 {
                    self.step(s - from)?;
                    return Ok(Some(s + 1));
                }
            } else if c == b {
                cont += 1;
            }
            s += 1;
        }
        self.step(s - from)?;
        Ok(None)
    }

    /// Steps for looking whether a byte is in the class `p..ep`, beyond that for the byte.
    fn class_steps(p: usize, ep: usize) -> usize {
        (ep - p) / 8
    }

    fn max_expand(&mut self, s: usize, p: usize, ep: usize) -> R<Option<usize>> {
        let weight = 1 + Self::class_steps(p, ep);
        let (mut i, mut taken) = (0, 0);
        while self.single(s + i, p, ep) {
            i += 1;
            taken += weight;
            if taken >= STEPS as usize {
                self.step(core::mem::take(&mut taken))?;
            }
        }
        self.step(taken)?;
        loop {
            if let Some(r) = self.do_match(s + i, ep + 1)? {
                return Ok(Some(r));
            }
            if i == 0 {
                return Ok(None);
            }
            i -= 1;
        }
    }

    fn min_expand(&mut self, mut s: usize, p: usize, ep: usize) -> R<Option<usize>> {
        loop {
            if let Some(r) = self.do_match(s, ep + 1)? {
                return Ok(Some(r));
            }
            self.step(Self::class_steps(p, ep))?;
            if self.single(s, p, ep) {
                s += 1;
            } else {
                return Ok(None);
            }
        }
    }

    fn start_capture(&mut self, s: usize, p: usize, what: isize) -> R<Option<usize>> {
        let level = self.level;
        if level >= MAX_CAPTURES {
            return Err(PatError::new("too many captures"));
        }
        self.caps[level] = Cap { init: s, len: what };
        self.level = level + 1;
        let r = self.do_match(s, p)?;
        if r.is_none() {
            self.level -= 1;
        }
        Ok(r)
    }

    fn end_capture(&mut self, s: usize, p: usize) -> R<Option<usize>> {
        let l = (0..self.level)
            .rev()
            .find(|&l| self.caps[l].len == CAP_UNFINISHED)
            .ok_or_else(|| PatError::new("invalid pattern capture"))?;
        self.caps[l].len = (s - self.caps[l].init) as isize;
        let r = self.do_match(s, p)?;
        if r.is_none() {
            self.caps[l].len = CAP_UNFINISHED;
        }
        Ok(r)
    }

    fn match_capture(&mut self, s: usize, l: u8) -> R<Option<usize>> {
        let l = l as isize - b'1' as isize;
        if l < 0 || l as usize >= self.level || self.caps[l as usize].len == CAP_UNFINISHED {
            return Err(PatError(format!("invalid capture index %{}", l + 1)));
        }
        let c = self.caps[l as usize];
        // C compares with the position marker as a length, which no source is long enough for.
        if c.len == CAP_POSITION {
            return Ok(None);
        }
        let len = c.len as usize;
        self.step(len / 32)?;
        if self.src.len() - s >= len && self.src[c.init..c.init + len] == self.src[s..s + len] {
            Ok(Some(s + len))
        } else {
            Ok(None)
        }
    }

    fn do_match(&mut self, s: usize, p: usize) -> R<Option<usize>> {
        if self.depth == 0 {
            return Err(PatError::new("pattern too complex"));
        }
        self.depth -= 1;
        let r = self.match_inner(s, p);
        self.depth += 1;
        r
    }

    fn match_inner(&mut self, mut s: usize, mut p: usize) -> R<Option<usize>> {
        loop {
            if p >= self.pat.len() {
                return Ok(Some(s));
            }
            self.step(1)?;
            match self.p(p) {
                b'(' => {
                    return if self.p(p + 1) == b')' {
                        self.start_capture(s, p + 2, CAP_POSITION)
                    } else {
                        self.start_capture(s, p + 1, CAP_UNFINISHED)
                    };
                }
                b')' => return self.end_capture(s, p + 1),
                b'$' if p + 1 == self.pat.len() => {
                    return Ok((s == self.src.len()).then_some(s));
                }
                ESC if self.p(p + 1) == b'b' => match self.balance(s, p + 2)? {
                    Some(e) => {
                        s = e;
                        p += 4;
                        continue;
                    }
                    None => return Ok(None),
                },
                ESC if self.p(p + 1) == b'f' => {
                    p += 2;
                    if self.p(p) != b'[' {
                        return Err(PatError::new("missing '[' after '%f' in pattern"));
                    }
                    let ep = self.class_end(p)?;
                    self.step(2 * Self::class_steps(p, ep))?;
                    let prev = if s == 0 { 0 } else { self.s(s - 1) };
                    if !self.bracket_class(prev, p, ep - 1) && self.bracket_class(self.s(s), p, ep - 1)
                    {
                        p = ep;
                        continue;
                    }
                    return Ok(None);
                }
                ESC if self.p(p + 1).is_ascii_digit() => {
                    match self.match_capture(s, self.p(p + 1))? {
                        Some(e) => {
                            s = e;
                            p += 2;
                            continue;
                        }
                        None => return Ok(None),
                    }
                }
                _ => {
                    let ep = self.class_end(p)?;
                    self.step(Self::class_steps(p, ep))?;
                    let suffix = self.p(ep);
                    let has_suffix = ep < self.pat.len();
                    if !self.single(s, p, ep) {
                        if has_suffix && matches!(suffix, b'*' | b'?' | b'-') {
                            p = ep + 1;
                            continue;
                        }
                        return Ok(None);
                    }
                    match if has_suffix { suffix } else { 0 } {
                        b'?' => {
                            if let Some(r) = self.do_match(s + 1, ep + 1)? {
                                return Ok(Some(r));
                            }
                            p = ep + 1;
                            continue;
                        }
                        b'+' => return self.max_expand(s + 1, p, ep),
                        b'*' => return self.max_expand(s, p, ep),
                        b'-' => return self.min_expand(s, p, ep),
                        _ => {
                            s += 1;
                            p = ep;
                            continue;
                        }
                    }
                }
            }
        }
    }
}

/// A successful `find` / `match`: the match `start..end` and its captures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub start: usize,
    pub end: usize,
    /// The explicit captures (for `match`, the whole match when there are none).
    pub captures: Vec<Capture>,
}

/// Luau's `str_find_aux`: search `src` from byte `init` (0-based, at most `src.len()`).
/// `find` reports only explicit captures; `match` reports the whole match when there are none.
/// `plain` (or a pattern without specials, for `find`) searches for the literal text.
pub fn find(src: &[u8], pat: &[u8], init: usize, plain: bool, find: bool) -> R<Option<Found>> {
    if find && (plain || no_specials(pat)) {
        return Ok(find_plain(src, pat, init));
    }
    find_with(&mut Matcher::new(src, unanchored(pat)), pat, init, find)
}

/// The first place at or after `init` where `src` holds `text`.
pub fn find_plain(src: &[u8], text: &[u8], init: usize) -> Option<Found> {
    let start = crate::search::find_from(src, text, init)?;
    Some(Found { start, end: start + text.len(), captures: Vec::new() })
}

/// `pat` without the `^` that ties it to its start.
pub fn unanchored(pat: &[u8]) -> &[u8] {
    pat.strip_prefix(b"^").unwrap_or(pat)
}

/// [`find`] with a matcher for the [unanchored] pattern.
pub fn find_with<W: Watch>(m: &mut Matcher<'_, W>, pat: &[u8], init: usize, find: bool) -> R<Option<Found>> {
    let src = m.src;
    let anchor = pat.first() == Some(&b'^');
    let mut s1 = init;
    loop {
        m.reset();
        if let Some(e) = m.match_at(s1)? {
            let captures = m.captures(s1, e, !find)?;
            return Ok(Some(Found {
                start: s1,
                end: e,
                captures,
            }));
        }
        s1 += 1;
        if anchor || s1 > src.len() {
            return Ok(None);
        }
    }
}

/// One piece of a `gsub` replacement string (Luau's `add_s`), resolved against a match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplPiece<'r> {
    Lit(&'r [u8]),
    Capture(Capture),
}

/// Give `each` the pieces of a `gsub` replacement string for the match `s..e` of `m` (`%0`-`%9`, `%%`).
pub fn expand_repl<'r, W: Watch>(m: &Matcher<'_, W>, repl: &'r [u8], s: usize, e: usize, mut each: impl FnMut(ReplPiece<'r>)) -> R<()> {
    let mut i = 0;
    let mut lit = 0;
    while i < repl.len() {
        if repl[i] != ESC {
            i += 1;
            continue;
        }
        if lit < i {
            each(ReplPiece::Lit(&repl[lit..i]));
        }
        i += 1;
        let c = repl.get(i).copied().unwrap_or(0);
        if !c.is_ascii_digit() {
            if c != ESC {
                return Err(PatError::new("invalid use of '%' in replacement string"));
            }
            each(ReplPiece::Lit(&repl[i..i + 1]));
        } else if c == b'0' {
            each(ReplPiece::Capture(Capture::Str(s, e)));
        } else {
            each(ReplPiece::Capture(m.capture((c - b'1') as usize, s, e)?));
        }
        i += 1;
        lit = i;
    }
    if lit < repl.len() {
        each(ReplPiece::Lit(&repl[lit..]));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(s: &str, p: &str) -> Option<String> {
        find(s.as_bytes(), p.as_bytes(), 0, false, true)
            .unwrap()
            .map(|f| s[f.start..f.end].to_string())
    }

    #[test]
    fn basics() {
        assert_eq!(sub("aaab", "a*").as_deref(), Some("aaa"));
        assert_eq!(sub("aabaaabaaabaaaba", "b.-b").as_deref(), Some("baaab"));
        assert_eq!(sub("a$a", ".$").as_deref(), Some("a"));
        assert_eq!(sub("alo xo", ".o$").as_deref(), Some("xo"));
        assert_eq!(sub("aaa", "ab+a"), None);
        assert_eq!(sub("12111>", "().+%1>"), None);
        assert_eq!(sub("11", "%C*()%1"), None);
    }

    #[test]
    fn errors() {
        let e = |p: &str| find(b"a", p.as_bytes(), 0, false, true).unwrap_err().0;
        assert!(e("[a").contains("missing ']'"));
        assert!(e("%").contains("ends with '%'"));
        assert!(e("%f").contains("missing '['"));
        assert!(e("(.").contains("unfinished capture"));
        assert!(e(".)").contains("invalid pattern capture"));
    }
}
