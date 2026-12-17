//! Native strings: NUL-terminated UTF-16 or UTF-8 (the ANSI encoding .NET uses on Unix, and this
//! runtime everywhere).

use crate::corelib::mem;
use crate::objects::chars_of;
use crate::runtime::Runtime;
use crate::value::Value;

type R<T> = Result<T, Value>;

/// A native text encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Enc {
    Utf8,
    Utf16,
}

impl Enc {
    /// Bytes per code unit.
    pub(crate) fn unit(self) -> u32 {
        match self {
            Enc::Utf8 => 1,
            Enc::Utf16 => 2,
        }
    }
}

/// The UTF-16 code units of a managed string (`None` for null).
pub(crate) fn chars(v: &Value) -> Option<Vec<u16>> {
    match v {
        Value::Str(s) => Some(s.as_str().encode_utf16().collect()),
        v => chars_of(v).map(<[u16]>::to_vec),
    }
}

/// A `char` as one ANSI byte (`?` when it has none).
pub(crate) fn ansi_byte(c: u16) -> u8 {
    if c < 0x80 {
        c as u8
    } else {
        b'?'
    }
}

/// `units` in `enc`, NUL-terminated.
pub(crate) fn encode(units: &[u16], enc: Enc) -> Vec<u8> {
    match enc {
        Enc::Utf8 => {
            let mut b = String::from_utf16_lossy(units).into_bytes();
            b.push(0);
            b
        }
        Enc::Utf16 => units.iter().chain(std::iter::once(&0)).flat_map(|u| u.to_le_bytes()).collect(),
    }
}

/// Copy a NUL-terminated string into task memory owned by the call or
/// pending structure conversion.
pub(crate) fn alloc_c_string(
    rt: &mut Runtime,
    owner: &mut mem::TaskBlocks,
    units: &[u16],
    enc: Enc,
) -> R<usize> {
    owner.copy_bytes(&encode(units, enc)).ok_or_else(|| rt.exc(crate::runtime::RtExc::OutOfMemory))
}

/// Transfer a possibly null string to a native return value or an
/// in/out slot. The receiving side owns the resulting task block.
#[cfg(feature = "interop")]
pub(crate) fn task_string(rt: &mut Runtime, v: &Value, enc: Enc) -> R<usize> {
    let Some(units) = chars(v) else { return Ok(0) };
    let mut owner = mem::TaskBlocks::default();
    let p = alloc_c_string(rt, &mut owner, &units, enc)?;
    owner.transfer();
    Ok(p)
}

/// The code units of the NUL-terminated native string at `p`.
///
/// # Safety
/// `p` is a readable NUL-terminated string in `enc`.
pub(crate) unsafe fn read_c_string(p: usize, enc: Enc) -> Vec<u16> {
    match enc {
        Enc::Utf8 => {
            let mut n = 0;
            while mem::read::<u8>(p + n) != 0 {
                n += 1;
            }
            String::from_utf8_lossy(mem::bytes(p, n)).encode_utf16().collect()
        }
        Enc::Utf16 => {
            let mut out = Vec::new();
            loop {
                let u = mem::read::<u16>(p + out.len() * 2);
                if u == 0 {
                    return out;
                }
                out.push(u);
            }
        }
    }
}

/// A managed string from the native string at `p`; null for a null pointer.
pub(crate) fn from_c_string(rt: &mut Runtime, p: usize, enc: Enc) -> R<Value> {
    if p == 0 {
        return Ok(Value::Null);
    }
    // SAFETY: native code hands out NUL-terminated strings in the declared encoding.
    let units = unsafe { read_c_string(p, enc) };
    rt.new_string_u16(&units)
}

/// Write `units` into a `chars`-unit inline buffer at `dst`, truncated so the NUL fits.
///
/// # Safety
/// `dst` has `chars * enc.unit()` writable bytes.
pub(crate) unsafe fn write_inline(dst: usize, units: &[u16], chars: usize, enc: Enc) {
    if chars == 0 {
        return;
    }
    let bytes = encode(units, enc);
    let cap = chars * enc.unit() as usize;
    let unit = enc.unit() as usize;
    let len = (bytes.len() - unit).min(cap - unit);
    mem::fill(dst, 0, cap);
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, len);
}

/// The code units of a `chars`-unit inline buffer at `src`, up to the first NUL.
///
/// # Safety
/// `src` has `chars * enc.unit()` readable bytes.
pub(crate) unsafe fn read_inline(src: usize, chars: usize, enc: Enc) -> Vec<u16> {
    match enc {
        Enc::Utf8 => {
            let b = mem::bytes(src, chars);
            let end = b.iter().position(|&x| x == 0).unwrap_or(chars);
            String::from_utf8_lossy(&b[..end]).encode_utf16().collect()
        }
        Enc::Utf16 => (0..chars).map(|i| mem::read::<u16>(src + i * 2)).take_while(|&u| u != 0).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let units: Vec<u16> = "h\u{e9}llo".encode_utf16().collect();
        for enc in [Enc::Utf8, Enc::Utf16] {
            let mut owner = mem::TaskBlocks::default();
            let mut rt = Runtime::new(crate::metadata::Universe::new());
            let p = alloc_c_string(&mut rt, &mut owner, &units, enc).unwrap();
            assert_eq!(unsafe { read_c_string(p, enc) }, units);
            let mut buf = [0u8; 8];
            unsafe { write_inline(buf.as_mut_ptr() as usize, &units, 8 / enc.unit() as usize, enc) };
            let back = unsafe { read_inline(buf.as_ptr() as usize, 8 / enc.unit() as usize, enc) };
            let fits = (8 / enc.unit() as usize) - 1;
            assert!(back.len() <= fits && units.starts_with(&back[..back.len().min(1)]));
        }
        assert_eq!(ansi_byte('A' as u16), b'A');
        assert_eq!(ansi_byte(0x20ac), b'?');
    }
}
