//! Finds what registers are expected to hold where `ir/infer.rs` cannot prove it, for a whole program.
//!
//! Nothing here is a promise. Values are followed through objects and unknown calls by a few simple rules, so
//! whoever uses an answer ([`Types::expected`]) has to test it, and has to do the usual thing when the test fails.
//!
//! - A field is known by its name alone: it is expected to hold the join of all that is stored under that name
//!   anywhere. Nothing and nil do not count, so an expected number can be absent.
//! - A container, a cell, a class or a closure is a [`Node`] for the place that makes it. Nodes that meet in one
//!   variable become one. A node has one hint for all its elements. A function, a class and an object that others
//!   inherit from stay themselves: several that meet are a node of their own, which says which they are.
//! - An instance is known by what it inherits from, where a field is looked for before its name decides.
//! - A call reaches the functions of the node in its callee, also when that comes out of a field, and calls of
//!   library functions reach the functions they are given.
//! - Where all of that says nothing, a value that is next used as a number is expected to be one.
use super::infer::{self, Elements, Types};
use super::{Arith, Capture, Compare, Const, FuncId, Function, Hook, Intrinsic, Module, Number, Op, Operand, Part, Reg, Results, Rules, Spread, Type};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

/// How often all functions are visited at most. What is found by then is used, right or wrong.
const ROUNDS: usize = 8;
/// How often what parameters are used for goes on to the callers.
const USE_ROUNDS: usize = 3;
/// In the first rounds, what nothing is known of may only not be seen yet.
const EARLY: usize = 2;
/// Steps along what an object inherits from.
const MOST_PARENTS: usize = 16;
/// Nodes of several that hold nodes of several.
const MOST_NESTED: u8 = 4;
/// Registers times places where control meets: functions with more are not followed.
const MAX_STATE: usize = 1 << 20;
/// Work for the whole program, in registers visited. Without enough of it there are no hints.
const BUDGET: u64 = 200_000_000;
/// A call that can reach more functions gives nothing known.
const MOST_FUNCTIONS: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Hint {
    /// Nothing but nil so far.
    #[default]
    Unseen,
    Is(Type),
    /// This text.
    Name(u32),
    /// A method of the library.
    Native(Intrinsic),
    /// What a place of the program makes.
    Node(u32),
    /// An object that inherits from this node.
    Made(u32),
    /// A view of numbers of one of these kinds, with a bit for each `ELEM_*` code.
    View(u32),
    /// A class that makes those.
    Views(u32),
    /// Some object.
    Object,
    Any,
}

impl Hint {
    fn ty(self) -> Type { match self { Self::Is(t) => t, Self::Name(_) => Type::Text, _ => Type::Any } }
    fn is_text(self) -> bool { self.ty() == Type::Text }
}

const LIST: u8 = 1;
const MAP: u8 = 2;
const SET: u8 = 4;
const CLASS: u8 = 8;
/// What an asynchronous function gives: its value arrives later.
const LATER: u8 = 16;

#[derive(Default)]
struct Node {
    /// Itself, or a node that it became one with.
    parent: u32,
    kinds: u8,
    /// Elements, the values under computed keys, or what a cell holds.
    holds: Hint,
    keys: Hint,
    /// What constructing it calls.
    init: Hint,
    functions: Vec<FuncId>,
    /// It never becomes one with another node.
    single: bool,
    /// The nodes that it stands for, when it is any of several.
    of: Vec<u32>,
    /// What the instances of a class inherit from, and what the thing itself does.
    proto: Hint,
    inherits: Hint,
    /// Its own fields, and the functions of its accessors, by name.
    fields: BTreeMap<(u32, Role), Hint>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role { Value, Getter, Setter }

impl Role { fn accessor(setter: bool) -> Self { if setter { Self::Setter } else { Self::Getter } } }

/// Where a hint is kept.
#[derive(Clone, Copy)]
enum Place { Field(u32), Accessor(u32, bool), Global(u32), Param(FuncId, usize), Rest(FuncId), Result(FuncId), Capture(FuncId, usize), Static(usize), Holds(u32), Keys(u32), Init(u32), Proto(u32), Inherits(u32), Own(u32, u32, Role) }

/// An instruction.
#[derive(Clone, Copy)]
struct At { id: FuncId, pc: usize, rules: Rules }

type Methods = BTreeMap<Vec<u8>, Vec<(u8, Intrinsic)>>;

struct World<'m> {
    m: &'m Module,
    /// The closures of every function, what a call of each gives when it does not run at once, and then
    /// those of `sites`.
    nodes: Vec<Node>,
    sites: BTreeMap<(FuncId, usize, u32), u32>,
    names: BTreeMap<Vec<u8>, u32>,
    /// By name.
    fields: Vec<Hint>,
    globals: Vec<Hint>,
    /// The functions of getters and of setters.
    accessors: [Vec<Hint>; 2],
    /// By function.
    params: Vec<Vec<Hint>>,
    rest: Vec<Hint>,
    results: Vec<Hint>,
    captures: Vec<Vec<Hint>>,
    statics: Vec<Hint>,
    methods: Methods,
    properties: Methods,
    /// The name that constructors are found by.
    initialize: Option<u32>,
    /// The accesses by position, and the functions that calls reach.
    positions: BTreeSet<(FuncId, usize)>,
    calls: BTreeMap<(FuncId, usize), Vec<FuncId>>,
    /// The fields that the object there is expected to have an accessor for.
    asked: BTreeSet<(FuncId, usize)>,
    /// The nodes that stand for several others, by those.
    several: BTreeMap<Vec<u32>, u32>,
    nested: u8,
    early: bool,
    changed: bool,
    budget: u64,
}

/// The join of two hints that are not both nodes.
fn meet(a: Hint, b: Hint) -> Hint {
    match (a, b) {
        _ if a == b => a,
        (Hint::Unseen, x) | (x, Hint::Unseen) => x,
        (Hint::View(a), Hint::View(b)) => Hint::View(a | b),
        (Hint::Views(a), Hint::Views(b)) => Hint::Views(a | b),
        (Hint::Node(_) | Hint::Made(_) | Hint::View(_) | Hint::Views(_) | Hint::Object, Hint::Node(_) | Hint::Made(_) | Hint::View(_) | Hint::Views(_) | Hint::Object) => Hint::Object,
        _ if a.is_text() && b.is_text() => Hint::Is(Type::Text),
        _ => Hint::Any,
    }
}

fn number_type(m: &Module, rules: Rules) -> Type {
    if rules.has(Rules::DOUBLE_NUMBERS) { return Type::Num; }
    match m.usual { Number::Double => Type::Num, Number::Int => Type::Int, Number::Int32 => Type::Int32 }
}

fn count_type(rules: Rules) -> Hint { Hint::Is(if rules.has(Rules::DOUBLE_NUMBERS) { Type::Num } else { Type::Int }) }

/// Whether a call runs the body and gives what it returns.
fn direct(f: &Function) -> bool { !(f.traits.generator || f.traits.asynchronous || f.traits.promise) }

/// What `r` holds before the instruction: what is proven, or what is expected.
fn look(types: &Types, st: &[Hint], pc: usize, r: Reg) -> Hint {
    match (types.get(pc, r), st[r]) {
        (Type::Any, h) => h,
        (Type::Text, h @ Hint::Name(_)) => h,
        (t, _) => Hint::Is(t),
    }
}

impl<'m> World<'m> {
    fn new(m: &'m Module) -> Self {
        let n = m.functions.len();
        let nodes = (0..2 * n).map(|k| Node {
            parent: k as u32,
            kinds: if k >= n && !m.functions[k - n].traits.generator { LATER } else { 0 },
            functions: if k < n { vec![k] } else { vec![] },
            single: k < n,
            ..Node::default()
        }).collect();
        let table = |entries: &[(u8, String, Intrinsic)]| {
            let mut out = Methods::new();
            for (kind, name, id) in entries { out.entry(name.as_bytes().to_vec()).or_default().push((*kind, *id)); }
            out
        };
        let mut w = Self {
            m, nodes, sites: BTreeMap::new(), names: BTreeMap::new(), fields: vec![], globals: vec![], accessors: Default::default(),
            params: m.functions.iter().map(|f| vec![Hint::Unseen; f.params]).collect(),
            rest: vec![Hint::Unseen; n], results: vec![Hint::Unseen; n],
            captures: m.functions.iter().map(|f| vec![Hint::Unseen; f.captures]).collect(), statics: vec![Hint::Unseen; m.statics],
            methods: table(&m.library.methods), properties: table(&m.library.properties), initialize: None,
            positions: BTreeSet::new(), calls: BTreeMap::new(), asked: BTreeSet::new(), several: BTreeMap::new(), nested: 0, early: true, changed: false, budget: BUDGET,
        };
        w.initialize = m.library.hooks.iter().find(|(h, _)| *h == Hook::Initialize).map(|(_, name)| w.name(name.as_bytes()));
        for (kind, name) in &m.library.views {
            let name = w.name(name.as_bytes());
            w.add(Place::Global(name), Hint::Views(1 << kind));
        }
        for (name, id) in &m.exports {
            let name = w.name(name.as_bytes());
            w.add(Place::Global(name), Hint::Node(*id as u32));
        }
        w
    }

    fn name(&mut self, text: &[u8]) -> u32 {
        if let Some(&k) = self.names.get(text) { return k; }
        let k = self.fields.len() as u32;
        self.names.insert(text.to_vec(), k);
        self.fields.push(Hint::Unseen);
        self.globals.push(Hint::Unseen);
        for all in &mut self.accessors { all.push(Hint::Unseen); }
        k
    }

