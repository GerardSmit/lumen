//! A pattern as a code generator takes it: the tree with the options applied, the elements that each
//! place accepts as a set, and what is known of each part.

use super::charclass::{Builtin, BuiltinSet, CharClass, Flavor, PreMap};
use super::compile::reverse_node;
use super::fold::{fold_eq, fold_orbit, is_line_terminator_u32, py_any_variant, CaseFold};
use super::ir::Node;
use super::program::{Dialect, Inst, Options};
use alloc::{boxed::Box, vec, vec::Vec};

/// No limit.
pub const MANY: u32 = u32::MAX;
/// The most parts of a pattern that code is made for.
const MAX_PARTS: usize = 3000;
/// The most parts that the rounds of a repeat become when each gets its own.
const MAX_COPIES: usize = 24;
const LAST: u32 = u32::MAX;

/// A set of elements below 256, a bit each.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Near(pub [u64; 4]);

impl Near {
    pub const NONE: Near = Near([0; 4]);
    pub const ALL: Near = Near([!0; 4]);

    pub fn of(mut has: impl FnMut(u32) -> bool) -> Near {
        let mut set = Near::NONE;
        for c in (0..256).filter(|&c| has(c)) {
            set.0[c as usize / 64] |= 1 << (c % 64);
        }
        set
    }

    pub fn has(self, c: u32) -> bool {
        c < 256 && self.0[c as usize / 64] >> (c % 64) & 1 != 0
    }

    pub fn or(self, other: Near) -> Near {
        Near(core::array::from_fn(|k| self.0[k] | other.0[k]))
    }

    pub fn and(self, other: Near) -> Near {
        Near(core::array::from_fn(|k| self.0[k] & other.0[k]))
    }

    pub fn others(self) -> Near {
        Near(self.0.map(|w| !w))
    }

    pub fn len(self) -> u32 {
        self.0.iter().map(|w| w.count_ones()).sum()
    }

    pub fn is_empty(self) -> bool {
        self == Near::NONE
    }

    pub fn iter(self) -> impl Iterator<Item = u32> {
        (0..256).filter(move |&c| self.has(c))
    }
}

/// The elements from 256 on that a place accepts.
#[derive(Clone)]
pub enum Far {
    None,
    All,
    /// In order, and none next to another.
    Ranges(Box<[(u32, u32)]>),
    /// Only the class itself can tell.
    Class(Box<Members>),
}

pub struct Members {
    class: CharClass,
    icase: bool,
    fold: CaseFold,
}

impl Clone for Members {
    fn clone(&self) -> Members {
        Members { class: self.class.duplicate(), ..*self }
    }
}

/// The elements a place accepts.
#[derive(Clone)]
pub struct Set {
    pub near: Near,
    pub far: Far,
}

impl Set {
    pub fn has(&self, c: u32) -> bool {
        if c < 256 {
            return self.near.has(c);
        }
        match &self.far {
            Far::None => false,
            Far::All => true,
            Far::Ranges(ranges) => {
                let k = ranges.partition_point(|&(_, hi)| hi < c);
                ranges.get(k).is_some_and(|&(lo, _)| lo <= c)
            }
            Far::Class(m) => m.class.matches(c, m.icase, m.fold),
        }
    }

    fn of_ranges(near: Near, ranges: Vec<(u32, u32)>) -> Set {
        let far = match &ranges[..] {
            [] => Far::None,
            [(256, LAST)] => Far::All,
            _ => Far::Ranges(ranges.into()),
        };
        Set { near, far }
    }

    /// The elements of both, when that can be told.
    fn with(&self, other: &Set) -> Option<Set> {
        let far = match (&self.far, &other.far) {
            (Far::None, x) | (x, Far::None) => x.clone(),
            (Far::All, _) | (_, Far::All) => Far::All,
            (Far::Ranges(a), Far::Ranges(b)) => {
                let all = joined(a.iter().chain(b.iter()).copied().collect());
                return Some(Set::of_ranges(self.near.or(other.near), all));
            }
            _ => return None,
        };
        Some(Set { near: self.near.or(other.near), far })
    }

