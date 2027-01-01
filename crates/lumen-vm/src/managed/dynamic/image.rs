//! Module images and the entry points of a dynamic-tier program. The image
//! layout is documented at [`crate::aot_abi::dynamic::MAGIC`]. Everything in
//! it is untrusted: every count, index and length is checked before use.
use super::*;
use abi::image_requirements as req;
use core::{cell::{Cell, UnsafeCell}, mem, slice};

/// Words of the register stack: the budget of all nested activations.
const MAX_STACK_WORDS: usize = 1 << 18;
const MIN_STACK_WORDS: usize = 1 << 10;

enum Constant<'a> {
    Plain(Word),
    Text(&'a [u8]),
    Spelled(&'a [u8]),
    Symbol(&'a [u8]),
    Big { negative: bool, magnitude: &'a [u8] },
    Bytes(&'a [u8]),
    /// A composite constant tag and the earlier constants it holds. A map has keys and values interleaved.
    Composite(u32, Vec<u32>),
}

struct Image<'a> {
    rules: Rules,
    constants: Vec<Constant<'a>>,
    functions: Vec<FunctionInfo>,
    sources: Vec<[u32; 3]>,
    globals: Vec<(u32, u32)>,
    methods: Vec<(u8, u32, u32)>,
    unnamed: Unnamed,
    hooks: [u32; abi::HOOKS],
    kind_names: Vec<(u8, u32)>,
    errors: Vec<(u32, u32)>,
    exports: Vec<u32>,
    callees: Vec<u32>,
    sets: Vec<Rules>,
    statics: usize,
    sites: usize,
    relied: Vec<[u32; 3]>,
    /// The constants of the source and the flags of regular expressions, in order.
    patterns: Vec<[u32; 2]>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    #[cfg_attr(feature = "aot-specialize", inline(never))]
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let part = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(part)
    }
    fn u8(&mut self) -> Option<u8> { self.take(1).map(|b| b[0]) }
    fn u16(&mut self) -> Option<u16> { self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]])) }
    #[cfg_attr(feature = "aot-specialize", inline(never))]
    fn u32(&mut self) -> Option<u32> { self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    /// Omitted sections still have a count in the ABI. Require zero rather
    /// than silently skipping data that the program could depend on.
    #[inline(always)]
    fn section(&mut self, flag: u32) -> Option<bool> {
        if req::enabled(flag) { Some(true) } else { (self.u32()? == 0).then_some(false) }
    }

    /// A record count whose records, each at least `min` bytes, fit in the rest.
    fn count(&mut self, min: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        (n.checked_mul(min)? <= self.bytes.len() - self.pos).then_some(n)
    }
}

fn reserved<T>(n: usize) -> Option<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    Some(v)
}

impl<'a> Image<'a> {
    /// The bytes of a constant that members can have as their name.
    fn name(&self, index: u32) -> Option<&'a [u8]> {
        match self.constants.get(index as usize)? {
            Constant::Symbol(t) => Some(*t),
            _ => self.text(index),
        }
    }

    fn text(&self, index: u32) -> Option<&'a [u8]> {
        match self.constants.get(index as usize)? {
            Constant::Text(t) | Constant::Spelled(t) => Some(*t),
            _ => None,
        }
    }

    fn constant(r: &mut Reader<'a>, rules: Rules, earlier: usize) -> Option<Constant<'a>> {
        let tag = u32::from(r.u8()?);
        Some(match tag {
            abi::REF | abi::CONST_SYMBOL | abi::CONST_SPELLED => {
                if tag == abi::CONST_SYMBOL && !req::enabled(req::SYMBOLS) { return None; }
                let length = r.u32()? as usize;
                let text = r.take(length)?;
                if rules.units() != crate::aot_abi::BYTES { core::str::from_utf8(text).ok()?; }
                if !req::enabled(req::ESCAPES) && text.contains(&lumen_common::smuggle::LEAD) { return None; }
                match tag {
                    abi::REF => Constant::Text(text),
                    abi::CONST_SPELLED => Constant::Spelled(text),
                    _ => Constant::Symbol(text),
                }
            }
            abi::CONST_LIST | abi::CONST_TUPLE | abi::CONST_SET | abi::CONST_FROZEN_SET | abi::CONST_MAP => {
                if !req::enabled(req::COMPOSITES) { return None; }
                let per = if tag == abi::CONST_MAP { 2 } else { 1 };
                let count = r.count(4 * per)?;
                let mut items = reserved(count * per)?;
                for _ in 0..count * per {
                    let index = r.u32()?;
                    if index as usize >= earlier { return None; }
                    items.push(index);
                }
                Constant::Composite(tag, items)
            }
            _ if !req::enabled(req::SCALARS) => return None,
            abi::NIL | abi::NULL | abi::HOLE => Constant::Plain(Word { tag, aux: 0, bits: 0 }),
            abi::BOOL => Constant::Plain(Word { tag, aux: 0, bits: u64::from(r.u8()? != 0) }),
            abi::INT | abi::NUM => Constant::Plain(Word { tag, aux: 0, bits: r.u64()? }),
            #[cfg(feature = "aot-bigint")]
            abi::BIG_UINT => Constant::Plain(Word::unsigned_integer(r.u64()?, rules.has(Rules::DISTINCT_BIGINTS))),
            abi::INT32 => Constant::Plain(Word { tag, aux: 0, bits: r.u32()? as i32 as i64 as u64 }),
            abi::FLOAT32 => Constant::Plain(Word { tag, aux: 0, bits: u64::from(r.u32()?) }),
            abi::NATIVE => {
                let id = r.u32()?;
                Intrinsic::from_id(id)?;
                Constant::Plain(Word { tag, aux: 0, bits: u64::from(id) })
            }
            abi::CONST_BIG if cfg!(feature = "aot-bigint") => {
                let negative = match r.u8()? { 0 => false, 1 => true, _ => return None };
                let length = r.u32()? as usize;
                let magnitude = r.take(length)?;
                if magnitude.last() == Some(&0) || (negative && magnitude.is_empty()) { return None; }
                Constant::Big { negative, magnitude }
            }
            abi::CONST_BYTES if cfg!(feature = "aot-buffer") => {
                let length = r.u32()? as usize;
                Constant::Bytes(r.take(length)?)
            }
            _ => return None,
        })
    }

    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut r = Reader { bytes, pos: 0 };
        if r.u32()? != abi::MAGIC || r.u32()? != abi::IMAGE_VERSION { return None; }
        let rules = Rules(u128::from(r.u64()?) | u128::from(r.u64()?) << 64);
        if rules.units() > crate::aot_abi::CODE_POINTS { return None; }

        let count = r.count(1)?;
        let mut constants = reserved(count)?;
        for _ in 0..count { constants.push(Self::constant(&mut r, rules, constants.len())?); }
        let mut image = Self {
            rules, constants, functions: Vec::new(), sources: Vec::new(), globals: Vec::new(), methods: Vec::new(),
            hooks: [abi::NONE; abi::HOOKS], kind_names: Vec::new(), errors: Vec::new(), exports: Vec::new(), callees: Vec::new(), sets: Vec::new(), statics: 0, relied: Vec::new(), sites: 0, patterns: Vec::new(), unnamed: Unnamed::default(),
        };

        let count = r.count(24)?;
        image.functions = reserved(count)?;
        for _ in 0..count {
            let name = r.u32()?;
            let flags = r.u32()?;
            let (registers, params, required, upvalues, named) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?, r.u16()?);
            let (only_positional, only_named, defaults) = (r.u16()?, r.u16()?, r.u16()?);
            if (name != abi::NONE && image.text(name).is_none()) || flags & !abi::FUNCTION_FLAGS != 0
                || registers < params.saturating_add(u16::from(flags & abi::COLLECT_NAMED != 0 && flags & abi::VARARG == 0)) || required > params || named > params
                || u32::from(only_positional) + u32::from(only_named) > u32::from(params) || defaults > params
                || (only_named != 0 && named != params)
            {
                return None;
            }
            let (names, constants) = if req::enabled(req::ARGUMENTS) {
                let mut names = reserved(usize::from(named))?;
                for _ in 0..named {
                    let n = r.u32()?;
                    image.text(n)?;
                    names.push(n);
                }
                let mut constants = reserved(usize::from(defaults))?;
                for _ in 0..defaults {
                    let n = r.u32()?;
                    if n != abi::NONE && n as usize >= image.constants.len() { return None; }
                    constants.push(n);
                }
                (names, constants)
            } else {
                if req::arguments(params, upvalues, flags) { return None; }
                (Vec::new(), Vec::new())
            };
            if flags & abi::HAS_SOURCE != 0 {
                if !req::enabled(req::SOURCE) { return None; }
                let (index, start, end) = (r.u32()?, r.u32()?, r.u32()?);
                let bytes = image.text(index)?;
                bytes.get(start as usize..end as usize)?;
                // The constant was already validated. Check only its boundaries,
                // without scanning enclosing functions again for each nested one.
                if rules.units() != crate::aot_abi::BYTES && [start, end].iter().any(|&at| {
                    bytes.get(at as usize).is_some_and(|&b| b & 0xc0 == 0x80)
                }) { return None; }
                if image.sources.is_empty() {
                    image.sources = reserved(count)?;
                    image.sources.resize(count, [abi::NONE, 0, 0]);
                }
                image.sources[image.functions.len()] = [index, start, end];
            }
            let flags = flags & !abi::HAS_SOURCE;
            image.functions.push(FunctionInfo {
                body: Cell::new(None), name, flags, registers, params, required, upvalues, names,
                only_positional, only_named, defaults: constants,
            });
        }

        if r.section(req::GLOBALS)? {
            let count = r.count(8)?;
            image.globals = reserved(count)?;
            for _ in 0..count {
                let (name, word) = (r.u32()?, r.u32()?);
                image.text(name)?;
                let valid = word == abi::NONE || word == abi::NONE - 1 || word == abi::NONE - 2
                    || if word & abi::FUNCTION_GLOBAL != 0 {
                        ((word & !abi::FUNCTION_GLOBAL) as usize) < image.functions.len()
                    } else {
                        (word as usize) < image.constants.len()
                    };
                if !valid { return None; }
                image.globals.push((name, word));
            }
        }
        if r.section(req::METHODS)? {
            let count = r.count(9)?;
            #[cfg(not(feature = "aot-lib-objects"))]
            if count != 0 { return None; }
            #[cfg(feature = "aot-lib-objects")]
            {
                let mut methods = reserved(count)?;
                for _ in 0..count {
                    let (kind, name, word) = (r.u8()?, r.u32()?, r.u32()?);
                    image.name(name)?;
                    if kind > abi::ON_LAST || Intrinsic::from_id(word & !abi::PROPERTY).is_none() { return None; }
                    methods.push((kind, name, word));
                }
                methods.sort_unstable_by(|x, y| {
                    (x.0, image.name(x.1).unwrap_or_default()).cmp(&(y.0, image.name(y.1).unwrap_or_default()))
                });
                image.methods = methods;
            }
        }
        if r.section(req::HOOKS)? {
            for _ in 0..r.count(5)? {
                let (hook, name) = (r.u8()?, r.u32()?);
                image.name(name)?;
                *image.hooks.get_mut(usize::from(hook))? = name;
            }
        }
        if r.section(req::KINDS)? {
            let count = r.count(5)?;
            image.kind_names = reserved(count)?;
            for _ in 0..count {
                let (kind, name) = (r.u8()?, r.u32()?);
                image.text(name)?;
                image.kind_names.push((kind, name));
            }
        }
        if r.section(req::TEMPLATES)? {
            let count = r.count(8)?;
            image.errors = reserved(count)?;
            for _ in 0..count {
                let (code, name) = (r.u32()?, r.u32()?);
                image.text(name)?;
                image.errors.push((code, name));
            }
        }
        if r.section(req::CALLEES)? {
            let count = r.count(4)?;
            image.callees = reserved(count)?;
            for _ in 0..count {
                let name = r.u32()?;
                image.text(name)?;
                image.callees.push(name);
            }
        }
        if r.section(req::EXPORTS)? {
            let count = r.count(4)?;
            image.exports = reserved(count)?;
            for _ in 0..count {
                let name = r.u32()?;
                image.text(name)?;
                image.exports.push(name);
            }
        }
        if r.section(req::SETS)? {
            let count = r.count(16)?;
            image.sets = reserved(count)?;
            for _ in 0..count {
                let set = Rules(u128::from(r.u64()?) | u128::from(r.u64()?) << 64);
                if rules.data_difference(set).is_some() { return None; }
                image.sets.push(set);
            }
        }
        if r.section(req::STATICS)? {
            image.statics = usize::try_from(r.u32()?).ok().filter(|&n| n <= abi::STATICS as usize)?;
        }
        if r.section(req::RELIED)? {
            let count = r.count(12)?;
            image.relied = reserved(count)?;
            for _ in 0..count {
                let member = [r.u32()?, r.u32()?, r.u32()?];
                image.text(member[0])?;
                image.text(member[1])?;
                if !matches!(image.constants.get(member[2] as usize)?, Constant::Plain(_)) { return None; }
                image.relied.push(member);
            }
        }
        if r.section(req::SITES)? {
            image.sites = usize::try_from(r.u32()?).ok()?;
        }
        if r.section(req::PATTERNS)? {
            let count = r.count(8)?;
            image.patterns = reserved(count)?;
            for _ in 0..count {
                let pattern = [r.u32()?, r.u32()?];
                for text in pattern { image.text(text)?; }
                if image.patterns.last().is_some_and(|last| *last >= pattern) { return None; }
                image.patterns.push(pattern);
            }
        }
        if r.section(req::UNNAMED)? {
            let count = r.count(8)?;
            let mut members = reserved(count)?;
            for _ in 0..count {
                let (kind, length, at, word) = (r.u8()?, r.u8()?, u16::from_le_bytes([r.u8()?, r.u8()?]), r.u32()?);
                if kind > abi::ON_LAST || Intrinsic::from_id(word & !abi::PROPERTY).is_none() { return None; }
                members.push((kind, length, at, word));
            }
            let length = r.count(1)?;
            let mut names = reserved(length)?;
            names.extend_from_slice(r.take(length)?);
            image.unnamed = Unnamed { members, names };
        } else if r.u32()? != 0 { return None; }
        (r.pos == bytes.len()).then_some(image)
    }
}