    // Nodes.

    fn root(&self, mut n: u32) -> u32 {
        while self.nodes[n as usize].parent != n { n = self.nodes[n as usize].parent; }
        n
    }

    fn now(&self, h: Hint) -> Hint { if let Hint::Node(n) = h { Hint::Node(self.root(n)) } else { h } }

    /// The node made at a place, the `nth` one there.
    fn site(&mut self, at: At, nth: u32, kinds: u8) -> u32 {
        let next = self.nodes.len() as u32;
        let n = *self.sites.entry((at.id, at.pc, nth)).or_insert(next);
        if n == next { self.nodes.push(Node { parent: n, kinds, ..Node::default() }); }
        self.root(n)
    }

    /// The node of a class or of an object that others inherit from.
    fn thing(&mut self, at: At, kinds: u8) -> u32 {
        let n = self.site(at, 0, kinds);
        self.nodes[n as usize].single = true;
        n
    }

    fn kinds(&self, h: Hint) -> u8 { if let Hint::Node(n) = h { self.nodes[self.root(n) as usize].kinds } else { 0 } }

    fn join(&mut self, a: Hint, b: Hint) -> Hint {
        let (a, b) = (self.now(a), self.now(b));
        let (Hint::Node(x), Hint::Node(y)) = (a, b) else { return meet(a, b) };
        if x == y { return a; }
        match (self.nodes[x as usize].single, self.nodes[y as usize].single) {
            (true, true) => return self.any_of(x, y),
            (false, false) => {}
            _ => return Hint::Object,
        }
        self.changed = true;
        let gone = std::mem::replace(&mut self.nodes[y as usize], Node { parent: x, ..Node::default() });
        self.nodes[x as usize].kinds |= gone.kinds;
        for (place, h) in [(Place::Holds(x), gone.holds), (Place::Keys(x), gone.keys), (Place::Init(x), gone.init)] { self.add(place, h); }
        self.now(a)
    }

    /// The node for whatever the two stand for.
    fn any_of(&mut self, x: u32, y: u32) -> Hint {
        let mut of = vec![];
        for n in [x, y] {
            let node = &self.nodes[n as usize];
            if node.of.is_empty() { of.push(n); } else { of.extend(&node.of); }
        }
        of.sort_unstable();
        of.dedup();
        if of.len() > MOST_FUNCTIONS { return Hint::Object; }
        let next = self.nodes.len() as u32;
        let n = *self.several.entry(of.clone()).or_insert(next);
        if n == next { self.nodes.push(Node { parent: n, single: true, of: of.clone(), ..Node::default() }); }
        // What constructs one can lead back here.
        if self.nested >= MOST_NESTED { return Hint::Node(n); }
        self.nested += 1;
        for part in of {
            let (kinds, functions) = (self.nodes[part as usize].kinds, self.nodes[part as usize].functions.clone());
            let node = &mut self.nodes[n as usize];
            node.kinds |= kinds;
            for f in functions {
                if !node.functions.contains(&f) {
                    node.functions.push(f);
                    self.changed = true;
                }
            }
            let init = self.read(Place::Init(part));
            self.add(Place::Init(n), init);
        }
        self.nested -= 1;
        Hint::Node(n)
    }

    fn slot(&mut self, p: Place) -> &mut Hint {
        match p {
            Place::Field(k) => &mut self.fields[k as usize],
            Place::Accessor(k, setter) => &mut self.accessors[usize::from(setter)][k as usize],
            Place::Global(k) => &mut self.globals[k as usize],
            Place::Param(f, i) => &mut self.params[f][i],
            Place::Rest(f) => &mut self.rest[f],
            Place::Result(f) => &mut self.results[f],
            Place::Capture(f, i) => &mut self.captures[f][i],
            Place::Static(i) => &mut self.statics[i],
            Place::Holds(n) | Place::Keys(n) | Place::Init(n) | Place::Proto(n) | Place::Inherits(n) | Place::Own(n, ..) => {
                let n = self.root(n);
                let node = &mut self.nodes[n as usize];
                match p {
                    Place::Keys(_) => &mut node.keys,
                    Place::Init(_) => &mut node.init,
                    Place::Proto(_) => &mut node.proto,
                    Place::Inherits(_) => &mut node.inherits,
                    Place::Own(_, name, role) => node.fields.entry((name, role)).or_default(),
                    _ => &mut node.holds,
                }
            }
        }
    }

    fn read(&mut self, p: Place) -> Hint {
        let h = *self.slot(p);
        self.now(h)
    }

    fn add(&mut self, p: Place, h: Hint) {
        let old = self.read(p);
        let new = self.join(old, h);
        if new != self.now(old) {
            self.changed = true;
            *self.slot(p) = new;
        }
    }

    fn holds(&mut self, h: Hint) -> Hint {
        match h {
            Hint::Node(n) => self.read(Place::Holds(n)),
            Hint::View(_) if self.m.rules.has(Rules::DOUBLE_NUMBERS) => Hint::Is(Type::Num),
            Hint::Unseen => Hint::Unseen,
            _ => Hint::Any,
        }
    }

    fn put(&mut self, on: Hint, value: Hint) { if let Hint::Node(n) = on { self.add(Place::Holds(n), value); } }

    /// A new container of a kind that holds `value`.
    fn made(&mut self, at: At, kinds: u8, value: Hint) -> Hint {
        let n = self.site(at, 0, kinds);
        self.add(Place::Holds(n), value);
        Hint::Node(self.root(n))
    }

    /// What iterating over the value gives. The entries of a map are pairs of different things.
    fn elements(&mut self, h: Hint) -> Hint {
        match h {
            _ if h.is_text() => Hint::Is(Type::Text),
            _ if self.kinds(h) & MAP != 0 => Hint::Any,
            h => self.holds(h),
        }
    }

    fn constant(&mut self, at: At, nth: &mut u32, value: &Const) -> Hint {
        match value {
            Const::Nil | Const::Null | Const::Hole => Hint::Unseen,
            Const::Text(t) => Hint::Name(self.name(t)),
            Const::List(items) | Const::Tuple(items) | Const::Set(items) | Const::FrozenSet(items) => {
                let n = self.site(at, *nth, if matches!(value, Const::Set(_) | Const::FrozenSet(_)) { SET } else { LIST });
                *nth += 1;
                for item in items {
                    let item = self.constant(at, nth, item);
                    self.add(Place::Holds(n), item);
                }
                Hint::Node(self.root(n))
            }
            Const::Map(entries) => {
                let n = self.site(at, *nth, 0);
                *nth += 1;
                for (key, item) in entries {
                    let (key, item) = (self.constant(at, nth, key), self.constant(at, nth, item));
                    self.define(Hint::Node(n), key, item);
                }
                Hint::Node(self.root(n))
            }
            Const::Spelled(text) => match Const::spelled(text) { Some(value) => self.constant(at, nth, &value), None => Hint::Any },
            value => infer::const_type(value).map_or(Hint::Any, Hint::Is),
        }
    }

    // Fields.

    /// Store `value` under a key that is given as a value.
    fn define(&mut self, on: Hint, key: Hint, value: Hint) {
        let (Hint::Name(k), false) = (key, self.kinds(on) & (LIST | MAP | SET) != 0) else {
            self.put(on, value);
            if let Hint::Node(n) = on { self.add(Place::Keys(n), key); }
            return;
        };
        self.add(Place::Field(k), value);
        let Hint::Node(n) = on else { return };
        self.own(on, k, Role::Value, value);
        if self.initialize == Some(k) { self.add(Place::Init(n), value); }
        // The object that instances of a class get their methods from has its constructor.
        if let (CLASS, Hint::Node(other), 0) = (self.kinds(on) & CLASS, value, self.kinds(value) & CLASS) {
            let init = self.read(Place::Init(other));
            self.add(Place::Init(n), init);
            let node = &self.nodes[other as usize];
            if node.single && node.functions.is_empty() { self.add(Place::Proto(n), value); }
        }
    }

    /// `on` itself has this under a name.
    fn own(&mut self, on: Hint, k: u32, role: Role, value: Hint) {
        if let Hint::Node(n) = on { if self.nodes[n as usize].single { self.add(Place::Own(n, k, role), value); } }
    }

    /// What `on` has under a name, or else the nearest that it inherits from.
    fn inherited(&self, on: Hint, k: u32, role: Role) -> Option<Hint> {
        let (Hint::Node(mut n) | Hint::Made(mut n)) = on else { return None };
        for _ in 0..MOST_PARENTS {
            let node = &self.nodes[self.root(n) as usize];
            if let Some(&found) = node.fields.get(&(k, role)).filter(|h| **h != Hint::Unseen) { return Some(self.now(found)); }
            let Hint::Node(next) = node.inherits else { return None };
            n = next;
        }
        None
    }

    /// Note whether `on` has an accessor for the field at a place, and nothing else before that.
    fn ask(&mut self, at: (FuncId, usize), on: Hint, name: &Const, role: Role) {
        let Const::Text(text) = name else { return };
        let k = self.name(text);
        let on = self.now(on);
        if self.inherited(on, k, role).is_some() && self.inherited(on, k, Role::Value).is_none() { self.asked.insert(at); } else { self.asked.remove(&at); }
    }

    fn prototype(&mut self, on: Hint) -> Hint {
        match self.now(on) {
            Hint::Node(n) => self.read(Place::Inherits(n)),
            Hint::Made(p) => Hint::Node(p),
            _ => Hint::Any,
        }
    }

