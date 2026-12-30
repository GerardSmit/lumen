//! The objects that every realm has from the start. A state refers to them by number, and has what they are
//! like only where a script changed something. The numbers are those of [`Baseline`], which every process of
//! the same Lumen makes in the same way.

use std::collections::VecDeque;
use std::mem::Discriminant;
use std::sync::OnceLock;

use lumen_common::fasthash::{fnv1a64, FastMap, FNV1A64_OFFSET};
use lumen_common::image::wire::Writer;

use crate::interpreter::Interp;
use crate::value::{Callable, Exotic, Gc, NativeFn, Object, Property, Value};

/// What can be told about a built-in without its properties. Objects that play the same part in two realms have
/// the same.
#[derive(Clone, Copy, PartialEq)]
struct Kind {
    call: Discriminant<Callable>,
    /// The address of the code of a native.
    code: usize,
    exotic: Exotic,
    constructor: bool,
}

impl Kind {
    fn of(object: &Object) -> Kind {
        let code = if let Callable::Native(f) = object.call { f as usize } else { 0 };
        Kind { call: std::mem::discriminant(&object.call), code, exotic: object.exotic, constructor: object.is_constructor }
    }
}

/// A value of a property, as plain data.
#[derive(Debug, PartialEq)]
enum Word {
    Undefined,
    Null,
    Bool(bool),
    Num(u64),
    Text(Box<str>),
    /// The name of a symbol in property maps.
    Symbol(Box<str>),
    Node(u32),
    /// What only native code could change.
    Other,
}

enum Slot {
    Data(Word),
    Accessor([Option<Word>; 2]),
}

pub(super) struct Node {
    kind: Kind,
    extensible: bool,
    plain: bool,
    proto: Option<u32>,
    props: Vec<(Box<str>, u8, Slot)>,
    /// What it is called in messages.
    pub name: String,
}

/// What a new realm consists of.
pub(super) struct Baseline {
    pub nodes: Vec<Node>,
    roots: Vec<(String, u32)>,
    /// The first node with the native code at an address.
    codes: FastMap<usize, u32>,
    /// Tells whether the numbers mean the same in another process.
    pub hash: u64,
    pub internal: super::natives::Internal,
}

const WRITABLE: u8 = 1;
const ENUMERABLE: u8 = 2;
const CONFIGURABLE: u8 = 4;

fn flags(p: &Property) -> u8 {
    u8::from(p.writable()) | u8::from(p.enumerable()) << 1 | u8::from(p.configurable()) << 2
}

/// Those that native code finds by itself, in a fixed order.
fn roots(i: &Interp) -> Vec<(String, Gc)> {
    let protos = [
        ("Object.prototype", &i.object_proto),
        ("Function.prototype", &i.function_proto),
        ("Array.prototype", &i.array_proto),
        ("String.prototype", &i.string_proto),
        ("Number.prototype", &i.number_proto),
        ("Boolean.prototype", &i.boolean_proto),
        ("Symbol.prototype", &i.symbol_proto),
    ];
    let mut roots: Vec<(String, Gc)> = protos.map(|(name, g)| (name.to_owned(), g.clone())).into();
    let mut named: Vec<_> = i.error_protos.iter().map(|(name, g)| (format!("{name}.prototype"), g.clone())).collect();
    named.sort_by(|a, b| a.0.cmp(&b.0));
    roots.append(&mut named);
    roots.extend(i.eval_fn.iter().map(|g| ("eval".to_owned(), g.clone())));
    named.extend(i.extra_protos.iter().map(|(name, g)| ((*name).to_owned(), g.clone())));
    named.sort_by(|a, b| a.0.cmp(&b.0));
    roots.append(&mut named);
    roots.push((GLOBAL.to_owned(), i.global.clone()));
    for (name, f) in [("a call with a list", i.call_list()), ("a construction with a list", i.construct_list())] {
        roots.extend(f.as_obj().map(|g| (name.to_owned(), g.clone())));
    }
    roots
}

