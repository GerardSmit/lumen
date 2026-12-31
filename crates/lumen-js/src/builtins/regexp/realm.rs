//! What the RegExps of a realm have in common: what they are made from, whether they still have the methods that the
//! language gives them, and the last match, of which properties like `RegExp.$1` tell.

use super::*;
use crate::embed_convert::js_entry;
use crate::lstr::LStr;
use crate::regex::{Regex, Runner};
use lumen_common::regex::ExecOptions;
use std::cell::RefCell;
use std::mem::ManuallyDrop;

pub(crate) struct Patterns {
    /// `RegExp.prototype` and `RegExp`, which the realm's tables keep.
    proto: ManuallyDrop<Gc>,
    class: ManuallyDrop<Gc>,
    /// The properties of a new RegExp: `lastIndex`.
    pub(super) template: Props,
    /// Reads 1 as long as [`Patterns::usual`] holds.
    #[cfg(feature = "jit")]
    unchanged: RefCell<Option<lumen_vm::heap::Flag>>,
    /// The program changes what it depends on all the time.
    #[cfg(feature = "jit")]
    restless: std::cell::Cell<bool>,
    /// Where the properties of [`OWN`] are.
    #[cfg(not(feature = "jit"))]
    slots: [crate::eval::fastpaths::SlotCache; OWN.len()],
    seen: RefCell<Seen>,
}

#[derive(Default)]
struct Seen {
    last: Option<Last>,
    /// What the program set `RegExp.input` to since.
    input: Option<LStr>,
}

/// The last match: of `re` in `text`, beginning with the element `at`. There is no more to keep of it, as matching
/// again just there finds the same.
struct Last {
    re: Rc<Regex>,
    text: LStr,
    at: usize,
}