    /// An instance of `class`.
    fn instance(&mut self, class: Hint) -> Hint {
        let proto = match class {
            Hint::Views(kinds) => return Hint::View(kinds),
            Hint::Node(n) => self.read(Place::Proto(n)),
            Hint::Unseen => Hint::Unseen,
            _ => return Hint::Object,
        };
        match proto {
            Hint::Node(p) => Hint::Made(p),
            Hint::Unseen if self.early => Hint::Unseen,
            _ => Hint::Object,
        }
    }

    /// The method or property of the library that a value of this kind has.
    fn builtin(&self, on: Hint, name: &[u8], rules: Rules) -> Option<Hint> {
        let kinds: &[u8] = match on {
            _ if on.is_text() => &[abi::ON_TEXT],
            Hint::Is(Type::Num | Type::Float32) => &[abi::ON_NUMBER],
            Hint::Is(Type::Int | Type::Int32) => &[abi::ON_INTEGER],
            Hint::Is(Type::Bool) => &[abi::ON_BOOL],
            Hint::Node(n) => match self.kinds(on) & (LIST | MAP | SET) {
                0 if self.kinds(on) & CLASS == 0 && !self.nodes[self.root(n) as usize].functions.is_empty() => &[abi::ON_FUNCTION],
                0 => return None,
                k if k & LIST != 0 => &[abi::ON_LIST],
                k if k & MAP != 0 => &[abi::ON_MAP],
                _ => &[abi::ON_SET],
            },
            Hint::View(_) => &[abi::ON_TYPED],
            Hint::Any => &[],
            _ => return None,
        };
        let find = |table: &Methods| {
            let mut ids = table.get(name)?.iter().filter(|(kind, _)| kinds.is_empty() || kinds.contains(kind)).map(|e| e.1);
            let first = ids.next()?;
            ids.all(|id| id == first).then_some(first)
        };
        find(&self.methods).map(Hint::Native).or_else(|| find(&self.properties).map(|id| self.plain(id, &[on], rules)))
    }

    fn field(&mut self, on: Hint, name: &Const, rules: Rules) -> Hint {
        let Const::Text(text) = name else { return Hint::Any };
        let known = !matches!(on, Hint::Any);
        let k = self.name(text);
        // The library's methods for functions come after what a function has itself.
        if let Some(found) = self.inherited(on, k, Role::Value) { return found; }
        if let (true, Some(found)) = (known, self.builtin(on, text, rules)) { return found; }
        match self.read(Place::Field(k)) {
            Hint::Unseen if known => Hint::Unseen,
            Hint::Unseen => self.builtin(on, text, rules).unwrap_or(Hint::Any),
            stored => stored,
        }
    }

    // Calls.

    /// What a call of `callee` gives, after it passed these arguments.
    fn invoke(&mut self, callee: Hint, receiver: Hint, args: &[Hint]) -> Hint {
        let Hint::Node(n) = self.now(callee) else { return if callee == Hint::Unseen { Hint::Unseen } else { Hint::Any } };
        let functions = self.nodes[n as usize].functions.clone();
        if functions.is_empty() || functions.len() > MOST_FUNCTIONS { return Hint::Any; }
        let mut out = Hint::Unseen;
        for g in functions {
            self.pass(g, receiver, args);
            let given = self.given(g);
            out = self.join(out, given);
        }
        out
    }

    fn pass(&mut self, g: FuncId, receiver: Hint, args: &[Hint]) {
        let m = self.m;
        let f = &m.functions[g];
        let first = usize::from(f.traits.method);
        if first == 1 && f.params > 0 { self.add(Place::Param(g, 0), receiver); }
        let named = f.params.saturating_sub(f.only_named);
        for (i, &h) in args.iter().enumerate() {
            self.add(if first + i < named { Place::Param(g, first + i) } else { Place::Rest(g) }, h);
        }
    }

    fn given(&mut self, g: FuncId) -> Hint {
        let f = &self.m.functions[g];
        if f.traits.elsewhere { return Hint::Any; }
        if !direct(f) { return self.now(Hint::Node((self.m.functions.len() + g) as u32)); }
        if f.result != Type::Any { return Hint::Is(f.result); }
        self.read(Place::Result(g))
    }

    /// What a library function gives that calls nothing and keeps nothing.
    fn plain(&self, id: Intrinsic, args: &[Hint], rules: Rules) -> Hint {
        use Intrinsic as I;
        match id {
            I::Length | I::MapSize | I::ListIndexOf | I::ListLastIndexOf | I::ListFindIndex | I::ListFindLastIndex | I::ListPush | I::ListUnshift
            | I::TextFind | I::TextFindLast | I::TextUnitAt | I::TextCodePointAt | I::TextCount | I::TextCompare | I::TextCollate | I::PatternSearch
            | I::TypedByteLength | I::TypedByteOffset => count_type(rules),
            I::ParseInteger | I::ParseNumber | I::TimeField | I::TimeWith | I::TimeParse | I::ClockWall | I::ClockEpoch | I::ClockMonotonic | I::TypedGet => Hint::Is(number_type(self.m, rules)),
            I::TextCharAt | I::TextAt | I::TextSlice | I::TextSubstring | I::TextSubstringBack | I::TextBetween | I::TextTrim | I::TextTrimStart | I::TextTrimEnd
            | I::TextUpper | I::TextLower | I::TextRepeat | I::TextPadStart | I::TextPadEnd | I::TextReplace | I::TextConcat | I::TextJoin
            | I::TextFromUnits | I::TextFromCodePoints | I::PatternReplace | I::PatternReplaceAll | I::NumberToFixed | I::NumberToRadix
            | I::NumberToPrecision | I::JsonStringify | I::ToText => Hint::Is(Type::Text),
            I::TextContains | I::TextStartsWith | I::TextEndsWith | I::PatternTest | I::ListContains | I::ListSome | I::ListEvery | I::MapHas
            | I::MapDelete => Hint::Is(Type::Bool),
            _ => {
                let types: Vec<Type> = args.iter().map(|h| h.ty()).collect();
                let usual = || infer::library_type(rules, id, &vec![number_type(self.m, rules); args.len()]);
                match Some(infer::library_type(rules, id, &types)).filter(|t| *t != Type::Any).unwrap_or_else(usual) {
                    Type::Any => Hint::Any,
                    t => Hint::Is(t),
                }
            }
        }
    }

    /// What a library function gives. A method gets its receiver as the first argument.
    fn native(&mut self, at: At, id: Intrinsic, args: &[Hint]) -> Hint {
        use Intrinsic as I;
        let arg = |i: usize| args.get(i).copied().unwrap_or_default();
        let (on, count) = (arg(0), count_type(at.rules));
        let more = args.get(1..).unwrap_or_default();
        match id {
            I::ListPush | I::ListUnshift => {
                for &h in more { self.put(on, h); }
                count
            }
            I::ListFill | I::SetAdd => {
                self.put(on, arg(1));
                on
            }
            I::ListWith | I::ListInsert => {
                self.put(on, arg(2));
                on
            }
            I::ListSplice | I::ListToSpliced => {
                for &h in args.get(3..).unwrap_or_default() { self.put(on, h); }
                on
            }
            I::ListPop | I::ListShift | I::ListAt | I::ListFirst | I::ListLast | I::ListRemoveAt => self.holds(on),
            I::ListConcat => {
                let mut out = on;
                for &h in more { if self.kinds(h) & LIST != 0 { out = self.join(out, h); } else { self.put(out, h); } }
                out
            }
            I::ListSlice | I::ListReverse | I::ListReversed | I::ListCopy | I::ListCopyWithin | I::Iterator | I::Freeze | I::ObjectAssign
            | I::TypedFill | I::TypedSlice | I::TypedSubarray | I::TypedCopyWithin | I::SortValues => on,
            I::SortPlaces => self.made(at, LIST, count),
            I::SortDone => arg(1),
            I::ListSort | I::ListSorted => {
                let h = self.holds(on);
                self.invoke(arg(1), Hint::Unseen, &[h, h]);
                on
            }
            I::ListForEach | I::ListSome | I::ListEvery | I::ListFindIndex | I::ListFindLastIndex | I::ListFind | I::ListFindLast | I::ListFilter
            | I::ListMap | I::ListFlatMap => {
                let h = self.holds(on);
                let given = self.invoke(arg(1), arg(2), &[h, count, on]);
                match id {
                    I::ListFind | I::ListFindLast => h,
                    I::ListFilter => on,
                    I::ListMap if matches!(on, Hint::View(_)) => on,
                    I::ListMap => self.made(at, LIST, given),
                    I::ListFlatMap => {
                        let given = if self.kinds(given) & LIST != 0 { self.holds(given) } else { given };
                        self.made(at, LIST, given)
                    }
                    id => self.plain(id, args, at.rules),
                }
            }
            I::ListReduce | I::ListReduceRight => {
                let h = self.holds(on);
                let first = if args.len() > 2 { arg(2) } else { h };
                let given = self.invoke(arg(1), Hint::Unseen, &[first, h, count, on]);
                let all = self.join(first, given);
                self.invoke(arg(1), Hint::Unseen, &[all, h, count, on]);
                all
            }
            I::ListFlat => {
                let h = self.holds(on);
                if self.kinds(h) & LIST != 0 { h } else { on }
            }
            I::ListFrom => {
                let h = self.elements(on);
                let h = if args.len() > 1 { self.invoke(arg(1), Hint::Unseen, &[h, count]) } else { h };
                self.made(at, LIST, h)
            }
            I::ListConstruct if args.len() == 1 && !on.is_text() => self.made(at, LIST, Hint::Unseen),
            I::ListOf | I::ListPack | I::ListConstruct => {
                let mut all = Hint::Unseen;
                for &h in args { all = self.join(all, h); }
                self.made(at, LIST, all)
            }
            I::TextSplit | I::PatternSplit | I::ObjectKeys | I::OwnKeys => self.made(at, LIST, Hint::Is(Type::Text)),
            I::MapFrom => self.made(at, MAP, if args.is_empty() { Hint::Unseen } else { Hint::Any }),
            I::SetFrom => {
                let h = self.elements(on);
                self.made(at, SET, h)
            }
            I::MapGet => self.holds(on),
            I::MapSet => {
                self.put(on, arg(2));
                if let Hint::Node(n) = on { self.add(Place::Keys(n), arg(1)); }
                on
            }
            I::MapKeys => {
                let h = match on { Hint::Node(n) if self.kinds(on) & MAP != 0 => self.read(Place::Keys(n)), _ => self.holds(on) };
                self.made(at, LIST, h)
            }
            I::MapValues => {
                let h = self.holds(on);
                self.made(at, LIST, h)
            }
            I::ListKeys => self.made(at, LIST, count),
            I::ListValues => {
                let h = self.holds(on);
                self.made(at, LIST, h)
            }
            I::MapForEach => {
                let h = self.holds(on);
                let key = match on { Hint::Node(n) if self.kinds(on) & MAP != 0 => self.read(Place::Keys(n)), _ => h };
                self.invoke(arg(1), arg(2), &[h, key, on]);
                Hint::Unseen
            }
            I::CallWithReceiver => self.invoke(on, arg(1), args.get(2..).unwrap_or_default()),
            I::GetOwn => match (self.now(on), arg(1)) {
                (Hint::Node(n), Hint::Name(k)) => self.read(Place::Own(n, k, Role::Value)),
                _ => Hint::Any,
            },
            I::ConstructorCall => {
                // A hint only. The arguments are elements of a list,
                // not the other operands of the library operation.
                if let Hint::Node(n) = self.now(on) {
                    self.calls.insert((at.id, at.pc), self.nodes[n as usize].functions.clone());
                } else {
                    self.calls.remove(&(at.id, at.pc));
                }
                Hint::Any
            }
            I::AddOwn | I::SetOwn | I::SetAttribute => {
                self.define(on, arg(1), arg(2));
                Hint::Any
            }
            id => self.plain(id, args, at.rules),
        }
    }

