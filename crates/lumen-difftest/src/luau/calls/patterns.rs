//! Lua patterns together with subjects that they are likely to match.

use super::values::pick;
use crate::common::Rng;

pub(super) struct Pattern {
    pub text: Vec<u8>,
    pub subject: Vec<u8>,
    pub captures: usize,
}

struct Builder<'a> {
    rng: &'a mut Rng,
    captures: usize,
    closed: Vec<Vec<u8>>,
    repeats: usize,
}

/// A byte that the class matches, and one that its complement matches.
const CLASSES: &[(u8, &[u8], &[u8])] = &[
    (b'a', b"aZq", b"1 _"),
    (b'c', b"\x01\n\x7f", b"a1"),
    (b'd', b"0179", b"a ."),
    (b'g', b"a!7", b" \n"),
    (b'l', b"aqz", b"A1"),
    (b'p', b",.!_", b"a1 "),
    (b's', b" \t\n\r\x0b\x0c", b"a."),
    (b'u', b"AQZ", b"a1"),
    (b'w', b"k3Z", b" _-"),
    (b'x', b"0fAc", b"gz "),
    (b'z', b"\0", b"a1"),
];

const LITERALS: &[u8] = b"abcxyz019 _,:=/\"'<>{}@#!~&|;";
const SPECIAL: &[u8] = b"^$()%.[]*+-?";

impl Builder<'_> {
    /// A class escape; returns its text and a byte it matches.
    fn class(&mut self) -> (Vec<u8>, u8) {
        let (letter, inside, outside) = pick(self.rng, CLASSES);
        if self.rng.chance(30) {
            (vec![b'%', letter.to_ascii_uppercase()], pick(self.rng, outside))
        } else {
            (vec![b'%', letter], pick(self.rng, inside))
        }
    }

    fn set(&mut self) -> (Vec<u8>, u8) {
        let negated = self.rng.chance(30);
        let mut text = vec![b'['];
        if negated {
            text.push(b'^');
        }
        if self.rng.chance(8) {
            text.push(b']');
        }
        if self.rng.chance(10) {
            text.push(b'-');
        }
        let mut members = Vec::new();
        for _ in 0..1 + self.rng.below(3) {
            match self.rng.below(5) {
                0 => {
                    let (class, sample) = self.class();
                    text.extend(class);
                    members.push(sample);
                }
                1 => {
                    let (lo, hi) = pick(self.rng, &[(b'a', b'f'), (b'0', b'9'), (b'A', b'Z'), (b'z', b'a'), (0x80, 0xff)]);
                    text.extend([lo, b'-', hi]);
                    members.push(lo);
                }
                2 => {
                    let c = pick(self.rng, b"]^-%[.");
                    text.extend([b'%', c]);
                    members.push(c);
                }
                _ => {
                    let c = pick(self.rng, b"abc123 _.*+?()$[");
                    text.push(c);
                    members.push(c);
                }
            }
        }
        if self.rng.chance(10) {
            text.push(b'-');
        }
        text.push(b']');
        let sample = if negated { pick(self.rng, b"Qm5~ ") } else { pick(self.rng, &members) };
        (text, sample)
    }

    fn single(&mut self) -> (Vec<u8>, u8) {
        match self.rng.below(10) {
            0..=2 => {
                let c = pick(self.rng, LITERALS);
                (vec![c], c)
            }
            3 => {
                let c = pick(self.rng, SPECIAL);
                (vec![b'%', c], c)
            }
            4..=6 => self.class(),
            7 => (vec![b'.'], pick(self.rng, b"a1 \0\n\xff")),
            _ => self.set(),
        }
    }

    fn item(&mut self, depth: usize, text: &mut Vec<u8>, subject: &mut Vec<u8>) {
        match self.rng.below(20) {
            0 => {
                let (open, close) = pick(self.rng, &[(b'(', b')'), (b'[', b']'), (b'{', b'}'), (b'"', b'"'), (b'a', b'b')]);
                text.extend([b'%', b'b', open, close]);
                subject.push(open);
                if self.rng.chance(50) {
                    subject.extend([b'x', open, b'y', close]);
                }
                if self.rng.chance(85) {
                    subject.push(close);
                }
            }
            1 => {
                text.extend(b"%f");
                if self.rng.chance(50) {
                    text.extend(pick(self.rng, &[&b"[%w]"[..], b"[%W]", b"[%s]", b"[^%a]", b"[%z]", b"[\0]", b"[a-c]"]));
                } else {
                    text.extend(self.set().0);
                }
            }
            2..=4 if depth < 3 && self.captures < 6 => {
                self.captures += 1;
                text.push(b'(');
                let start = subject.len();
                for _ in 0..self.rng.below(3) {
                    self.item(depth + 1, text, subject);
                }
                text.push(b')');
                self.closed.push(subject[start..].to_vec());
            }
            5 if !self.closed.is_empty() => {
                let k = self.rng.below(self.closed.len().min(9));
                text.extend([b'%', b'1' + k as u8]);
                subject.extend_from_slice(&self.closed[k]);
            }
            6 if self.captures < 6 => {
                self.captures += 1;
                self.closed.push(Vec::new());
                text.extend(b"()");
            }
            7 => {
                let c = pick(self.rng, b"^$");
                text.push(c);
                subject.push(c);
            }
            _ => {
                let (single, sample) = self.single();
                text.extend(single);
                // Few quantifiers: more would make backtracking take very long.
                if self.repeats < 4 && self.rng.chance(35) {
                    self.repeats += 1;
                    let q = pick(self.rng, b"*+-?");
                    text.push(q);
                    let times = match q {
                        b'?' => self.rng.below(2),
                        b'+' => 1 + self.rng.below(3),
                        _ => self.rng.below(4),
                    };
                    subject.extend(std::iter::repeat_n(sample, times));
                } else {
                    subject.push(sample);
                }
            }
        }
    }
}