/// Members of the library whose names a program can only compute: their kind and what a [`Module::methods`] has as well.
#[derive(Default)]
pub struct Unnamed {
    /// `(kind, length of the name, its place in names, word)`, sorted by the kind and the name.
    members: Vec<(u8, u8, u16, u32)>,
    names: Vec<u8>,
}

impl Unnamed {
    /// The names and words for the kind `kind`.
    pub(super) fn of(&self, kind: u8) -> impl Iterator<Item = (&[u8], u32)> {
        self.members.iter().filter(move |m| m.0 == kind)
            .filter_map(|&(_, length, at, word)| Some((self.names.get(usize::from(at)..usize::from(at) + usize::from(length))?, word)))
    }

    /// What a kind calls the method `word`.
    pub(super) fn name_of(&self, word: u32) -> Option<&[u8]> {
        let &(_, length, at, _) = self.members.iter().find(|m| m.3 == word)?;
        self.names.get(usize::from(at)..usize::from(at) + usize::from(length))
    }

    pub(super) fn find(&self, kind: u8, name: &[u8]) -> Option<u32> {
        let named = |&(_, length, at, _): &(u8, u8, u16, u32)| {
            self.names.get(usize::from(at)..usize::from(at) + usize::from(length)).unwrap_or_default()
        };
        let at = self.members.binary_search_by(|m| (m.0, named(m)).cmp(&(kind, name))).ok()?;
        self.members.get(at).map(|m| m.3)
    }
}

/// [`Module::of_lists`] of methods, each with the kind that has it.
fn of_lists(methods: impl Iterator<Item = (u8, u32)>) -> [u64; super::OF_LISTS] {
    let (mut lists, mut others) = ([0; super::OF_LISTS], [0; super::OF_LISTS]);
    for (kind, word) in methods {
        let id = word & !abi::PROPERTY;
        // That goes over what it is called on as over its arguments, which can be anything.
        if word & abi::PROPERTY != 0 || id == Intrinsic::ListConcat as u32 { continue; }
        let to = match kind {
            abi::ON_LIST => &mut lists,
            abi::ON_TYPED => continue,
            _ => &mut others,
        };
        if let Some(bits) = to.get_mut(id as usize / 64) { *bits |= 1 << (id % 64); }
    }
    for (bits, other) in lists.iter_mut().zip(others) { *bits &= !other; }
    lists
}

fn double_nul(spelled: &[u8]) -> Option<usize> { spelled.windows(2).position(|w| w == [0, 0]) }

impl Context {
    fn text_value(&self, bytes: &[u8]) -> Res<Value> {
        if self.rules().units() == crate::aot_abi::BYTES { return self.new_bytes(bytes); }
        match core::str::from_utf8(bytes) {
            Ok(text) => self.new_text(text),
            Err(_) => self.raise(abi::MALFORMED),
        }
    }

    /// The map that holds the last segment of a `\0` separated global name.
    fn global_map(&self, path: &[u8]) -> Res<(Value, usize)> {
        let mut map = self.state().globals.clone();
        let mut start = 0;
        while let Some(at) = path[start..].iter().position(|&b| b == 0) {
            let key = self.text_value(&path[start..start + at])?;
            map = match self.raw_get(&map, &key)? {
                Some(next) if matches!(next.table_kind(), Some(abi::MAP | abi::OBJECT)) => next,
                _ => return self.raise(abi::MALFORMED),
            };
            start += at + 1;
        }
        Ok((map, start))
    }

    /// The value of a global name, which may be a `\0` separated path.
    fn resolve_global(&self, name: &Value) -> Res<Option<Value>> {
        let Some(text) = self.text_of(name) else { return self.raise(abi::MALFORMED) };
        let bytes = text.bytes();
        if !bytes.contains(&0) { return self.raw_get(&self.state().globals, name); }
        let (map, start) = self.global_map(bytes)?;
        let key = self.text_value(&bytes[start..])?;
        self.raw_get(&map, &key)
    }

    #[cfg(feature = "aot-lib-objects")]
    fn define_error_class(&self, name: u32, base: Option<&Value>) -> Res<Value> {
        let mut regs = [Value::NIL, base.cloned().unwrap_or_default()];
        // SAFETY: two valid registers; the service writes register 0.
        let status = unsafe {
            lumen_d1_new_class(
                self as *const Context as *mut Context, regs.as_mut_ptr().cast::<Word>(),
                0, 1, u32::from(base.is_some()), name,
            )
        };
        if status != OK { return Err(status); }
        Ok(mem::take(&mut regs[0]))
    }

    /// A table that calls and constructs through intrinsics found on its prototype.
    #[cfg(feature = "aot-lib-objects")]
    fn callable_table(&self, call: u32, construct: u32) -> Res<Value> {
        let proto = self.new_object_with(abi::OBJECT, &Value::NIL)?;
        for (hook, word) in [(Hook::Call, call), (Hook::Construct, construct)] {
            let Some(native) = self.state().module.constants.get(word as usize).cloned() else {
                return self.raise(abi::MALFORMED);
            };
            if native.is_nil() { continue; }
            let index = self.state().module.hooks[hook as usize];
            if index == abi::NONE { return self.raise(abi::MALFORMED); }
            self.raw_set(&proto, self.constant(index).clone(), native)?;
        }
        self.new_object_with(abi::OBJECT, &proto)
    }

    #[cfg(feature = "aot-lib-objects")]
    fn define_globals(&self, image: &Image<'_>, class_names: &[u32]) -> Res<()> {
        let state = self.state();
        let mut skip = 0;
        for (i, &(name, word)) in image.globals.iter().enumerate() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let spelled = image.text(name).unwrap_or_default();
            let (path, base) = match double_nul(spelled) {
                Some(at) => (&spelled[..at], Some(&spelled[at + 2..])),
                None => (spelled, None),
            };
            if base.is_some() && word != abi::NONE - 1 { return self.raise(abi::MALFORMED); }
            let (map, start) = self.global_map(path)?;
            let leaf = &path[start..];
            let value = if word == abi::NONE {
                self.new_list(abi::MAP, Vec::new())?
            } else if word == abi::NONE - 2 {
                let (Some(&(_, call)), Some(&(_, construct))) = (image.globals.get(i + 1), image.globals.get(i + 2))
                else {
                    return self.raise(abi::MALFORMED);
                };
                skip = 2;
                self.callable_table(call, construct)?
            } else if word == abi::NONE - 1 {
                let base = match base {
                    Some(b) => {
                        let (base_map, at) = self.global_map(b)?;
                        let key = self.text_value(&b[at..])?;
                        match self.raw_get(&base_map, &key)? {
                            Some(class) => Some(class),
                            None => return self.raise(abi::MALFORMED),
                        }
                    }
                    None => None,
                };
                self.define_error_class(class_names[i], base.as_ref())?
            } else if word & abi::FUNCTION_GLOBAL != 0 {
                self.new_closure(word & !abi::FUNCTION_GLOBAL)?
            } else {
                state.module.constants[word as usize].clone()
            };
            let key = self.text_value(leaf)?;
            self.raw_set(&map, key, value)?;
        }
        Ok(())
    }
}

