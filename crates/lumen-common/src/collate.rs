//! The order of texts for people, alike for all languages: first by letters, then by their marks, then by case. The
//! characters of ASCII lie in the order of the root of the Unicode collation (UTS #10), others behind them by code point.
use crate::smuggle::smuggled;
use crate::unicode_norm_impl::{ccc, decompose};
use alloc::vec::Vec;
use core::cmp::Ordering;

/// What tells two texts apart, and which one comes first.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Letters with other marks are different.
    pub marks: bool,
    /// Letters of the other case are different.
    pub case: bool,
    /// Digits that follow each other are one number.
    pub numeric: bool,
    pub ignore_punctuation: bool,
    /// Of two texts that differ in case only, the one with the capital comes first.
    pub upper_first: bool,
    /// An umlaut is the letter with an `e` behind it, as in German phone books.
    pub expand_umlaut: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { marks: true, case: true, numeric: false, ignore_punctuation: false, upper_first: false, expand_umlaut: false }
    }
}

/// The printable characters and spaces of ASCII in their order, without capitals.
const ORDER: &[u8; 74] = b"\t\n\x0b\x0c\r _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

/// Where each character of ASCII comes, from one. Zero for control characters, which count for nothing.
const RANKS: [u8; 128] = {
    let (mut ranks, mut i) = ([0; 128], 0);
    while i < ORDER.len() {
        ranks[ORDER[i] as usize] = i as u8 + 1;
        ranks[ORDER[i].to_ascii_uppercase() as usize] = i as u8 + 1;
        i += 1;
    }
    ranks
};
const ZERO: u32 = RANKS[b'0' as usize] as u32;

/// The order of `a` and `b`, which can hold lone surrogates as [`crate::smuggle`] spells them.
pub fn compare(a: &str, b: &str, options: &Options) -> Ordering {
    if !options.numeric && !options.ignore_punctuation {
        if let Some(order) = compare_ascii(a.as_bytes(), b.as_bytes(), options) { return order; }
    }
    let (a, b) = (elements(a, options), elements(b, options));
    let letters = if options.numeric { compare_numeric(&a, &b) } else { a.iter().map(|e| e.letter).cmp(b.iter().map(|e| e.letter)) };
    letters
        .then_with(|| if options.marks { a.iter().map(|e| &e.marks).cmp(b.iter().map(|e| &e.marks)) } else { Ordering::Equal })
        .then_with(|| {
            let case = |e: &Element| e.upper != options.upper_first;
            if options.case { a.iter().map(case).cmp(b.iter().map(case)) } else { Ordering::Equal }
        })
}

/// [`compare`] when printable ASCII decides it. What is the same in both up to a character of ASCII takes no part in it,
/// and what comes behind the first letter that differs does not either.
fn compare_ascii(a: &[u8], b: &[u8], options: &Options) -> Option<Ordering> {
    let rank = |c: u8| RANKS.get(usize::from(c)).copied().filter(|&r| r != 0);
    let small = |c: u8| c.is_ascii_uppercase() == options.upper_first;
    let mut at = crate::scan::common_prefix(a, b);
    let mut case = Ordering::Equal;
    loop {
        match (a.get(at), b.get(at)) {
            (Some(&x), Some(&y)) => {
                let (p, q) = (rank(x)?, rank(y)?);
                if p != q { return Some(p.cmp(&q)); }
                case = case.then(small(y).cmp(&small(x)));
            }
            (None, None) => return Some(if options.case { case } else { Ordering::Equal }),
            (x, y) => {
                rank(*x.or(y)?)?;
                return Some(x.is_some().cmp(&y.is_some()));
            }
        }
        at += 1;
    }
}

struct Element {
    /// The place of the small letter.
    letter: u32,
    marks: Vec<u32>,
    upper: bool,
}

fn elements(s: &str, options: &Options) -> Vec<Element> {
    let points: Vec<u32> = s.chars().map(|c| smuggled(c).map_or(c as u32, u32::from)).collect();
    let mut points = decompose(&points, false).into_iter().peekable();
    let mut out: Vec<Element> = Vec::with_capacity(points.len());
    while let Some(point) = points.next() {
        if ccc(point) != 0 {
            if let Some(last) = out.last_mut() {
                last.marks.push(point);
                continue;
            }
        }
        let c = char::from_u32(point);
        if options.ignore_punctuation && c.is_some_and(|c| c.is_whitespace() || c.is_ascii_punctuation() || ('\u{2000}'..='\u{206f}').contains(&c)) {
            continue;
        }
        let upper = c.is_some_and(char::is_uppercase);
        let small = c.and_then(|c| c.to_lowercase().next()).map_or(point, u32::from);
        let letter = match RANKS.get(small as usize) {
            Some(0) => continue,
            Some(&rank) => u32::from(rank),
            None => small,
        };
        let expanded = options.expand_umlaut && [b'a', b'o', b'u'].contains(&(small as u8)) && small < 128 && points.next_if_eq(&0x308).is_some();
        out.push(Element { letter, marks: if expanded { alloc::vec![0x308] } else { Vec::new() }, upper });
        if expanded { out.push(Element { letter: u32::from(RANKS[usize::from(b'e')]), marks: Vec::new(), upper: false }); }
    }
    out
}

