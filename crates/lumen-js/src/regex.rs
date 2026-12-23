//! The engine's regular-expression layer: ECMAScript patterns compiled by the shared core in
//! `lumen_common::regex`, and the subject views the interpreter matches them over.

use crate::fasthash::FastMap;
use crate::lstr::LStr;
use crate::str_index::UnitIndex;
use lumen_common::regex::js::{self, elem_of_cp};
use lumen_common::regex::{self as core, ExecOptions};
pub(crate) use lumen_common::regex::{set_host_poll, take_abort, Places, Runner};
pub use lumen_common::regex::{Abort, BacktrackLimit, BACKTRACK_LIMIT_MSG};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::rc::Rc;

/// A compiled ECMAScript regular expression.
pub struct Regex {
    core: core::Regex,
    pub unicode: bool,
    pub source: String,
    pub flags: String,
    pub global: bool,
    pub sticky: bool,
    /// The `d` flag: results tell where each group matched.
    pub indices: bool,
}

impl std::ops::Deref for Regex {
    type Target = core::Regex;
    fn deref(&self) -> &core::Regex {
        &self.core
    }
}

impl Regex {
    pub fn new(pattern: &str, flags: &str) -> Result<Regex, String> {
        let f = js::Flags::parse(flags)?;
        let elems = pattern_elements(f.unicode, pattern);
        Ok(Regex {
            core: js::compile(elems, &f)?,
            unicode: f.unicode,
            source: if pattern.is_empty() {
                "(?:)".into()
            } else {
                pattern.to_string()
            },
            global: f.global,
            sticky: f.sticky,
            indices: f.canonical.contains('d'),
            flags: f.canonical,
        })
    }

    #[cfg(feature = "jit")]
    pub(crate) fn with_maker(self, maker: Option<core::native::Maker>) -> Regex {
        Regex { core: self.core.with_maker(maker), ..self }
    }

    /// A search from the element `start` on, or with the `y` flag a try to match just there.
    pub(crate) fn from(&self, start: usize) -> ExecOptions {
        if self.sticky {
            ExecOptions::anchored(start)
        } else {
            ExecOptions::search(start)
        }
    }
}

/// The element sequence regular expressions operate over. In unicode (`u`/`v`) mode an element
/// is a code point; otherwise it is a UTF-16 code unit. Surrogate units/code points are carried
/// as their jstr-smuggled plane-16 scalars so every element is a valid `char` — an astral
/// character in a non-unicode pattern or subject is therefore TWO elements (its two halves).
pub fn pattern_elements(unicode: bool, s: &str) -> Vec<char> {
    if unicode {
        crate::jstr::code_points(s)
            .into_iter()
            .map(elem_of_cp)
            .collect()
    } else {
        crate::jstr::units(s)
            .into_iter()
            .map(|u| {
                if (0xD800..0xE000).contains(&(u as u32)) {
                    crate::jstr::smuggle(u)
                } else {
                    char::from_u32(u as u32).unwrap()
                }
            })
            .collect()
    }
}

/// A string that is not ASCII, as patterns take it: its code units.
pub(crate) struct Wide {
    units: Box<[u16]>,
    index: UnitIndex,
    points: OnceCell<Option<Points>>,
}

/// Its characters, where one is two units.
struct Points {
    elems: Box<[u32]>,
    /// The unit that each begins with, and the number of units.
    unit_of: Box<[u32]>,
}

impl Wide {
    fn new(s: &LStr) -> Wide {
        Wide { units: crate::jstr::units(s).into(), index: UnitIndex::new(s), points: OnceCell::new() }
    }

    fn points(&self) -> Option<&Points> {
        self.points.get_or_init(|| self.find_points()).as_ref()
    }

    fn find_points(&self) -> Option<Points> {
        let (mut elems, mut unit_of) = (Vec::with_capacity(self.units.len()), Vec::with_capacity(self.units.len() + 1));
        let mut at = 0;
        for c in char::decode_utf16(self.units.iter().copied()) {
            let (c, units) = c.map_or_else(|e| (u32::from(e.unpaired_surrogate()), 1), |c| (c as u32, c.len_utf16() as u32));
            elems.push(c);
            unit_of.push(at);
            at += units;
        }
        unit_of.push(at);
        (elems.len() != self.units.len()).then(|| Points { elems: elems.into(), unit_of: unit_of.into() })
    }

    fn bytes(&self, s: &str) -> usize {
        s.len() + 2 * self.units.len()
    }
}

/// The strings that were matched last and are not ASCII.
#[derive(Default)]
pub(crate) struct Texts {
    /// The last one, of any length: a loop over its matches asks for it again and again.
    last: Option<(LStr, Rc<Wide>)>,
    /// By their addresses, which are theirs as long as they are kept.
    all: FastMap<usize, (LStr, Rc<Wide>)>,
    bytes: usize,
}

