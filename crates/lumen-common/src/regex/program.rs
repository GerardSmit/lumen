//! The compiled program and the [`Regex`] that owns it.

use super::charclass::{CharClass, Flavor, PreMap};
use super::compile::compile_program;
use super::fold::{fold_eq, CaseFold};
use super::ir::Node;
use crate::search::Needle;
use alloc::{boxed::Box, rc::Rc, string::String, vec, vec::Vec};

/// Which language's matching rules the program follows where they differ: line terminators,
/// `$`, unset back references, and repeat-iteration semantics.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Dialect {
    #[default]
    Js,
    Python,
}

/// Matching options fixed when a [`Regex`] is built.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub ignore_case: bool,
    pub multiline: bool,
    pub dotall: bool,
    pub fold: CaseFold,
    pub dialect: Dialect,
}

impl Options {
    /// Python `str` pattern defaults: Unicode case folding and Python's anchors and repeats.
    pub fn python() -> Options {
        Options {
            ignore_case: false,
            multiline: false,
            dotall: false,
            fold: CaseFold::Python,
            dialect: Dialect::Python,
        }
    }
}

#[derive(Clone)]
pub(super) enum Inst {
    Char(u32),
    Any,
    Class(Rc<CharClass>),
    Save(usize),
    Split(usize, usize),
    Jmp(usize),
    Match,
    AssertStart,
    AssertEnd,
    AssertStartText,
    AssertEndText,
    AssertStartLine,
    AssertEndLine,
    WordBoundary(bool, Flavor),
    Backref(usize),
    BackrefMapped(usize, PreMap),
    /// Record `group` as the last one closed (Python dialect; stored in the slot after the
    /// last real group so backtracking undoes it like a capture).
    SetLast(usize),
    /// Matches via whichever of the groups captured (duplicate named groups).
    BackrefAlt(Rc<Vec<usize>>),
    /// Reset capture slots for groups `lo..=hi` at the start of a quantifier iteration.
    ClearCaps(usize, usize),
    Look {
        negate: bool,
        prog: Rc<Vec<Inst>>,
    },
    /// The body must match text ending at the current position.
    LookBehind {
        negate: bool,
        prog: Rc<Vec<Inst>>,
    },
    /// A fixed-width lookbehind: the body runs forward from `width` elements back.
    LookBack {
        negate: bool,
        width: usize,
        prog: Rc<Vec<Inst>>,
    },
    /// Runs the body once and continues from where it ended, discarding its alternatives.
    Atomic(Rc<Vec<Inst>>),
    /// Continue when the group has captured, else jump to the second operand.
    CondGroup(usize, usize),
    /// A repeated single-character matcher (`a*`, `\w+`, `.{2,5}`, `\p{L}+`). Consumed iteratively so
    /// a long run doesn't recurse once per character (which overflows the backtracking depth limit).
    Many {
        rep: Rep,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    /// Inline modifiers: push a new `(icase, multiline, dotall)` flag set for the group body
    /// (`Some` = add/remove, `None` = inherit), then `PopFlags` restores it.
    PushFlags(Option<bool>, Option<bool>, Option<bool>),
    PopFlags,
    /// `SetMark` records the position entering an optional quantifier iteration;
    /// `CheckProgress` FAILS (forcing backtracking into the body or out of the loop) when the
    /// iteration consumed nothing (the ECMAScript rule).
    SetMark(usize),
    CheckProgress(usize),
    /// The Python rule: an iteration that consumed nothing keeps its captures and leaves the
    /// loop by jumping to the second operand.
    ExitIfEmpty(usize, usize),
}

/// A single-codepoint matcher, for the `Inst::Many` fast path.
#[derive(Clone)]
pub(super) enum Rep {
    Char(u32),
    Any,
    Class(Rc<CharClass>),
}

/// What the compiled program says about how a match can begin.
pub(super) enum FirstFilter {
    /// No usable information — the scan tries every position.
    None,
    /// Every path first asserts the start of input: a match can only begin at position 0, so
    /// one attempt decides the whole scan.
    Anchored,
    /// Every path begins by consuming one element matching one of these atoms; positions whose
    /// element matches none can be skipped without entering the backtracker. The predicate is a
    /// superset of what the matcher accepts, so a pass is never wrong — only a reject is binding.
    Atoms(Vec<Rep>),
}

/// Compute the [`FirstFilter`] by ε-walking the program from its entry: through saves, jumps,
/// splits, capture clears and marks, collecting the first thing each path does. A successful
/// zero-width assertion or lookaround consumes nothing, so the atom after it is still required
/// at the same position; the matcher checks the assertion at each candidate. Anything not
/// modelled (start anchors mixed with atoms, backrefs, atomic and conditional groups, inline
/// flags, or an ε-reachable `Match` — an empty-matchable pattern) disables the filter.
fn first_filter(prog: &[Inst], multiline: bool) -> FirstFilter {
    let mut atoms: Vec<Rep> = Vec::new();
    let mut asserts = 0usize;
    let mut line_sensitive = false;
    let mut stack = vec![0usize];
    let mut seen = vec![false; prog.len()];
    while let Some(pc) = stack.pop() {
        if seen[pc] {
            continue;
        }
        seen[pc] = true;
        match &prog[pc] {
            Inst::Save(_)
            | Inst::ClearCaps(..)
            | Inst::SetMark(_)
            | Inst::AssertEnd
            | Inst::AssertEndText
            | Inst::AssertStartLine
            | Inst::AssertEndLine
            | Inst::WordBoundary(..)
            | Inst::Look { .. }
            | Inst::LookBehind { .. }
            | Inst::LookBack { .. } => stack.push(pc + 1),
            Inst::Jmp(t) => stack.push(*t),
            Inst::Split(a, b) => {
                stack.push(*a);
                stack.push(*b);
            }
            Inst::Char(c) => atoms.push(Rep::Char(*c)),
            Inst::Any => atoms.push(Rep::Any),
            Inst::Class(cc) => atoms.push(Rep::Class(cc.clone())),
            Inst::Many { rep, min, .. } => {
                atoms.push(rep.clone());
                if *min == 0 {
                    stack.push(pc + 1); // may consume nothing — the next inst also "begins" a path
                }
            }
            Inst::AssertStart => {
                asserts += 1;
                line_sensitive |= multiline;
            }
            Inst::AssertStartText => asserts += 1,
            _ => return FirstFilter::None,
        }
    }
    if asserts > 0 {
        if atoms.is_empty() && !line_sensitive {
            FirstFilter::Anchored
        } else {
            FirstFilter::None
        }
    } else if !atoms.is_empty() {
        FirstFilter::Atoms(atoms)
    } else {
        FirstFilter::None
    }
}

/// A compiled regular expression.
pub struct Regex {
    pub(super) prog: Vec<Inst>,
    pub(super) nmarks: usize,
    /// Start-position prescan derived from the program (see [`first_filter`]): lets the scan
    /// skip positions that cannot begin a match instead of running the backtracker at each.
    pub(super) first: FirstFilter,
    /// Up to three possible first bytes, only for input consisting entirely of bytes.
    pub(super) starts: Option<Starts>,
    pub(super) literal: Option<(Needle, Required)>,
    /// The program consists of a single greedy, nonempty run whose byte table is exact.
    pub(super) byte_run: bool,
    /// [`FirstFilter::Atoms`] baked into a byte-indexed table (elements < 256): the scan loop
    /// becomes one load per position.
    pub(super) first_lut: Option<Box<[bool; 256]>>,
    /// The program opens with an unbounded `C*` / `C{m,}` outside every group. A
    /// failed attempt at `s` then already tried every continuation an attempt at `s' ∈ (s, e)`
    /// could reach (`e` = end of the `C` run at `s`): the run's end choices from `s'` are a subset
    /// of those from `s`, and the continuation depends only on its position and its own
    /// captures, never on group 0's start. So the scan resumes at `e`, keeping `\w+@x`-style
    /// scans linear instead of quadratic per run. A lazy run followed by
    /// a required literal tries the same continuations in reverse order.
    pub(super) lead_run: Option<Rep>,
    pub(super) options: Options,
    pub ngroups: usize,
    /// Capture slots the matcher allocates: two per group (group 0 included), plus two more in
    /// the Python dialect for the last-closed-group record.
    pub(super) nslots: usize,
    /// Named groups paired with their capture index.
    pub names: Vec<(String, usize)>,
    #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
    pub(super) natives: super::native::Natives,
}

impl Regex {
    /// Compile `node`, whose capture groups are numbered `1..=ngroups`.
    pub fn build(
        node: Node,
        ngroups: usize,
        names: Vec<(String, usize)>,
        options: Options,
    ) -> Result<Regex, String> {
        let (prog, nmarks) = compile_program(&node, ngroups, options.dialect)?;
        let first = first_filter(&prog, options.multiline);
        let literal = if options.ignore_case { None } else { required(&prog, ngroups) };
        let byte_run = ngroups == 0 && matches!(prog.as_slice(), [
            Inst::Save(0),
            Inst::Many { rep: Rep::Char(_) | Rep::Class(_), min: 1, max: None, greedy: true },
            Inst::Save(1),
            Inst::Match,
        ]);
        let lead_run = match prog.get(1) {
            Some(Inst::Many { rep, max: None, greedy, .. })
                if *greedy || matches!(literal, Some((_, Required::AfterRun))) => Some(rep.clone()),
            _ => None,
        };
        let mut re = Regex {
            nmarks,
            first,
            starts: None,
            literal,
            byte_run,
            first_lut: None,
            lead_run,
            prog,
            options,
            ngroups,
            nslots: 2 * (ngroups + 1)
                + if options.dialect == Dialect::Python {
                    2
                } else {
                    0
                },
            names,
            #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
            natives: super::native::Natives::new(node),
        };
        if let FirstFilter::Atoms(atoms) = &re.first {
            let mut lut = Box::new([false; 256]);
            for (c, slot) in lut.iter_mut().enumerate() {
                *slot = re.first_matches(atoms, c as u32);
            }
            re.starts = Starts::of(&lut);
            re.first_lut = Some(lut);
        }
        Ok(re)
    }

    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Whether a cache can keep this program within an instruction budget.
    /// A short source can still expand into a very large counted repeat.
    pub fn fits_instructions(&self, budget: usize) -> bool {
        fn remaining(prog: &[Inst], budget: usize) -> Option<usize> {
            let mut left = budget.checked_sub(prog.len())?;
            for inst in prog {
                match inst {
                    Inst::Atomic(inner) | Inst::Look { prog: inner, .. } | Inst::LookBehind { prog: inner, .. }
                    | Inst::LookBack { prog: inner, .. } => left = remaining(inner, left)?,
                    _ => {}
                }
            }
            Some(left)
        }
        remaining(&self.prog, budget).is_some()
    }

