//! Owned, parser-free modules for the numeric interpreter. Format 6 is
//! shared with the hosted VM. This codec has no AST, handlers, external
//! pointers, decompressor or implicit language dispatch.
//!
//! The host supplies its expected identity, state layout, dependencies
//! and resource limits. A function key is stable across edits to its body.
//! All version and integrity fields detect mistakes in trusted inputs, not
//! the identity of the producer.

#[cfg(feature = "portable-package-builder")]
mod encode;
#[cfg(feature = "portable-package-builder")]
pub use encode::{encode, Body, Source};

#[cfg(feature = "portable-generator")]
mod generator;
#[cfg(feature = "portable-generator")]
pub use generator::Generator;
#[cfg(feature = "portable-reload")]
pub mod reload;

use alloc::vec::Vec;
use core::mem::size_of;

use super::{Limits, Program};
use lumen_common::fasthash::{fnv1a64, FNV1A64_OFFSET};
use lumen_common::image::{self, wire::Reader, Section};

const CODEC: u32 = 0x4c50_4b01;
const ABI: u32 = 1;
const SHAPE: u64 = crate::bytecode::fingerprint::layout(ABI, 8, 0, CODEC as u64);
const MANIFEST: u32 = 30;
const ENTRIES: u32 = 31;
const WORDS: u32 = 32;
const NUMBERS: u32 = 33;
const SECTIONS: usize = 4;
const TABLE_BYTES: usize = image::HEADER_LEN + SECTIONS * image::SECTION_ENTRY_LEN;
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The numeric service means IEEE binary64 operands and one binary64 result.
/// Frontends must prove that the selected code has these semantics.
pub const NUMERIC: u32 = 1;
#[cfg(feature = "portable-generator")]
pub const GENERATOR: u32 = 2;
#[cfg(feature = "portable-generator")]
pub const SUPPORTED: u32 = NUMERIC | GENERATOR;
#[cfg(not(feature = "portable-generator"))]
pub const SUPPORTED: u32 = NUMERIC;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Format(&'static str),
    Incompatible,
    Capability(u32),
    Dependency,
    Integrity,
    Budget,
    Allocation,
    Entry,
    Arguments,
    Bytecode(super::Error),
    #[cfg(feature = "portable-reload")]
    Busy,
    #[cfg(feature = "portable-reload")]
    Stale,
}

impl From<&'static str> for Error {
    fn from(reason: &'static str) -> Self {
        Self::Format(reason)
    }
}

impl From<super::Error> for Error {
    fn from(err: super::Error) -> Self {
        Self::Bytecode(err)
    }
}

type Result<T> = core::result::Result<T, Error>;

/// The adapter owns the stable layout identity, including field order.
/// This codec supports only host-owned state composed of binary64 fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Identity {
    pub module: u64,
    pub adapter: u32,
    pub adapter_version: u32,
    pub layout: u64,
    pub fields: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct Dependency {
    pub module: u64,
    pub interface: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    pub module: u64,
    pub function: u32,
}

/// The entry kind is part of the call contract, including across reloads.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Function = 0,
    #[cfg(feature = "portable-generator")]
    Generator = 1,
}

impl Kind {
    fn decode(tag: u32) -> Result<Self> {
        match tag {
            0 => Ok(Self::Function),
            #[cfg(feature = "portable-generator")]
            1 => Ok(Self::Generator),
            _ => Err(Error::Entry),
        }
    }

    fn services(self) -> u32 {
        match self {
            Self::Function => NUMERIC,
            #[cfg(feature = "portable-generator")]
            Self::Generator => NUMERIC | GENERATOR,
        }
    }
}

/// Arguments are followed by captures, then a snapshot of the state.
/// Captures and state have no pointers and cannot alias the live frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct Signature {
    pub arguments: u32,
    pub captures: u32,
    pub frame: u32,
    pub kind: Kind,
}

#[derive(Clone, Copy)]
pub struct Policy<'a> {
    pub identity: Identity,
    /// Exact, sorted dependency identities, resolved by the host.
    pub dependencies: &'a [Dependency],
    pub services: u32,
    pub entries: usize,
    /// Maximum simultaneous input and decoded heap bytes.
    pub staging: usize,
    /// Limits are per module except for registers, which are per entry.
    pub limits: Limits,
}