    pub fn starts(&self) -> Starts {
        Starts { near: self.near, far: !matches!(self.far, Far::None) }
    }
}

/// `ranges` in order, those that meet as one.
fn joined(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        match out.last_mut() {
            Some((_, end)) if lo <= end.saturating_add(1) => *end = hi.max(*end),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// What of 256 and up is not in `ranges`, which are in order.
fn others(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut next = 256;
    for &(lo, hi) in ranges {
        if lo > next {
            out.push((next, lo - 1));
        }
        if hi == LAST {
            return out;
        }
        next = hi + 1;
    }
    out.push((next, LAST));
    out
}

/// More than the elements something can begin with, not less.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Starts {
    pub near: Near,
    pub far: bool,
}

impl Starts {
    pub const NONE: Starts = Starts { near: Near::NONE, far: false };
    pub const ALL: Starts = Starts { near: Near::ALL, far: true };

    pub fn or(self, other: Starts) -> Starts {
        Starts { near: self.near.or(other.near), far: self.far || other.far }
    }

    pub fn meets(self, other: Starts) -> bool {
        self.far && other.far || !self.near.and(other.near).is_empty()
    }

    /// Whether `set` has each of them.
    pub fn within(self, set: &Set) -> bool {
        self.near.and(set.near) == self.near && (!self.far || matches!(set.far, Far::All))
    }
}

/// How a back reference compares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Like {
    Same,
    Fold(CaseFold),
    Map(PreMap),
}

impl Like {
    pub fn same(self, a: u32, b: u32) -> bool {
        match self {
            Like::Same => a == b,
            Like::Fold(fold) => fold_eq(fold, a, b),
            Like::Map(pre) => pre.apply(a) == pre.apply(b),
        }
    }
}

/// A place that takes no element.
pub enum Edge {
    Start,
    End,
    /// The start, or behind one of these.
    StartOf(Set),
    /// The end, or ahead of one of these.
    EndOf(Set),
    /// The end, or ahead of this one when it is the last.
    EndBut(u32),
    /// Between one of these and none, or (`false`) anywhere else.
    Word(bool, Set),
}

/// Where the body of a look begins, and which way it goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Toward {
    Ahead,
    /// From here back, its parts from the last to the first.
    Behind,
    /// Ahead, from so many elements back.
    From(u32),
}

pub enum What {
    Empty,
    One(Set),
    Seq(Vec<Part>),
    /// The first that what follows matches behind.
    Either(Vec<Part>),
    Group(u32, Box<Part>),
    Repeat { body: Box<Part>, min: u32, max: u32, greedy: bool },
    Edge(Edge),
    /// What the first of these groups that is set matched.
    Same(Vec<u32>, Like),
    Look { not: bool, toward: Toward, body: Box<Part> },
    /// The first way the body matches, whatever follows.
    Atomic(Box<Part>),
    /// The first if the group is set, else the second.
    Given(u32, Box<[Part; 2]>),
}

pub struct Part {
    pub what: What,
    /// How many elements it takes at the least and at the most.
    pub least: u32,
    pub most: u32,
    /// Where it matches ahead of an element, that is one of these,
    pub starts: Starts,
    /// or anything that what follows matches.
    pub passes: bool,
    /// It only matches at the start of the input.
    pub anchored: bool,
    /// The first and the last of the groups in it.
    pub groups: Option<(u32, u32)>,
}

impl Part {
    fn new(what: What) -> Part {
        Part { what, least: 0, most: 0, starts: Starts::NONE, passes: true, anchored: false, groups: None }
    }

    fn one(set: Set) -> Part {
        let starts = set.starts();
        Part { least: 1, most: 1, starts, passes: false, ..Part::new(What::One(set)) }
    }

    fn joined_groups(&mut self, other: &Part) {
        self.groups = match (self.groups, other.groups) {
            (Some((a, b)), Some((c, d))) => Some((a.min(c), b.max(d))),
            (a, None) => a,
            (None, b) => b,
        };
    }