    // Instructions.

    /// Follow one instruction. `out` gets what it is expected to write, where that is anything.
    fn step(&mut self, at: At, types: &Types, op: &Op, st: &[Hint], out: &mut Vec<(Reg, Hint)>) {
        let At { id, pc, rules } = at;
        let see = |r: Reg| look(types, st, pc, r);
        let all = |regs: &[Reg]| -> Vec<Hint> { regs.iter().map(|&r| look(types, st, pc, r)).collect() };
        let count = count_type(rules);
        let usual = Hint::Is(number_type(self.m, rules));
        match op {
            Op::Const { dst, value } => {
                let h = self.constant(at, &mut 0, value);
                out.push((*dst, h));
            }
            Op::Literal { dst, value, .. } => {
                // A large one is read once.
                let h = match self.sites.get(&(id, pc, 0)) {
                    Some(&n) => Hint::Node(self.root(n)),
                    None => self.constant(at, &mut 0, value),
                };
                out.push((*dst, h));
            }
            Op::Copy { dst, src } | Op::CopyValue { dst, src } => out.push((*dst, see(*src))),
            Op::Clear { first, count } => out.extend((*first..first + count).map(|r| (r, Hint::Unseen))),
            Op::Release { src } => out.push((*src, Hint::Unseen)),
            Op::Typed { reg, ty, .. } => out.push((*reg, if *ty == Type::Any { see(*reg) } else { Hint::Is(*ty) })),

            Op::NewCell { dst, src } => {
                let h = self.made(at, 0, see(*src));
                out.push((*dst, h));
            }
            Op::SetCell { cell, src } => self.put(st[*cell], see(*src)),
            Op::GetCell { dst, cell, .. } => {
                let h = self.holds(st[*cell]);
                out.push((*dst, h));
            }
            Op::GetCapture { dst, index } => {
                let h = self.read(Place::Capture(id, *index));
                out.push((*dst, h));
            }
            Op::GetCapturedCell { dst, index } => {
                let cell = self.read(Place::Capture(id, *index));
                let h = self.holds(cell);
                out.push((*dst, h));
            }
            Op::SetCapturedCell { index, src } => {
                let cell = self.read(Place::Capture(id, *index));
                self.put(cell, see(*src));
            }
            Op::GetStatic { dst, index, .. } => {
                let h = self.read(Place::Static(*index));
                out.push((*dst, h));
            }
            Op::SetStatic { index, src } => self.add(Place::Static(*index), see(*src)),
            Op::Closure { dst, function, captures } => {
                for (i, c) in captures.iter().enumerate() {
                    let h = match c { Capture::Reg(r) => st[*r], Capture::Outer(i) => self.read(Place::Capture(id, *i)) };
                    self.add(Place::Capture(*function, i), h);
                }
                out.push((*dst, Hint::Node(*function as u32)));
            }
            Op::Running { dst } => out.push((*dst, Hint::Node(id as u32))),
            Op::CaptureOf { dst, function, index, .. } => {
                let h = self.read(Place::Capture(*function, *index));
                out.push((*dst, h));
            }

            Op::GetGlobal { dst, name: Const::Text(name), .. } => {
                let k = self.name(name);
                let h = self.read(Place::Global(k));
                out.push((*dst, h));
            }
            Op::SetGlobal { name: Const::Text(name), src } => {
                let k = self.name(name);
                self.add(Place::Global(k), see(*src));
            }

            Op::Binary { dst, op, lhs, rhs, .. } => {
                let x = see(*lhs);
                let y = match rhs { Operand::Reg(r) => see(*r), Operand::Const(c) => infer::const_type(c).map_or(Hint::Any, Hint::Is) };
                let h = match infer::binary_type(rules, *op, x.ty(), y.ty()) {
                    Type::Any if *op != Arith::Add => usual,
                    Type::Any if x == Hint::Unseen || y == Hint::Unseen => Hint::Unseen,
                    Type::Any if rules.has(Rules::ADD_TEXT) && (x.is_text() || y.is_text()) => Hint::Is(Type::Text),
                    Type::Any => Hint::Any,
                    t => Hint::Is(t),
                };
                out.push((*dst, h));
            }
            Op::Negate { dst, src } | Op::Increment { dst, src, .. } | Op::Invert { dst, src } => {
                let h = match see(*src) { h @ Hint::Is(Type::Num | Type::Int | Type::Int32) => h, _ => usual };
                out.push((*dst, h));
            }
            Op::Truth { dst, .. } | Op::Compare { dst, .. } | Op::IsKind { dst, .. } | Op::RunsNative { dst, .. } | Op::Contains { dst, .. } | Op::InstanceOf { dst, .. }
            | Op::Delete { existed: dst, .. } | Op::IsClosure { dst, .. } | Op::StepsPlainly { dst, .. } | Op::RunsBound { dst, .. } | Op::HasAccessor { dst, .. } => out.push((*dst, Hint::Is(Type::Bool))),
            Op::Convert { dst, to, .. } => out.push((*dst, Some(infer::convert_type(*to)).filter(|t| *t != Type::Any).map_or(Hint::Any, Hint::Is))),
            Op::Length { dst, .. } | Op::ArgCount { dst } | Op::RestCount { dst } => out.push((*dst, count)),
            Op::Concat { dst, .. } | Op::Format { dst, .. } => out.push((*dst, Hint::Is(Type::Text))),

            Op::GetField { dst, on, name, called } => {
                let h = self.field(see(*on), name, rules);
                if !called { self.ask((id, pc), see(*on), name, Role::Getter); }
                out.push((*dst, h));
            }
            Op::Method { dst, on, name } => {
                let h = self.field(see(*on), name, rules);
                out.extend([(*dst, h), (*dst + 1, see(*on))]);
            }
            Op::GetPath { dst, names } => {
                let h = match names.last() { Some(name) if names.len() > 1 => self.field(Hint::Any, name, rules), _ => Hint::Any };
                out.push((*dst, h));
            }
            Op::SetField { on, name: Const::Text(name), src } | Op::DefineField { on, name: Const::Text(name), src } => {
                let k = self.name(name);
                self.define(see(*on), Hint::Name(k), see(*src));
                if let Op::SetField { name, .. } = op { self.ask((id, pc), see(*on), name, Role::Setter); }
            }
            Op::GetIndex { dst, on, key } => {
                let (on, key) = (see(*on), see(*key));
                if self.kinds(on) & LIST != 0 || on.is_text() || matches!(on, Hint::View(_)) { self.positions.insert((id, pc)); }
                let h = match key {
                    Hint::Name(k) if self.kinds(on) & (LIST | MAP | SET) == 0 && !on.is_text() => self.read(Place::Field(k)),
                    _ if on.is_text() => Hint::Is(Type::Text),
                    _ => self.holds(on),
                };
                out.push((*dst, h));
            }
            Op::SetIndex { on, key, src } => {
                let on = see(*on);
                if self.kinds(on) & LIST != 0 {
                    self.positions.insert((id, pc));
                    self.put(on, see(*src));
                } else {
                    self.define(on, see(*key), see(*src));
                }
            }
            Op::Define { on, key, src, .. } => self.define(see(*on), see(*key), see(*src)),
            Op::FindAccessor { dst, on, name: Const::Text(name), setter } => {
                let k = self.name(name);
                let h = match self.inherited(see(*on), k, Role::accessor(*setter)) {
                    Some(h) => h,
                    None => self.read(Place::Accessor(k, *setter)),
                };
                out.push((*dst, h));
            }
            Op::Instance { init: into, class, .. } | Op::FindInitializer { dst: into, class, .. } => {
                let class = self.now(see(*class));
                let h = match class {
                    Hint::Node(n) => self.initializer(n),
                    _ => Hint::Any,
                };
                out.push((*into, h));
                if let Op::Instance { dst, .. } = op { out.push((*dst, self.instance(class))); }
            }
            Op::GetPrototype { dst, src } => {
                let h = self.prototype(see(*src));
                out.push((*dst, h));
            }
            Op::GetInherited { dst, proto, name, .. } => {
                let h = self.field(see(*proto), name, rules);
                out.push((*dst, h));
            }
            Op::GetParent { dst, after, name, .. } if !rules.has(Rules::FIELD_ROLES) => {
                let parent = self.prototype(see(*after));
                let h = self.field(parent, name, rules);
                self.ask((id, pc), parent, name, Role::Getter);
                out.push((*dst, h));
            }
            Op::Initialize { class, object, args, .. } => {
                let (on, given) = (see(*object), all(args));
                if let Hint::Node(n) = self.now(see(*class)) {
                    let target = self.initializer(n);
                    self.call(at, target, on, &given);
                }
                out.push((*object, on));
            }
            Op::Accessor { on, key, function, setter, .. } => if let Hint::Name(k) = see(*key) {
                self.own(self.now(see(*on)), k, Role::accessor(*setter), see(*function));
                self.add(Place::Accessor(k, *setter), see(*function));
                if *setter {
                    let value = self.read(Place::Field(k));
                    self.invoke(see(*function), Hint::Unseen, &[value]);
                } else {
                    let value = self.invoke(see(*function), Hint::Unseen, &[]);
                    self.add(Place::Field(k), value);
                }
            },

            Op::New { dst, kind, items } => {
                let kinds = match *kind { abi::LIST | abi::TUPLE => LIST, abi::SET => SET, abi::MAP => MAP, _ => 0 };
                let n = Hint::Node(self.site(at, 0, kinds));
                if kinds & (LIST | SET) != 0 {
                    for &r in items { self.put(n, see(r)); }
                } else {
                    for pair in items.chunks_exact(2) {
                        // Some rules read the entries of a map as fields.
                        if let (Hint::Name(k), true) = (see(pair[0]), kinds == MAP) { self.add(Place::Field(k), see(pair[1])); }
                        self.define(n, see(pair[0]), see(pair[1]));
                    }
                }
                out.push((*dst, self.now(n)));
            }
            Op::NewSized { dst, kind, .. } => {
                let kinds = match *kind { abi::LIST | abi::TUPLE => LIST, abi::SET => SET, abi::MAP => MAP, _ => 0 };
                out.push((*dst, Hint::Node(self.site(at, 0, kinds))));
            }
            Op::NewObject { dst, proto, .. } | Op::NewInstance { dst, proto, .. } => {
                let n = self.thing(at, 0);
                self.add(Place::Inherits(n), see(*proto));
                out.push((*dst, Hint::Node(n)));
            }
            Op::NewClass { dst, bases, .. } => {
                let n = self.thing(at, CLASS);
                if let Some(&base) = bases.first() { self.add(Place::Inherits(n), see(base)); }
                out.push((*dst, Hint::Node(n)));
            }
            Op::NewCopy { dst, from, .. } => {
                let n = Hint::Node(self.site(at, 0, 0));
                let from = see(*from);
                let h = if matches!(from, Hint::Node(_)) { self.join(n, from) } else { n };
                out.push((*dst, h));
            }
            Op::NewFilled { dst, fill, .. } => {
                let fill = infer::const_type(fill).map_or(Hint::Unseen, Hint::Is);
                let h = self.made(at, LIST, fill);
                out.push((*dst, h));
            }
            Op::NewRepeated { dst, fill, .. } => {
                let h = self.made(at, LIST, see(*fill));
                out.push((*dst, h));
            }
            Op::Append { to, items } | Op::SetRun { on: to, items, .. } => for &r in &items.regs { self.put(see(*to), see(r)); },
            Op::Extend { to, from } => {
                let h = self.elements(see(*from));
                self.put(see(*to), h);
            }

            Op::Call { callee, receiver, args, results } => {
                let target = types.callee(pc).map_or(see(*callee), |g| Hint::Node(g as u32));
                let (receiver, given) = (receiver.map_or(Hint::Unseen, see), all(&args.regs));
                let h = self.call(at, target, receiver, &given);
                if let Results::To { first, count: 1.. } = results { out.push((*first, h)); }
            }
            Op::TailCall { callee, receiver, args } => {
                let target = types.callee(pc).map_or(see(*callee), |g| Hint::Node(g as u32));
                let (receiver, given) = (receiver.map_or(Hint::Unseen, see), all(&args.regs));
                let h = self.call(at, target, receiver, &given);
                self.returns(id, h);
            }
            Op::Expand { dst, src } => {
                let holds = self.elements(see(*src));
                let h = self.made(at, LIST, holds);
                out.push((*dst, h));
            }
            Op::CallList { dst, callee, receiver, parts, .. } => {
                let target = types.callee(pc).map_or(see(*callee), |g| Hint::Node(g as u32));
                let given = self.listed(target, parts, &see);
                let h = self.call(at, target, receiver.map_or(Hint::Unseen, see), &given);
                out.push((*dst, h));
            }
            Op::Construct { dst, class, args } => {
                let h = self.constructed(at, see(*class), |_, _| all(args));
                out.push((*dst, h));
            }
            Op::ConstructList { dst, class, parts } => {
                let h = self.constructed(at, see(*class), |w, target| w.listed(target, parts, &see));
                out.push((*dst, h));
            }
            Op::NewList { dst, parts } => {
                let n = Hint::Node(self.site(at, 0, LIST));
                for part in parts {
                    let h = match *part { Part::One(r) => see(r), Part::All(r) => self.elements(see(r)) };
                    self.put(n, h);
                }
                out.push((*dst, self.now(n)));
            }
            Op::InitializeList { class, object, parts, .. } => {
                let on = see(*object);
                if let Hint::Node(n) = self.now(see(*class)) {
                    let target = self.initializer(n);
                    let given = self.listed(target, parts, &see);
                    self.call(at, target, on, &given);
                }
                out.push((*object, on));
            }
            Op::Library { dst, id, args } => {
                let args = all(args);
                let h = self.native(at, *id, &args);
                out.push((*dst, h));
            }
            Op::Attempt { dst, id, on, args, .. } => {
                let given: Vec<Reg> = std::iter::once(*on).chain(args.iter().copied()).collect();
                let given = all(&given);
                let h = match given[0] {
                    on if self.kinds(on) & LIST != 0 => self.native(at, id.for_lists(), &given),
                    Hint::Unseen if id.for_lists() != *id => Hint::Unseen,
                    on if on != Hint::Is(Type::Text) && matches!(id, Intrinsic::TextSlice | Intrinsic::TextConcat | Intrinsic::TextAt) => Hint::Any,
                    _ => self.native(at, *id, &given),
                };
                out.push((*dst, h));
            }
            Op::Return { values } => if let Some(&r) = values.regs.first() { self.returns(id, see(r)); },
            Op::Yield { values, .. } => if let Some(&r) = values.regs.first() { self.put(Hint::Node((self.m.functions.len() + id) as u32), see(r)); },
            Op::Delegate { src, .. } => {
                let h = self.elements(see(*src));
                self.put(Hint::Node((self.m.functions.len() + id) as u32), h);
            }
            Op::Await { dst, src } => {
                let h = see(*src);
                let h = if self.kinds(h) & LATER != 0 { self.holds(h) } else { h };
                out.push((*dst, h));
            }
            Op::RestList { dst, .. } => {
                let h = self.read(Place::Rest(id));
                let h = self.made(at, LIST, h);
                out.push((*dst, h));
            }
            Op::Varargs { results: Results::To { first, count } } => {
                let h = self.read(Place::Rest(id));
                out.extend((*first..first + count).map(|r| (r, h)));
            }

            Op::Iterate { dst, src, over } => {
                let h = if matches!(over, super::Over::Values | super::Over::Default) { self.elements(see(*src)) } else { Hint::Any };
                let h = self.made(at, 0, h);
                out.push((*dst, h));
            }
            Op::Next { dst, iterator, has } => {
                let h = self.holds(see(*iterator));
                out.extend([(*dst, h), (*has, Hint::Is(Type::Bool))]);
            }
            Op::Unpack { first, count, src, how } => {
                let on = see(*src);
                let h = self.elements(on);
                out.extend((*first..first + count).map(|r| (r, h)));
                if let Spread::Rest(k) = how { out.push((first + k, if self.kinds(on) & LIST != 0 { on } else { Hint::Object })); }
            }
            Op::ForPrep { at: first, .. } | Op::ForLoop { at: first, .. } => {
                let h = match (see(*first), see(first + 1), see(first + 2)) { (a, b, c) if a == b && b == c && a.ty() != Type::Any => a, _ => usual };
                out.extend((*first..first + 3).map(|r| (r, h)));
            }
            _ => {}
        }
    }