pub(super) const GLOBAL: &str = "globalThis";

impl Baseline {
    /// That of this build of Lumen.
    pub fn get() -> &'static Baseline {
        static BASELINE: OnceLock<Baseline> = OnceLock::new();
        BASELINE.get_or_init(|| {
            // A realm of its own thread leaves nothing behind in this one.
            let made = std::thread::Builder::new().stack_size(8 << 20).spawn(Baseline::make);
            match made.map(std::thread::JoinHandle::join) {
                Ok(Ok(baseline)) => baseline,
                Ok(Err(panic)) => std::panic::resume_unwind(panic),
                Err(_) => crate::interpreter::sym_for_apart(Baseline::make),
            }
        })
    }

    fn make() -> Baseline {
        let mut engine = crate::Engine::new();
        let i = &mut *engine.interp;
        let global = i.global.clone();
        if i.materialize_lazy_globals(&global, None).is_err() {
            unreachable!("a new realm has all of its globals");
        }
        let mut numbers = FastMap::default();
        let mut all: Vec<(Gc, String)> = Vec::new();
        let mut number = |all: &mut Vec<(Gc, String)>, g: &Gc, name: &dyn Fn() -> String| {
            let next = all.len() as u32;
            let n = *numbers.entry(Gc::as_ptr(g) as usize).or_insert(next);
            if n == next {
                all.push((g.clone(), name()));
            }
            n
        };
        let roots = roots(i).into_iter().map(|(name, g)| (name.clone(), number(&mut all, &g, &|| name.clone()))).collect();
        let mut nodes = Vec::new();
        while let Some((g, name)) = all.get(nodes.len()).cloned() {
            i.materialize(&g);
            let object = g.borrow();
            let proto = object.proto.as_ref().map(|p| number(&mut all, p, &|| format!("the prototype of {name}")));
            let mut props = Vec::new();
            for (key, p) in object.props.iter() {
                let shown = || shown_key(i, &name, &key);
                let mut word = |v: &Value, part: &str| match v {
                    Value::Obj(g) => Word::Node(number(&mut all, g, &|| format!("{part}{}", shown()))),
                    v => plain_word(v),
                };
                let slot = if p.accessor() {
                    Slot::Accessor([p.getter().map(|v| word(v, "the getter of ")), p.setter().map(|v| word(v, "the setter of "))])
                } else {
                    Slot::Data(word(&p.value(), ""))
                };
                props.push((Box::from(&*key), flags(&p), slot));
            }
            let (extensible, plain) = (object.extensible, object.ic_plain.get());
            nodes.push(Node { kind: Kind::of(&object), extensible, plain, proto, props, name });
        }
        drop(all);
        let mut codes = FastMap::default();
        for (n, node) in nodes.iter().enumerate().filter(|(_, node)| node.kind.code != 0) {
            codes.entry(node.kind.code).or_insert(n as u32);
        }
        let internal = super::natives::Internal::all(&mut engine, |code| codes.contains_key(&code));
        let mut baseline = Baseline { nodes, roots, codes, hash: 0, internal };
        baseline.hash = baseline.hashed();
        baseline
    }

    /// Everything that is the same in each process.
    fn hashed(&self) -> u64 {
        fn word(w: &mut Writer, word: &Word) {
            match word {
                Word::Undefined => w.u8(0),
                Word::Null => w.u8(1),
                Word::Bool(b) => w.u8(2 + u8::from(*b)),
                Word::Num(n) => {
                    w.u8(4);
                    w.u64_le(*n);
                }
                Word::Text(t) => {
                    w.u8(5);
                    w.str(t);
                }
                Word::Symbol(key) => {
                    w.u8(6);
                    w.str(key);
                }
                Word::Node(n) => {
                    w.u8(7);
                    w.uv((*n).into());
                }
                Word::Other => w.u8(8),
            }
        }
        let mut w = Writer::new();
        for node in &self.nodes {
            w.u8(node.kind.exotic as u8);
            for flag in [node.kind.constructor, node.kind.code != 0, node.extensible, node.plain] {
                w.bool(flag);
            }
            w.uv(node.proto.map_or(0, |n| u64::from(n) + 1));
            for (key, flags, slot) in &node.props {
                w.str(key);
                w.u8(*flags);
                match slot {
                    Slot::Data(value) => word(&mut w, value),
                    Slot::Accessor(parts) => parts.iter().for_each(|part| word(&mut w, part.as_ref().unwrap_or(&Word::Other))),
                }
            }
        }
        for (name, node) in &self.roots {
            w.str(name);
            w.uv((*node).into());
        }
        fnv1a64(FNV1A64_OFFSET, &w.finish())
    }
}

