//! Random patterns match the same with code and without.

use super::{maker, Form, JitMode, Links, Width};
use lumen_common::regex::{Builtin, BuiltinSet, CaseFold, CharClass, Dialect, ExecOptions, Flavor, Mode, Node, Options, PreMap, Regex};
use std::panic::{catch_unwind, AssertUnwindSafe};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
    fn odds(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// Elements that have variants, end lines, or are next to a limit.
const NEAR: &[u32] = &[0x61, 0x61, 0x61, 0x62, 0x62, 0x41, 0x6B, 0x4B, 0x73, 0x5F, 0x20, 0x0A, 0x30, 0x2D, 0x7F];
const WIDE: &[u32] = &[0xE9, 0xC9, 0xB5, 0xFF, 0xDF, 0x100, 0x101, 0x17F, 0x212A, 0x2028, 0x3BC, 0x39C, 0x3000, 0xFEFF];
const FAR: &[u32] = &[0x1F600, 0x10400, 0x10428];
static LETTERS: &[(u32, u32)] = &[(0x41, 0x5A), (0x61, 0x7A), (0xC0, 0xFF), (0x100, 0x17F), (0x391, 0x3C9), (0x10400, 0x1044F)];

struct Patterns {
    random: Random,
    options: Options,
    groups: usize,
    /// All groups there will be, for references to those that are still to come.
    most: usize,
    wide: bool,
    /// The elements that the pattern names.
    named: Vec<u32>,
}

impl Patterns {
    fn python(&self) -> bool {
        self.options.dialect == Dialect::Python
    }

    fn char(&mut self) -> u32 {
        let r = &mut self.random;
        let c = match r.below(12) {
            0..2 if self.wide => r.of(WIDE),
            2 if self.wide => r.of(FAR),
            _ => r.of(NEAR),
        };
        self.named.push(c);
        c
    }

    fn flavor(&mut self) -> Flavor {
        if !self.python() {
            return Flavor::Js;
        }
        self.random.of(&[Flavor::PyUnicode, Flavor::PyAscii])
    }

    fn class(&mut self) -> CharClass {
        let mut class = CharClass::new().negated(self.random.odds(3));
        for _ in 0..1 + self.random.below(3) {
            match self.random.below(6) {
                0..3 => {
                    let (a, b) = (self.char(), self.char());
                    class.ranges.push(if self.random.odds(2) { (a, a) } else { (a.min(b), a.max(b)) });
                }
                3..5 => {
                    let (set, flavor) = (self.random.of(&[BuiltinSet::Digit, BuiltinSet::Word, BuiltinSet::Space]), self.flavor());
                    class.builtins.push(Builtin::new(set, self.random.odds(3), flavor));
                }
                _ if self.python() => class.upper_ranges.push((0x41, 0x4B)),
                _ => class.props.push((self.random.odds(3), LETTERS)),
            }
        }
        if self.python() && self.random.odds(4) {
            class.pre = Some(self.random.of(&[PreMap::PyLower, PreMap::AsciiLower, PreMap::AsciiEither]));
        }
        class
    }

    fn one(&mut self) -> Node {
        match self.random.below(8) {
            0 => Node::Any,
            1..3 => Node::Class(Box::new(self.class())),
            _ => Node::Char(self.char()),
        }
    }

    fn list(&mut self, deep: usize) -> Node {
        let n = 1 + self.random.below(4);
        Node::Concat((0..n).map(|_| self.node(deep)).collect())
    }

    fn node(&mut self, deep: usize) -> Node {
        if deep == 0 {
            return self.one();
        }
        let inner = deep - 1;
        match self.random.below(24) {
            0..6 => self.one(),
            6..9 => self.list(inner),
            9..12 => Node::Alt((0..2 + self.random.below(3)).map(|_| if self.random.odds(8) { Node::Empty } else { self.list(inner) }).collect()),
            12..15 if self.groups < self.most => {
                self.groups += 1;
                let g = self.groups;
                Node::Group(Some(g), Box::new(self.list(inner)))
            }
            12..19 => {
                let (min, max) = self.random.of(&[
                    (0, Some(1)), (0, Some(1)), (0, None), (0, None), (0, None), (1, None), (1, None), (2, None), (0, Some(2)), (1, Some(3)),
                    (2, Some(2)), (3, Some(5)), (6, None), (7, Some(7)), (0, Some(0)), (5, Some(30)),
                ]);
                let body = if self.random.odds(2) { self.one() } else { self.node(inner) };
                let repeat = Node::Repeat(Box::new(body), min, max, !self.random.odds(3));
                if self.python() && self.random.odds(6) { Node::Atomic(Box::new(repeat)) } else { repeat }
            }
            19 => {
                let flavor = self.flavor();
                match self.random.below(8) {
                    0 => Node::Start,
                    1 => Node::End,
                    2 => Node::StartText,
                    3 => Node::EndText,
                    4 => Node::StartLine,
                    5 => Node::EndLine,
                    k => Node::WordB(k == 6, flavor),
                }
            }
            20 if self.most != 0 => {
                let g = 1 + self.random.below(self.most);
                match self.random.below(4) {
                    0 if self.python() => Node::BackrefMapped(g, self.random.of(&[PreMap::PyLower, PreMap::AsciiLower])),
                    0 => Node::BackrefAlt(vec![g, 1 + self.random.below(self.most)]),
                    1 if self.python() => Node::Cond { group: g, yes: Box::new(self.list(inner)), no: Box::new(self.list(inner)) },
                    _ => Node::Backref(g),
                }
            }
            21 => Node::Look(self.random.odds(2), Box::new(self.list(inner))),
            22 if self.python() => {
                let (n, negate) = (1 + self.random.below(3), self.random.odds(2));
                let body = Node::Concat((0..n).map(|_| self.one()).collect());
                Node::LookBehindFixed { negate, width: n, body: Box::new(body) }
            }
            22 => Node::LookBehind(self.random.odds(2), Box::new(self.list(inner))),
            _ if self.python() => Node::Atomic(Box::new(self.list(inner))),
            _ => {
                let mut flags = || (self.random.odds(2), self.random.odds(2), self.random.odds(2));
                let (add, remove) = (flags(), flags());
                let remove = (remove.0 && !add.0, remove.1 && !add.1, remove.2 && !add.2);
                Node::Modifier { add, remove, inner: Box::new(self.list(inner)) }
            }
        }
    }
}

fn show(n: &Node) -> String {
    let all = |v: &[Node], by: &str| v.iter().map(show).collect::<Vec<_>>().join(by);
    let c = |c: u32| if (0x21..0x7F).contains(&c) { (c as u8 as char).to_string() } else { format!("\\u{{{c:X}}}") };
    match n {
        Node::Empty => "()".into(),
        Node::Char(x) => c(*x),
        Node::Any => ".".into(),
        Node::Class(k) => {
            let ranges: String = k.ranges.iter().map(|&(a, b)| format!("{}-{}", c(a), c(b))).collect();
            let more = format!("{:?}{:?}{:?}{:?}", k.builtins, k.props.iter().map(|p| p.0).collect::<Vec<_>>(), k.upper_ranges, k.pre);
            format!("[{}{ranges} {more}]", if k.negate { "^" } else { "" })
        }
        Node::Concat(v) => format!("(?:{})", all(v, "")),
        Node::Alt(v) => format!("(?:{})", all(v, "|")),
        Node::Group(g, b) => format!("(#{} {})", g.unwrap_or(0), show(b)),
        Node::Repeat(b, min, max, greedy) => format!("{}{{{min},{}}}{}", show(b), max.map_or(String::new(), |m| m.to_string()), if *greedy { "" } else { "?" }),
        Node::Start => "^".into(),
        Node::End => "$".into(),
        Node::StartText => "\\A".into(),
        Node::EndText => "\\Z".into(),
        Node::StartLine => "(?m:^)".into(),
        Node::EndLine => "(?m:$)".into(),
        Node::WordB(yes, flavor) => format!("\\{}<{flavor:?}>", if *yes { "b" } else { "B" }),
        Node::Backref(g) => format!("\\{g}"),
        Node::BackrefMapped(g, pre) => format!("\\{g}<{pre:?}>"),
        Node::BackrefAlt(g) => format!("\\{g:?}"),
        Node::NamedBackref(_) => "\\k".into(),
        Node::Look(not, b) => format!("(?{}{})", if *not { "!" } else { "=" }, show(b)),
        Node::LookBehind(not, b) => format!("(?<{}{})", if *not { "!" } else { "=" }, show(b)),
        Node::LookBehindFixed { negate, width, body } => format!("(?<{}{width} {})", if *negate { "!" } else { "=" }, show(body)),
        Node::Atomic(b) => format!("(?>{})", show(b)),
        Node::Cond { group, yes, no } => format!("(?({group}){}|{})", show(yes), show(no)),
        Node::Modifier { add, remove, inner } => format!("(?{add:?}-{remove:?}:{})", show(inner)),
    }
}

/// `n` with one part replaced by something smaller, for each part.
fn smaller(n: &Node, out: &mut Vec<Node>) {
    let mut with = |b: &Node, make: &dyn Fn(Box<Node>) -> Node| {
        let mut inner = Vec::new();
        smaller(b, &mut inner);
        out.extend(inner.into_iter().map(|b| make(Box::new(b))));
        out.push(b.clone());
    };
    match n {
        Node::Concat(v) | Node::Alt(v) => {
            let make = |v: Vec<Node>| if matches!(n, Node::Concat(_)) { Node::Concat(v) } else { Node::Alt(v) };
            for k in 0..v.len() {
                let mut less = v.clone();
                less.remove(k);
                if !less.is_empty() {
                    out.push(make(less));
                }
                out.push(v[k].clone());
                let mut inner = Vec::new();
                smaller(&v[k], &mut inner);
                for x in inner {
                    let mut other = v.clone();
                    other[k] = x;
                    out.push(make(other));
                }
            }
        }
        Node::Group(g, b) => with(b, &|b| Node::Group(*g, b)),
        Node::Repeat(b, min, max, greedy) => with(b, &|b| Node::Repeat(b, *min, *max, *greedy)),
        Node::Look(not, b) => with(b, &|b| Node::Look(*not, b)),
        Node::LookBehind(not, b) => with(b, &|b| Node::LookBehind(*not, b)),
        Node::LookBehindFixed { body, .. } => out.push((**body).clone()),
        Node::Atomic(b) => with(b, &Node::Atomic),
        Node::Cond { group, yes, no } => {
            with(yes, &|yes| Node::Cond { group: *group, yes, no: no.clone() });
            with(no, &|no| Node::Cond { group: *group, yes: yes.clone(), no });
        }
        Node::Modifier { add, remove, inner } => with(inner, &|inner| Node::Modifier { add: *add, remove: *remove, inner }),
        Node::Class(_) | Node::Any => out.push(Node::Char(0x61)),
        Node::Empty | Node::Char(0x61) => {}
        _ => out.push(Node::Empty),
    }
}

type Found = Result<Option<(Vec<Option<(usize, usize)>>, Option<usize>)>, ()>;

fn exec(re: &Regex, input: &[u32], width: usize, opts: ExecOptions) -> Found {
    let bytes: Vec<u8> = input.iter().map(|&c| c as u8).collect();
    let twos: Vec<u16> = input.iter().map(|&c| c as u16).collect();
    let found = match width {
        1 => re.exec(&bytes[..], opts),
        2 => re.exec(&twos[..], opts),
        _ => re.exec(input, opts),
    };
    found.map(|m| m.map(|m| (m.to_vec(), m.last_group()))).map_err(|_| ())
}

struct Case {
    node: Node,
    groups: usize,
    options: Options,
    inputs: Vec<(Vec<u32>, usize, ExecOptions)>,
}

impl Case {
    fn random(seed: u64) -> Case {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        (0..4).for_each(|_| drop(random.next()));
        let python = random.odds(2);
        let options = Options {
            ignore_case: random.odds(3),
            multiline: random.odds(3),
            dotall: random.odds(3),
            fold: if python { CaseFold::Python } else { random.of(&[CaseFold::Legacy, CaseFold::Full]) },
            dialect: if python { Dialect::Python } else { Dialect::Js },
        };
        let (most, wide, deep) = (random.of(&[0, 0, 1, 2, 3, 5]), random.odds(3), 1 + random.below(4));
        let mut p = Patterns { random, options, groups: 0, most, wide, named: Vec::new() };
        let node = p.list(deep);
        let node = if p.random.odds(4) { Node::Alt(vec![node, p.list(deep)]) } else { node };
        let named = std::mem::take(&mut p.named);
        let inputs = (0..24).map(|_| {
            let width = p.random.of(&[1, 1, 2, 4]);
            let len = p.random.of(&[0, 1, 2, 3, 5, 8, 8, 12, 12, 20, 40]);
            let mut one = || if named.is_empty() || p.random.odds(5) { p.char() } else { p.random.of(&named) };
            let few: Vec<u32> = (0..1 + len / 4).map(|_| one()).collect();
            let input = (0..len).map(|_| if p.random.odds(4) { p.char() } else { p.random.of(&few) });
            let input: Vec<u32> = input.map(|c| match width { 1 => c & 0xFF, 2 => c & 0xFFFF, _ => c }).collect();
            let start = if p.random.odds(2) { 0 } else { p.random.below(len + 1) };
            let end = p.random.odds(6).then(|| p.random.below(len + 1));
            let mode = p.random.of(&[Mode::Search, Mode::Search, Mode::Search, Mode::Match, Mode::FullMatch]);
            // Only Python asks for these.
            let mode = if python || mode != Mode::FullMatch { mode } else { Mode::Search };
            (input, width, ExecOptions { start, end, mode, must_advance: python && p.random.odds(5) })
        });
        let inputs = inputs.collect();
        Case { node, groups: most, options, inputs }
    }

    /// The first input that code and matcher do not agree on, and what both say. `matched` counts the matches.
    fn differs(&self, matched: &mut usize) -> Option<String> {
        let build = || Regex::build(self.node.clone(), self.groups, Vec::new(), self.options);
        let (Ok(plain), Ok(coded)) = (build(), build()) else { return None };
        let coded = coded.with_maker(maker(JitMode::Eager));
        if let Some(wrong) = coded.form().and_then(|form| ill_typed(&form)) { return Some(wrong); }
        let all: Vec<Found> = self.inputs.iter().map(|(input, width, opts)| exec(&plain, input, *width, *opts)).collect();
        *matched += all.iter().filter(|m| matches!(m, Ok(Some(_)))).count();
        let differs = catch_unwind(AssertUnwindSafe(|| {
            self.inputs.iter().zip(all).find_map(|((input, width, opts), want)| {
                let got = exec(&coded, input, *width, *opts);
                (want.is_ok() && want != got).then(|| {
                    format!("{input:X?} width {width} {opts:?}\n   matcher: {want:?}\n   code:    {got:?}")
                })
            })
        }));
        differs.unwrap_or_else(|_| Some("panicked".into()))
    }

    fn smallest(mut self) -> Case {
        let mut tries = 3000;
        'again: loop {
            let mut less = Vec::new();
            smaller(&self.node, &mut less);
            less.sort_by_key(|n| show(n).len());
            for node in less {
                tries -= 1;
                if tries == 0 {
                    return self;
                }
                let case = Case { node, inputs: self.inputs.clone(), ..self };
                if case.differs(&mut 0).is_some() {
                    self = case;
                    continue 'again;
                }
            }
            return self;
        }
    }
}