    /// The arguments that the functions `callee` can be get from `parts`. From the first list on any of the rest can be
    /// any argument.
    fn listed(&mut self, callee: Hint, parts: &[Part], see: &dyn Fn(Reg) -> Hint) -> Vec<Hint> {
        let alone = parts.iter().take_while(|p| matches!(p, Part::One(_))).count();
        let mut out: Vec<Hint> = parts[..alone].iter().map(|p| see(p.reg())).collect();
        let mut rest = Hint::Unseen;
        for part in &parts[alone..] {
            let h = match *part { Part::One(r) => see(r), Part::All(r) => self.elements(see(r)) };
            rest = self.join(rest, h);
        }
        let most = match self.now(callee) {
            Hint::Node(n) => self.nodes[n as usize].functions.iter().map(|&g| self.m.functions[g].params).max().unwrap_or(0),
            _ => 0,
        };
        // One more than the parameters is what a rest parameter gets.
        out.resize((most + 1).max(alone + 1), rest);
        out
    }

    /// What initializes the instances of `n`: a function does that itself.
    fn initializer(&mut self, n: u32) -> Hint {
        match self.read(Place::Init(n)) {
            Hint::Unseen if !self.nodes[n as usize].functions.is_empty() => Hint::Node(n),
            init => init,
        }
    }