fn empty_state(module: Module) -> State {
    State {
        #[cfg(feature = "aot-buffer")]
        buffered: Cell::new(0),
        #[cfg(feature = "aot-buffer")]
        released: Default::default(),
        module, globals: Value::NIL, extensions: RefCell::new(Vec::new()), descriptors: Default::default(), stack: Vec::new().into_boxed_slice(),
        places: Default::default(),
        activations: Activations::new(), pack: RefCell::new(Vec::new()),
        #[cfg(feature = "aot-regex")]
        patterns: Default::default(),
        raised: RefCell::new(Value::NIL), frames: RefCell::new(Vec::new()), shown: RefCell::new(alloc::string::String::new()), named: RefCell::new(Value::NIL), target: RefCell::new(Value::NIL), constructing: Cell::new(false), failed: Cell::new(false), failure: RefCell::new(None), random: Cell::new(0), unique: Cell::new(0), spread: Cell::new(false),
        #[cfg(target_pointer_width = "64")]
        own_native: Cell::new(0),
        #[cfg(target_pointer_width = "64")]
        library_tokens: [const { Cell::new(0) }; 2],
        library_names: core::cell::OnceCell::new(),
        numberless: Cell::new(u32::MAX),
        overflowing: Cell::new(false), site: RefCell::new(None), detail: RefCell::new((0, Vec::new())), direct: Cell::new(usize::MAX), native: Cell::new(0), epoch: Cell::new(1), roots: [table::Shape::root(abi::MAP), table::Shape::root(abi::OBJECT)], names: Default::default(), made_names: Default::default(), read_names: Default::default(), methods: RefCell::new(Vec::new()), reads: RefCell::new(Vec::new()), lookups: Default::default(), unhooked: Default::default(), inherited: Default::default(), other_adds: Cell::new(0), global_sites: RefCell::new(Vec::new()), prototype: RefCell::new(Value::NIL), made: RefCell::new(Vec::new()), births: Default::default(), closures: Default::default(), literals: Default::default(), spares: Default::default(), joins: Default::default(), made_next: Cell::new(0), calls: RefCell::new(Vec::new()), layouts: RefCell::new(Vec::new()), returned: RefCell::new(Value::NIL), culprit: RefCell::new(Value::NIL),
        #[cfg(feature = "aot-fiber")]
        fibers: Default::default(),
        #[cfg(feature = "aot-bind")]
        bound: Default::default(),
    }
}

fn bare_module(rules: Rules) -> Module {
    Module {
        rules, sets: Vec::new(), constants: Vec::new(), functions: Vec::new(), sources: Vec::new(), methods: Vec::new(), of_lists: [0; super::OF_LISTS], unnamed: Unnamed::default(), hooks: [abi::NONE; abi::HOOKS],
        kind_names: Vec::new(), errors: Vec::new(), exports: Vec::new(), callees: Vec::new(), hints: Vec::new(),
        found: [const { Cell::new((u32::MAX, 0)) }; super::FOUND],
    }
}

/// Replace the open state. The previous one drops after the swap.
///
/// # Safety
/// The owner thread runs this and no service or other entry point is active,
/// so no reference into the state is live.
unsafe fn replace_state(raw: *mut Context, next: Option<Box<State>>) {
    #[cfg(not(feature = "hosted"))]
    (*raw).heap.have_wait(false);
    (*raw).call_stack.set(next.as_ref().map_or(0, |s| s.activations.header() as usize as u64));
    let old = (*raw).dynamic.take();
    if let Some(next) = next { let _ = (*raw).dynamic.set(next); }
    drop(old);
}

unsafe fn open(raw: *mut Context, bytes: &[u8]) -> Res<()> {
    let ctx = &*raw;
    #[cfg(all(feature = "aot-lib-objects", not(feature = "hosted")))]
    let first = ctx.heap.live_objects() == 0;
    let Some(mut image) = Image::parse(bytes) else { return Err(ctx.fail(INVALID, abi::MALFORMED)) };
    // Error class declarations accompany the diagnostic names even when no
    // program code can catch or inspect an exception. Reporting its text uses
    // image.errors directly. Other globals need a real namespace.
    #[cfg(not(feature = "aot-lib-objects"))]
    if (req::enabled(req::GLOBALS) && image.globals.iter().any(|&(_, word)| word != abi::NONE - 1))
        || (req::enabled(req::RELIED) && !image.relied.is_empty())
        || (req::enabled(req::EXPORTS) && !image.exports.is_empty())
        || (req::enabled(req::ARGUMENTS) && image.functions.iter().any(|f| f.only_named != 0)) {
        return Err(ctx.fail(UNSUPPORTED, abi::MALFORMED));
    }
    let provisional = ctx.boxed(empty_state(bare_module(image.rules)))?;
    replace_state(raw, Some(provisional));
    let built = build(&*raw, &mut image);
    match built {
        Ok((install, _class_names)) => {
            // All potentially collecting work has finished. Take exclusive ownership
            // of the provisional allocation before writing its final stack pointers.
            let Some(mut state) = (*raw).dynamic.take() else { return Err(INVALID) };
            install(&mut state, &mut image);
            replace_state(raw, Some(state));
            #[cfg(feature = "aot-lib-objects")]
            {
                let ctx = &*raw;
                let result = (|| {
                    if req::enabled(req::GLOBALS) { ctx.define_globals(&image, &_class_names)?; }
                    if req::enabled(req::RELIED) { ctx.watch_library(&image.relied)?; }
                    Ok(())
                })();
                if result.is_err() { replace_state(raw, None); }
                // Objects of a module that was open before can have shapes that went with it.
                #[cfg(not(feature = "hosted"))]
                ctx.heap.have_wait(first && result.is_ok());
                result
            }
            #[cfg(not(feature = "aot-lib-objects"))]
            Ok(())
        }
        Err(status) => {
            replace_state(raw, None);
            Err(status)
        }
    }
}

fn big_constant(ctx: &Context, negative: bool, magnitude: &[u8]) -> Res<Value> {
    #[cfg(feature = "aot-bigint")]
    {
        let mut words = Vec::new();
        ctx.try_storage(|| words.try_reserve(magnitude.len() / 8 + 1).ok())?;
        for chunk in magnitude.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            words.push(u64::from_le_bytes(word));
        }
        ctx.integer_value(lumen_common::bigint::BigInt::from_words(negative, words))
    }
    #[cfg(not(feature = "aot-bigint"))]
    { let _ = (negative, magnitude); ctx.raise(UNSUPPORTED) }
}

fn bytes_constant(ctx: &Context, bytes: &[u8]) -> Res<Value> {
    #[cfg(feature = "aot-buffer")]
    {
        let mut copy = Vec::new();
        ctx.try_storage(|| copy.try_reserve_exact(bytes.len()).ok())?;
        copy.extend_from_slice(bytes);
        ctx.object(Object::Frozen(copy))
    }
    #[cfg(not(feature = "aot-buffer"))]
    { let _ = bytes; ctx.raise(UNSUPPORTED) }
}

#[cfg(feature = "aot-lib-objects")]
fn composite_constant(ctx: &Context, tag: u32, items: &[u32], earlier: &[Value]) -> Res<Value> {
    let get = |i: u32| earlier[i as usize].clone();
    let table = match tag {
        abi::CONST_LIST | abi::CONST_TUPLE => {
            let mut values = Vec::new();
            ctx.try_storage(|| values.try_reserve_exact(items.len()).ok())?;
            values.extend(items.iter().map(|&i| get(i)));
            ctx.new_list(if tag == abi::CONST_LIST { abi::LIST } else { abi::TUPLE }, values)?
        }
        abi::CONST_MAP => {
            let map = ctx.new_list(abi::MAP, Vec::new())?;
            for pair in items.chunks_exact(2) { ctx.raw_set(&map, get(pair[0]), get(pair[1]))?; }
            map
        }
        _ => {
            let set = ctx.new_list(abi::SET, Vec::new())?;
            for &i in items { ctx.raw_set(&set, get(i), Value::bool(true))?; }
            set
        }
    };
    super::library::freeze(&table);
    Ok(table)
}

