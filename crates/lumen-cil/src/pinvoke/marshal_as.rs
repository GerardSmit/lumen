//! `MarshalAs` descriptors (the `FieldMarshal` blobs of ECMA-335 II.23.4).

/// `System.Runtime.InteropServices.UnmanagedType` values.
pub(crate) mod ut {
    pub const I1: u8 = 3;
    pub const U1: u8 = 4;
    pub const I2: u8 = 5;
    pub const U2: u8 = 6;
    pub const LPSTR: u8 = 20;
    pub const LPWSTR: u8 = 21;
    pub const LPTSTR: u8 = 22;
    pub const BYVALTSTR: u8 = 23;
    pub const BYVALARRAY: u8 = 30;
    pub const VARIANTBOOL: u8 = 37;
    pub const LPUTF8STR: u8 = 48;
}

/// The parts of a descriptor the marshallers use: the native type and `SizeConst`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MarshalAs {
    pub native: u8,
    pub size_const: Option<u32>,
}

/// An ECMA-335 compressed unsigned integer.
fn compressed(b: &[u8]) -> Option<u32> {
    let b0 = *b.first()? as u32;
    if b0 & 0x80 == 0 {
        Some(b0)
    } else if b0 & 0xc0 == 0x80 {
        Some(((b0 & 0x3f) << 8) | *b.get(1)? as u32)
    } else if b0 & 0xe0 == 0xc0 {
        Some(((b0 & 0x1f) << 24) | ((*b.get(1)? as u32) << 16) | ((*b.get(2)? as u32) << 8) | *b.get(3)? as u32)
    } else {
        None
    }
}

impl MarshalAs {
    pub(crate) fn parse(blob: &[u8]) -> Option<MarshalAs> {
        let (&native, rest) = blob.split_first()?;
        let size_const = match native {
            ut::BYVALTSTR | ut::BYVALARRAY => compressed(rest),
            _ => None,
        };
        Some(MarshalAs { native, size_const })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors() {
        assert_eq!(MarshalAs::parse(&[ut::U1]), Some(MarshalAs { native: ut::U1, size_const: None }));
        assert_eq!(MarshalAs::parse(&[ut::BYVALTSTR, 0x20]).and_then(|m| m.size_const), Some(32));
        assert_eq!(MarshalAs::parse(&[ut::BYVALARRAY, 0x81, 0x00, ut::U1]).and_then(|m| m.size_const), Some(256));
        assert_eq!(MarshalAs::parse(&[]), None);
    }
}
