//! Encoder of the module image read by `managed::dynamic::image`.
use crate::ir::{Const, Global};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

/// ASCII has the same spelling in each supported text mode. The image
/// loader builds constants with the module's rules, before any function
/// can override them. Keep the same hint used by field and index lookups.
pub(super) fn inline_text(sets: &[abi::Rules], value: &Const, index: u32) -> Option<abi::Word> {
    let Const::Text(bytes) = value else { return None };
    if bytes.len() > abi::SHORT_BYTES || !bytes.is_ascii() { return None; }
    let mut word = abi::Word::short(sets.first().copied().unwrap_or_default().units(), bytes)?;
    word.name_constant(index as usize);
    Some(word)
}

#[derive(Default)]
pub(super) struct Pool {
    spelled: bool,
    index: BTreeMap<Vec<u8>, u32>,
    bytes: Vec<u8>,
    /// Every symbol.
    pub(super) symbols: BTreeSet<Vec<u8>>,
    pub(super) big: bool,
    pub(super) byte_strings: bool,
    /// Every library function the image or a body refers to.
    pub(super) natives: BTreeSet<u32>,
}

impl Pool {
    pub(super) fn new(rules: abi::Rules) -> Self {
        Self { spelled: rules.has(abi::Rules::SPELLED_LITERALS), ..Self::default() }
    }

    pub(super) fn add(&mut self, value: &Const) -> u32 {
        self.encode_constant(value, self.spelled)
    }

    fn encode_constant(&mut self, value: &Const, spelled: bool) -> u32 {
        let mut record = Vec::new();
        let mut members = |this: &mut Self, tag: u32, items: &[&Const]| {
            record.push(tag as u8);
            record.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for item in items { record.extend_from_slice(&this.add(item).to_le_bytes()); }
        };
        match value {
            Const::List(v) => members(self, abi::CONST_LIST, &v.iter().collect::<Vec<_>>()),
            Const::Tuple(v) => members(self, abi::CONST_TUPLE, &v.iter().collect::<Vec<_>>()),
            Const::Set(v) => members(self, abi::CONST_SET, &v.iter().collect::<Vec<_>>()),
            Const::FrozenSet(v) => members(self, abi::CONST_FROZEN_SET, &v.iter().collect::<Vec<_>>()),
            Const::Map(pairs) => {
                let flat: Vec<&Const> = pairs.iter().flat_map(|(k, v)| [k, v]).collect();
                members(self, abi::CONST_MAP, &flat);
                let count = (flat.len() / 2) as u32;
                record[1..5].copy_from_slice(&count.to_le_bytes());
            }
            _ => {}
        }
        let mut put = |tag: u32, payload: &[u8]| {
            record.push(tag as u8);
            record.extend_from_slice(payload);
        };
        match value {
            Const::Nil => put(abi::NIL, &[]),
            Const::Null => put(abi::NULL, &[]),
            Const::Hole => put(abi::HOLE, &[]),
            Const::Bool(b) => put(abi::BOOL, &[u8::from(*b)]),
            Const::Int(n) => put(abi::INT, &n.to_le_bytes()),
            Const::Num(n) => put(abi::NUM, &n.to_bits().to_le_bytes()),
            Const::Int32(n) => put(abi::INT32, &n.to_le_bytes()),
            Const::Float32(n) => put(abi::FLOAT32, &n.to_bits().to_le_bytes()),
            Const::Native(id) => {
                self.natives.insert(*id as u32);
                put(abi::NATIVE, &(*id as u32).to_le_bytes());
            }
            Const::List(_) | Const::Tuple(_) | Const::Set(_) | Const::FrozenSet(_) | Const::Map(_) => {}
            Const::Value(_) => unreachable!("instances are spelled out"),
            Const::Spelled(_) | Const::Regex { .. } => unreachable!("literals are unfolded"),
            Const::Big { negative, magnitude } => {
                self.big = true;
                if let Some(word) = super::big::literal(value) {
                    put(abi::BIG_UINT, &word.to_le_bytes());
                } else {
                    let mut end = magnitude.len();
                    while end > 0 && magnitude[end - 1] == 0 { end -= 1; }
                    put(abi::CONST_BIG, &[u8::from(*negative && end > 0)]);
                    put_bytes(&mut record, &(end as u32).to_le_bytes());
                    put_bytes(&mut record, &magnitude[..end]);
                }
            }
            Const::Bytes(b) => {
                self.byte_strings = true;
                put(abi::CONST_BYTES, &(b.len() as u32).to_le_bytes());
                put_bytes(&mut record, b);
            }
            Const::Symbol(s) => {
                self.symbols.insert(s.clone());
                put(abi::CONST_SYMBOL, &(s.len() as u32).to_le_bytes());
                put_bytes(&mut record, s);
            }
            Const::Text(s) => {
                // Only plane 16 can distinguish a spelled literal from
                // the same bytes in a source file or a library name.
                let tag = if spelled && s.contains(&lumen_common::smuggle::LEAD) { abi::CONST_SPELLED } else { abi::REF };
                put(tag, &(s.len() as u32).to_le_bytes());
                put_bytes(&mut record, s);
            }
        }
        if let Some(&n) = self.index.get(&record) { return n; }
        let n = self.index.len() as u32;
        self.bytes.extend_from_slice(&record);
        self.index.insert(record, n);
        n
    }