/// Prepare the owned data using the provisional state's unit mode and shapes.
/// Installation needs exclusive access to the state and cannot fail.
fn build(ctx: &Context, image: &mut Image<'_>) -> Res<(impl FnOnce(&mut State, &mut Image<'_>), Vec<u32>)> {
    let mut constants = Vec::new();
    let names = if cfg!(feature = "aot-lib-objects") { image.globals.len() } else { 0 };
    ctx.try_storage(|| constants.try_reserve(image.constants.len() + names).ok())?;
    for constant in &image.constants {
        constants.push(match constant {
            Constant::Plain(word) => Value::plain(*word),
            // The parser validated the unit mode and ruled out every scalar
            // that could need escaping or surrogate-pair normalization.
            Constant::Text(bytes) | Constant::Spelled(bytes) if !req::enabled(req::ESCAPES) => {
                if bytes.len() > ctx.text_budget() {
                    if matches!(constant, Constant::Text(_)) && image.rules.units() != crate::aot_abi::BYTES {
                        return ctx.try_storage(|| None);
                    }
                    return ctx.oversized("string length");
                }
                super::text::cut(ctx, image.rules.units(), bytes)?
            }
            Constant::Text(bytes) => ctx.text_value(bytes)?,
            Constant::Spelled(bytes) => super::text::make(ctx, bytes)?,
            #[cfg(feature = "aot-lib-objects")]
            Constant::Symbol(bytes) if req::enabled(req::SYMBOLS) => {
                let Some(t) = ctx.text_of(&ctx.text_value(bytes)?) else { return ctx.exhausted() };
                super::text::symbol_text(ctx, t)?
            }
            Constant::Symbol(_) => return Err(ctx.fail(UNSUPPORTED, abi::MALFORMED)),
            Constant::Big { negative, magnitude } => big_constant(ctx, *negative, magnitude)?,
            Constant::Bytes(bytes) => bytes_constant(ctx, bytes)?,
            #[cfg(feature = "aot-lib-objects")]
            Constant::Composite(tag, items) if req::enabled(req::COMPOSITES) => composite_constant(ctx, *tag, items, &constants)?,
            Constant::Composite(..) => return Err(ctx.fail(UNSUPPORTED, abi::MALFORMED)),
        });
    }
    // Reserved scalars may be escaped in the runtime spelling. Map source
    // offsets once, and only for constants whose byte length changed.
    for source in &mut image.sources {
        if !req::enabled(req::SOURCE) { break; }
        let [index, start, end] = *source;
        if index == abi::NONE { continue; }
        let Constant::Text(bytes) = &image.constants[index as usize] else { return ctx.raise(abi::MALFORMED) };
        if !req::enabled(req::ESCAPES) { continue; }
        let Some(text) = ctx.text_of(&constants[index as usize]) else { return ctx.exhausted() };
        if text.bytes().len() == bytes.len() { continue; }
        let encoded_offset = |at: u32| -> Res<u32> {
            let prefix = ctx.text_value(&bytes[..at as usize])?;
            let Some(t) = ctx.text_of(&prefix) else { return ctx.exhausted() };
            match u32::try_from(t.bytes().len()) {
                Ok(n) => Ok(n),
                Err(_) => ctx.raise(abi::MALFORMED),
            }
        };
        *source = [index, encoded_offset(start)?, encoded_offset(end)?];
    }
    #[cfg(not(feature = "aot-lib-objects"))]
    let class_names = Vec::new();
    #[cfg(feature = "aot-lib-objects")]
    let class_names = if !req::enabled(req::GLOBALS) { Vec::new() } else {
        let mut class_names = Vec::new();
        ctx.try_storage(|| class_names.try_reserve(image.globals.len()).ok())?;
        for &(name, word) in &image.globals {
            let mut index = abi::NONE;
            if word == abi::NONE - 1 {
                let spelled = image.text(name).unwrap_or_default();
                let end = double_nul(spelled).unwrap_or(spelled.len());
                let leaf = spelled[..end].rsplit(|&b| b == 0).next().unwrap_or_default();
                constants.push(ctx.text_value(leaf)?);
                index = constants.len() as u32 - 1;
            }
            class_names.push(index);
        }
        class_names
    };
    let mut cells = Vec::new();
    // At most a quarter of the slab budget the host states, but deep enough for
    // ordinary recursion.
    let words = (ctx.limits.1 / (4 * size_of::<Word>())).clamp(MIN_STACK_WORDS, MAX_STACK_WORDS);
    ctx.try_storage(|| cells.try_reserve_exact(image.statics + words).ok())?;
    cells.resize_with(image.statics, || UnsafeCell::new(Value::plain(Word { tag: abi::HOLE, aux: 0, bits: 0 })));
    cells.resize_with(image.statics + words, || UnsafeCell::new(Value::NIL));
    #[cfg(not(feature = "aot-lib-objects"))]
    let hints = Vec::new();
    #[cfg(feature = "aot-lib-objects")]
    let hints = {
        let mut hints = Vec::new();
        ctx.try_storage(|| hints.try_reserve_exact(constants.len()).ok())?;
        for (i, c) in constants.iter_mut().enumerate() {
            let hash = if c.is_text() { c.name_constant(i); ctx.text_hash(c) } else { 0 };
            hints.push(NameHint::new(hash));
        }
        hints
    };
    let of_lists = if req::enabled(req::METHODS | req::UNNAMED) {
        of_lists(image.methods.iter().map(|m| (m.0, m.2)).chain(image.unnamed.members.iter().map(|m| (m.0, m.3))))
    } else { [0; super::OF_LISTS] };
    #[cfg(feature = "aot-lib-objects")]
    let globals = {
        let map = ctx.new_list(abi::MAP, Vec::new())?;
        map.adjust_table(|t| t.scope = true);
        map
    };
    let stack = cells.into_boxed_slice();
    let statics = image.statics;
    let sites = if req::enabled(req::SITES) { ctx.try_storage(|| empty_sites(image.sites))? } else { Vec::new() };
    #[cfg(all(feature = "aot-regex", target_pointer_width = "64"))]
    let literals = if req::enabled(req::PATTERNS) {
        ctx.try_storage(|| super::library::regex::Literals::of(&image.patterns))?
    } else { Default::default() };
    let install = move |state: &mut State, image: &mut Image<'_>| {
        let module = &mut state.module;
        if req::enabled(req::METHODS | req::UNNAMED) { module.of_lists = of_lists; }
        if req::enabled(req::SETS) { module.sets = mem::take(&mut image.sets); }
        module.hints = hints;
        module.constants = constants;
        module.functions = mem::take(&mut image.functions);
        if req::enabled(req::SOURCE) { module.sources = mem::take(&mut image.sources); }
        if req::enabled(req::METHODS) { module.methods = mem::take(&mut image.methods); }
        if req::enabled(req::UNNAMED) { module.unnamed = mem::take(&mut image.unnamed); }
        if req::enabled(req::HOOKS) { module.hooks = image.hooks; }
        if req::enabled(req::KINDS) { module.kind_names = mem::take(&mut image.kind_names); }
        if req::enabled(req::TEMPLATES) { module.errors = mem::take(&mut image.errors); }
        if req::enabled(req::EXPORTS) { module.exports = mem::take(&mut image.exports); }
        if req::enabled(req::CALLEES) { module.callees = mem::take(&mut image.callees); }
        #[cfg(feature = "aot-lib-objects")]
        { state.globals = globals; }
        state.stack = stack;
        state.activations.bind(&state.stack, state.stack.len() / 8, &module.constants, statics);
        state.activations.set_methods(&sites);
        state.methods = RefCell::new(sites);
        #[cfg(all(feature = "aot-regex", target_pointer_width = "64"))]
        { state.patterns.literals = literals; }
        state.activations.set_places(state.places.address());
    };
    Ok((install, class_names))
}

/// Records of sites that know nothing. Those that are never used take no memory on most hosts.
fn empty_sites(count: usize) -> Option<Vec<MethodSite>> {
    const { assert!(abi::NIL == 0) };
    let layout = core::alloc::Layout::array::<MethodSite>(count).ok()?;
    if layout.size() == 0 { return Some(Vec::new()); }
    // SAFETY: the layout has a size. An empty record is numbers and values without an owner, all of them zero.
    unsafe {
        let first = alloc::alloc::alloc_zeroed(layout).cast::<MethodSite>();
        (!first.is_null()).then(|| Vec::from_raw_parts(first, count, count))
    }
}

/// # Safety
/// `image` is readable for `length` bytes. The context has no open module and
/// no other call is active.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_module_open(raw: *mut Context, image: *const u8, length: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.dynamic.get().is_some() || (image.is_null() && length != 0) { return INVALID; }
    let bytes = if length == 0 { &[][..] } else { slice::from_raw_parts(image, length as usize) };
    match open(raw, bytes) { Ok(()) => OK, Err(status) => status }
}

/// # Safety
/// The body follows the contract of [`Body`] for the function's registers.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_module_code(raw: *mut Context, function: u32, body: Body) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let Some(state) = ctx.dynamic.get() else { return INVALID };
    if function & abi::QUICK_CODE != 0 {
        state.activations.set_quick((function & !abi::QUICK_CODE) as usize, body as usize as u64);
        return OK;
    }
    if function & abi::PATTERN_CODE != 0 {
        #[cfg(all(feature = "aot-regex", target_pointer_width = "64"))]
        if state.patterns.literals.give(function & !abi::PATTERN_CODE, body) { return OK; }
        return INVALID;
    }
    match state.module.functions.get(function as usize) {
        Some(info) => {
            let install = || {
                let record = state.module.callee(info, body);
                state.activations.set_callee(state.module.functions.len(), function as usize, record).then_some(())
            };
            if let Err(status) = ctx.try_storage(install) { return status; }
            info.body.set(Some(body));
            OK
        }
        None => INVALID,
    }
}

/// # Safety
/// Called from the owner thread outside any service.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_module_run(raw: *mut Context, function: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.dynamic.get().is_none() { return INVALID; }
    // The host names an image function by index. A fresh closure has no
    // receiver, bound arguments or target to resolve. Still enter through
    // the ordinary activation and stack/arity checks, including suspension.
    let result = ctx.run_entry(function);
    ctx.set_pack(Vec::new());
    match result {
        Ok(()) if ctx.state().failed.get() => ctx.fail(EXCEPTION, abi::REPORTED),
        Ok(()) => OK,
        Err(status) => status,
    }
}

/// # Safety
/// The pointers must refer to a live context and readable managed words.
/// The projection must not release an owner, collect or invoke guest code.
unsafe fn probe_words(
    raw: *const Context, on: *const Word, key: *const Word,
    read: impl FnOnce(&Context, &Value, &Value) -> Option<*const Word>,
) -> *const Word {
    // Value is transparent over Word. Borrowing does not duplicate its owner.
    let (Some(ctx), Some(receiver), Some(key)) = (raw.as_ref(), on.cast::<Value>().as_ref(), key.cast::<Value>().as_ref())
        else { return core::ptr::null() };
    if ctx.dynamic.get().is_none() { return core::ptr::null(); }
    read(ctx, receiver, key).unwrap_or(core::ptr::null())
}

/// Probe an identity-keyed map without allocating, invoking code,
/// retaining an owner, writing the frame, or triggering collection.
/// A miss includes any lookup requiring hooks or structural comparison.
///
/// # Safety
/// All three pointers must refer to a live context and its readable
/// managed words. The result is null or a borrowed word in the map,
/// valid only while the caller keeps the owners live and performs no
/// mutation, release, collection, or other potentially reentrant call.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_lookup_identity(
    raw: *const Context, on: *const Word, key: *const Word,
) -> *const Word {
    probe_words(raw, on, key, |ctx, map, key| ctx.t_read_identity(map, key, |v| core::ptr::from_ref(&v.0)))
}

/// Run the map or set method at `callee`, with its receiver in the word before and its arguments in the
/// words after, when it calls nothing of the program. It returns 0, with nothing changed, when it does
/// not. Otherwise the result, if `c` wants one, takes the place of the method. It never raises.
///
/// # Safety
/// Called by compiled code for a call with receiver of a module that is open, for a method that takes
/// as many arguments as there are.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_entry_method(raw: *mut Context, callee: *mut Word, c: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return 0 };
    if ctx.dynamic.get().is_none() { return 0; }
    u32::from(ctx.entry_method(&Regs::new(callee.sub(1)), c))
}

/// The value under `key` in the map `on`, or NIL when there is none, where a call of the library method that
/// reads it gives that and runs nothing of the program. Null when the call has to tell.
///
/// # Safety
/// The live input and result lifetime rules of lumen_v1_lookup_identity apply.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_entry_get(raw: *const Context, on: *const Word, key: *const Word) -> *const Word {
    static ABSENT: Word = Word::NIL;
    probe_words(raw, on, key, |ctx, on, key| {
        let give = |v: Option<&Value>| {
            let word = v.map_or(&ABSENT, |v| &v.0);
            (word.tag != abi::HOLE).then(|| core::ptr::from_ref(word))
        };
        let kinds = crate::kind::Kinds::of(&[abi::ON_MAP]);
        #[cfg(target_pointer_width = "64")]
        if let Some(found) = ctx.t_probe(key).and_then(|k| ctx.t_ready_entry(on, k, kinds, true, give)) { return found; }
        ctx.t_library_entry(on, key, (kinds, Intrinsic::MapGet), None, give)?
    })
}