    fn seq(parts: Vec<Part>) -> Part {
        let mut flat = Vec::with_capacity(parts.len());
        for p in parts {
            match p.what {
                What::Empty => {}
                What::Seq(inner) => flat.extend(inner),
                _ => flat.push(p),
            }
        }
        if flat.len() < 2 {
            return flat.pop().unwrap_or_else(|| Part::new(What::Empty));
        }
        let mut all = Part::new(What::Empty);
        for p in &flat {
            all.anchored |= p.anchored && all.most == 0;
            all.least = all.least.saturating_add(p.least);
            all.most = all.most.saturating_add(p.most);
            if all.passes {
                all.starts = all.starts.or(p.starts);
                all.passes = p.passes;
            }
            all.joined_groups(p);
        }
        all.what = What::Seq(flat);
        all
    }

    fn either(parts: Vec<Part>) -> Part {
        let mut some: Vec<Part> = Vec::with_capacity(parts.len());
        for p in parts {
            // Of two that take one element, the second is never needed where both take it.
            if let (Some(Part { what: What::One(a), .. }), What::One(b)) = (some.last(), &p.what) {
                if let Some(set) = a.with(b) {
                    *some.last_mut().unwrap() = Part::one(set);
                    continue;
                }
            }
            some.push(p);
        }
        if some.len() < 2 {
            return some.pop().unwrap_or_else(|| Part::new(What::Empty));
        }
        let mut all = Part { least: MANY, passes: false, anchored: true, ..Part::new(What::Empty) };
        for p in &some {
            all.met(p);
        }
        all.what = What::Either(some);
        all
    }

    /// One of those that go on in the same way.
    fn met(&mut self, p: &Part) {
        self.least = self.least.min(p.least);
        self.most = self.most.max(p.most);
        self.starts = self.starts.or(p.starts);
        self.passes |= p.passes;
        self.anchored &= p.anchored;
        self.joined_groups(p);
    }

    /// This part, leaving what is known of it.
    fn taken(&mut self) -> Box<Part> {
        let what = core::mem::replace(&mut self.what, What::Empty);
        Box::new(Part { what, ..*self })
    }

    /// The same parts once more.
    fn again(&self) -> Part {
        let list = |parts: &[Part]| parts.iter().map(Part::again).collect();
        let what = match &self.what {
            What::Empty => What::Empty,
            What::One(set) => What::One(set.clone()),
            What::Seq(parts) => What::Seq(list(parts)),
            What::Either(parts) => What::Either(list(parts)),
            What::Group(g, body) => What::Group(*g, Box::new(body.again())),
            What::Repeat { body, min, max, greedy } => {
                What::Repeat { body: Box::new(body.again()), min: *min, max: *max, greedy: *greedy }
            }
            What::Edge(e) => What::Edge(match e {
                Edge::Start => Edge::Start,
                Edge::End => Edge::End,
                Edge::StartOf(set) => Edge::StartOf(set.clone()),
                Edge::EndOf(set) => Edge::EndOf(set.clone()),
                Edge::EndBut(c) => Edge::EndBut(*c),
                Edge::Word(want, set) => Edge::Word(*want, set.clone()),
            }),
            What::Same(groups, like) => What::Same(groups.clone(), *like),
            What::Look { not, toward, body } => What::Look { not: *not, toward: *toward, body: Box::new(body.again()) },
            What::Atomic(body) => What::Atomic(Box::new(body.again())),
            What::Given(g, both) => What::Given(*g, Box::new([both[0].again(), both[1].again()])),
        };
        Part { what, ..*self }
    }

    fn size(&self) -> usize {
        let all = |parts: &[Part]| parts.iter().map(Part::size).sum::<usize>();
        1 + match &self.what {
            What::Seq(parts) | What::Either(parts) => all(parts),
            What::Group(_, body) | What::Repeat { body, .. } | What::Look { body, .. } | What::Atomic(body) => body.size(),
            What::Given(_, both) => all(&both[..]),
            _ => 0,
        }
    }
}

/// A text that every match has.
#[derive(Debug, PartialEq, Eq)]
pub struct Needed {
    /// Its elements, all below 256.
    pub text: Vec<u8>,
    /// How many elements of the match there are before it, at the least and at the most.
    pub least: u32,
    pub most: u32,
}