    pub(super) fn text(&mut self, s: &str) -> u32 { self.encode_constant(&Const::text(s), false) }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) { out.extend_from_slice(bytes); }

pub(super) struct FunctionRecord {
    pub name: u32,
    pub source: Option<[u32; 3]>,
    pub flags: u32,
    pub registers: u16,
    pub params: u16,
    pub required: u16,
    pub upvalues: u16,
    pub names: Vec<u32>,
    pub only_positional: u16,
    pub only_named: u16,
    /// A constant per parameter, [`abi::NONE`] where it has no constant default. Shortened after the last default.
    pub defaults: Vec<u32>,
}

#[derive(Default)]
pub(super) struct Section {
    count: u32,
    bytes: Vec<u8>,
}

impl Section {
    pub(super) fn add(&mut self, kind: Option<u8>, words: &[u32]) {
        self.count += 1;
        self.bytes.extend(kind);
        for w in words { self.bytes.extend_from_slice(&w.to_le_bytes()); }
    }
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.bytes);
    }
}

/// Flatten nested libraries into the global records of the image format.
pub(super) fn add_global(pool: &mut Pool, out: &mut Section, path: &str, value: &Global) {
    let name = pool.text(path);
    match value {
        Global::Value(v) => {
            let v = pool.add(v);
            out.add(None, &[name, v]);
        }
        Global::Library(fields) => {
            out.add(None, &[name, abi::NONE]);
            for (field, value) in fields { add_global(pool, out, &format!("{path}\0{field}"), value); }
        }
        Global::Callable { call, construct, fields } => {
            out.add(None, &[name, abi::NONE - 2]);
            let call = pool.add(&Const::Native(*call));
            let construct = pool.add(&construct.map_or(Const::Nil, Const::Native));
            out.add(None, &[name, call]);
            out.add(None, &[name, construct]);
            for (field, value) in fields { add_global(pool, out, &format!("{path}\0{field}"), value); }
        }
        Global::ErrorClass { base } => {
            let name = match base {
                Some(base) => pool.text(&format!("{path}\0\0{base}")),
                None => name,
            };
            out.add(None, &[name, abi::NONE - 1]);
        }
    }
}

pub(super) struct Image {
    pub pool: Pool,
    pub functions: Vec<FunctionRecord>,
    pub globals: Section,
    pub methods: Section,
    pub hooks: Section,
    pub kinds: Section,
    pub errors: Section,
    pub callees: Section,
    pub exports: Section,
    pub statics: u32,
    pub relied: Section,
    /// How many [`abi::Method`] records the code uses.
    pub sites: u32,
    /// The constants with the source and the flags of regular expressions.
    pub patterns: Section,
    /// The members of the library that no constant names, sorted: a program can compute their names.
    pub unnamed: Vec<(u8, String, u32)>,
}