/// `object.key` or `object[symbol]`.
pub(super) fn shown_key(i: &Interp, object: &str, key: &str) -> String {
    let object = object.strip_prefix(GLOBAL).filter(|rest| rest.is_empty()).unwrap_or(object);
    let symbol = Interp::is_sym_key(key).then(|| i.sym_from_key(key)).flatten();
    let name = |key: &str| key.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$') && key.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
    match symbol {
        Some(Value::Sym(s)) => format!("{object}[{}]", s.description.as_deref().unwrap_or("a symbol")),
        _ if name(key) && object.is_empty() => key.to_owned(),
        _ if name(key) => format!("{object}.{key}"),
        // A private name has a number after it.
        _ if key.starts_with('#') => format!("{object}.{}", key.split(['\u{0}', '\u{1}']).next().unwrap_or(key)),
        _ if key.parse::<u32>().is_ok() => format!("{object}[{key}]"),
        _ => format!("{object}[{key:?}]"),
    }
}

fn plain_word(v: &Value) -> Word {
    match v {
        Value::Undefined => Word::Undefined,
        Value::Null => Word::Null,
        Value::Bool(b) => Word::Bool(*b),
        Value::Num(n) => Word::Num(n.to_bits()),
        Value::Str(s) => Word::Text((**s).into()),
        Value::Sym(s) => Word::Symbol((*s.key).into()),
        _ => Word::Other,
    }
}

/// Which object of a realm each built-in is.
pub(super) struct Pairs {
    base: &'static Baseline,
    numbers: FastMap<usize, u32>,
    pub live: Vec<Option<Gc>>,
    /// The natives that no object is, by their code.
    left: Option<FastMap<usize, Vec<u32>>>,
}

impl Pairs {
    /// Find them all, from those that native code finds by itself on. One that a script put elsewhere is only
    /// found by [`Pairs::claim`].
    pub fn of(i: &mut Interp) -> Result<Pairs, String> {
        let global = i.global.clone();
        i.materialize_lazy_globals(&global, None).map_err(|_| "a global cannot be made".to_owned())?;
        let base = Baseline::get();
        let mut pairs = Pairs { base, numbers: FastMap::default(), live: vec![None; base.nodes.len()], left: None };
        let live: FastMap<String, Gc> = roots(i).into_iter().collect();
        let mut found = VecDeque::new();
        for (name, node) in &base.roots {
            if let Some(g) = live.get(name) {
                found.extend(pairs.pair(*node, g));
            }
        }
        while let Some(node) = found.pop_front() {
            let g = pairs.live[node as usize].clone().expect("it was found");
            i.materialize(&g);
            let (object, node) = (g.borrow(), &base.nodes[node as usize]);
            if let (Some(p), Some(n)) = (&*object.proto, node.proto) {
                found.extend(pairs.pair(n, p));
            }
            let mut meet = |v: Option<&Value>, w: Option<&Word>| {
                if let (Some(Value::Obj(g)), Some(Word::Node(n))) = (v, w) {
                    found.extend(pairs.pair(*n, g));
                }
            };
            for (key, _, slot) in &node.props {
                let Some(p) = object.props.get(key) else { continue };
                match slot {
                    Slot::Data(w) if !p.accessor() => meet(Some(&p.value()), Some(w)),
                    Slot::Accessor([get, set]) if p.accessor() => {
                        meet(p.getter(), get.as_ref());
                        meet(p.setter(), set.as_ref());
                    }
                    _ => {}
                }
            }
        }
        Ok(pairs)
    }