/// How many elements a needed text has at the most, and may have before it.
const NEEDED_MOST: usize = 32;
const NEEDED_BEFORE: u32 = 256;

/// The search for the text that is needed the most: parts are seen in the order they match.
#[derive(Default)]
struct Needs {
    best: Option<Needed>,
    text: Vec<u8>,
    /// What there is before the text.
    before: (u32, u32),
    /// What was seen.
    least: u32,
    most: u32,
}

impl Needs {
    fn byte(&mut self, byte: u8) {
        if self.text.is_empty() { self.before = (self.least, self.most); }
        self.text.push(byte);
        self.took(1, 1);
        if self.text.len() == NEEDED_MOST { self.end(); }
    }

    fn see(&mut self, part: &Part) {
        match &part.what {
            What::Empty | What::Edge(_) | What::Look { .. } => {}
            What::One(Set { near, far: Far::None }) if near.len() == 1 => {
                for c in near.iter() { self.byte(c as u8); }
            }
            What::Seq(parts) => parts.iter().for_each(|p| self.see(p)),
            What::Group(_, body) | What::Atomic(body) => self.see(body),
            What::Repeat { body, min, max, .. } if *min > 0 => {
                self.see(body);
                if (*min, *max) != (1, 1) {
                    self.end();
                    self.took(body.least.saturating_mul(min - 1), body.most.saturating_mul(max - 1));
                }
            }
            _ => {
                self.end();
                self.took(part.least, part.most);
            }
        }
    }

    fn took(&mut self, least: u32, most: u32) {
        self.least = self.least.saturating_add(least);
        self.most = self.most.saturating_add(most);
    }

    fn end(&mut self) {
        let text = core::mem::take(&mut self.text);
        let (least, most) = self.before;
        // A longer text is found less often, up to a point; then one whose place is better known is of more use.
        let worth = |n: &Needed| (n.text.len().min(4), core::cmp::Reverse(n.most - n.least), n.text.len());
        let new = Needed { text, least, most };
        if !new.text.is_empty() && most <= NEEDED_BEFORE && self.best.as_ref().is_none_or(|best| worth(best) < worth(&new)) {
            self.best = Some(new);
        }
    }
}

impl Needed {
    /// Feed the same search directly from the straight-line prefix of a
    /// case-sensitive program, without building a code generator's tree.
    pub(super) fn prefix(prog: &[Inst]) -> Option<Needed> {
        let mut needs = Needs::default();
        for inst in prog {
            let width = match inst {
                Inst::Save(_) | Inst::SetLast(_) | Inst::WordBoundary(..) | Inst::Look { .. }
                | Inst::LookBehind { .. } | Inst::LookBack { .. } => continue,
                Inst::Char(c) if *c < 256 => {
                    needs.byte(*c as u8);
                    continue;
                }
                Inst::Char(_) | Inst::Any | Inst::Class(_) => 1,
                Inst::Many { min, max: Some(max), .. } if min == max => *min,
                _ => break,
            };
            needs.end();
            let Ok(width) = u32::try_from(width) else { break };
            if width > NEEDED_BEFORE { break; }
            needs.took(width, width);
            if needs.most > NEEDED_BEFORE { break; }
        }
        needs.end();
        needs.best
    }
}

/// A pattern for a code generator.
pub struct Form {
    pub root: Part,
    pub groups: u32,
    pub dialect: Dialect,
    /// The groups something refers to before it is known whether they match.
    pub early: Vec<u32>,
}

impl Form {
    /// The form of `node` under `options`, unless it is too large.
    pub fn of(node: &Node, groups: usize, options: &Options) -> Option<Form> {
        let mut early = Early { closed: Vec::new(), early: Vec::new() };
        early.see(node);
        let mut m = Maker {
            icase: options.ignore_case,
            multiline: options.multiline,
            dotall: options.dotall,
            fold: options.fold,
            dialect: options.dialect,
            back: false,
            left: MAX_PARTS,
            groups,
        };
        let root = m.part(node)?;
        Some(Form { root, groups: groups as u32, dialect: options.dialect, early: early.early })
    }