fn compare_numeric(a: &[Element], b: &[Element]) -> Ordering {
    /// The digits from `at` on without zeros before them, and where they end.
    fn number(e: &[Element], at: usize) -> (&[Element], usize) {
        let end = e[at..].iter().position(|e| !digit(e)).map_or(e.len(), |n| at + n);
        let start = e[at..end].iter().position(|e| e.letter != ZERO).map_or(end, |n| at + n);
        (&e[start..end], end)
    }
    fn digit(e: &Element) -> bool { (ZERO..ZERO + 10).contains(&e.letter) }
    let (mut i, mut j) = (0, 0);
    loop {
        let order = match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if digit(x) && digit(y) => {
                let ((x, next), (y, after)) = (number(a, i), number(b, j));
                (i, j) = (next, after);
                x.len().cmp(&y.len()).then_with(|| x.iter().map(|e| e.letter).cmp(y.iter().map(|e| e.letter)))
            }
            (Some(x), Some(y)) => {
                (i, j) = (i + 1, j + 1);
                x.letter.cmp(&y.letter)
            }
            (x, y) => return x.is_some().cmp(&y.is_some()),
        };
        if order != Ordering::Equal { return order; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec;

    fn sorted(mut texts: Vec<&str>, options: Options) -> String {
        texts.sort_by(|a, b| compare(a, b, &options));
        texts.join("|")
    }

    #[test]
    fn letters_come_before_marks_and_marks_before_case() {
        let texts = vec!["b", "a", "C", "B", "é", "e", "f", "Z", "item10", "item2", "_x", "1", " ", "ä", "A"];
        assert_eq!(sorted(texts, Options::default()), " |_x|1|a|A|ä|b|B|C|e|é|f|item10|item2|Z");
        assert_eq!(sorted(vec!["résumé", "Resume", "resumes", "resume"], Options::default()), "resume|Resume|résumé|resumes");
        assert_eq!(sorted(vec!["aB", "Ab", "AB", "ab"], Options { upper_first: true, ..Options::default() }), "AB|Ab|aB|ab");
    }

    #[test]
    fn ascii_is_the_same_on_both_ways() {
        let texts = ["", "a", "A", "ab", "aB", "Ab", "a b", "a-b", "a\0b", "\x01", "a\x7f", "b", "ab!", "aB?", "0", "~", "item 2", "Item 10"];
        for options in [
            Options::default(), Options { case: false, ..Options::default() }, Options { upper_first: true, ..Options::default() },
            Options { marks: false, case: false, ..Options::default() },
        ] {
            for a in texts {
                for b in texts {
                    let order = |e: Element| (e.letter, options.marks.then_some(e.marks), options.case.then_some(e.upper));
                    let equal = elements(a, &options).into_iter().map(order).eq(elements(b, &options).into_iter().map(order));
                    // Texts in front of both that differ for this function only keep the order.
                    let (x, y) = (alloc::format!("\x01{a}"), alloc::format!("\x02{b}"));
                    assert_eq!(compare(a, b, &options), compare(&x, &y, &options), "{a:?} {b:?}");
                    assert_eq!(compare(a, b, &options) == Ordering::Equal, equal, "{a:?} {b:?}");
                    assert_eq!(compare(a, b, &options), compare(b, a, &options).reverse(), "{a:?} {b:?}");
                }
            }
        }
        assert_eq!(compare("a\0b", "ab", &Options::default()), Ordering::Equal);
        assert_eq!(compare("ab", "a\u{301}", &Options::default()), Ordering::Greater);
        assert_eq!(compare("aéb", "aéA\u{301}", &Options::default()), Ordering::Greater);
        assert_eq!(compare("a\u{301}", "a", &Options::default()), Ordering::Greater);
    }

    #[test]
    fn options_change_what_counts() {
        let base = Options { marks: false, case: false, ..Options::default() };
        assert_eq!(compare("Résumé", "resume", &base), Ordering::Equal);
        assert_eq!(compare("Résumé", "résumé", &Options { case: false, ..Options::default() }), Ordering::Equal);
        assert_eq!(compare("résumé", "resume", &Options { marks: false, ..Options::default() }), Ordering::Equal);
        assert_eq!(compare("co-op", "coop", &Options { ignore_punctuation: true, ..Options::default() }), Ordering::Equal);
        let numeric = Options { numeric: true, ..Options::default() };
        assert_eq!(sorted(vec!["a10", "a2", "a02b", "b1", "a", "a2a"], numeric), "a|a2|a2a|a02b|a10|b1");
        let german = Options { expand_umlaut: true, ..Options::default() };
        assert_eq!(sorted(vec!["Äb", "Ad", "Af", "AEb"], german), "Ad|AEb|Äb|Af");
    }
}