    /// Whether a match is one text, always the same, for which a search is all it takes.
    pub fn is_text(&self) -> bool {
        matches!(self.literal, Some((_, Required::Whole)))
    }

    /// The pattern as a code generator takes it.
    #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
    pub fn form(&self) -> Option<super::form::Form> {
        self.natives.form(self.ngroups, &self.options)
    }

    /// Have `maker` make machine code for it when it is worth that; without one it never gets any.
    #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
    pub fn with_maker(mut self, maker: Option<super::native::Maker>) -> Regex {
        self.natives.maker = maker;
        self
    }

    /// Have the code `entry` match inputs of `width`.
    ///
    /// # Safety
    /// It was made from the [`Regex::form`] of a pattern like this one for that width, and stays for as long as this.
    #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
    pub unsafe fn with_code(self, width: super::native::Width, entry: super::native::Entry) -> Regex {
        self.natives.give(width, entry, self.ngroups, &self.options);
        self
    }

    /// Whether a match could begin with element `c` — the [`FirstFilter::Atoms`] predicate.
    /// Deliberately a superset of what the matcher accepts (e.g. `Any` only excludes `\n`), so a
    /// pass costs a wasted attempt at worst; only a reject skips work.
    pub(super) fn first_matches(&self, atoms: &[Rep], c: u32) -> bool {
        let o = &self.options;
        atoms.iter().any(|rep| match rep {
            Rep::Char(ch) => *ch == c || (o.ignore_case && fold_eq(o.fold, c, *ch)),
            Rep::Any => o.dotall || c != '\n' as u32,
            Rep::Class(cc) => cc.matches(c, o.ignore_case, o.fold),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Starts {
    One(u8),
    Two(u8, u8),
    Three(u8, u8, u8),
}

impl Starts {
    fn of(lut: &[bool; 256]) -> Option<Self> {
        let mut bytes = (0..=u8::MAX).filter(|&b| lut[b as usize]);
        let a = bytes.next()?;
        let Some(b) = bytes.next() else { return Some(Self::One(a)) };
        let Some(c) = bytes.next() else { return Some(Self::Two(a, b)) };
        bytes.next().is_none().then_some(Self::Three(a, b, c))
    }

    pub(super) fn find(self, bytes: &[u8]) -> Option<usize> {
        match self {
            Self::One(a) => crate::search::memchr(a, bytes),
            Self::Two(a, b) => crate::search::memchr2(a, b, bytes),
            Self::Three(a, b, c) => crate::search::memchr3(a, b, c, bytes),
        }
    }
}

pub(super) enum Required {
    Whole,
    At(usize),
    AfterRun,
}

fn required(prog: &[Inst], groups: usize) -> Option<(Needle, Required)> {
    // The program has group-zero saves around its body and a final Match.
    let body = &prog[1..prog.len() - 2];
    let bytes = |part: &[Inst]| part.iter().map(|inst| match inst {
        Inst::Char(c) if *c < 256 => Some(*c as u8),
        _ => None,
    }).collect::<Option<Vec<_>>>();
    if groups == 0 && !body.is_empty() {
        if let Some(text) = bytes(body) { return Some((Needle::new(&text), Required::Whole)); }
    }
    // A leading unbounded run has no fixed width. Search for the literal
    // immediately after it and walk back over that run only. The literal
    // must occur even if the run can be empty or prefers its shortest end.
    if let [Inst::Many { max: None, .. }, rest @ ..] = body {
        let n = rest.iter().take_while(|i| matches!(i, Inst::Char(c) if *c < 256)).count();
        if n != 0 { return Some((Needle::new(&bytes(&rest[..n])?), Required::AfterRun)); }
    }
    let needed = super::form::Needed::prefix(body)?;
    if needed.least == 0 && needed.text.len() == 1 { return None; }
    Some((Needle::new(&needed.text), Required::At(needed.least as usize)))
}