    /// What constructing `class` makes with the arguments that `given` finds for its initializer.
    fn constructed(&mut self, at: At, class: Hint, given: impl FnOnce(&mut Self, Hint) -> Vec<Hint>) -> Hint {
        let class = self.now(class);
        let made = self.instance(class);
        if let Hint::Node(n) = class {
            let target = self.initializer(n);
            let given = given(self, target);
            self.call(at, target, made, &given);
        }
        made
    }

    fn call(&mut self, at: At, callee: Hint, receiver: Hint, args: &[Hint]) -> Hint {
        match self.now(callee) {
            Hint::Native(id) => {
                let mut all = vec![receiver];
                all.extend_from_slice(args);
                self.native(at, id, &all)
            }
            callee => {
                if let Hint::Node(n) = callee {
                    let functions = self.nodes[n as usize].functions.clone();
                    self.calls.insert((at.id, at.pc), functions);
                } else {
                    self.calls.remove(&(at.id, at.pc));
                }
                self.invoke(callee, receiver, args)
            }
        }
    }

    fn returns(&mut self, id: FuncId, h: Hint) {
        let f = &self.m.functions[id];
        if direct(f) { self.add(Place::Result(id), h); }
        else if !f.traits.generator { self.put(Hint::Node((self.m.functions.len() + id) as u32), h); }
    }

    /// Join a state with the one at a place where control meets.
    fn arrive(&mut self, states: &mut BTreeMap<usize, Vec<Hint>>, work: &mut BTreeSet<usize>, to: usize, st: &[Hint]) {
        self.budget = self.budget.saturating_sub(st.len() as u64 + 1);
        let Some(old) = states.get_mut(&to) else {
            states.insert(to, st.to_vec());
            work.insert(to);
            return;
        };
        for (old, &new) in old.iter_mut().zip(st) {
            if *old == new { continue; }
            let joined = self.join(*old, new);
            if joined != self.now(*old) {
                *old = joined;
                work.insert(to);
            }
        }
    }

    /// Follow a function. With `found` also note what its instructions read and write.
    fn follow(&mut self, id: FuncId, types: &Types, shape: &Shape, found: Option<&mut Hints>) {
        let m = self.m;
        let f = &m.functions[id];
        if f.code.is_empty() { return; }
        let mut first = vec![Hint::Unseen; f.regs];
        for (r, first) in first.iter_mut().enumerate().take(super::live::inputs(f)) {
            *first = match f.param_types.get(r) {
                Some(&t) if t != Type::Any => Hint::Is(t),
                _ if r < f.params => self.read(Place::Param(id, r)),
                _ => Hint::Any,
            };
        }
        let (mut states, mut work) = (BTreeMap::from([(0, first)]), BTreeSet::from([0]));
        if let Some(h) = f.frame_handler {
            let mut st = states[&0].clone();
            st[h.value] = Hint::Any;
            self.arrive(&mut states, &mut work, h.at, &st);
        }
        let mut out = vec![];
        while let Some(at) = work.pop_first() {
            if self.budget == 0 { return; }
            let mut st = states[&at].clone();
            for pc in at..f.code.len() {
                let op = &f.code[pc].op;
                self.budget = self.budget.saturating_sub(1);
                self.write(At { id, pc, rules: m.rules_at(f, pc) }, types, op, &mut st, &mut out);
                if let Some(to) = op.target() { self.arrive(&mut states, &mut work, to, &st); }
                if let Op::Enter { handler, value, .. } = op {
                    let before = std::mem::replace(&mut st[*value], Hint::Any);
                    self.arrive(&mut states, &mut work, *handler, &st);
                    st[*value] = before;
                }
                if op.ends() { break; }
                if shape.meets.get(pc + 1) == Some(&true) {
                    self.arrive(&mut states, &mut work, pc + 1, &st);
                    break;
                }
            }
        }
        let Some(found) = found else { return };
        for (at, mut st) in states {
            for pc in at..f.code.len() {
                if pc != at && shape.meets[pc] { break; }
                let op = &f.code[pc].op;
                op.visit(&mut |r, written| if !written && types.get(pc, r) == Type::Any {
                    note(&mut found.types, pc, r, false, st[r]);
                    let elements = match st[r] {
                        Hint::View(kinds) => Elements::Numbers(kinds),
                        h if self.kinds(h) == LIST => Elements::Words,
                        _ => return,
                    };
                    found.elements.push((pc as u32, r as u32, elements));
                });
                self.write(At { id, pc, rules: m.rules_at(f, pc) }, types, op, &mut st, &mut out);
                op.visit(&mut |r, written| if written {
                    note(&mut found.types, pc, r, true, st[r]);
                    if matches!(st[r], Hint::Node(_) | Hint::Made(_) | Hint::View(_) | Hint::Object) { found.objects.push((pc as u32, r as u32)); }
                });
                if op.ends() { break; }
            }
        }
    }

    /// Change the state as the instruction does.
    fn write(&mut self, at: At, types: &Types, op: &Op, st: &mut [Hint], out: &mut Vec<(Reg, Hint)>) {
        self.step(at, types, op, st, out);
        // The register of an exception is written where the handler starts.
        if !matches!(op, Op::Enter { .. }) { op.visit(&mut |r, written| if written { st[r] = Hint::Any; }); }
        for (r, h) in out.drain(..) { st[r] = self.now(h); }
    }
}

/// `(instruction, twice the register and one for after the instruction, type)`. `Any` is something known that has no type.
type Found = (u32, u32, Type);

/// What was found for a function, in any order.
#[derive(Default)]
struct Hints { types: Vec<Found>, elements: Vec<(u32, u32, Elements)>, objects: Vec<(u32, u32)> }

fn note(found: &mut Vec<Found>, pc: usize, r: Reg, after: bool, h: Hint) {
    let ty = match h {
        // Its use may still tell.
        Hint::Unseen | Hint::Any => return,
        h => h.ty(),
    };
    found.push((pc as u32, 2 * r as u32 + u32::from(after), ty));
}

/// Where control meets in a function.
struct Shape { meets: Vec<bool>, starts: Vec<usize> }

impl Shape {
    /// None for a function that is too much to follow.
    fn of(f: &Function) -> Option<Self> {
        let mut meets = vec![false; f.code.len()];
        if let Some(first) = meets.first_mut() { *first = true; }
        let handlers = f.code.iter().filter_map(|i| match i.op { Op::Enter { handler, .. } => Some(handler), _ => None });
        for to in f.code.iter().filter_map(|i| i.op.target()).chain(handlers).chain(f.frame_handler.map(|h| h.at)) {
            if let Some(meets) = meets.get_mut(to) { *meets = true; }
        }
        let starts: Vec<usize> = meets.iter().enumerate().filter(|(_, m)| **m).map(|(pc, _)| pc).collect();
        (starts.len().saturating_mul(f.regs) <= MAX_STATE).then_some(Self { meets, starts })
    }
}

// What values are used for next, from the end of a function to its start.

const UNUSED: u8 = 0;
const NUMBER: u8 = 1;
const OTHER: u8 = 2;