/// A property that the methods for patterns read, and what it is as long as the program did not change it.
enum Own {
    /// Of `RegExp.prototype`: a method, one whose name is a well-known symbol, a getter.
    Method(&'static str, NativeFn),
    Symbol(&'static str, NativeFn),
    Getter(&'static str, NativeFn),
    /// `RegExp.prototype.constructor` is `RegExp`.
    Class,
    /// `RegExp[Symbol.species]` is the usual one.
    Species,
}

static OWN: [Own; 17] = [
    Own::Method("exec", regexp_exec),
    Own::Symbol("match", re_sym_match),
    Own::Symbol("matchAll", re_sym_matchall),
    Own::Symbol("replace", re_sym_replace),
    Own::Symbol("search", re_sym_search),
    Own::Symbol("split", re_sym_split),
    Own::Getter("flags", js_entry::<flags_getter::flags::Op>),
    Own::Getter("hasIndices", re_has_indices_get),
    Own::Getter("global", re_global_get),
    Own::Getter("ignoreCase", re_ignore_case_get),
    Own::Getter("multiline", re_multiline_get),
    Own::Getter("dotAll", re_dot_all_get),
    Own::Getter("unicode", re_unicode_get),
    Own::Getter("unicodeSets", re_unicode_sets_get),
    Own::Getter("sticky", re_sticky_get),
    Own::Class,
    Own::Species,
];

impl Patterns {
    /// Those of the realm whose `RegExp.prototype` is `proto` and whose `RegExp` is `class`.
    pub(super) fn new(proto: &Gc, class: &Gc) -> Patterns {
        let mut template = Props::on(proto);
        template.insert("lastIndex", Property::data(Value::Num(0.0), true, false, false));
        // SAFETY: the realm keeps both, and nothing drops these.
        let kept = |o: &Gc| ManuallyDrop::new(unsafe { std::ptr::read(o) });
        Patterns {
            proto: kept(proto),
            class: kept(class),
            template,
            #[cfg(feature = "jit")]
            unchanged: RefCell::default(),
            #[cfg(feature = "jit")]
            restless: Default::default(),
            #[cfg(not(feature = "jit"))]
            slots: Default::default(),
            seen: RefCell::default(),
        }
    }

    pub(super) fn is_class(&self, v: &Value) -> bool {
        matches!(v, Value::Obj(o) if Gc::ptr_eq(o, &self.class))
    }

    /// A new RegExp for `re`.
    pub(crate) fn object(&self, re: Rc<Regex>) -> Value {
        Value::Obj(self.object_on(re, Gc::clone(&self.proto)))
    }

    /// [`Patterns::object`] with the prototype `proto`.
    pub(crate) fn object_on(&self, re: Rc<Regex>, proto: Gc) -> Gc {
        let o = Object::new_inline_copy(Some(proto), &self.template, []);
        o.borrow_mut().call = Callable::Pattern(re);
        o
    }

    /// Whether all that the methods of strings and RegExps read of a RegExp that has no properties beside `lastIndex` is
    /// what the language gives it, so that nobody can tell whether they read it.
    #[inline]
    pub(super) fn usual(&self, i: &Interp) -> bool {
        #[cfg(feature = "jit")]
        if self.unchanged.borrow().as_ref().is_some_and(|flag| flag.holds()) {
            return true;
        }
        self.look(i)
    }

    #[cfg_attr(feature = "jit", cold)]
    fn look(&self, i: &Interp) -> bool {
        #[cfg(feature = "jit")]
        let (flag, mut rests) = (lumen_vm::heap::Signal::flag(), !self.restless.get());
        #[cfg(feature = "jit")]
        if !rests {
            return false;
        }
        for (_n, own) in OWN.iter().enumerate() {
            let symbol;
            let (of, key) = match own {
                Own::Method(name, _) | Own::Getter(name, _) => (&self.proto, *name),
                Own::Class => (&self.proto, "constructor"),
                Own::Symbol(..) | Own::Species => {
                    let (of, name) = if let Own::Symbol(name, _) = own { (&self.proto, *name) } else { (&self.class, "species") };
                    let Some(key) = well_known_key(i, name) else { return false };
                    symbol = key;
                    (of, &*symbol)
                }
            };
            let Ok(b) = of.try_borrow() else { return false };
            #[cfg(feature = "jit")]
            let property = b.props.get(key);
            #[cfg(not(feature = "jit"))]
            let property = self.slots[_n].get(&b.props, key);
            let same = property.is_some_and(|p| match own {
                Own::Method(_, f) | Own::Symbol(_, f) => !p.accessor() && is_native(&p.value(), *f),
                Own::Getter(_, f) => p.accessor() && p.getter().is_some_and(|g| is_native(g, *f)),
                Own::Class => !p.accessor() && self.is_class(&p.value()),
                Own::Species => p.accessor() && p.getter().is_some_and(|g| is_native(g, nf_species_getter)),
            });
            drop(b);
            if !same {
                return false;
            }
            #[cfg(feature = "jit")]
            {
                rests &= crate::value::facts::rests(of, key, &flag);
            }
        }
        #[cfg(feature = "jit")]
        {
            self.restless.set(!rests);
            *self.unchanged.borrow_mut() = rests.then_some(flag);
        }
        true
    }

    /// Note that `re` matched in `text`, from the element `at` on.
    #[inline]
    pub(super) fn note(&self, re: &Rc<Regex>, text: &LStr, at: usize) {
        let mut seen = self.seen.borrow_mut();
        if seen.input.is_some() {
            seen.input = None;
        }
        match &mut seen.last {
            Some(last) if Rc::ptr_eq(&last.re, re) && LStr::ptr_eq(&last.text, text) => last.at = at,
            last => *last = Some(Last { re: re.clone(), text: text.clone(), at }),
        }
    }
}

/// Whether `v` is a native function with the code `f`.
fn is_native(v: &Value, f: NativeFn) -> bool {
    let Value::Obj(o) = v else { return false };
    o.try_borrow().is_ok_and(|b| matches!(b.call, Callable::Native(g) if g as usize == f as usize))
}

/// The parts of the last match beside its groups 1 to 9, for [`seen`].
const MATCH: usize = 0;
const INPUT: usize = 10;
const LAST_GROUP: usize = 11;
const BEFORE: usize = 12;
const AFTER: usize = 13;

/// The properties of `RegExp` that tell of the last match.
const SEEN: [(&[&str], NativeFn); 14] = [
    (&["input", "$_"], seen::<INPUT>),
    (&["lastMatch", "$&"], seen::<MATCH>),
    (&["lastParen", "$+"], seen::<LAST_GROUP>),
    (&["leftContext", "$`"], seen::<BEFORE>),
    (&["rightContext", "$'"], seen::<AFTER>),
    (&["$1"], seen::<1>),
    (&["$2"], seen::<2>),
    (&["$3"], seen::<3>),
    (&["$4"], seen::<4>),
    (&["$5"], seen::<5>),
    (&["$6"], seen::<6>),
    (&["$7"], seen::<7>),
    (&["$8"], seen::<8>),
    (&["$9"], seen::<9>),
];

pub(super) fn install_seen(it: &mut Interp, class: &Gc) {
    for (names, get) in SEEN {
        for name in names {
            let getter = Value::Obj(it.make_native("get", 0, get));
            let setter = (*name == "input" || *name == "$_").then(|| Value::Obj(it.make_native("set", 1, set_input)));
            class.borrow_mut().props.insert(*name, Property::accessor_prop(Some(getter), setter, false, true));
        }
    }
}

/// What the RegExps of the realm have in common, asked of `this`, which has to be its `RegExp`.
fn of_class(i: &Interp, this: &Value) -> Result<Rc<Patterns>, Value> {
    let all = i.patterns.clone().filter(|all| all.is_class(this));
    all.ok_or_else(|| i.make_error("TypeError", "RegExp legacy static accessor called on an incompatible receiver"))
}

/// The part `WHAT` of the last match; empty if there was none, or it has none.
fn seen<const WHAT: usize>(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    let all = of_class(i, &this)?;
    let (re, s, at) = {
        let seen = all.seen.borrow();
        if let (INPUT, Some(input)) = (WHAT, &seen.input) {
            return Ok(Value::Str(input.clone()));
        }
        let Some(Last { re, text, at }) = &seen.last else { return Ok(Value::str("")) };
        if WHAT == INPUT {
            return Ok(Value::Str(text.clone()));
        }
        (re.clone(), text.clone(), *at)
    };
    let text = i.re_texts.text(&s, re.unicode);
    let mut run = Runner::default();
    let found = text.exec(&mut run, &re, &ExecOptions::anchored(at)).map_err(|e| backtrack_error(i, e))?;
    let part = found.and_then(|m| match WHAT {
        BEFORE => Some((0, m.whole().0)),
        AFTER => Some((m.whole().1, text.len())),
        LAST_GROUP => Some(m.groups()).filter(|&n| n > 0).and_then(|n| m.get(n)),
        n => if n <= m.groups() { m.get(n) } else { None },
    });
    Ok(part.map_or_else(|| Value::str(""), |(from, to)| Value::Str(text.cut(from, to))))
}

fn set_input(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let all = of_class(i, &this)?;
    let input = ab(i.to_string(&arg(args, 0)))?;
    all.seen.borrow_mut().input = Some(input);
    Ok(Value::Undefined)
}

#[cfg(test)]
mod tests {
    /// The build must not have two copies of any of those functions, which are told by their address.
    #[test]
    fn a_new_realm_has_what_the_language_gives_it() {
        let i = crate::interpreter::Interp::new();
        assert!(i.patterns.as_deref().expect("a realm").usual(&i));
    }
}