/// Give the integer `key` the value `value` in the map `on`, or add it to the set `on` when that is null. 0, with
/// nothing changed, when `lumen_v1_entry_edit` has to do it, else 1.
///
/// # Safety
/// As for lumen_v1_entry_edit.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_entry_put_at(raw: *mut Context, kinds: u32, on: *const Word, key: i64, value: *const Word) -> u32 {
    #[cfg(target_pointer_width = "64")]
    {
        // Value is transparent over Word.
        let (Some(ctx), Some(on)) = (raw.as_ref(), on.cast::<Value>().as_ref()) else { return 0 };
        let (key, added) = (Value::int(key), Value::bool(true));
        let value = value.cast::<Value>().as_ref().unwrap_or(&added);
        // What was there goes when nothing looks at the arguments any more.
        u32::from(ctx.t_ready_store(on, table::Probe::integer(&key), value, crate::kind::Kinds(kinds)).is_some())
    }
    #[cfg(not(target_pointer_width = "64"))]
    { let _ = (raw, kinds, on, key, value); 0 }
}

/// Words as the values they are.
///
/// # Safety
/// Something else owns what the words refer to for as long as the result is used.
unsafe fn lent(words: &[Word]) -> &[Value] {
    // SAFETY: Value is transparent over Word, and nothing drops the values of a slice.
    unsafe { core::slice::from_raw_parts(words.as_ptr().cast(), words.len()) }
}

/// Do what the method `id` does with `on`, see [`Context::method`].
///
/// # Safety
/// The words are owned by the caller. Only the one at `result` changes, at the end.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_method(
    raw: *const Context, id: u32, kinds: u32, on: *const Word, first: *const Word, second: *const Word, result: *mut Word,
) -> u32 {
    let (Some(ctx), Some(on)) = (raw.as_ref(), on.as_ref()) else { return 0 };
    let Some(id) = Intrinsic::from_id(id).filter(|_| ctx.dynamic.get().is_some()) else { return 0 };
    let (mut words, mut count) = ([*on, Word::NIL, Word::NIL], 1);
    for given in [first, second] {
        let Some(given) = given.as_ref() else { break };
        words[count] = *given;
        count += 1;
    }
    let Some(Ok(value)) = ctx.method(id, crate::kind::Kinds(kinds), lent(&words[..count])) else { return 0 };
    // Value is transparent over Word.
    if let Some(result) = result.cast::<Value>().as_mut() { *result = value; }
    1
}

/// The number that the conversion `id` of the library reads in a text, see [`text::read_number`].
///
/// # Safety
/// The words are owned by the caller and remain unchanged.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_read_number(raw: *const Context, id: u32, text: *const Word, radix: *const Word) -> f64 {
    // Value is transparent over Word. Reading a text cannot run program code.
    let (Some(ctx), Some(text)) = (raw.as_ref(), text.cast::<Value>().as_ref()) else { return f64::NAN };
    if ctx.dynamic.get().is_none() { return f64::NAN; }
    Intrinsic::from_id(id).and_then(|id| text::read_number(ctx, id, text, radix.cast::<Value>().as_ref())).unwrap_or(f64::NAN)
}

/// A library search in a text or a list, or for a match of a pattern. Zero leaves conversions and the call to the program.
///
/// # Safety
/// The two live words are owned by the caller and remain unchanged during the search.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_search(raw: *const Context, id: u32, kinds: u32, on: *const Word, needle: *const Word) -> u32 {
    // Value is transparent over Word. The search cannot run program code.
    let (Some(ctx), Some(on), Some(needle)) =
        (raw.as_ref(), on.cast::<Value>().as_ref(), needle.cast::<Value>().as_ref()) else { return 0 };
    if ctx.dynamic.get().is_none() || !ctx.steps_as_declared() { return 0; }
    if on.tag() == abi::REF {
        #[cfg(feature = "aot-regex")]
        if id == Intrinsic::PatternTest as u32 {
            let found = crate::kind::Kinds(kinds).has(abi::ON_REGEX).then(|| library::regex::method(ctx, Intrinsic::PatternTest, on, needle));
            return found.flatten().and_then(Result::ok).and_then(|v| v.as_bool()).map_or(0, |found| 1 + u32::from(found));
        }
        let listed = crate::kind::Kinds(kinds).has(abi::ON_LIST) && ctx.t_only_elements(on);
        return if listed { Intrinsic::from_id(id).map_or(0, |id| library::lists::search_list(ctx, on, needle, id)) } else { 0 };
    }
    let Some(id) = Intrinsic::from_id(id).filter(|_| crate::kind::Kinds(kinds).has(abi::ON_TEXT)) else { return 0 };
    let answer = match id {
        Intrinsic::TextUnitAt | Intrinsic::TextCodePointAt => text::unit_in(ctx, id, lent(&[on.word(), needle.word()])),
        _ => text::search_texts(ctx, id, on, needle),
    };
    let Some(answer) = answer else { return 0 };
    if let Some(found) = answer.as_bool() { return 1 + u32::from(found); }
    // Positions fit in a signed word (the text's length is at most CAP_MASK).
    let base = if id == Intrinsic::TextCollate { 3 } else { 2 };
    answer.as_index().map_or(0, |n| (n + base) as u32)
}

/// Do what the method `id` of a map or set does, see [`Context::entry_edit`].
///
/// # Safety
/// Called by compiled code of a module that is open. The addresses are of words that a live value owns.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_entry_edit(
    raw: *mut Context, id: u32, kinds: u32, on: *const Word, key: *const Word, value: *const Word,
) -> u32 {
    // Value is transparent over Word.
    let (Some(ctx), Some(on), Some(key), Some(value)) =
        (raw.as_ref(), on.cast::<Value>().as_ref(), key.cast::<Value>().as_ref(), value.cast::<Value>().as_ref()) else { return 0 };
    if ctx.dynamic.get().is_none() { return 0; }
    ctx.entry_edit(id, crate::kind::Kinds(kinds), on, key, value)
}

/// What the object at `object` gives for `index` where it has no element, see [`Context::t_item_absent`] and
/// [`Context::t_read_index`]. Null when the general read has to tell.
///
/// # Safety
/// The live input and result lifetime rules of lumen_v1_lookup_identity apply. `object` is what a REF that a live
/// value owns refers to.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_item_get(raw: *const Context, object: *const u8, index: i64) -> *const Word {
    static ABSENT: Word = Word::NIL;
    let Some(ctx) = raw.as_ref() else { return core::ptr::null() };
    if ctx.dynamic.get().is_none() { return core::ptr::null(); }
    let on = borrowed_object(object);
    if ctx.t_item_absent(&on, index) { return &ABSENT; }
    ctx.t_read_index(&on, index, |v| core::ptr::from_ref(v.map_or(&ABSENT, |v| &v.0))).unwrap_or(core::ptr::null())
}

/// The object at `object`, which has other owners than this.
///
/// # Safety
/// `object` is what a REF refers to that a live value owns for as long as this is used.
unsafe fn borrowed_object(object: *const u8) -> core::mem::ManuallyDrop<Value> {
    core::mem::ManuallyDrop::new(Value(Word { tag: abi::REF, aux: 0, bits: object as usize as u64 }))
}

/// Have the list at `object` make room for one more element, see [`Value::grow_plain`]. 0, with nothing changed, when
/// what appends one has to do that.
///
/// # Safety
/// `object` is what a REF that a live value owns refers to, and nothing borrows it.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_list_grow(object: *mut u8) -> u32 { u32::from(borrowed_object(object).grow_plain()) }

/// A step of the cursor over a map or set that compiled code keeps in the register `it` and the scratch words at
/// `at`, see [`Context::entry_step`]. It never raises.
///
/// # Safety
/// Called by compiled code of a module that is open. The addresses are of registers of its activation, `at` has
/// three words that own nothing, and `second` can be null.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_entry_next(
    raw: *mut Context, it: *const Word, at: *mut Word, first: *mut Word, second: *mut Word,
) -> u32 {
    // Value is transparent over Word.
    let (Some(ctx), Some(source)) = (raw.as_ref(), it.cast::<Value>().as_ref()) else { return 0 };
    if ctx.dynamic.get().is_none() { return 0; }
    let places = [0, 1, 2].map(|i| (*at.add(i)).bits);
    let Some((places, one, two)) = ctx.entry_step(source, places, !second.is_null()) else { return 0 };
    for (i, n) in places.into_iter().enumerate() { at.add(i).write(Word::int(n)); }
    let old = core::ptr::replace(first.cast::<Value>(), one);
    let other = two.map(|v| core::ptr::replace(second.cast::<Value>(), v));
    // What was there goes when nothing looks at the registers any more.
    drop((old, other));
    1
}

/// Read a constant-name property without invoking an accessor, hook or
/// conversion. A proved absence returns a real NIL word. An unknown
/// result returns null and restarts the original operation.
///
/// # Safety
/// The live input and result lifetime rules of lumen_v1_lookup_identity apply.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_lookup_name(
    raw: *const Context, on: *const Word, key: *const Word,
) -> *const Word {
    static ABSENT: Word = Word::NIL;
    probe_words(raw, on, key, |ctx, on, key| {
        let rules = ctx.rules();
        if !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::FIELD_ROLES)
            || !rules.has(Rules::PROTOTYPE_FIELD) || ctx.state().module.hooks[Hook::GetIndex as usize] != abi::NONE {
            return None;
        }
        ctx.t_read_named(on, key, 0, |v| core::ptr::from_ref(v.map_or(&ABSENT, |v| &v.0)))
            .map(|(ptr, _)| ptr)
    })
}

fn number_result(ctx: &Context, v: &Value) -> Res<f64> {
    match v.tag() {
        abi::NIL | abi::NULL | abi::HOLE => Ok(0.0),
        abi::BOOL => Ok(f64::from(u8::from(v.word().bits != 0))),
        _ => v.as_num().map_or_else(|| ctx.raise(TYPE), Ok),
    }
}

/// # Safety
/// `args` is readable for `count` doubles and `out` is writable.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_module_call(
    raw: *mut Context, export: u32, args: *const f64, count: u32, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let Some(state) = ctx.dynamic.get() else { return INVALID };
    if out.is_null() || (args.is_null() && count != 0) { return INVALID; }
    let Some(&name) = state.module.exports.get(export as usize) else { return INVALID };
    let given = if count == 0 { &[][..] } else { slice::from_raw_parts(args, count as usize) };
    let result = (|| -> Res<f64> {
        let Some(function) = ctx.resolve_global(ctx.constant(name))? else { return ctx.raise(abi::NOT_CALLABLE) };
        let mut values = Vec::new();
        ctx.try_storage(|| values.try_reserve(given.len()).ok())?;
        values.extend(given.iter().map(|&n| Value::num(n)));
        number_result(ctx, &ctx.call_free(&function, values)?)
    })();
    match result {
        Ok(_) if state.failed.get() => ctx.fail(EXCEPTION, abi::REPORTED),
        Ok(n) => { out.write_unaligned(n); OK }
        Err(status) => status,
    }
}