    fn pair(&mut self, node: u32, g: &Gc) -> Option<u32> {
        let (at, place) = (Gc::as_ptr(g) as usize, &mut self.live[node as usize]);
        if place.is_some() || self.numbers.contains_key(&at) || Kind::of(&g.borrow()) != self.base.nodes[node as usize].kind {
            return None;
        }
        *place = Some(g.clone());
        self.numbers.insert(at, node);
        Some(node)
    }

    /// The number of the built-in that is `g`.
    pub fn number(&self, g: &Gc) -> Option<u32> {
        self.numbers.get(&(Gc::as_ptr(g) as usize)).copied()
    }

    /// The number for `g`, a native that is none of those found, but has the code of one that is missing.
    pub fn claim(&mut self, g: &Gc) -> Option<u32> {
        let Callable::Native(f) = g.borrow().call else { return None };
        let (base, live) = (self.base, &self.live);
        let left = self.left.get_or_insert_with(|| {
            let mut left: FastMap<usize, Vec<u32>> = FastMap::default();
            for (n, node) in base.nodes.iter().enumerate().filter(|(n, node)| live[*n].is_none() && node.kind.code != 0) {
                left.entry(node.kind.code).or_default().push(n as u32);
            }
            left
        });
        let left = left.get(&(f as usize))?.clone();
        let mut free = left.into_iter().filter(|n| self.live[*n as usize].is_none());
        let name = g.borrow().props.get("name").filter(|p| !p.accessor()).map(|p| plain_word(&p.value()));
        let same = |n: &u32| {
            let own = base.nodes[*n as usize].props.iter().find(|p| &*p.0 == "name");
            matches!((own, &name), (Some((_, _, Slot::Data(own))), Some(name)) if own == name)
        };
        let node = free.clone().find(same).or_else(|| free.next())?;
        self.pair(node, g)
    }

    /// The number of a built-in with the code `f`.
    pub fn with_code(&self, f: NativeFn) -> Option<u32> {
        self.base.codes.get(&(f as usize)).copied()
    }

    pub fn code(&self, node: u32) -> Option<NativeFn> {
        let code = self.base.nodes.get(node as usize)?.kind.code;
        // SAFETY: it is the address of a function of this type.
        (code != 0).then(|| unsafe { std::mem::transmute::<usize, NativeFn>(code) })
    }