    /// The text to look for where a match is wanted.
    pub fn needed(&self) -> Option<Needed> {
        let mut needs = Needs::default();
        if !self.root.anchored {
            needs.see(&self.root);
            needs.end();
        }
        needs.best
    }

    /// Memory for each group's start and end, and for the last group that matched where that is told.
    pub fn slots(&self) -> usize {
        2 * (self.groups as usize + 1) + if self.dialect == Dialect::Python { 2 } else { 0 }
    }
}

struct Early {
    closed: Vec<u32>,
    early: Vec<u32>,
}

impl Early {
    fn refer(&mut self, group: usize) {
        let group = group as u32;
        if !self.closed.contains(&group) && !self.early.contains(&group) {
            self.early.push(group);
        }
    }

    /// Go through `node` in the order its parts match.
    fn see(&mut self, node: &Node) {
        match node {
            Node::Concat(v) | Node::Alt(v) => v.iter().for_each(|n| self.see(n)),
            Node::Group(group, inner) => {
                self.see(inner);
                self.closed.extend(group.map(|g| g as u32));
            }
            Node::LookBehind(_, inner) => self.see(&reverse_node(inner)),
            Node::Repeat(inner, ..) | Node::Look(_, inner) | Node::Atomic(inner) => self.see(inner),
            Node::LookBehindFixed { body: inner, .. } | Node::Modifier { inner, .. } => self.see(inner),
            Node::Cond { group, yes, no } => {
                self.refer(*group);
                self.see(yes);
                self.see(no);
            }
            Node::Backref(g) | Node::BackrefMapped(g, _) => self.refer(*g),
            Node::BackrefAlt(groups) => groups.iter().for_each(|&g| self.refer(g)),
            _ => {}
        }
    }
}

struct Maker {
    icase: bool,
    multiline: bool,
    dotall: bool,
    fold: CaseFold,
    dialect: Dialect,
    /// The parts match from the last to the first.
    back: bool,
    left: usize,
    groups: usize,
}

impl Maker {
    fn boxed(&mut self, node: &Node) -> Option<Box<Part>> {
        self.part(node).map(Box::new)
    }

    fn part(&mut self, node: &Node) -> Option<Part> {
        self.left = self.left.checked_sub(1)?;
        Some(match node {
            Node::Empty => Part::new(What::Empty),
            Node::Char(c) => Part::one(self.char(*c)),
            Node::Any => Part::one(self.any()),
            Node::Class(class) => Part::one(self.class(class)),
            Node::Concat(v) => Part::seq(v.iter().map(|n| self.part(n)).collect::<Option<_>>()?),
            Node::Alt(v) => Part::either(v.iter().map(|n| self.part(n)).collect::<Option<_>>()?),
            Node::Group(None, inner) => self.part(inner)?,
            Node::Group(Some(g), inner) => {
                let mut body = self.part(inner)?;
                let g = *g as u32;
                let groups = body.groups.map_or((g, g), |(a, b)| (a.min(g), b.max(g)));
                Part { groups: Some(groups), what: What::Group(g, body.taken()), ..body }
            }
            Node::Repeat(inner, min, max, greedy) => {
                let body = self.part(inner)?;
                let min = (*min).min(MANY as usize - 1) as u32;
                let max = max.map_or(MANY, |m| m.min(MANY as usize - 1) as u32);
                self.repeat(body, min, max, *greedy)?
            }
            Node::Start if self.multiline => self.edge(Edge::StartOf(self.lines())),
            Node::Start | Node::StartText => self.edge(Edge::Start),
            Node::End => match self.dialect {
                _ if self.multiline => self.edge(Edge::EndOf(self.lines())),
                Dialect::Js => self.edge(Edge::End),
                Dialect::Python => self.edge(Edge::EndBut(0x0A)),
            },
            Node::EndText => self.edge(Edge::End),
            Node::StartLine => self.edge(Edge::StartOf(self.lines())),
            Node::EndLine => self.edge(Edge::EndOf(self.lines())),
            Node::WordB(want, flavor) => self.edge(Edge::Word(*want, self.word(*flavor))),
            Node::NamedBackref(_) => Part::new(What::Empty),
            Node::Backref(g) => self.same(core::slice::from_ref(g), None),
            Node::BackrefMapped(g, pre) => self.same(core::slice::from_ref(g), Some(Like::Map(*pre))),
            Node::BackrefAlt(groups) => self.same(groups, None),
            Node::Look(not, inner) => self.look(*not, Toward::Ahead, inner)?,
            Node::LookBehind(not, inner) => self.look(*not, Toward::Behind, &reverse_node(inner))?,
            Node::LookBehindFixed { negate, width, body } => {
                self.look(*negate, Toward::From(u32::try_from(*width).ok()?), body)?
            }
            Node::Atomic(inner) => {
                let mut body = self.part(inner)?;
                Part { what: What::Atomic(body.taken()), ..body }
            }
            Node::Cond { group, yes, no } => {
                let both = [self.part(yes)?, self.part(no)?];
                let mut all = Part { least: MANY, passes: false, anchored: true, ..Part::new(What::Empty) };
                both.iter().for_each(|p| all.met(p));
                all.what = What::Given(*group as u32, Box::new(both));
                all
            }
            Node::Modifier { add, remove, inner } => {
                let old = (self.icase, self.multiline, self.dotall);
                self.icase = (old.0 || add.0) && (add.0 || !remove.0);
                self.multiline = (old.1 || add.1) && (add.1 || !remove.1);
                self.dotall = (old.2 || add.2) && (add.2 || !remove.2);
                let part = self.part(inner);
                (self.icase, self.multiline, self.dotall) = old;
                part?
            }
        })
    }