/// Writes the pending exception as `ClassName: message` and consumes it.
/// Returns the byte count written, without the terminating zero. With no
/// room it returns the length needed and leaves the exception pending.
///
/// # Safety
/// `out` is writable for `capacity` bytes.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_module_status(raw: *mut Context, out: *mut u8, capacity: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.dynamic.get().is_none() { return 0; }
    let Ok(Some(text)) = ctx.describe_pending() else { return 0 };
    let bytes = text.as_bytes();
    if out.is_null() || capacity == 0 { return bytes.len() as u32; }
    let written = bytes.len().min(capacity as usize - 1);
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, written);
    out.add(written).write(0);
    ctx.pending.set(0);
    drop(ctx.take_raised());
    written as u32
}

/// # Safety
/// The sink follows the contract of [`Output`] and stays valid.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_set_output(raw: *mut Context, output: Option<Output>) {
    if let Some(ctx) = raw.as_ref() { ctx.output.set(output); }
}

/// # Safety
/// The clock follows the contract of [`Clock`] and stays valid.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_set_clock(raw: *mut Context, clock: Option<Clock>) {
    if let Some(ctx) = raw.as_ref() { ctx.clock.set(clock); }
}

/// Bytes of native stack the program may use below the caller's frame.
/// # Safety
/// `raw` is null or a live context.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_set_stack(raw: *mut Context, bytes: u32) {
    if let Some(ctx) = raw.as_ref() { ctx.native_stack.set(NativeStack::here(bytes as usize)); }
}

