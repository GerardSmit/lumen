//! The container of a saved state: what a running program held, to go on with in another process.
//! The language that wrote the body reads it. This module frames it, names who can read it, and
//! tells a damaged file from a whole one.

use super::wire::{Reader, Writer};
use super::{encode as encode_sections, Container, Header, Section};
use crate::crc32::crc32_from;
use crate::native::Data;
use alloc::string::String;
use alloc::vec::Vec;

/// The format-6 codec version of saved states.
pub const CODEC: u32 = 0x4C56_5301;
pub const SEC_MANIFEST: u32 = 30;
pub const SEC_STATE: u32 = 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saved<'a> {
    pub language: &'a str,
    /// What the body depends on: the op set, the value layout and the version of the language's encoding.
    pub fingerprint: u64,
    pub lumen_version: [u8; 16],
    pub body: &'a [u8],
}

impl<'a> Saved<'a> {
    pub fn encode(&self) -> Result<Vec<u8>, &'static str> {
        let mut manifest = Writer::new();
        manifest.str(self.language);
        manifest.u32_le(crc32_from(0, self.body));
        encode_sections(
            Header { codec_version: CODEC, layout_fp: self.fingerprint, lumen_version: self.lumen_version },
            &[
                Section { kind: SEC_MANIFEST, flags: 0, data: &manifest.finish() },
                Section { kind: SEC_STATE, flags: 0, data: self.body },
            ],
        )
    }

    pub fn parse(bytes: &'a [u8]) -> Result<Saved<'a>, &'static str> {
        let Container { header, sections } = Container::parse(bytes)?;
        if header.codec_version != CODEC {
            return Err("not a saved state");
        }
        let [Section { kind: SEC_MANIFEST, flags: 0, data: manifest }, Section { kind: SEC_STATE, flags: 0, data: body }] =
            sections[..]
        else {
            return Err("a saved state without its parts");
        };
        let mut manifest = Reader::new(manifest);
        let language = manifest.str()?;
        if manifest.u32_le()? != crc32_from(0, body) || !manifest.is_empty() {
            return Err("the saved state is damaged");
        }
        Ok(Saved { language, fingerprint: header.layout_fp, lumen_version: header.lumen_version, body })
    }

    /// The body, if `language` with this `fingerprint` and version of Lumen wrote it.
    pub fn read(bytes: &'a [u8], language: &str, fingerprint: u64, lumen_version: [u8; 16]) -> Result<&'a [u8], &'static str> {
        let saved = Saved::parse(bytes)?;
        if saved.language != language {
            return Err("the state of another language");
        }
        if saved.fingerprint != fingerprint || saved.lumen_version != lumen_version {
            return Err("the state was saved by another version of Lumen");
        }
        Ok(saved.body)
    }

    /// For the tests of a language: have `read` read this state `rounds` times with some bytes of the body
    /// changed, or without the end of it. Whatever is in one, `read` has to end, and to take the state as it is
    /// after that.
    #[doc(hidden)]
    pub fn try_other_bytes<T>(&self, rounds: u32, mut read: impl FnMut(&[u8]) -> Result<T, StateError>) {
        let whole = self.encode().expect("a state");
        let mut random = 0x9e37_79b9_u32;
        let (mut taken, mut refused) = (0, 0);
        for i in 0..rounds {
            let mut body = self.body.to_vec();
            for _ in 0..=i % 3 {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (random >> 8) as usize % body.len();
                body[at] = match random >> 6 & 3 {
                    0 => 0xff,
                    1 => 0,
                    2 => body[at].wrapping_add(1),
                    _ => (random >> 3) as u8,
                };
            }
            if i % 16 == 0 {
                body.truncate((random >> 8) as usize % body.len());
            }
            match read(&Saved { body: &body, ..*self }.encode().expect("a state")) {
                Ok(_) => taken += 1,
                Err(_) => refused += 1,
            }
            if let Some(why) = (i % 64 == 0).then(|| read(&whole).err()).flatten() {
                panic!("the state itself is refused after round {i}: {why}");
            }
        }
        let least = rounds / 200;
        assert!(taken > least && refused > least, "{taken} taken, {refused} refused");
    }
}