    fn same(&self, groups: &[usize], like: Option<Like>) -> Part {
        let there: Vec<u32> = groups.iter().filter(|&&g| g != 0 && g <= self.groups).map(|&g| g as u32).collect();
        // A group that there is none of matches nothing.
        if there.is_empty() {
            return Part::new(What::Empty);
        }
        let like = like.unwrap_or(if self.icase { Like::Fold(self.fold) } else { Like::Same });
        Part { most: MANY, starts: Starts::ALL, ..Part::new(What::Same(there, like)) }
    }

    fn look(&mut self, not: bool, toward: Toward, inner: &Node) -> Option<Part> {
        let back = core::mem::replace(&mut self.back, toward == Toward::Behind);
        let body = self.boxed(inner);
        self.back = back;
        let body = body?;
        let mut look = Part { groups: body.groups, ..Part::new(What::Empty) };
        if !not && !back && toward == Toward::Ahead && !body.passes {
            (look.starts, look.passes) = (body.starts, false);
        }
        look.what = What::Look { not, toward, body };
        Some(look)
    }

    fn edge(&self, edge: Edge) -> Part {
        // What it says about the element ahead, which is the one before it when going back.
        let ahead = match &edge {
            Edge::Start if self.back => Some(Starts::NONE),
            Edge::StartOf(set) if self.back => Some(set.starts()),
            Edge::End if !self.back => Some(Starts::NONE),
            Edge::EndOf(set) if !self.back => Some(set.starts()),
            Edge::EndBut(c) if !self.back => Some(Starts { near: Near::of(|x| x == *c), far: false }),
            _ => None,
        };
        let anchored = matches!(edge, Edge::Start);
        let part = Part { anchored, ..Part::new(What::Edge(edge)) };
        match ahead {
            Some(starts) => Part { starts, passes: false, ..part },
            None => part,
        }
    }