/// # Safety
/// `ran` is null or writable.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_run_jobs(raw: *mut Context, limit: u32, ran: *mut u32) -> u32 {
    #[cfg(feature = "aot-fiber")]
    return super::fiber::run_jobs(raw, limit, ran);
    #[cfg(not(feature = "aot-fiber"))]
    {
        let _ = limit;
        if raw.as_ref().is_none() { return INVALID; }
        if !ran.is_null() { ran.write_unaligned(0); }
        OK
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn header(rules: u128) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(abi::MAGIC.to_le_bytes());
        v.extend(abi::IMAGE_VERSION.to_le_bytes());
        v.extend(rules.to_le_bytes());
        v
    }

    fn empty_sections(v: &mut Vec<u8>, count: usize) {
        for _ in 0..count { v.extend(0u32.to_le_bytes()); }
    }

    /// End an image that has `done` sections so far.
    fn empty_rest(v: &mut Vec<u8>, done: usize) { empty_sections(v, 16 - done); }

    fn minimal_image_with(rules: u128) -> Vec<u8> {
        let mut v = header(rules);
        empty_rest(&mut v, 0);
        v
    }

    fn minimal_image() -> Vec<u8> { minimal_image_with(0) }

    pub(in crate::managed::dynamic) fn with_module(test: impl FnOnce(&Context)) {
        with_image(&minimal_image(), test);
    }

    #[test]
    fn the_methods_that_only_lists_have_are_known() {
        let (push, slice, concat, length) = (Intrinsic::ListPush as u32, Intrinsic::TextSlice as u32, Intrinsic::ListConcat as u32, Intrinsic::Length as u32);
        let methods = [
            (abi::ON_LIST, push), (abi::ON_TYPED, push), (abi::ON_LIST, slice), (abi::ON_TEXT, slice), (abi::ON_LIST, concat),
            (abi::ON_LIST, length | abi::PROPERTY), (abi::ON_MAP, Intrinsic::MapDelete as u32),
        ];
        let only = of_lists(methods.into_iter());
        let known: Vec<u32> = (0..only.len() as u32 * 64).filter(|id| only[*id as usize / 64] >> (id % 64) & 1 != 0).collect();
        assert_eq!(known, [push]);
    }

    #[test]
    fn a_method_of_a_plain_list_runs_without_a_call() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::SPARSE_LISTS).with(Rules::RANGES_FROM_END);
        let numbers = |v: &Value| library::read_items(v, |items| items.iter().map(Value::as_index).collect::<Vec<_>>());
        let run = |ctx: &Context, id: Intrinsic, on: &Value, args: [Option<Value>; 2], result: Option<&mut Value>| {
            let [first, second] = args.each_ref().map(|v| v.as_ref().map_or(core::ptr::null(), |v| core::ptr::from_ref(v).cast()));
            let result = result.map_or(core::ptr::null_mut(), |v| core::ptr::from_mut(v).cast());
            // SAFETY: this open module and all owning words outlive the call.
            unsafe { lumen_v1_method(ctx, id as u32, crate::kind::Kinds::of(&[abi::ON_TEXT, abi::ON_LIST]).0, core::ptr::from_ref(on).cast(), first, second, result) }
        };
        for silent in [false, true] {
            with_names(if silent { rules.with(Rules::NIL_MUTATORS) } else { rules }, &[], |ctx| {
                let list = ctx.new_list(abi::LIST, (1..=4).map(Value::int).chain([Value::HOLE]).collect()).unwrap();
                let mut out = Value::NIL;
                assert_eq!(run(ctx, Intrinsic::TextSlice, &list, [Some(Value::num(-3.0)), None], Some(&mut out)), 1);
                assert_eq!(numbers(&out), Some(vec![Some(3), Some(4), None]));
                assert_eq!(run(ctx, Intrinsic::TextConcat, &list, [Some(Value::int(9)), None], Some(&mut out)), 1);
                assert_eq!(numbers(&out).unwrap()[3..], [Some(4), None, Some(9)]);
                assert_eq!(run(ctx, Intrinsic::ListShift, &list, [None, None], Some(&mut out)), 1);
                assert_eq!(out.as_index(), Some(1));
                assert_eq!(run(ctx, Intrinsic::ListReverse, &list, [None, None], Some(&mut out)), 1);
                assert_eq!((out.is_nil(), out.same(&list)), (silent, !silent));
                assert_eq!(numbers(&list), Some(vec![None, Some(4), Some(3), Some(2)]));
                for left in (0..4).rev() {
                    assert_eq!(run(ctx, Intrinsic::ListShift, &list, [None, None], None), 1);
                    assert_eq!(numbers(&list).unwrap().len(), left);
                }
                assert_eq!(run(ctx, Intrinsic::ListShift, &list, [None, None], None), 0);
                let locked = ctx.new_list(abi::LIST, vec![Value::int(1)]).unwrap();
                locked.adjust_table(Table::freeze);
                for id in [Intrinsic::ListShift, Intrinsic::ListReverse] { assert_eq!(run(ctx, id, &locked, [None, None], None), 0); }
                assert_eq!(run(ctx, Intrinsic::TextSlice, &Value::int(1), [None, None], Some(&mut out)), 0);
            });
        }
    }

    #[test]
    fn a_plain_search_distinguishes_absence_from_a_call_and_counts_units() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::LOOSE_EQUALITY);
        with_names(rules, &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let search = |id: Intrinsic, hay: &Value, needle: &Value| {
                // SAFETY: this open module and both owning arguments outlive the call.
                unsafe { lumen_v1_search(ctx, id as u32, crate::kind::Kinds::of(&[abi::ON_TEXT, abi::ON_LIST]).0, &hay.word(), &needle.word()) }
            };
            let list = ctx.new_list(abi::LIST, vec![Value::num(4.0), Value::NULL, text("ab"), Value::num(f64::NAN)]).unwrap();
            for (needle, at) in [(Value::num(4.0), 2), (Value::NULL, 3), (text("ab"), 4), (text("abc"), 1), (Value::num(5.0), 1), (Value::num(f64::NAN), 0)] {
                assert_eq!(search(Intrinsic::TextFind, &list, &needle), at);
                assert_eq!(search(Intrinsic::TextContains, &list, &needle), at.min(2));
            }
            // SAFETY: as above.
            assert_eq!(unsafe { lumen_v1_search(ctx, Intrinsic::TextFind as u32, crate::kind::Kinds::of(&[abi::ON_TEXT]).0, &list.word(), &Value::NULL.word()) }, 0);
            let s = text("🙂abcédef");
            assert_eq!(search(Intrinsic::TextFind, &s, &text("a")), 4);
            assert_eq!(search(Intrinsic::TextFind, &s, &text("z")), 1);
            assert_eq!(search(Intrinsic::TextFind, &s, &Value::int(0)), 0);
            assert_eq!(search(Intrinsic::TextContains, &s, &text("cé")), 2);
            assert_eq!(search(Intrinsic::TextStartsWith, &s, &text("a")), 1);
            assert_eq!(search(Intrinsic::TextEndsWith, &text("ab"), &text("b")), 2);
            assert_eq!(search(Intrinsic::TextEndsWith, &Value::NIL, &text("b")), 0);
            #[cfg(feature = "aot-normalize")]
            for (a, b, answer) in [("a", "B", 2), ("a", "a", 3), ("A", "a", 4), ("résumé", "resumf", 2)] {
                assert_eq!(search(Intrinsic::TextCollate, &text(a), &text(b)), answer, "{a} {b}");
            }
        });
    }

    pub(in crate::managed::dynamic) fn with_names(rules: Rules, names: &[&str], test: impl FnOnce(&Context)) {
        with_methods(rules, names, &[], test)
    }

    pub(in crate::managed::dynamic) fn with_methods(
        rules: Rules, names: &[&str], methods: &[(u8, u32, u32)], test: impl FnOnce(&Context),
    ) {
        with_hooks(rules, names, methods, &[], test)
    }

    pub(in crate::managed::dynamic) fn with_hooks(
        rules: Rules, names: &[&str], methods: &[(u8, u32, u32)], hooks: &[(Hook, u32)], test: impl FnOnce(&Context),
    ) {
        let mut image = header(rules.0);
        image.extend((names.len() as u32).to_le_bytes());
        for name in names {
            image.push(abi::REF as u8);
            image.extend((name.len() as u32).to_le_bytes());
            image.extend_from_slice(name.as_bytes());
        }
        empty_sections(&mut image, 2);
        image.extend((methods.len() as u32).to_le_bytes());
        for &(kind, name, word) in methods {
            image.push(kind);
            image.extend(name.to_le_bytes());
            image.extend(word.to_le_bytes());
        }
        image.extend((hooks.len() as u32).to_le_bytes());
        for &(hook, name) in hooks {
            image.push(hook as u8);
            image.extend(name.to_le_bytes());
        }
        empty_rest(&mut image, 5);
        with_image(&image, test);
    }

    /// One two-parameter function and two spare registers for call tests.
    pub(in crate::managed::dynamic) fn with_callback(
        rules: Rules, flags: u32, body: Body, test: impl FnOnce(&Context, Value),
    ) {
        with_named_callback(rules, flags, &[], body, test)
    }

    /// [`with_callback`] in a program with `names` for constants.
    pub(in crate::managed::dynamic) fn with_named_callback(
        rules: Rules, flags: u32, names: &[&str], body: Body, test: impl FnOnce(&Context, Value),
    ) {
        let mut image = header(rules.0);
        image.extend((names.len() as u32).to_le_bytes());
        for name in names {
            image.push(abi::REF as u8);
            image.extend((name.len() as u32).to_le_bytes());
            image.extend_from_slice(name.as_bytes());
        }
        image.extend(1u32.to_le_bytes());
        image.extend(abi::NONE.to_le_bytes());
        image.extend(flags.to_le_bytes());
        for field in [4u16, 2, 2, 0, 0, 0, 0, 0] { image.extend(field.to_le_bytes()); }
        empty_rest(&mut image, 2);
        with_image(&image, |ctx| {
            ctx.state().module.functions[0].body.set(Some(body));
            test(ctx, ctx.new_closure(0).unwrap());
        });
    }

    pub(in crate::managed::dynamic) fn with_image(image: &[u8], test: impl FnOnce(&Context)) {
        with_limits(image, 16, 2, test);
    }

    pub(in crate::managed::dynamic) fn with_budget(live: u32, chunks: u32, test: impl FnOnce(&Context)) {
        with_limits(&minimal_image(), live, chunks, test);
    }

    pub(in crate::managed::dynamic) fn with_rules_budget(rules: Rules, live: u32, chunks: u32, test: impl FnOnce(&Context)) {
        with_limits(&minimal_image_with(rules.0), live, chunks, test);
    }

    fn with_limits(image: &[u8], live: u32, chunks: u32, test: impl FnOnce(&Context)) {
        let raw = lumen_v1_context_new(live, chunks);
        assert!(!raw.is_null());
        // SAFETY: this thread owns the fresh context, the image stays live through open
        // and the test drops its values and borrows before the context closes.
        unsafe {
            assert_eq!(lumen_v1_module_open(raw, image.as_ptr(), image.len() as u32), OK);
            test(&*raw);
            assert_eq!(lumen_v1_context_close(raw), OK);
        }
    }

    #[test]
    fn a_reserved_scalar_in_source_and_a_spelled_surrogate_are_distinct() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::SPELLED_LITERALS);
        let mut image = header(rules.0);
        image.extend(2u32.to_le_bytes());
        let bytes = "\u{10f83d}".as_bytes();
        for tag in [abi::CONST_SPELLED, abi::REF] {
            image.push(tag as u8);
            image.extend((bytes.len() as u32).to_le_bytes());
            image.extend_from_slice(bytes);
        }
        empty_rest(&mut image, 1);
        with_image(&image, |ctx| {
            assert_eq!(ctx.text_of(ctx.constant(0)).unwrap().bytes(), bytes);
            assert_eq!(ctx.text_of(ctx.constant(1)).unwrap().bytes().len(), 8);
            assert!(!ctx.identical(ctx.constant(0), ctx.constant(1)));
            for i in [0, 1] {
                let text = ctx.constant(i);
                let valid = ctx.intrinsic(Intrinsic::TextIsWellFormed, vec![text.clone()]).unwrap();
                assert_eq!(valid.as_bool(), Some(i == 1));
                let fixed = ctx.intrinsic(Intrinsic::TextToWellFormed, vec![text.clone()]).unwrap();
                if i == 1 {
                    assert!(ctx.identical(&fixed, text));
                } else {
                    assert_eq!(ctx.text_of(&fixed).unwrap().bytes(), "\u{fffd}".as_bytes());
                }
            }
        });
    }

    #[test]
    fn kept_function_text_is_a_checked_range_shared_by_closures() {
        let source = "before (x) => 'π' after";
        let start = source.find('(').unwrap() as u32;
        let end = source.find(" after").unwrap() as u32;
        let record = |index: u32, start: u32, end: u32| {
            let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest);
            let mut image = header(rules.0);
            image.extend(1u32.to_le_bytes());
            image.push(abi::REF as u8);
            image.extend((source.len() as u32).to_le_bytes());
            image.extend_from_slice(source.as_bytes());
            image.extend(1u32.to_le_bytes());
            image.extend(abi::NONE.to_le_bytes());
            image.extend(abi::HAS_SOURCE.to_le_bytes());
            for n in [1u16, 1, 1, 0, 0, 0, 0, 0] { image.extend(n.to_le_bytes()); }
            for word in [index, start, end] { image.extend(word.to_le_bytes()); }
            empty_rest(&mut image, 2);
            image
        };
        assert!(Image::parse(&record(1, start, end)).is_none());
        assert!(Image::parse(&record(0, end, start)).is_none());
        assert!(Image::parse(&record(0, start, u32::MAX)).is_none());
        assert!(Image::parse(&record(0, start, source.find('π').unwrap() as u32 + 1)).is_none());
        with_image(&record(0, start, end), |ctx| {
            let first = ctx.new_closure(0).unwrap();
            let second = ctx.new_closure(0).unwrap();
            assert_eq!(ctx.display(&first, false).unwrap(), "(x) => 'π'");
            let text = ctx.intrinsic(Intrinsic::FunctionSource, vec![second]).unwrap();
            assert_eq!(ctx.display(&text, false).unwrap(), "(x) => 'π'");
        });
    }

    #[test]
    fn word_integer_images_require_the_integer_service_and_match_the_rules() {
        for rules in [Rules::PROMOTE_INTEGERS, Rules::DISTINCT_BIGINTS] {
            let mut image = header(rules.0);
            image.extend(2_u32.to_le_bytes());
            for n in [7, u64::MAX] {
                image.push(abi::BIG_UINT as u8);
                image.extend(n.to_le_bytes());
            }
            empty_rest(&mut image, 1);
            #[cfg(not(feature = "aot-bigint"))]
            assert!(Image::parse(&image).is_none());
            #[cfg(feature = "aot-bigint")]
            with_image(&image, |ctx| {
                let tag = if rules.has(Rules::DISTINCT_BIGINTS) { abi::BIG_UINT } else { abi::INT };
                assert_eq!((ctx.constant(0).tag(), ctx.constant(0).word().bits), (tag, 7));
                assert_eq!(ctx.constant(1).word(), Word::big_uint(u64::MAX));
            });
        }
    }

    #[test]
    fn disabled_sections_must_be_present_and_empty() {
        // Zero cannot be selected by any mask.
        let mut r = Reader { bytes: &[0, 0, 0, 0, 1, 0, 0, 0], pos: 0 };
        assert_eq!(r.section(0), Some(false));
        assert_eq!(r.section(0), None);
        assert_eq!(r.section(0), None);
    }

    #[test]
    fn minimal_image_parses_and_truncations_do_not() {
        let mut v = minimal_image();
        assert!(Image::parse(&v).is_some());
        for cut in 0..v.len() { assert!(Image::parse(&v[..cut]).is_none(), "{cut}"); }
        v.push(0);
        assert!(Image::parse(&v).is_none());
    }

    #[test]
    fn indexed_entry_keeps_the_ordinary_activation_and_arity_checks() {
        unsafe extern "C" fn body(raw: *mut Context, base: *mut Word, pc: u32) -> u32 {
            // SAFETY: with_callback installs this body with four writable registers.
            unsafe {
                if pc != 0 || (*base).tag != abi::NIL || (*raw).state().activations.depth() != 1 { return INVALID; }
                (*raw).set_pack(vec![Value::int(42)]);
            }
            OK
        }
        for (rules, status) in [(Rules::default(), OK), (Rules::CHECKED_ARITY, EXCEPTION)] {
            with_callback(rules, 0, body, |ctx, _| {
                let raw = core::ptr::from_ref(ctx).cast_mut();
                // SAFETY: the module is open and idle, and this thread owns it.
                unsafe {
                    assert_eq!(lumen_v1_module_run(raw, 0), status);
                    assert_eq!(ctx.state().activations.depth(), 0);
                    assert!(ctx.take_pack().is_empty());
                    assert_eq!(lumen_v1_take_error(raw), if status == OK { 0 } else { abi::ARITY });
                    assert_eq!(lumen_v1_module_run(raw, 1), EXCEPTION);
                    assert_eq!(lumen_v1_take_error(raw), abi::MALFORMED);
                }
            });
        }
    }

    #[test]
    fn indexed_entry_keeps_defaults_and_marks_missing_parameters() {
        unsafe extern "C" fn body(raw: *mut Context, base: *mut Word, pc: u32) -> u32 {
            // SAFETY: this body is registered below with two parameters and registers.
            unsafe {
                let state = (*raw).state();
                if pc != 0 || (*base).tag != abi::INT || (*base).bits != 73 || (*base.add(1)).tag != abi::HOLE
                    || !state.activations.borrow().last().is_some_and(|frame| frame.given == 0) {
                    return INVALID;
                }
            }
            OK
        }
        let mut v = header(Rules::CHECKED_ARITY.0);
        v.extend(1u32.to_le_bytes());
        v.push(abi::INT as u8);
        v.extend(73u64.to_le_bytes());
        for n in [1u32, abi::NONE, abi::MARKS_MISSING] { v.extend(n.to_le_bytes()); }
        for n in [2u16, 2, 0, 0, 0, 0, 0, 1] { v.extend(n.to_le_bytes()); }
        v.extend(0u32.to_le_bytes());
        empty_rest(&mut v, 2);
        with_image(&v, |ctx| {
            let raw = core::ptr::from_ref(ctx).cast_mut();
            let state = ctx.state();
            assert_eq!(ctx.call_stack.get(), state.activations.header() as usize as u64);
            // SAFETY: idle module with a matching body. The caller owns the context.
            unsafe {
                assert_eq!((*state.activations.header()).constants, state.module.constants.as_ptr() as usize as u64);
                assert_eq!(lumen_v1_module_code(raw, 0, body), OK);
                for _ in 0..2 {
                    assert_eq!(lumen_v1_module_run(raw, 0), OK);
                    assert_eq!(state.top(), 0);
                    assert_eq!(state.activations.depth(), 0);
                }
            }
        });
    }

    #[test]
    fn method_records_require_object_support() {
        let mut v = header(0);
        v.extend(1u32.to_le_bytes());
        v.push(abi::REF as u8);
        v.extend(3u32.to_le_bytes());
        v.extend_from_slice(b"len");
        empty_sections(&mut v, 2);
        v.extend(1u32.to_le_bytes());
        v.push(abi::ON_TEXT);
        v.extend(0u32.to_le_bytes());
        v.extend((Intrinsic::Length as u32).to_le_bytes());
        empty_rest(&mut v, 4);
        assert_eq!(Image::parse(&v).is_some(), cfg!(feature = "aot-lib-objects"));
    }

    #[test]
    fn diagnostic_names_survive_without_constructing_error_objects() {
        let mut v = header(0);
        v.extend(1u32.to_le_bytes());
        v.push(abi::REF as u8);
        v.extend(5u32.to_le_bytes());
        v.extend_from_slice(b"Fault");
        empty_sections(&mut v, 1); // functions
        for n in [1u32, 0, abi::NONE - 1] { v.extend(n.to_le_bytes()); }
        empty_sections(&mut v, 3); // methods, hooks, type names
        for n in [1u32, TYPE, 0] { v.extend(n.to_le_bytes()); }
        empty_rest(&mut v, 7);
        with_image(&v, |ctx| {
            assert_eq!(ctx.state().globals.is_nil(), !cfg!(feature = "aot-lib-objects"));
            assert_eq!(ctx.raise::<()>(TYPE), Err(EXCEPTION));
            let mut out = [0u8; 64];
            // SAFETY: the caller owns the idle context and the result buffer.
            let n = unsafe { lumen_v1_module_status(core::ptr::from_ref(ctx).cast_mut(), out.as_mut_ptr(), out.len() as u32) };
            assert_eq!(&out[..n as usize], b"Fault: type error");
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn a_program_starts_with_an_empty_record_for_every_site() {
        let mut v = header(0);
        empty_sections(&mut v, 12);
        v.extend(3u32.to_le_bytes());
        empty_rest(&mut v, 13);
        with_image(&v, |ctx| {
            let sites = ctx.state().methods.borrow();
            assert_eq!(sites.len(), 3);
            assert!(sites.iter().all(|s| s.shape == 0 && s.slot == 0 && s.function.is_nil() && s.proto.is_nil()));
            // SAFETY: the thread owns the open, idle context.
            let stack = unsafe { &*ctx.state().activations.header() };
            assert_eq!((stack.methods, stack.method_count), (sites.as_ptr() as usize as u64, 3));
        });
    }

    #[test]
    fn statics_are_words_of_the_program_below_its_registers() {
        let image = |statics: u32| {
            let mut v = header(0);
            empty_sections(&mut v, 10);
            v.extend(statics.to_le_bytes());
            empty_rest(&mut v, 11);
            v
        };
        assert!(Image::parse(&image(abi::STATICS + 1)).is_none());
        with_image(&image(3), |ctx| {
            let state = ctx.state();
            assert_eq!(state.top(), 3);
            // SAFETY: the thread owns the open, idle context.
            assert_eq!(unsafe { (*state.activations.header()).statics }, state.stack.as_ptr() as usize as u64);
            let mut regs = [ctx.new_list(abi::LIST, Vec::new()).unwrap(), Value::NIL];
            let list = regs[0].clone();
            let raw = ctx as *const Context as *mut Context;
            let base = regs.as_mut_ptr().cast::<Word>();
            // SAFETY: two valid registers, and the program has the statics that are named.
            unsafe {
                let read = |index, unset| super::super::call::lumen_d1_get_static(raw, base, 1, index, unset, 0);
                assert_eq!(read(2, 0), EXCEPTION);
                assert_eq!(read(2, 1), OK);
                assert_eq!((*base.add(1)).tag, abi::HOLE);
                let owners = list.payload().unwrap().strong();
                assert_eq!(super::super::call::lumen_d1_set_static(raw, base, 0, 2, 0, 0), OK);
                assert_eq!(list.payload().unwrap().strong(), owners + 1);
                assert_eq!(read(2, 0), OK);
                assert!((*base.add(1).cast::<Value>()).same(&list));
                assert_eq!(read(1, 0), EXCEPTION);
                *base.cast::<Value>() = Value::NIL;
                *base.add(1).cast::<Value>() = Value::NIL;
                assert_eq!(super::super::call::lumen_d1_set_static(raw, base, 0, 2, 0, 0), OK);
                assert_eq!(list.payload().unwrap().strong(), owners - 1);
            }
            let _ = ctx.take_raised();
            ctx.pending.set(0);
        });
    }

    /// A program with the global `space` whose members `long name` and `one` hold the constants 3 and 4, and that
    /// relies on `relied`.
    pub(in crate::managed::dynamic) fn with_library(relied: &[[u32; 3]], test: impl FnOnce(&Context)) {
        let mut v = header(Rules::FIELDS_ARE_KEYS.0);
        v.extend(6u32.to_le_bytes());
        for text in ["space", "long name", "one"] {
            v.push(abi::REF as u8);
            v.extend((text.len() as u32).to_le_bytes());
            v.extend_from_slice(text.as_bytes());
        }
        for n in [7.0f64, 1.0] {
            v.push(abi::NUM as u8);
            v.extend(n.to_bits().to_le_bytes());
        }
        v.push(abi::REF as u8);
        v.extend(15u32.to_le_bytes());
        v.extend_from_slice(b"space\0long name");
        empty_sections(&mut v, 1);
        v.extend(2u32.to_le_bytes());
        for word in [0, abi::NONE, 5, 3] { v.extend(word.to_le_bytes()); }
        empty_sections(&mut v, 8);
        v.extend((relied.len() as u32).to_le_bytes());
        for word in relied.iter().flatten() { v.extend(word.to_le_bytes()); }
        empty_rest(&mut v, 12);
        with_image(&v, test);
    }

    #[test]
    fn a_program_relies_on_names_that_are_constants() {
        let mut v = header(0);
        empty_sections(&mut v, 11);
        v.extend(1u32.to_le_bytes());
        v.extend([0; 12]);
        empty_rest(&mut v, 12);
        assert!(Image::parse(&v).is_none());
    }

    /// A program with the texts `a+`, `g` and `i` as constants, and these regular expressions of them.
    pub(in crate::managed::dynamic) fn with_patterns(rules: Rules, patterns: &[[u32; 2]]) -> Vec<u8> {
        let mut v = header(rules.0);
        v.extend(3u32.to_le_bytes());
        for text in ["a+", "g", "i"] {
            v.push(abi::REF as u8);
            v.extend((text.len() as u32).to_le_bytes());
            v.extend_from_slice(text.as_bytes());
        }
        empty_sections(&mut v, 12);
        v.extend((patterns.len() as u32).to_le_bytes());
        for word in patterns.iter().flatten() { v.extend(word.to_le_bytes()); }
        empty_rest(&mut v, 14);
        v
    }

    #[test]
    fn members_without_a_constant_are_found_by_kind_and_name() {
        let members = |entries: &[(u8, u8, u16, Intrinsic)], names: &str| {
            let mut v = header(0);
            empty_sections(&mut v, 14);
            v.extend((entries.len() as u32).to_le_bytes());
            for &(kind, length, at, id) in entries {
                v.extend([kind, length]);
                v.extend(at.to_le_bytes());
                v.extend((id as u32).to_le_bytes());
            }
            v.extend((names.len() as u32).to_le_bytes());
            v.extend_from_slice(names.as_bytes());
            Image::parse(&v).map(|image| image.unnamed)
        };
        let entries = [(abi::ON_TEXT, 2, 0, Intrinsic::TextJoin), (abi::ON_TEXT, 4, 2, Intrinsic::Length), (abi::ON_LIST, 2, 6, Intrinsic::ListReversed)];
        let found = members(&entries, "atjoinat").unwrap();
        let at = |kind, name: &str| found.find(kind, name.as_bytes());
        assert_eq!(at(abi::ON_TEXT, "at"), Some(Intrinsic::TextJoin as u32));
        assert_eq!(at(abi::ON_TEXT, "join"), Some(Intrinsic::Length as u32));
        assert_eq!(at(abi::ON_LIST, "at"), Some(Intrinsic::ListReversed as u32));
        assert_eq!([at(abi::ON_LIST, "join"), at(abi::ON_MAP, "at"), at(abi::ON_TEXT, "a")], [None; 3]);
        assert!(members(&[(abi::ON_LAST + 1, 2, 0, Intrinsic::TextJoin)], "at").is_none());
        // A place outside the names finds nothing.
        assert_eq!(members(&[(abi::ON_TEXT, 9, 0, Intrinsic::TextJoin)], "at").unwrap().find(abi::ON_TEXT, b"at"), None);
    }

    #[test]
    fn expressions_are_texts_in_the_order_of_their_constants() {
        let parsed = |patterns: &[[u32; 2]]| Image::parse(&with_patterns(Rules::default(), patterns)).map(|i| i.patterns);
        assert_eq!(parsed(&[[0, 1], [0, 2]]), Some(vec![[0, 1], [0, 2]]));
        for wrong in [&[[0, 2], [0, 1]][..], &[[0, 1], [0, 1]], &[[0, 3]]] { assert_eq!(parsed(wrong), None); }
    }

    #[test]
    fn rule_sets_differ_only_in_what_is_not_data() {
        let image = |set: Rules| {
            let mut v = header(0);
            empty_sections(&mut v, 9);
            v.extend(1u32.to_le_bytes());
            v.extend(set.0.to_le_bytes());
            empty_rest(&mut v, 10);
            v
        };
        assert_eq!(Image::parse(&image(Rules::IGNORED_WRITES)).map(|i| i.sets), Some(vec![Rules::IGNORED_WRITES]));
        assert!(Image::parse(&image(Rules::DOUBLE_NUMBERS)).is_none());
    }

    fn composite_image(refs: &[u32]) -> Vec<u8> {
        let mut v = header(0);
        v.extend(2u32.to_le_bytes());
        v.push(abi::NIL as u8);
        v.push(abi::CONST_TUPLE as u8);
        v.extend((refs.len() as u32).to_le_bytes());
        for r in refs { v.extend(r.to_le_bytes()); }
        empty_rest(&mut v, 1);
        v
    }

    #[test]
    fn composite_constants_refer_only_to_earlier_constants() {
        assert!(Image::parse(&composite_image(&[0, 0])).is_some());
        assert!(Image::parse(&composite_image(&[1])).is_none());
        assert!(Image::parse(&composite_image(&[2])).is_none());
    }

    #[test]
    fn counts_larger_than_the_data_are_rejected() {
        let mut v = header(0);
        v.extend(u32::MAX.to_le_bytes());
        assert!(Image::parse(&v).is_none());
    }

    #[test]
    fn references_to_missing_constants_are_rejected() {
        let mut v = header(0);
        v.extend(1u32.to_le_bytes());
        v.push(abi::REF as u8);
        v.extend(1u32.to_le_bytes());
        v.push(b'x');
        v.extend(0u32.to_le_bytes());
        v.extend(1u32.to_le_bytes());
        v.extend(7u32.to_le_bytes());
        v.extend(abi::NONE.to_le_bytes());
        empty_rest(&mut v, 3);
        assert!(Image::parse(&v).is_none());
    }

    #[test]
    fn spelled_class_names_split_on_two_zero_bytes() {
        assert_eq!(double_nul(b"Error\0\0Base"), Some(5));
        assert_eq!(double_nul(b"lib\0field"), None);
    }
}