/// What the verifier says of the code for the JIT, and of that for a program with tables of its own.
fn ill_typed(form: &Form) -> Option<String> {
    [Width::One, Width::Two, Width::Four].into_iter().flat_map(|width| [None, Some(7)].map(|tables| (width, tables))).find_map(|(width, tables)| {
        let (code, _) = super::emit::build(form, width, &Links { helpers: 0, tables }).ok()?;
        lumen_codegen::verify::verify(&code).err()
    })
}

/// In Python a round that takes nothing is the last: what follows then asks for its other ways, not for more rounds.
#[test]
fn lazy_rounds_that_take_nothing_end() {
    let a = || Box::new(Node::Repeat(Box::new(Node::Char(0x61)), 0, Some(1), true));
    for (min, max) in [(0, None), (1, None), (2, None), (0, Some(3)), (1, Some(200))] {
        let node = Node::Concat(vec![Node::Repeat(a(), min, max, false), Node::Char(0x79)]);
        let texts: [&[u32]; 5] = [&[], &[0x61], &[0x61, 0x61, 0x61], &[0x61, 0x61, 0x79], &[0x62, 0x79]];
        let inputs = texts.map(|t| (t.to_vec(), 1, ExecOptions::default())).to_vec();
        let case = Case { node, groups: 0, options: Options::python(), inputs };
        assert_eq!(case.differs(&mut 0), None, "{min} to {max:?}");
    }
}

#[test]
fn random_patterns_match_the_same() {
    let from = std::env::var("PATTERN_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
    let count = std::env::var("PATTERN_COUNT").ok().and_then(|s| s.parse().ok()).unwrap_or(if cfg!(debug_assertions) { 400 } else { 2000 });
    let tell = std::env::var("PATTERN_TELL").is_ok();
    let (mut wrong, mut matched) = (0, 0);
    for seed in from..from + count {
        let case = Case::random(seed);
        if tell {
            eprintln!("{seed}: {} {:?}", show(&case.node), case.options);
        }
        if case.differs(&mut matched).is_none() {
            continue;
        }
        let case = case.smallest();
        eprintln!("seed {seed}: {}\n   {:?}, {} groups\n   {}", show(&case.node), case.options, case.groups, case.differs(&mut 0).unwrap_or_default());
        wrong += 1;
        if wrong == 5 {
            break;
        }
    }
    assert_eq!(wrong, 0, "patterns match otherwise with code");
    // So that something is compared. A few patterns alone may well match nothing.
    assert!(count < 100 || matched as u64 > 4 * count, "only {matched} matches");
}