    fn repeat(&mut self, body: Part, min: u32, max: u32, greedy: bool) -> Option<Part> {
        if max == 0 || matches!(body.what, What::Empty) {
            // Its groups stay unset, as they are from the start.
            return Some(Part::new(What::Empty));
        }
        if (min, max) == (1, 1) {
            return Some(body);
        }
        // A round that is not needed and takes nothing does not count in ECMAScript.
        let counts = min == max || body.least > 0 || self.dialect == Dialect::Python;
        let once = body.groups.is_none() || (min, max) == (0, 1);
        if max != MANY && counts && once && !matches!(body.what, What::One(_)) {
            let (size, rounds) = (body.size(), max as usize);
            if rounds == 1 || size.saturating_mul(rounds) <= MAX_COPIES {
                self.left = self.left.checked_sub(size * (rounds - 1))?;
                return Some(self.rounds(body, min, max, greedy));
            }
        }
        let most = if body.most == 0 {
            0
        } else if max == MANY || body.most == MANY {
            MANY
        } else {
            body.most.saturating_mul(max)
        };
        Some(Part {
            least: body.least.saturating_mul(min),
            most,
            starts: body.starts,
            passes: body.passes || min == 0,
            anchored: body.anchored && min != 0,
            groups: body.groups,
            what: What::Repeat { body: Box::new(body), min, max, greedy },
        })
    }

    /// `body` so often, each round on its own: those there may be are each in the one before.
    fn rounds(&self, body: Part, min: u32, max: u32, greedy: bool) -> Part {
        let mut all = Part::new(What::Empty);
        for k in (0..max).rev() {
            all = Part::seq(vec![body.again(), all]);
            if k >= min {
                let none = Part::new(What::Empty);
                all = Part::either(if greedy { vec![all, none] } else { vec![none, all] });
            }
        }
        all
    }

    fn lines(&self) -> Set {
        match self.dialect {
            Dialect::Js => Set::of_ranges(Near::of(is_line_terminator_u32), vec![(0x2028, 0x2029)]),
            Dialect::Python => Set { near: Near::of(|c| c == 0x0A), far: Far::None },
        }
    }

    fn any(&self) -> Set {
        if self.dotall {
            return Set { near: Near::ALL, far: Far::All };
        }
        let lines = self.lines();
        let far = match &lines.far {
            Far::Ranges(ranges) => others(ranges),
            _ => others(&[]),
        };
        Set::of_ranges(lines.near.others(), far)
    }

    fn char(&self, c: u32) -> Set {
        if !self.icase {
            let far = if c < 256 { Vec::new() } else { vec![(c, c)] };
            return Set::of_ranges(Near::of(|x| x == c), far);
        }
        let near = Near::of(|x| fold_eq(self.fold, x, c));
        let mut far: Vec<(u32, u32)> = variants(c).into_iter().filter(|&x| x >= 256 && fold_eq(self.fold, x, c)).map(|x| (x, x)).collect();
        far.sort_unstable();
        Set::of_ranges(near, joined(far))
    }

    /// What `\b` takes for a character of a word.
    fn word(&self, flavor: Flavor) -> Set {
        let word = Builtin::new(BuiltinSet::Word, false, flavor);
        let has = |c| word.matches(c, self.icase, self.fold);
        if flavor == Flavor::PyUnicode {
            let members = Members { class: CharClass::new().with_builtin(word), icase: false, fold: self.fold };
            return Set { near: Near::of(has), far: Far::Class(Box::new(members)) };
        }
        // The two that are variants of an ASCII letter.
        Set::of_ranges(Near::of(has), [0x17F, 0x212A].into_iter().filter(|&c| has(c)).map(|c| (c, c)).collect())
    }

    fn class(&self, class: &CharClass) -> Set {
        let near = Near::of(|c| class.matches(c, self.icase, self.fold));
        match self.far_ranges(class) {
            Some(ranges) => Set::of_ranges(near, ranges),
            None => {
                let members = Members { class: class.duplicate(), icase: self.icase, fold: self.fold };
                Set { near, far: Far::Class(Box::new(members)) }
            }
        }
    }