/// One descriptor is 32 bytes on both host and target.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Entry {
    function: u32,
    version: u32,
    signature: Signature,
    first: u32,
    words: u32,
}

const _: () = assert!(size_of::<Entry>() == 32 && size_of::<Dependency>() == 16);

impl Entry {
    fn parameters(self, fields: u32) -> Result<usize> {
        self.signature
            .arguments
            .checked_add(self.signature.captures)
            .and_then(|n| n.checked_add(fields))
            .filter(|&n| n <= self.signature.frame)
            .map(|n| n as usize)
            .ok_or(Error::Entry)
    }

    fn code(self, words: &[u32]) -> Result<&[u32]> {
        let start = self.first as usize;
        let end = start.checked_add(self.words as usize).ok_or(Error::Entry)?;
        words.get(start..end).ok_or(Error::Entry)
    }
}

/// All dynamic storage for a verified module. Arrays never grow after load.
/// No borrowed slices of the input are retained.
pub struct Module {
    identity: Identity,
    generation: u32,
    services: u32,
    dependencies: Vec<Dependency>,
    entries: Vec<Entry>,
    words: Vec<u32>,
    numbers: Vec<f64>,
}

/// Resource requirements for decoding one module. The caller budgets
/// its fixed stack, embedding metadata and its own allocator separately.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cost {
    pub input: usize,
    pub decoded: usize,
    pub registers: usize,
}

impl Cost {
    pub fn staging(self) -> Result<usize> {
        self.input.checked_add(self.decoded).ok_or(Error::Budget)
    }
}

fn storage(dependencies: usize, entries: usize, words: usize, numbers: usize) -> Result<usize> {
    let mut total = 0usize;
    for (count, size) in [
        (dependencies, size_of::<Dependency>()),
        (entries, size_of::<Entry>()),
        (words, size_of::<u32>()),
        (numbers, size_of::<f64>()),
    ] {
        let bytes = count.checked_mul(size).ok_or(Error::Budget)?;
        total = total.checked_add(bytes).ok_or(Error::Budget)?;
    }
    Ok(total)
}

fn reserved<T>(count: usize) -> Result<Vec<T>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation)?;
    // The overlap budget assumes exact capacities for all decoded
    // arrays, captured values, frames and retirement descriptors.
    if result.capacity() != count {
        return Err(Error::Budget);
    }
    Ok(result)
}