impl Image {
    /// Inspect the final deduplicated records, including names and constants
    /// added while registering the library. Function data is still structured.
    #[cfg(feature = "aot-runtime-manifest")]
    pub(super) fn requirements(&self, sets: &[abi::Rules]) -> u32 {
        use abi::image_requirements as req;
        let mut mask = 0;
        for record in self.pool.index.keys() {
            match u32::from(record[0]) {
                abi::REF | abi::CONST_SPELLED | abi::CONST_SYMBOL => {
                    if u32::from(record[0]) == abi::CONST_SYMBOL { mask |= req::SYMBOLS; }
                    if record[5..].contains(&lumen_common::smuggle::LEAD) { mask |= req::ESCAPES; }
                }
                abi::CONST_LIST | abi::CONST_TUPLE | abi::CONST_MAP | abi::CONST_SET | abi::CONST_FROZEN_SET => mask |= req::COMPOSITES,
                _ => mask |= req::SCALARS,
            }
        }
        for f in &self.functions {
            if req::arguments(f.params, f.upvalues, f.flags) { mask |= req::ARGUMENTS; }
            if f.source.is_some() { mask |= req::SOURCE; }
        }
        for (section, flag) in [
            (&self.globals, req::GLOBALS), (&self.methods, req::METHODS), (&self.hooks, req::HOOKS),
            (&self.kinds, req::KINDS), (&self.errors, req::TEMPLATES), (&self.callees, req::CALLEES),
            (&self.exports, req::EXPORTS), (&self.relied, req::RELIED), (&self.patterns, req::PATTERNS),
        ] {
            if section.count != 0 { mask |= flag; }
        }
        if sets.len() > 1 { mask |= req::SETS; }
        if self.statics != 0 { mask |= req::STATICS; }
        if self.sites != 0 { mask |= req::SITES; }
        if !self.unnamed.is_empty() { mask |= req::UNNAMED; }
        mask
    }

    /// `sets` holds the rules of the module first, then those that functions and operations
    /// follow instead.
    pub(super) fn encode(self, sets: &[abi::Rules]) -> Vec<u8> {
        let (module, others) = sets.split_first().map_or((abi::Rules::default(), &[][..]), |(first, rest)| (*first, rest));
        let mut out = Vec::new();
        out.extend_from_slice(&abi::MAGIC.to_le_bytes());
        out.extend_from_slice(&abi::IMAGE_VERSION.to_le_bytes());
        out.extend_from_slice(&module.0.to_le_bytes());
        out.extend_from_slice(&(self.pool.index.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.pool.bytes);
        out.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());
        for f in &self.functions {
            let flags = if f.source.is_some() { f.flags | abi::HAS_SOURCE } else { f.flags };
            for w in [f.name, flags] { out.extend_from_slice(&w.to_le_bytes()); }
            let counts = [f.registers, f.params, f.required, f.upvalues, f.names.len() as u16, f.only_positional, f.only_named, f.defaults.len() as u16];
            for n in counts { out.extend_from_slice(&n.to_le_bytes()); }
            for w in f.names.iter().chain(&f.defaults) { out.extend_from_slice(&w.to_le_bytes()); }
            if let Some(source) = f.source {
                for w in source { out.extend_from_slice(&w.to_le_bytes()); }
            }
        }
        for section in [&self.globals, &self.methods, &self.hooks, &self.kinds, &self.errors, &self.callees, &self.exports] {
            section.write(&mut out);
        }
        out.extend_from_slice(&(others.len() as u32).to_le_bytes());
        for set in others { out.extend_from_slice(&set.0.to_le_bytes()); }
        out.extend_from_slice(&self.statics.to_le_bytes());
        self.relied.write(&mut out);
        out.extend_from_slice(&self.sites.to_le_bytes());
        self.patterns.write(&mut out);
        out.extend_from_slice(&(self.unnamed.len() as u32).to_le_bytes());
        let mut names = Vec::new();
        for (kind, name, word) in &self.unnamed {
            out.extend_from_slice(&[*kind, name.len() as u8]);
            out.extend_from_slice(&(names.len() as u16).to_le_bytes());
            out.extend_from_slice(&word.to_le_bytes());
            names.extend_from_slice(name.as_bytes());
        }
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&names);
        out
    }
}

