//! Producer side only. Never needed in the image loader.
use super::*;
use lumen_common::image::{wire::Writer, Header};

/// Bodies must be in strictly increasing function-ID order. The body
/// version is assigned by the producer and is independent of the bytes.
#[derive(Clone, Copy)]
pub struct Body<'a> {
    pub function: u32,
    pub version: u32,
    pub signature: Signature,
    pub code: &'a [u32],
}

#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub identity: Identity,
    pub generation: u32,
    pub dependencies: &'a [Dependency],
    pub bodies: &'a [Body<'a>],
    pub constants: &'a [f64],
}

/// Produce a canonical section table and require the target verifier to
/// accept every instruction, including uncalled functions, before returning.
pub fn encode(source: Source<'_>) -> Result<Vec<u8>> {
    let bytes = serialize(source)?;
    let policy = Policy {
        identity: source.identity,
        dependencies: source.dependencies,
        services: SUPPORTED,
        entries: source.bodies.len(),
        staging: usize::MAX,
        limits: Limits {
            registers: 256,
            constants: source.constants.len(),
            words: u32::MAX as usize,
        },
    };
    Module::load(&bytes, policy)?;
    Ok(bytes)
}

fn section(kind: u32, writer: &Writer) -> Section<'_> {
    Section {
        kind,
        flags: 0,
        data: &writer.bytes,
    }
}

pub(super) fn serialize(source: Source<'_>) -> Result<Vec<u8>> {
    let mut entries = Writer::new();
    let mut words = Writer::new();
    let mut numbers = Writer::new();
    let mut first = 0u32;
    let mut registers = 0;
    let mut services = 0;
    for body in source.bodies {
        let n = u32::try_from(body.code.len()).map_err(|_| Error::Budget)?;
        entries.u32_le(body.function);
        entries.u32_le(body.version);
        entries.u32_le(body.signature.arguments);
        entries.u32_le(body.signature.captures);
        entries.u32_le(body.signature.frame);
        entries.u32_le(body.signature.kind as u32);
        services |= body.signature.kind.services();
        entries.u32_le(first);
        entries.u32_le(n);
        first = first.checked_add(n).ok_or(Error::Budget)?;
        registers = registers.max(body.signature.frame);
        for &word in body.code {
            words.u32_le(word);
        }
    }
    for &number in source.constants {
        numbers.f64(number);
    }
    let sections = [
        section(ENTRIES, &entries),
        section(WORDS, &words),
        section(NUMBERS, &numbers),
    ];
    let mut meta = Writer::new();
    let identity = source.identity;
    meta.u32_le(ABI);
    meta.u64_le(identity.module);
    meta.u32_le(identity.adapter);
    meta.u32_le(identity.adapter_version);
    meta.u64_le(identity.layout);
    meta.u32_le(identity.fields);
    meta.u32_le(source.generation);
    meta.u32_le(services);
    meta.u32_le(1); // No calls or recursion.
    meta.u32_le(registers);
    let at = meta.bytes.len();
    meta.u64_le(0);
    meta.u32_le(u32::try_from(source.dependencies.len()).map_err(|_| Error::Budget)?);
    for dependency in source.dependencies {
        meta.u64_le(dependency.module);
        meta.u64_le(dependency.interface);
    }
    let input = sections
        .iter()
        .try_fold(TABLE_BYTES + 8, |n, s| n.checked_add(s.data.len()))
        .and_then(|n| n.checked_add(meta.bytes.len()))
        .ok_or(Error::Budget)?;
    let decoded = storage(
        source.dependencies.len(),
        source.bodies.len(),
        first as usize,
        source.constants.len(),
    )?;
    let staging = Cost {
        input,
        decoded,
        registers: registers as usize,
    }
    .staging()?;
    meta.bytes[at..at + 8].copy_from_slice(&(staging as u64).to_le_bytes());
    meta.u64_le(digest(&meta.bytes, &sections));
    let header = Header {
        codec_version: CODEC,
        layout_fp: SHAPE,
        lumen_version: image::version_bytes(VERSION),
    };
    Ok(image::encode(
        header,
        &[
            section(MANIFEST, &meta),
            sections[0],
            sections[1],
            sections[2],
        ],
    )?)
}