impl World<'_> {
    /// Whether values are used as numbers, given what each start of a stretch of code found before. Returns whether
    /// that changed. `needs` are the parameters of all functions.
    fn uses(
        &self, id: FuncId, types: &Types, shape: &Shape, needs: &[Vec<u8>], states: &mut BTreeMap<usize, Vec<u8>>, mut found: Option<&mut Vec<Found>>,
    ) -> bool {
        let f = &self.m.functions[id];
        let mut changed = false;
        let mut end = f.code.len();
        for &start in shape.starts.iter().rev() {
            let mut st = states.get(&end).cloned().unwrap_or_else(|| vec![UNUSED; f.regs]);
            for pc in (start..end).rev() {
                let (op, rules) = (&f.code[pc].op, self.m.rules_at(f, pc));
                if op.ends() { st.fill(UNUSED); }
                if let Some(other) = op.target().and_then(|to| states.get(&to)) {
                    for (a, &b) in st.iter_mut().zip(other) {
                        *a = match (*a, b) { (UNUSED, x) | (x, UNUSED) => x, (x, y) if x == y => x, _ => OTHER };
                    }
                }
                let ty = number_type(self.m, rules);
                if let Some(found) = found.as_deref_mut() {
                    op.visit(&mut |r, written| if written && st[r] == NUMBER { found.push((pc as u32, 2 * r as u32 + 1, ty)); });
                }
                self.demand(id, pc, op, rules, needs, &mut st);
                if let Some(found) = found.as_deref_mut() {
                    op.visit(&mut |r, written| if !written && st[r] == NUMBER && types.get(pc, r) == Type::Any {
                        found.push((pc as u32, 2 * r as u32, ty));
                    });
                }
            }
            if states.get(&start) != Some(&st) {
                states.insert(start, st);
                changed = true;
            }
            end = start;
        }
        changed
    }

    /// Change what registers are used for from after the instruction to before it.
    fn demand(&self, id: FuncId, pc: usize, op: &Op, rules: Rules, needs: &[Vec<u8>], st: &mut [u8]) {
        let mut result = UNUSED;
        if !matches!(op, Op::Enter { .. }) { op.visit(&mut |r, written| if written { result = std::mem::take(&mut st[r]); }); }
        let doubles = rules.has(Rules::DOUBLE_NUMBERS);
        match op {
            Op::Copy { src, .. } | Op::CopyValue { src, .. } => if st[*src] != NUMBER && result != UNUSED { st[*src] = result; },
            Op::Binary { op, lhs, rhs, .. } => {
                // Other rules repeat, format and combine things that are no numbers.
                let number = match op { Arith::Add => result == NUMBER, Arith::Div | Arith::IDiv | Arith::Pow => true, _ => doubles };
                if !number { return; }
                st[*lhs] = NUMBER;
                if let Operand::Reg(r) = rhs { st[*r] = NUMBER; }
            }
            Op::Negate { src, .. } | Op::Increment { src, .. } => st[*src] = NUMBER,
            Op::Invert { src, .. } if doubles => st[*src] = NUMBER,
            Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. }
                if matches!(op, Compare::Lt | Compare::Le | Compare::Gt | Compare::Ge) => for r in [*lhs, *rhs] {
                    // Texts have an order too.
                    if st[r] == UNUSED { st[r] = NUMBER; }
                },
            Op::GetIndex { on, key, .. } | Op::SetIndex { on, key, .. } => {
                if self.positions.contains(&(id, pc)) { st[*key] = NUMBER; }
                st[*on] = OTHER;
            }
            Op::GetField { on, .. } | Op::Method { on, .. } | Op::SetField { on, .. } | Op::DefineField { on, .. } => st[*on] = OTHER,
            Op::Length { src, .. } | Op::Iterate { src, .. } | Op::Unpack { src, .. } => st[*src] = OTHER,
            Op::Construct { class, args, .. } => {
                self.passed(id, pc, args, needs, st);
                st[*class] = OTHER;
            }
            Op::Call { callee, args, .. } | Op::TailCall { callee, args, .. } => {
                self.passed(id, pc, &args.regs, needs, st);
                st[*callee] = OTHER;
            }
            Op::Library { id, args, .. } => {
                let numbers = vec![Type::Num; args.len()];
                if *id != Intrinsic::NumberOf && infer::library_type(rules, *id, &numbers) == Type::Num && infer::library_computes(rules, *id, &numbers) {
                    for &r in args { st[r] = NUMBER; }
                }
            }
            _ => {}
        }
    }

    /// Arguments of a call are used as all the functions it reaches use their parameters.
    fn passed(&self, id: FuncId, pc: usize, args: &[Reg], needs: &[Vec<u8>], st: &mut [u8]) {
        let Some(functions) = self.calls.get(&(id, pc)).filter(|f| !f.is_empty() && f.len() <= MOST_FUNCTIONS) else { return };
        for (i, &r) in args.iter().enumerate() {
            let number = |&g: &FuncId| needs[g].get(i + usize::from(self.m.functions[g].traits.method)) == Some(&NUMBER);
            if functions.iter().all(number) { st[r] = NUMBER; }
        }
    }
}

/// The functions that calls are expected to reach, by the function and instruction of the call.
pub(super) fn reached(m: &Module, types: &[Types]) -> BTreeMap<(FuncId, usize), Vec<FuncId>> {
    let shapes: Vec<Option<Shape>> = m.functions.iter().map(Shape::of).collect();
    followed(m, types, &shapes).map(|w| w.calls).unwrap_or_default()
}

/// The calls that are expected to reach one function.
pub(super) fn callees(m: &Module, types: &[Types]) -> BTreeMap<(FuncId, usize), FuncId> {
    callees_and_accessors(m, types).0
}

/// These calls, and the fields that an object is expected to have an accessor for.
pub(super) fn callees_and_accessors(m: &Module, types: &[Types]) -> (BTreeMap<(FuncId, usize), FuncId>, BTreeSet<(FuncId, usize)>) {
    let shapes: Vec<Option<Shape>> = m.functions.iter().map(Shape::of).collect();
    let Some(w) = followed(m, types, &shapes) else { return Default::default() };
    let calls = w.calls.iter().filter_map(|(&at, functions)| match functions[..] { [g] => Some((at, g)), _ => None }).collect();
    (calls, w.asked)
}

/// The functions that are followed.
fn known(shapes: &[Option<Shape>]) -> Vec<(FuncId, &Shape)> { shapes.iter().enumerate().filter_map(|(id, s)| Some((id, s.as_ref()?))).collect() }

/// Follow the program until nothing changes. None when it is too much.
fn followed<'m>(m: &'m Module, types: &[Types], shapes: &[Option<Shape>]) -> Option<World<'m>> {
    if types.len() != m.functions.len() { return None; }
    let mut w = World::new(m);
    // What nobody follows can be anything.
    for (f, _) in m.functions.iter().zip(shapes).filter(|(_, s)| s.is_none()) {
        for i in &f.code {
            if let Op::SetField { name: Const::Text(name), .. } | Op::DefineField { name: Const::Text(name), .. } = &i.op {
                let k = w.name(name);
                w.add(Place::Field(k), Hint::Any);
            }
        }
    }
    let known = known(shapes);
    for round in 0..ROUNDS {
        w.changed = false;
        w.early = round < EARLY;
        for &(id, shape) in &known { w.follow(id, &types[id], shape, None); }
        if w.budget == 0 {
            if super::logging() { eprintln!("[ir] expected types: gave up, the program is too large to follow"); }
            return None;
        }
        if !w.changed && round >= EARLY { break; }
    }
    Some(w)
}

