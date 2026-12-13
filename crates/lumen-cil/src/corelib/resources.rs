//! The string resources embedded in a framework assembly (`System.Private.CoreLib.Strings.resources`),
//! so `System.SR` can hand out CoreCLR's real message texts without `ResourceManager`.
//!
//! Only the `.resources` v2 container is read, and only entries of the `string` type.

use std::collections::HashMap;
use std::sync::OnceLock;

use cildec::TableId;

use crate::metadata::Assembly;

const MAGIC: u32 = 0xBEEF_CACE;
const STRING_TYPE_CODE: u32 = 1;

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn u32(&mut self) -> Option<u32> {
        let v = u32::from_le_bytes(self.b.get(self.at..self.at + 4)?.try_into().ok()?);
        self.at += 4;
        Some(v)
    }

    fn varint(&mut self) -> Option<u32> {
        let mut v = 0u32;
        for shift in (0..35).step_by(7) {
            let byte = *self.b.get(self.at)?;
            self.at += 1;
            v |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
}

/// Every string entry of a `.resources` blob.
pub fn parse_strings(blob: &[u8]) -> Option<HashMap<String, String>> {
    let mut r = Reader { b: blob, at: 0 };
    if r.u32()? != MAGIC {
        return None;
    }
    r.u32()?;
    let header = r.u32()? as usize;
    r.take(header)?;
    if r.u32()? != 2 {
        return None;
    }
    let count = r.u32()? as usize;
    let types = r.u32()? as usize;
    for _ in 0..types {
        let n = r.varint()? as usize;
        r.take(n)?;
    }
    r.at = (r.at + 7) & !7;
    r.take(count.checked_mul(8)?)?;
    let positions_at = r.at - count * 4;
    let data_start = r.u32()? as usize;
    let names_start = r.at;

    let mut out = HashMap::with_capacity(count);
    for i in 0..count {
        let p = u32::from_le_bytes(blob.get(positions_at + i * 4..positions_at + i * 4 + 4)?.try_into().ok()?) as usize;
        let mut e = Reader { b: blob, at: names_start + p };
        let n = e.varint()? as usize;
        let units: Vec<u16> = e.take(n)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let off = e.u32()? as usize;
        let mut d = Reader { b: blob, at: data_start + off };
        if d.varint()? != STRING_TYPE_CODE {
            continue;
        }
        let len = d.varint()? as usize;
        out.insert(String::from_utf16_lossy(&units), String::from_utf8_lossy(d.take(len)?).into_owned());
    }
    Some(out)
}

/// The string resources of the embedded `.resources` blob called `name` in `asm`.
pub fn embedded_strings(asm: &Assembly, name: &str) -> Option<HashMap<String, String>> {
    let image = asm.image();
    let md = asm.metadata();
    let dir = image.cli_header().ok()?.resources;
    let rows = md.tables().logical_row_count(TableId::ManifestResource);
    for rid in 1..=rows {
        let row = md.tables().manifest_resource(rid).ok()?;
        if asm.str(row.name) != name {
            continue;
        }
        let rest = image.rva_slice(dir.rva + row.offset, 4).ok()?;
        let len = u32::from_le_bytes(rest.try_into().ok()?) as usize;
        let blob = image.rva_slice(dir.rva + row.offset + 4, len).ok()?;
        return parse_strings(blob);
    }
    None
}

/// The message texts of `System.Private.CoreLib`, read once.
pub fn corelib_strings(asm: &Assembly) -> &'static HashMap<String, String> {
    static STRINGS: OnceLock<HashMap<String, String>> = OnceLock::new();
    STRINGS.get_or_init(|| embedded_strings(asm, "System.Private.CoreLib.Strings.resources").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_other_blobs() {
        assert!(parse_strings(b"not a resource file").is_none());
        assert!(parse_strings(&[]).is_none());
    }

    #[test]
    fn reads_the_corelib_messages() {
        let Some(dir) = crate::metadata::installed_framework_dir(std::path::Path::new(".")) else { return };
        let Ok(bytes) = std::fs::read(dir.join("System.Private.CoreLib.dll")) else { return };
        let asm = Assembly::load(crate::metadata::AsmId(0), bytes, None).unwrap();
        let strings = embedded_strings(&asm, "System.Private.CoreLib.Strings.resources").unwrap();
        assert_eq!(strings.get("Arg_OverflowException").map(String::as_str), Some("Arithmetic operation resulted in an overflow."));
    }
}