    pub fn name(&self, node: u32) -> &'static str {
        &self.base.nodes[node as usize].name
    }

    pub fn len(&self) -> usize {
        self.live.len()
    }

    /// Whether the built-in `node` is not like in a new realm.
    pub fn changed(&self, i: &Interp, node: u32) -> bool {
        let Some(g) = &self.live[node as usize] else { return false };
        i.materialize(g);
        let (object, node) = (g.borrow(), &self.base.nodes[node as usize]);
        let same = |v: Option<&Value>, w: Option<&Word>| match (v, w) {
            (Some(Value::Obj(g)), Some(Word::Node(n))) => self.number(g) == Some(*n),
            (Some(v), Some(w)) => plain_word(v) == *w,
            (None, None) => true,
            _ => false,
        };
        let mut left = node.props.iter();
        let same_props = object.props.iter().all(|(key, p)| {
            let Some((own, own_flags, slot)) = left.next() else { return false };
            let same = match slot {
                Slot::Data(w) => !p.accessor() && same(Some(&p.value()), Some(w)),
                Slot::Accessor([get, set]) => p.accessor() && same(p.getter(), get.as_ref()) && same(p.setter(), set.as_ref()),
            };
            same && **own == *key && *own_flags == flags(&p)
        });
        let same_proto = object.proto.as_ref().map(|p| self.number(p)) == node.proto.map(Some);
        !(same_props && left.next().is_none() && same_proto && object.extensible == node.extensible)
    }

    /// The object that the built-in `node` is, which is made if it is not there any more. `made` gets those.
    pub fn partner(&mut self, node: u32, made: &mut Vec<u32>) -> Result<Gc, String> {
        let place = self.live.get(node as usize).ok_or("a built-in that there is none of")?;
        if let Some(g) = place {
            return Ok(g.clone());
        }
        let kind = self.base.nodes[node as usize].kind;
        let g = Object::new(None);
        {
            let mut object = g.borrow_mut();
            match self.code(node) {
                Some(f) => object.call = Callable::Native(f),
                None if kind.call == std::mem::discriminant(&Callable::None) => object.set_exotic(kind.exotic, None),
                None => return Err(format!("{} is not there any more", self.name(node))),
            }
            object.is_constructor = kind.constructor;
        }
        made.push(node);
        self.pair(node, &g);
        Ok(g)
    }

    /// What the built-in `node` is like in a new realm.
    pub fn first_contents(&mut self, i: &Interp, node: u32, made: &mut Vec<u32>) -> Result<super::Contents, String> {
        let node = &self.base.nodes[node as usize];
        let mut value = |w: &Word| -> Result<Value, String> {
            Ok(match w {
                Word::Undefined => Value::Undefined,
                Word::Null => Value::Null,
                Word::Bool(b) => Value::Bool(*b),
                Word::Num(n) => Value::Num(f64::from_bits(*n)),
                Word::Text(t) => i.program_text(t),
                Word::Symbol(key) => i.sym_from_key(key).ok_or_else(|| format!("a symbol of {} is not there any more", node.name))?,
                Word::Node(n) => Value::Obj(self.partner(*n, made)?),
                Word::Other => return Err(format!("something of {} is not there any more", node.name)),
            })
        };
        let proto = match node.proto {
            Some(n) => value(&Word::Node(n))?.as_obj().cloned(),
            None => None,
        };
        let mut props = Vec::new();
        for (key, flags, slot) in &node.props {
            let [writable, enumerable, configurable] = [WRITABLE, ENUMERABLE, CONFIGURABLE].map(|flag| flags & flag != 0);
            let p = match slot {
                Slot::Data(w) => Property::data(value(w)?, writable, enumerable, configurable),
                Slot::Accessor([get, set]) => {
                    let [get, set] = [get, set].map(|w| w.as_ref().map(&mut value).transpose());
                    Property::accessor_prop(get?, set?, enumerable, configurable)
                }
            };
            props.push((key.as_ref().into(), p));
        }
        Ok(super::Contents { proto, extensible: node.extensible, plain: node.plain, constructor: node.kind.constructor, props, elements: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_realm_is_like_the_baseline() {
        let mut engine = crate::Engine::new();
        let i = &mut *engine.interp;
        let mut pairs = Pairs::of(i).unwrap();
        let name = |n: usize| pairs.name(n as u32);
        let missing: Vec<_> = (0..pairs.len()).filter(|n| pairs.live[*n].is_none()).map(name).collect();
        assert!(missing.is_empty(), "not found: {missing:?}");
        let changed: Vec<_> = (0..pairs.len()).filter(|n| pairs.changed(i, *n as u32)).map(name).collect();
        assert!(changed.is_empty(), "changed: {changed:?}");
        let mut made = Vec::new();
        let base = Baseline::get();
        let lost: Vec<_> = (0..pairs.len() as u32).filter_map(|n| pairs.first_contents(i, n, &mut made).err()).collect();
        assert!(lost.is_empty() && made.is_empty(), "{lost:?}");
        let none = std::mem::discriminant(&Callable::None);
        let others = base.nodes.iter().filter(|n| n.kind.code == 0 && n.kind.call != none || !matches!(n.kind.exotic, Exotic::None | Exotic::Array));
        let others: Vec<_> = others.map(|n| &*n.name).collect();
        eprintln!("{} built-ins, those that cannot be made again: {others:?}", base.nodes.len());
    }
}