/// Add to the types of every function what its registers are expected to hold.
pub(crate) fn module(m: &Module, types: &mut [Types]) {
    let shapes: Vec<Option<Shape>> = m.functions.iter().map(Shape::of).collect();
    let Some(mut w) = followed(m, types, &shapes) else { return };
    let known = known(&shapes);
    let mut found: Vec<Hints> = m.functions.iter().map(|_| Default::default()).collect();
    for &(id, shape) in &known { w.follow(id, &types[id], shape, Some(&mut found[id])); }

    let mut needs: Vec<Vec<u8>> = m.functions.iter().map(|f| vec![UNUSED; f.params]).collect();
    for round in 1..=USE_ROUNDS {
        for &(id, shape) in &known {
            let mut states = BTreeMap::new();
            for _ in 0..ROUNDS { if !w.uses(id, &types[id], shape, &needs, &mut states, None) { break; } }
            if round == USE_ROUNDS { w.uses(id, &types[id], shape, &needs, &mut states, Some(&mut found[id].types)); }
            if let Some(first) = states.get(&0) { needs[id].clear(); needs[id].extend(first.iter().take(m.functions[id].params)); }
        }
    }
    for (types, Hints { types: mut found, mut elements, mut objects }) in types.iter_mut().zip(found) {
        // What was followed there comes before what the use tells.
        found.sort_by_key(|&(pc, r, _)| (pc, r));
        found.dedup_by_key(|&mut (pc, r, _)| (pc, r));
        found.retain(|f| f.2 != Type::Any);
        elements.sort_by_key(|&(pc, r, _)| (pc, r));
        elements.dedup_by_key(|&mut (pc, r, _)| (pc, r));
        objects.sort_unstable();
        types.expect(found, elements, objects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Over};

    const RULES: Rules = Rules::DOUBLE_NUMBERS.with(Rules::ADD_TEXT).with(Rules::COERCES_TO_NUMBER);

    fn typed(functions: Vec<Function>) -> (Module, Vec<Types>) {
        let mut m = Module { rules: RULES, functions, init: vec![0], ..Module::default() };
        m.library.methods = vec![
            (abi::ON_LIST, "push".into(), Intrinsic::ListPush), (abi::ON_LIST, "map".into(), Intrinsic::ListMap),
            (abi::ON_TEXT, "unit".into(), Intrinsic::TextUnitAt), (abi::ON_FUNCTION, "unit".into(), Intrinsic::CallWithReceiver),
        ];
        m.library.properties = vec![(abi::ON_LIST, "size".into(), Intrinsic::Length)];
        m.library.hooks = vec![(Hook::Initialize, "init".into())];
        m.library.methods.push((abi::ON_TYPED, "fill".into(), Intrinsic::TypedFill));
        m.library.views = vec![(abi::ELEM_U8, "Bytes".into()), (abi::ELEM_I32, "Ints".into())];
        let mut types = infer::module(&m);
        module(&m, &mut types);
        (m, types)
    }

    /// The expected type of what the last instruction that writes `r` of the function gives it.
    fn after((m, types): &(Module, Vec<Types>), id: FuncId, r: Reg) -> Type {
        let mut at = None;
        for (pc, i) in m.functions[id].code.iter().enumerate() { i.op.visit(&mut |w, written| if written && w == r { at = Some(pc); }); }
        types[id].expected_after(at.unwrap(), r)
    }

    fn method(b: &mut Builder, on: Reg, name: &str, args: &[Reg]) -> Reg {
        let (f, out) = (b.reg(), b.reg());
        b.emit(Op::GetField { dst: f, on, name: Const::text(name), called: true });
        b.emit(Op::Call { callee: f, receiver: Some(on), args: Args::from(args.to_vec()), results: Results::one(out) });
        out
    }

    fn object(b: &mut Builder, fields: &[(&str, Const)]) -> Reg {
        let (o, v) = (b.reg(), b.reg());
        b.emit(Op::New { dst: o, kind: abi::OBJECT, items: vec![] });
        for (name, value) in fields {
            b.constant(v, value.clone());
            b.emit(Op::DefineField { on: o, name: Const::text(name), src: v });
        }
        o
    }

    #[test]
    fn a_field_is_expected_to_hold_what_is_stored_under_its_name() {
        let mut b = Builder::new("main", 0);
        object(&mut b, &[("x", Const::Num(1.0)), ("y", Const::Num(1.0)), ("z", Const::Nil)]);
        let o = object(&mut b, &[("x", Const::Num(2.0)), ("y", Const::text("a")), ("z", Const::Num(3.0))]);
        let (list, x, y, z) = (b.reg(), b.reg(), b.reg(), b.reg());
        // Through a list and a global, which nobody proves anything of.
        b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![o] });
        b.set_global("all", list);
        let (all, zero, p) = (b.reg(), b.reg(), b.reg());
        b.get_global(all, "all");
        b.constant(zero, Const::Num(0.0));
        b.emit(Op::GetIndex { dst: p, on: all, key: zero });
        for (r, name) in [(x, "x"), (y, "y"), (z, "z")] { b.get_field(r, p, name); }
        b.ret([x, y, z]);
        let all = typed(vec![b.finish().unwrap()]);
        assert_eq!([x, y, z, p].map(|r| after(&all, 0, r)), [Type::Num, Type::Any, Type::Num, Type::Any]);
        // Nothing is proven by that.
        let last = all.0.functions[0].code.len() - 1;
        assert_eq!(all.1[0].get(last, x), Type::Any);
        assert_eq!(all.1[0].expected(last, x), Type::Num);
    }

    #[test]
    fn elements_are_what_the_program_puts_in_lists_from_one_place() {
        for (pushed, expected) in [(Const::Num(2.0), Type::Num), (Const::text("a"), Type::Any)] {
            let mut b = Builder::new("main", 0);
            let (list, v, f) = (b.reg(), b.reg(), b.reg());
            b.constant(v, Const::Num(1.0));
            b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![v] });
            b.constant(v, pushed);
            let size = method(&mut b, list, "push", &[v]);
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            let mapped = method(&mut b, list, "map", &[f]);
            let (it, step, has) = (b.reg(), b.reg(), b.reg());
            b.emit(Op::Iterate { dst: it, src: mapped, over: Over::Default });
            b.emit(Op::Next { dst: step, iterator: it, has });
            b.ret([step]);
            let mut g = Builder::new("same", 2);
            g.ret([0]);
            let all = typed(vec![b.finish().unwrap(), g.finish().unwrap()]);
            assert_eq!((after(&all, 0, size), after(&all, 0, step)), (Type::Num, expected));
            assert_eq!((all.1[1].expected(0, 0), all.1[1].get(0, 0)), (expected, Type::Any));
        }
    }

    #[test]
    fn calls_through_fields_pass_and_give_types() {
        let mut b = Builder::new("main", 0);
        let (class, f, n) = (b.reg(), b.reg(), b.reg());
        b.emit(Op::NewClass { dst: class, name: Const::text("C"), bases: vec![], members: None });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        b.set_field(class, "init", f);
        b.emit(Op::Closure { dst: f, function: 2, captures: vec![] });
        b.set_field(class, "area", f);
        b.constant(n, Const::Num(2.0));
        let o = b.reg();
        b.emit(Op::Construct { dst: o, class, args: vec![n] });
        b.set_global("shape", o);
        b.get_global(o, "shape");
        let out = method(&mut b, o, "area", &[]);
        b.ret([out]);
        let mut init = Builder::new("init", 2);
        init.function().traits.method = true;
        init.set_field(0, "side", 1);
        init.ret(Args::none());
        let mut area = Builder::new("area", 1);
        area.function().traits.method = true;
        let side = area.reg();
        area.get_field(side, 0, "side");
        area.ret([side]);
        let all = typed(vec![b.finish().unwrap(), init.finish().unwrap(), area.finish().unwrap()]);
        assert_eq!(all.1[1].expected(0, 1), Type::Num);
        assert_eq!((after(&all, 2, side), after(&all, 0, out)), (Type::Num, Type::Num));
    }

    #[test]
    fn functions_have_the_methods_of_the_library_after_their_own() {
        for own in [false, true] {
            let mut b = Builder::new("main", 0);
            let (f, g, o, called) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.emit(Op::Closure { dst: g, function: 2, captures: vec![] });
            // Something else has a method of that name.
            b.emit(Op::New { dst: o, kind: abi::OBJECT, items: vec![] });
            b.set_field(o, "unit", g);
            if own { b.set_field(f, "unit", g); }
            b.emit(Op::GetField { dst: called, on: f, name: Const::text("unit"), called: true });
            b.emit(Op::Call { callee: called, receiver: Some(f), args: Args::none(), results: Results::one(o) });
            b.ret([o]);
            let at = b.function().code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
            let same = |name| { let mut b = Builder::new(name, 0); b.ret(Args::none()); b.finish().unwrap() };
            let (m, types) = typed(vec![b.finish().unwrap(), same("first"), same("second")]);
            assert_eq!(callees(&m, &types).get(&(0, at)), own.then_some(&2));
        }
    }

    #[test]
    fn what_is_used_as_a_number_is_expected_to_be_one() {
        let mut b = Builder::new("main", 1);
        let (f, x, y, z, out) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        for (r, name) in [(x, "x"), (y, "y"), (z, "z")] { b.get_global(r, name); }
        b.binary(out, Arith::Mul, x, x);
        b.call(out, f, [y]);
        b.get_field(out, z, "other");
        b.ret([out]);
        let mut g = Builder::new("half", 1);
        let v = g.reg();
        g.binary(v, Arith::Div, 0usize, Const::Num(2.0));
        g.ret([v]);
        let all = typed(vec![b.finish().unwrap(), g.finish().unwrap()]);
        assert_eq!([x, y, z].map(|r| after(&all, 0, r)), [Type::Num, Type::Num, Type::Any]);
        assert_eq!(all.1[1].expected(0, 0), Type::Num);
    }

    #[test]
    fn the_kinds_of_numbers_that_a_view_has_go_where_it_goes() {
        // `sum(made, n)` reads the elements of a view that comes through a call, a method and a captured variable.
        let mut b = Builder::new("main", 0);
        let (bytes, ints, n, v, f, g, out) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.constant(n, Const::Num(8.0));
        b.get_global(bytes, "Bytes");
        b.get_global(ints, "Ints");
        b.emit(Op::Construct { dst: v, class: ints, args: vec![n] });
        let filled = method(&mut b, v, "fill", &[n]);
        let other = b.reg();
        b.emit(Op::Construct { dst: other, class: bytes, args: vec![n] });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![crate::ir::Capture::Reg(filled)] });
        b.emit(Op::Closure { dst: g, function: 2, captures: vec![] });
        b.call(out, f, [other]);
        b.call(out, g, [filled]);
        b.call(out, g, [other]);
        b.ret([out]);
        let mut one = Builder::new("one", 1);
        one.function().captures = 1;
        let (zero, own, x, y) = (one.reg(), one.reg(), one.reg(), one.reg());
        one.constant(zero, Const::Num(0.0));
        one.emit(Op::GetCapture { dst: own, index: 0 });
        one.emit(Op::GetIndex { dst: x, on: own, key: zero });
        one.emit(Op::GetIndex { dst: y, on: 0, key: zero });
        one.ret([x, y]);
        let mut both = Builder::new("both", 1);
        let (zero, x) = (both.reg(), both.reg());
        both.constant(zero, Const::Num(0.0));
        both.emit(Op::GetIndex { dst: x, on: 0, key: zero });
        both.ret([x]);
        let all = typed(vec![b.finish().unwrap(), one.finish().unwrap(), both.finish().unwrap()]);
        let (ints, bytes) = (1 << abi::ELEM_I32, 1 << abi::ELEM_U8);
        assert_eq!(all.1[1].elements(2, own), Some(Elements::Numbers(ints)));
        assert_eq!(all.1[1].elements(3, 0), Some(Elements::Numbers(bytes)));
        assert_eq!(all.1[2].elements(1, 0), Some(Elements::Numbers(ints | bytes)));
        assert_eq!(after(&all, 1, 3), Type::Num);
    }

    #[test]
    fn different_uses_on_two_paths_tell_nothing() {
        let mut b = Builder::new("main", 2);
        let (x, out, other) = (b.reg(), b.reg(), b.label());
        b.get_global(x, "x");
        b.branch(1, true, other);
        b.binary(out, Arith::Mul, x, x);
        b.ret([out]);
        b.bind(other);
        b.get_field(out, x, "size");
        b.ret([out]);
        let all = typed(vec![b.finish().unwrap()]);
        assert_eq!(all.1[0].expected_after(0, x), Type::Any);
        assert_eq!(all.1[0].expected(2, x), Type::Num);
    }

    #[test]
    fn lists_that_hold_each_other_come_to_an_end() {
        let mut b = Builder::new("main", 0);
        let (x, y) = (b.reg(), b.reg());
        b.emit(Op::New { dst: x, kind: abi::LIST, items: vec![] });
        b.emit(Op::New { dst: y, kind: abi::LIST, items: vec![x] });
        method(&mut b, x, "push", &[y]);
        method(&mut b, x, "push", &[x]);
        b.ret([x]);
        let all = typed(vec![b.finish().unwrap()]);
        assert_eq!(after(&all, 0, x), Type::Any);
    }
}