impl Texts {
    /// The most bytes to keep, and those of one string.
    const MOST: usize = 4 << 20;
    const MOST_OF_ONE: usize = 256 << 10;

    /// `s` as the patterns of a kind take it: where `whole` says so, both units of a character as one element.
    pub(crate) fn text<'a>(&mut self, s: &'a LStr, whole: bool) -> Text<'a> {
        if s.ascii_hint() {
            return Text { s, wide: None, whole };
        }
        if let Some((_, wide)) = self.last.as_ref().filter(|(last, _)| LStr::ptr_eq(last, s)) {
            return Text { s, wide: Some(wide.clone()), whole };
        }
        Text { s, wide: self.wide(s), whole }
    }

    #[cold]
    fn wide(&mut self, s: &LStr) -> Option<Rc<Wide>> {
        let at = s.as_ptr() as usize;
        let known = self.all.get(&at).map(|(_, wide)| wide.clone());
        if known.is_none() && s.is_ascii() {
            s.mark_ascii();
            return None;
        }
        let wide = known.unwrap_or_else(|| {
            let wide = Rc::new(Wide::new(s));
            let bytes = wide.bytes(s);
            if bytes <= Self::MOST_OF_ONE {
                if self.bytes + bytes > Self::MOST {
                    self.all.clear();
                    self.bytes = 0;
                }
                self.bytes += bytes;
                self.all.insert(at, (s.clone(), wide.clone()));
            }
            wide
        });
        self.last = Some((s.clone(), wide.clone()));
        Some(wide)
    }

    /// Keep no long string for what may not come.
    pub(crate) fn forget_long(&mut self) {
        self.last.take_if(|(s, wide)| wide.bytes(s) > Self::MOST_OF_ONE);
    }
}

/// A string as the patterns of a kind take it. Positions are those of elements: of units, or of characters where
/// one with two units is one element.
pub(crate) struct Text<'a> {
    s: &'a LStr,
    /// None: every element is a byte.
    wide: Option<Rc<Wide>>,
    whole: bool,
}

impl Text<'_> {
    #[inline]
    fn points(&self) -> Option<&Points> {
        self.wide.as_ref().filter(|_| self.whole)?.points()
    }

    /// Match with `re` as `opts` says.
    #[inline(always)]
    pub(crate) fn exec<'r>(&self, run: &'r mut Runner, re: &Regex, opts: &ExecOptions) -> Result<Option<Places<'r>>, BacktrackLimit> {
        match &self.wide {
            None => run.exec(re, self.s.as_bytes(), opts),
            Some(wide) => self.exec_wide(wide, run, re, opts),
        }
    }

    #[inline(never)]
    fn exec_wide<'r>(&self, wide: &Wide, run: &'r mut Runner, re: &Regex, opts: &ExecOptions) -> Result<Option<Places<'r>>, BacktrackLimit> {
        match self.points() {
            None => run.exec(re, &wide.units[..], opts),
            Some(points) => run.exec(re, &points.elems[..], opts),
        }
    }

    /// How many elements there are.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match (&self.wide, self.points()) {
            (None, _) => self.s.len(),
            (Some(wide), None) => wide.units.len(),
            (_, Some(points)) => points.elems.len(),
        }
    }

    /// The unit that the element `at` begins with; that of the end is their number.
    #[inline]
    pub(crate) fn unit_of(&self, at: usize) -> usize {
        self.points().map_or(at, |p| p.unit_of[at] as usize)
    }

    /// The element that the unit `at` is of; behind the last one is their number.
    #[inline]
    pub(crate) fn element_of(&self, at: usize) -> usize {
        match self.points() {
            None => at.min(self.len()),
            Some(p) => (p.unit_of.partition_point(|&u| u as usize <= at) - 1).min(p.elems.len()),
        }
    }

    /// What is between two elements.
    #[inline]
    pub(crate) fn cut(&self, from: usize, to: usize) -> LStr {
        let Some(wide) = &self.wide else {
            return match to - from {
                0 => crate::jstr::empty(),
                1 => crate::jstr::unit_lstr(u16::from(self.s.as_bytes()[from])),
                _ => {
                    let piece = self.s.sub(&self.s[from..to]);
                    piece.mark_ascii();
                    piece
                }
            };
        };
        let (from, to) = (self.unit_of(from), self.unit_of(to));
        match (to - from, self.bytes_of(wide, from, to)) {
            (0, _) => crate::jstr::empty(),
            (1, _) => crate::jstr::unit_lstr(wide.units[from]),
            (_, Some(piece)) => self.s.sub(piece),
            _ => crate::jstr::from_units(&wide.units[from..to]).into(),
        }
    }

    /// [`Text::cut`] without a string of its own, if it can be.
    #[inline]
    pub(crate) fn piece(&self, from: usize, to: usize) -> Cow<'_, str> {
        let Some(wide) = &self.wide else { return Cow::Borrowed(&self.s[from..to]) };
        let (from, to) = (self.unit_of(from), self.unit_of(to));
        self.bytes_of(wide, from, to).map_or_else(|| Cow::Owned(crate::jstr::from_units(&wide.units[from..to])), Cow::Borrowed)
    }

    /// What is between two units, unless a character is cut in two for it.
    fn bytes_of(&self, wide: &Wide, from: usize, to: usize) -> Option<&str> {
        let ((from, half), (to, cut)) = (wide.index.locate(self.s, from), wide.index.locate(self.s, to));
        (!half && !cut).then(|| &self.s[from..to])
    }
}