    /// The elements from 256 on that `class` has, when they are easy to tell.
    fn far_ranges(&self, class: &CharClass) -> Option<Vec<(u32, u32)>> {
        if class.pre.is_some() || !class.props.is_empty() || !class.upper_ranges.is_empty() {
            return None;
        }
        // No element from 128 on is a variant of one below without `u`.
        let plain = !self.icase || self.fold == CaseFold::Legacy && class.ranges.iter().all(|&(_, hi)| hi < 128);
        if !plain {
            return None;
        }
        let mut far: Vec<(u32, u32)> = class.ranges.iter().filter(|r| r.1 >= 256).map(|&(lo, hi)| (lo.max(256), hi)).collect();
        for b in &class.builtins {
            let has: &[(u32, u32)] = match (b.set, b.flavor) {
                (BuiltinSet::Digit | BuiltinSet::Word, Flavor::Js | Flavor::PyAscii) | (BuiltinSet::Space, Flavor::PyAscii) => &[],
                (BuiltinSet::Space, Flavor::Js) => {
                    &[(0x1680, 0x1680), (0x2000, 0x200A), (0x2028, 0x2029), (0x202F, 0x202F), (0x205F, 0x205F), (0x3000, 0x3000), (0xFEFF, 0xFEFF)]
                }
                _ => return None,
            };
            if b.negated {
                far.extend(others(has));
            } else {
                far.extend_from_slice(has);
            }
        }
        let far = joined(far);
        Some(if class.negate { others(&far) } else { far })
    }
}

/// All that `c` can be equal to when case does not count, and maybe more.
fn variants(c: u32) -> Vec<u32> {
    let mut all = vec![c];
    if let Some(c) = char::from_u32(c) {
        all.extend(c.to_lowercase().chain(c.to_uppercase()).map(|c| c as u32));
    }
    for k in 0..all.len() {
        let x = all[k];
        all.extend(fold_orbit(x));
        py_any_variant(x, |v| {
            all.push(v);
            false
        });
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regex::{canonicalize_legacy, fold_canon, js, py_fold};
    use std::collections::HashMap;

    #[test]
    fn a_needed_text_is_in_every_match() {
        let needed = |pattern: &str, flags: &str| {
            let re = js::compile(pattern.chars().collect(), &js::Flags::parse(flags).unwrap()).unwrap();
            let form = re.form().unwrap();
            form.needed().map(|n| (String::from_utf8(n.text).unwrap(), n.least, n.most))
        };
        let is = |text: &str, least, most| Some((text.into(), least, most));
        assert_eq!(needed(r#"(^|[^\\])\"\\\/Qngr\((-?[0-9]+)\)"#, ""), is("\"\\/Qngr(", 0, 1));
        assert_eq!(needed("ab+c", ""), is("ab", 0, 0));
        assert_eq!(needed("(?:ab){2}c", ""), is("ababc", 0, 0));
        assert_eq!(needed("a(?:bc|bd)e", ""), is("a", 0, 0));
        assert_eq!(needed("x?y{0,3}(foo)(?=z)bar", ""), is("foobar", 0, 4));
        assert_eq!(needed("[ab]*foobar", ""), None);
        assert_eq!(needed("[ab]*|foobar", ""), None);
        assert_eq!(needed("^foobar", ""), None);
        assert_eq!(needed("^foobar", "m"), is("foobar", 0, 0));
        assert_eq!(needed("foo-1", "i"), is("-1", 3, 3));
        assert_eq!(needed("(?:foobar)?", ""), None);
    }

    #[test]
    fn variants_are_all_that_is_equal_but_for_case() {
        for fold in [CaseFold::Legacy, CaseFold::Full, CaseFold::Python, CaseFold::PythonAscii] {
            let mut same: HashMap<u32, Vec<u32>> = HashMap::new();
            for c in '\0'..=char::MAX {
                let u = c as u32;
                let key = match fold {
                    CaseFold::Legacy => canonicalize_legacy(c) as u32,
                    CaseFold::Full => fold_canon(u),
                    CaseFold::Python => py_fold(u),
                    CaseFold::PythonAscii => u32::from(c.to_ascii_lowercase()),
                };
                same.entry(key).or_default().push(u);
            }
            for all in same.values().filter(|all| all.len() > 1) {
                for &c in all {
                    let known = variants(c);
                    for &x in all {
                        assert!(fold_eq(fold, c, x) && known.contains(&x), "{fold:?}: {c:X} and {x:X}");
                    }
                }
            }
        }
    }
}