#[cfg(test)]
mod inline_tests {
    use super::*;
    use crate::aot_abi::{BYTES, UTF16, CODE_POINTS};
    use abi::{NumberFormat, Rules};

    #[cfg(feature = "aot-runtime-manifest")]
    #[test]
    fn image_mask_tracks_encoded_records_and_dependencies() {
        use abi::image_requirements as req;
        let mut image = Image {
            pool: Pool::default(), functions: Vec::new(), globals: Section::default(), methods: Section::default(),
            hooks: Section::default(), kinds: Section::default(), errors: Section::default(), callees: Section::default(),
            exports: Section::default(), statics: 0, relied: Section::default(), sites: 0, patterns: Section::default(),
            unnamed: Vec::new(),
        };
        let name = image.pool.text("π");
        image.functions.push(FunctionRecord {
            name, source: None, flags: 0, registers: 3, params: 0, required: 0, upvalues: 0,
            names: vec![], only_positional: 0, only_named: 0, defaults: vec![],
        });
        assert_eq!(image.requirements(&[Rules::default()]), 0);
        image.errors.add(None, &[abi::TYPE, name]);
        assert_eq!(image.requirements(&[]), req::TEMPLATES);
        image.functions[0].flags = abi::VARARG;
        image.functions[0].source = Some([name, 0, 2]);
        image.pool.add(&Const::List(vec![Const::Int(1), Const::text("\u{10f000}")]));
        let expected = req::TEMPLATES | req::ARGUMENTS | req::SOURCE | req::COMPOSITES | req::SCALARS | req::ESCAPES;
        assert_eq!(image.requirements(&[]), expected);
        image.functions[0].flags = 0;
        image.functions[0].params = 1;
        image.sites = 2;
        assert_eq!(image.requirements(&[Rules::default(); 2]), expected | req::SITES | req::SETS);
    }

    #[test]
    fn spelled_literals_and_plain_source_can_have_the_same_bytes() {
        let s = "\u{10f83d}";
        let mut pool = Pool::new(Rules::SPELLED_LITERALS);
        assert_ne!(pool.add(&Const::text(s)), pool.text(s));
        assert_eq!(pool.add(&Const::text("π")), pool.text("π"));
        let mut plain = Pool::default();
        assert_eq!(plain.add(&Const::text(s)), plain.text(s));
    }

    #[test]
    fn inline_names_keep_image_mode_length_payload_and_hint() {
        for mode in [BYTES, UTF16, CODE_POINTS] {
            let sets = [Rules::new(0, mode, NumberFormat::Shortest), Rules::default()];
            for s in ["", "a", "a\0b", "1234567"] {
                let w = inline_text(&sets, &Const::text(s), 37).unwrap();
                assert_eq!((w.tag, w.aux >> abi::TEXT_NAME_SHIFT, w.aux & abi::TEXT_MODE), (abi::SHORT, 38, mode));
                assert_eq!(&w.bits.to_le_bytes()[..s.len()], s.as_bytes());
                assert_eq!(w.bits >> 56, u64::from(mode) << 4 | s.len() as u64);
            }
            assert!(inline_text(&sets, &Const::text("12345678"), 0).is_none());
            assert!(inline_text(&sets, &Const::text("é"), 0).is_none());
            assert!(inline_text(&sets, &Const::Symbol(b"key".to_vec()), 0).is_none());
            assert_eq!(inline_text(&sets, &Const::text("test"), u32::MAX).unwrap().aux, mode);
        }
    }
}