#[cfg(test)]
mod internal_engine_diagnostics {
    use super::{LStr, Runner, Texts};

    /// The match of `re` in `s` from the unit `start` on, in units.
    fn exec_at(re: &super::Regex, s: &LStr, start: usize) -> Result<Option<Vec<Option<(usize, usize)>>>, super::BacktrackLimit> {
        let mut texts = Texts::default();
        let text = texts.text(s, re.unicode);
        let units = |(a, b)| (text.unit_of(a), text.unit_of(b));
        let mut run = Runner::default();
        let found = text.exec(&mut run, re, &re.from(text.element_of(start)))?;
        Ok(found.map(|m| (0..=m.groups()).map(|g| m.get(g).map(units)).collect()))
    }

    #[test]
    fn escaped_open_bracket_patterns_compile() {
        for pattern in [r"\s*([+>~\s])\s*([a-zA-Z#.*:\[])", r"^[\s[]?shapgvba"] {
            super::Regex::new(pattern, "g")
                .unwrap_or_else(|error| panic!("internal matcher rejected {pattern:?}: {error}"));
        }
    }

    #[test]
    fn legacy_identity_escaped_punctuation_compiles() {
        super::Regex::new(r#"(^|[^\\])\"\\\/Qngr\((-?[0-9]+)\)\\\/\""#, "g")
            .expect("internal matcher should accept legacy identity escapes");
    }

    #[test]
    fn guaranteed_ascii_backreference_matches() {
        let re =
            super::Regex::new(r#"^(\[) *@?([\w-]+) *([!*$^~=]*) *('?"?)(.*?)\4 *\]"#, "").unwrap();
        let caps = exec_at(&re, &LStr::from("[glcr=fhozvg]"), 0).unwrap().unwrap();
        assert_eq!(caps[0], Some((0, 13)));
    }

    #[test]
    fn capture_free_ascii_lookahead_matches() {
        let re = super::Regex::new("HF(?=;)", "i").unwrap();
        assert_eq!(exec_at(&re, &LStr::from("xhf;y"), 0).unwrap().unwrap()[0], Some((1, 3)));
    }

    #[test]
    fn legacy_pattern_uses_utf16_element_offsets() {
        let re = super::Regex::new(r"Qngr\((-?[0-9]+)\)", "").unwrap();
        let caps = exec_at(&re, &LStr::from("‰Qngr(-12)"), 0).unwrap().unwrap();
        assert_eq!(caps[0], Some((1, 10)));
        assert_eq!(caps[1], Some((6, 9)));
    }

    #[test]
    fn internal_literal_plan_honors_start_and_sticky() {
        for input in ["xxneedle--needle", "é‰needle--needle"].map(LStr::from) {
            let search = super::Regex::new("needle", "").unwrap();
            assert_eq!(exec_at(&search, &input, 3).unwrap().unwrap()[0], Some((10, 16)));
            let sticky = super::Regex::new("needle", "y").unwrap();
            assert!(exec_at(&sticky, &input, 3).unwrap().is_none());
            assert_eq!(exec_at(&sticky, &input, 10).unwrap().unwrap()[0], Some((10, 16)));
        }
    }

    #[test]
    fn a_text_is_cut_between_any_two_elements() {
        for s in ["", "abc", "aéb", "€\u{1F600}x\u{1F601}", "\u{1F600}"] {
            // With a half of a character at either end, too.
            let units = crate::jstr::units(s);
            for (from, to) in (0..=units.len()).flat_map(|a| (a..=units.len()).map(move |b| (a, b))) {
                let s = LStr::from(crate::jstr::from_units(&units[from..to]));
                let all = crate::jstr::units(&s);
                for whole in [false, true] {
                    let mut texts = Texts::default();
                    let text = texts.text(&s, whole);
                    assert_eq!(text.unit_of(text.len()), all.len());
                    for (a, b) in (0..=text.len()).flat_map(|a| (a..=text.len()).map(move |b| (a, b))) {
                        let (from, to) = (text.unit_of(a), text.unit_of(b));
                        assert_eq!(text.element_of(from), a);
                        assert_eq!(crate::jstr::units(&text.cut(a, b)), all[from..to]);
                        assert_eq!(crate::jstr::units(&text.piece(a, b)), all[from..to]);
                    }
                }
            }
        }
    }

    type Found = Result<Option<Vec<Option<(usize, usize)>>>, super::BacktrackLimit>;

    fn try_find(pattern: &str, flags: &str, subject: &str) -> Found {
        exec_at(&super::Regex::new(pattern, flags).unwrap(), &LStr::from(subject), 0)
    }

    fn find(pattern: &str, flags: &str, subject: &str) -> Option<Vec<Option<(usize, usize)>>> {
        try_find(pattern, flags, subject).unwrap()
    }

    fn assert_limit(pattern: &str, subject: &str) {
        let t = std::time::Instant::now();
        assert_eq!(
            try_find(pattern, "", subject),
            Err(super::BacktrackLimit),
            "{pattern}"
        );
        assert!(
            t.elapsed().as_secs() < 5,
            "{pattern} took {:?}",
            t.elapsed()
        );
    }

    #[test]
    fn catastrophic_backtracking_hits_the_limit() {
        assert_limit("(a+)+b", &"a".repeat(40));
        assert_limit("(x+x+)+y", &"x".repeat(5000));
        assert_limit("(a|aa)*b", &"a".repeat(100));
        assert_limit("(?=(a+)+b)", &"a".repeat(40));
        assert_limit("^(\\w+\\s?)*$", &("a".repeat(30) + "!"));
        assert_limit("(a*)*\\1b", &"a".repeat(30));
        assert_limit("a*a*a*a*b", &"a".repeat(3000));
    }

    #[test]
    fn long_linear_matches_stay_under_the_limit() {
        let subject = "ab".repeat(500_000) + "c";
        assert_eq!(
            find("(a|b)*c", "", &subject).unwrap()[0],
            Some((0, subject.len()))
        );
        let words = "lorem ipsum, dolor sit amet. ".repeat(40_000);
        let mut pos = 0;
        let re = super::Regex::new("\\w+", "g").unwrap();
        let input = LStr::from(words.as_str());
        let mut n = 0;
        while let Some(c) = exec_at(&re, &input, pos).unwrap() {
            pos = c[0].unwrap().1;
            n += 1;
        }
        assert_eq!(n, 200_000);
        let tail = "x".repeat(1_000_000);
        assert!(find(".*y", "", &tail).is_none());
        assert!(find("[^\"]*\"", "", &tail).is_none());
    }

    #[test]
    fn long_star_of_alternation_matches_at_first_position() {
        let subject = "ab".repeat(50_000) + "c";
        let caps = find("(a|b)*c", "", &subject).unwrap();
        assert_eq!(caps[0], Some((0, subject.len())));
        assert_eq!(caps[1], Some((subject.len() - 2, subject.len() - 1)));
    }

    #[test]
    fn lookaround_failures_and_capture_rollback() {
        assert!(find("(?<=q)z", "", "xyzwxyzw").is_none());
        assert!(find("(?=q)z", "", "xyzw").is_none());
        assert_eq!(find("(?!x)z", "", "xz").unwrap()[0], Some((1, 2)));
        assert!(find("(?!z)z", "", "zz").is_none());
        let caps = find("(?=(a+))a*b\\1", "", "baaabac").unwrap();
        assert_eq!(caps[0], Some((3, 6)));
        assert_eq!(caps[1], Some((3, 4)));
        let caps = find("(?=(\\d+))\\w+x|\\w", "", "12y").unwrap();
        assert_eq!(caps[0], Some((0, 1)));
        assert_eq!(caps[1], None);
        let caps = find("(a)|b", "", "b").unwrap();
        assert_eq!(caps[1], None);
        let caps = find("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac").unwrap();
        assert_eq!(caps[0], Some((0, 10)));
        assert_eq!(caps[2], Some((8, 10)));
        assert_eq!(caps[3], Some((8, 9)));
        assert_eq!(caps[4], None);
        assert_eq!(caps[5], Some((9, 10)));
    }

    #[test]
    fn lazy_run_does_not_scan_whole_subject() {
        let subject = "a1".to_string() + &"x".repeat(200_000);
        assert_eq!(find("a.*?\\d", "g", &subject).unwrap()[0], Some((0, 2)));
        assert_eq!(find("a.*?(\\d)y|a", "", "a1x2y").unwrap()[0], Some((0, 5)));
    }
}