fn digest(header: &[u8], sections: &[Section<'_>]) -> u64 {
    let mut hash = fnv1a64(FNV1A64_OFFSET, header);
    for section in sections {
        hash = fnv1a64(hash, &section.kind.to_le_bytes());
        hash = fnv1a64(hash, &(section.data.len() as u64).to_le_bytes());
        hash = fnv1a64(hash, section.data);
    }
    hash
}

struct Input<'a> {
    generation: u32,
    services: u32,
    dependencies: Reader<'a>,
    sections: [Section<'a>; 3],
    cost: Cost,
}

impl<'a> Input<'a> {
    /// Check the entire envelope and all declared sizes without allocating.
    fn parse(bytes: &'a [u8], policy: Policy<'_>) -> Result<Self> {
        if bytes.len() > policy.staging {
            return Err(Error::Budget);
        }
        let (header, sections) = image::fixed::<SECTIONS>(bytes)?;
        if header.codec_version != CODEC
            || header.layout_fp != SHAPE
            || header.lumen_version != image::version_bytes(VERSION)
        {
            return Err(Error::Incompatible);
        }
        let mut next = TABLE_BYTES;
        for (section, kind) in sections.iter().zip([MANIFEST, ENTRIES, WORDS, NUMBERS]) {
            if section.flags != 0
                || section.kind != kind
                || section.data.as_ptr() != bytes[next..].as_ptr()
            {
                return Err(Error::Format("expected dense, uncompressed sections"));
            }
            next += section.data.len();
        }
        if next != bytes.len() {
            return Err(Error::Format("unowned trailing bytes"));
        }
        let [metadata, entries, words, numbers] = sections;
        let sections = [entries, words, numbers];
        let split = metadata.data.len().checked_sub(8).ok_or(Error::Integrity)?;
        let (prefix, suffix) = metadata.data.split_at(split);
        let mut r = Reader::new(prefix);
        if r.u32_le()? != ABI {
            return Err(Error::Incompatible);
        }
        let identity = Identity {
            module: r.u64_le()?,
            adapter: r.u32_le()?,
            adapter_version: r.u32_le()?,
            layout: r.u64_le()?,
            fields: r.u32_le()?,
        };
        let generation = r.u32_le()?;
        if identity != policy.identity
            || identity.module == 0
            || generation == 0
            || identity.adapter == 0
            || identity.adapter_version == 0
            || (identity.layout == 0) != (identity.fields == 0)
        {
            return Err(Error::Incompatible);
        }
        let services = r.u32_le()?;
        let missing = services & !(policy.services & SUPPORTED);
        if missing != 0 {
            return Err(Error::Capability(missing));
        }
        if services & NUMERIC == 0 || r.u32_le()? != 1 {
            return Err(Error::Format("expected one numeric frame"));
        }
        let registers = r.u32_le()? as usize;
        let declared = r.u64_le()?;
        let deps = r.u32_le()? as usize;
        if deps != policy.dependencies.len() {
            return Err(Error::Dependency);
        }
        let dependencies = r;
        let mut previous = 0;
        for expected in policy.dependencies {
            let item = Dependency {
                module: r.u64_le()?,
                interface: r.u64_le()?,
            };
            if item.module <= previous
                || item.module == identity.module
                || item.interface == 0
                || item != *expected
            {
                return Err(Error::Dependency);
            }
            previous = item.module;
        }
        if !r.is_empty()
            || entries.data.len() % 32 != 0
            || words.data.len() % 4 != 0
            || numbers.data.len() % 8 != 0
            || entries.data.is_empty()
        {
            return Err(Error::Format("invalid payload sizes"));
        }
        let n = entries.data.len() / 32;
        let w = words.data.len() / 4;
        let k = numbers.data.len() / 8;
        let cost = Cost {
            input: bytes.len(),
            decoded: storage(deps, n, w, k)?,
            registers,
        };
        if registers > policy.limits.registers
            || n > policy.entries
            || w > policy.limits.words
            || k > policy.limits.constants
            || cost.staging()? > policy.staging
            || cost.staging()? as u64 != declared
        {
            return Err(Error::Budget);
        }
        if Reader::new(suffix).u64_le()? != digest(prefix, &sections) {
            return Err(Error::Integrity);
        }
        Ok(Self {
            generation,
            services,
            dependencies,
            sections,
            cost,
        })
    }
}

impl Module {
    /// Check envelope, profile and cost only. Use load for full verification.
    pub fn cost(bytes: &[u8], policy: Policy<'_>) -> Result<Cost> {
        Ok(Input::parse(bytes, policy)?.cost)
    }

    /// Fail before publishing a handle if any entry, including an unused one,
    /// is invalid. No application instruction is executed while loading.
    pub fn load(bytes: &[u8], policy: Policy<'_>) -> Result<Self> {
        let input = Input::parse(bytes, policy)?;
        Self::decode(input, policy)
    }

    fn decode(mut input: Input<'_>, policy: Policy<'_>) -> Result<Self> {
        let [directory, code, constants] = input.sections;
        let mut module = Module {
            identity: policy.identity,
            generation: input.generation,
            services: input.services,
            dependencies: reserved(policy.dependencies.len())?,
            entries: reserved(directory.data.len() / 32)?,
            words: reserved(code.data.len() / 4)?,
            numbers: reserved(constants.data.len() / 8)?,
        };
        debug_assert_eq!(module.reserved_bytes(), input.cost.decoded);
        while !input.dependencies.is_empty() {
            module.dependencies.push(Dependency {
                module: input.dependencies.u64_le()?,
                interface: input.dependencies.u64_le()?,
            });
        }
        let mut words = Reader::new(code.data);
        while !words.is_empty() {
            module.words.push(words.u32_le()?);
        }
        let mut numbers = Reader::new(constants.data);
        while !numbers.is_empty() {
            module.numbers.push(numbers.f64()?);
        }
        let mut r = Reader::new(directory.data);
        let mut previous = 0;
        let mut next = 0;
        let mut registers = 0;
        let mut services = 0;
        while !r.is_empty() {
            let entry = Entry {
                function: r.u32_le()?,
                version: r.u32_le()?,
                signature: Signature {
                    arguments: r.u32_le()?,
                    captures: r.u32_le()?,
                    frame: r.u32_le()?,
                    kind: Kind::decode(r.u32_le()?)?,
                },
                first: r.u32_le()?,
                words: r.u32_le()?,
            };
            if entry.function <= previous || entry.version == 0 || entry.first != next {
                return Err(Error::Entry);
            }
            previous = entry.function;
            next = next.checked_add(entry.words).ok_or(Error::Entry)?;
            let frame = entry.signature.frame as usize;
            registers = registers.max(frame);
            services |= entry.signature.kind.services();
            Program::checked(
                entry.code(&module.words)?,
                &module.numbers,
                entry.parameters(module.identity.fields)?,
                frame,
                policy.limits,
                entry.signature.kind != Kind::Function,
            )?;
            module.entries.push(entry);
        }
        if services != input.services
            || registers != input.cost.registers
            || next as usize != module.words.len()
        {
            return Err(Error::Entry);
        }
        Ok(module)
    }

    pub fn identity(&self) -> Identity {
        self.identity
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn services(&self) -> u32 {
        self.services
    }

    /// Live heap bytes in this module, excluding the fixed Module descriptor.
    pub fn reserved_bytes(&self) -> usize {
        storage(
            self.dependencies.capacity(),
            self.entries.capacity(),
            self.words.capacity(),
            self.numbers.capacity(),
        )
        .unwrap_or(usize::MAX)
    }

    fn resolve(&self, key: Key) -> Result<Entry> {
        if self.identity.module != key.module {
            return Err(Error::Entry);
        }
        let i = self
            .entries
            .binary_search_by_key(&key.function, |e| e.function)
            .map_err(|_| Error::Entry)?;
        Ok(self.entries[i])
    }

    pub fn describe(&self, key: Key) -> Result<(u32, Signature)> {
        let entry = self.resolve(key)?;
        Ok((entry.version, entry.signature))
    }

    fn program(&self, entry: Entry) -> Result<Program<'_>> {
        Ok(Program {
            code: entry.code(&self.words)?,
            constants: &self.numbers,
            params: entry.parameters(self.identity.fields)?,
            frame: entry.signature.frame as usize,
        })
    }

    fn bind(&self, entry: Entry, inputs: Inputs<'_>, frame: &mut [f64]) -> Result<()> {
        if inputs.arguments.len() != entry.signature.arguments as usize
            || inputs.captures.len() != entry.signature.captures as usize
            || inputs.state.len() != self.identity.fields as usize
            || frame.len() < entry.signature.frame as usize
        {
            return Err(Error::Arguments);
        }
        let mut tail = frame;
        for values in [inputs.arguments, inputs.captures, inputs.state] {
            let (params, rest) = tail.split_at_mut(values.len());
            params.copy_from_slice(values);
            tail = rest;
        }
        Ok(())
    }

    /// Native code can dispatch a verified numeric entry without a JIT,
    /// allocating a thread, or looking up a name at runtime.
    pub fn call(&self, key: Key, inputs: Inputs<'_>, frame: &mut [f64]) -> Result<f64> {
        let entry = self.resolve(key)?;
        if entry.signature.kind != Kind::Function {
            return Err(Error::Entry);
        }
        self.bind(entry, inputs, frame)?;
        Ok(self.program(entry)?.run(frame)?)
    }
}

#[derive(Default, Clone, Copy)]
pub struct Inputs<'a> {
    pub arguments: &'a [f64],
    pub captures: &'a [f64],
    pub state: &'a [f64],
}

#[cfg(all(test, feature = "portable-package-builder"))]
mod tests;