/// What came between a program and a file with its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateError(pub String);

impl core::fmt::Display for StateError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for StateError {}

impl<T: Into<String>> From<T> for StateError {
    fn from(message: T) -> Self {
        StateError(message.into())
    }
}

/// How deep lists can be in others in [`Data`] of a state.
const MOST_NESTED: usize = 64;

/// Write what the host keeps in a state, which [`read_data`] reads.
pub fn write_data(w: &mut Writer, data: &Data) -> Result<(), &'static str> {
    write_nested(w, data, 0)
}

fn write_nested(w: &mut Writer, data: &Data, depth: usize) -> Result<(), &'static str> {
    if depth > MOST_NESTED {
        return Err("lists nest too deeply");
    }
    match data {
        Data::None => w.u8(0),
        Data::Bool(b) => w.u8(1 + u8::from(*b)),
        Data::Int(n) => {
            w.u8(3);
            w.iv(*n);
        }
        Data::Float(x) => {
            w.u8(4);
            w.f64(*x);
        }
        Data::Str(s) => {
            w.u8(5);
            w.str(s);
        }
        Data::Bytes(b) => {
            w.u8(6);
            w.bytes(b);
        }
        Data::List(items) => {
            w.u8(7);
            w.usize(items.len());
            for item in items {
                write_nested(w, item, depth + 1)?;
            }
        }
    }
    Ok(())
}

pub fn read_data(r: &mut Reader<'_>) -> Result<Data, &'static str> {
    read_nested(r, 0)
}

fn read_nested(r: &mut Reader<'_>, depth: usize) -> Result<Data, &'static str> {
    if depth > MOST_NESTED {
        return Err("lists nest too deeply");
    }
    Ok(match r.u8()? {
        0 => Data::None,
        1 => Data::Bool(false),
        2 => Data::Bool(true),
        3 => Data::Int(r.iv()?),
        4 => Data::Float(r.f64()?),
        5 => Data::Str(r.str()?.into()),
        6 => Data::Bytes(r.bytes()?.into()),
        7 => {
            let n = r.count()?;
            Data::List((0..n).map(|_| read_nested(r, depth + 1)).collect::<Result<_, _>>()?)
        }
        _ => return Err("unknown kind of data"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_of_a_host_comes_back() {
        let inner = Data::List(alloc::vec![Data::Float(-0.5), Data::Bytes(alloc::vec![0, 255]), Data::Bool(false)]);
        let data = Data::List(alloc::vec![Data::None, Data::Bool(true), Data::Int(-7), Data::Str("text".into()), inner]);
        let mut w = Writer::new();
        write_data(&mut w, &data).unwrap();
        let bytes = w.finish();
        assert_eq!(read_data(&mut Reader::new(&bytes)), Ok(data));
        for n in 0..bytes.len() {
            assert!(read_data(&mut Reader::new(&bytes[..n])).is_err());
        }
        let deep = (0..=MOST_NESTED).fold(Data::None, |data, _| Data::List(alloc::vec![data]));
        assert!(write_data(&mut Writer::new(), &deep).is_err());
    }
    use crate::image::version_bytes;

    #[test]
    fn a_state_comes_back_whole_or_not_at_all() {
        let version = version_bytes("1.2");
        let saved = Saved { language: "luau", fingerprint: 7, lumen_version: version, body: b"what it held" };
        let bytes = saved.encode().unwrap();
        assert_eq!(Saved::parse(&bytes), Ok(saved));
        assert_eq!(Saved::read(&bytes, "luau", 7, version), Ok(&b"what it held"[..]));
        assert!(Saved::read(&bytes, "js", 7, version).is_err());
        assert!(Saved::read(&bytes, "luau", 8, version).is_err());
        assert!(Saved::read(&bytes, "luau", 7, version_bytes("1.3")).is_err());
        for n in 0..bytes.len() {
            assert!(Saved::parse(&bytes[..n]).is_err());
        }
        let body = bytes.len() - saved.body.len();
        for at in body..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] ^= 0x10;
            assert_eq!(Saved::parse(&damaged), Err("the saved state is damaged"));
        }
    }
}