pub(super) fn pattern(rng: &mut Rng) -> Pattern {
    let mut b = Builder { rng, captures: 0, closed: Vec::new(), repeats: 0 };
    let mut text = Vec::new();
    let mut sample = Vec::new();
    if b.rng.chance(20) {
        text.push(b'^');
    }
    for _ in 0..1 + b.rng.below(4) {
        b.item(0, &mut text, &mut sample);
    }
    if b.rng.chance(15) {
        text.push(b'$');
    }
    let captures = b.captures;
    let rng = b.rng;
    if rng.chance(12) {
        let broken: &[&[u8]] =
            &[b"[", b"%", b"(", b")", b"%b", b"%bx", b"%f", b"%fa", b"%9", b"%0", b"[^", b"[a-", b"[%", b"**"];
        let piece = pick(rng, broken);
        let at = if rng.chance(50) { text.len() } else { rng.below(text.len() + 1) };
        text.splice(at..at, piece.iter().copied());
    } else if rng.chance(4) && !text.is_empty() {
        text.remove(rng.below(text.len()));
    }
    let mut subject = Vec::new();
    if rng.chance(40) {
        subject.extend_from_slice(pick(rng, &[&b"x "[..], b"12", b"ab", b"  ", b"\0", b"(", b"Hello, "]));
    }
    sample.truncate(24);
    subject.extend_from_slice(&sample);
    if rng.chance(30) {
        subject.push(pick(rng, b" ,;-"));
        subject.extend_from_slice(&sample);
    }
    if rng.chance(30) {
        subject.extend_from_slice(pick(rng, &[&b" end"[..], b"99", b")", b"\n", b"zz", b"\xc3\xa9"]));
    }
    if rng.chance(6) {
        subject = super::values::bytes(rng);
    }
    subject.truncate(40);
    Pattern { text, subject, captures }
}
