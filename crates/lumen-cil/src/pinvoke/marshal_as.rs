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
    pub const LPARRAY: u8 = 42;
    pub const LPUTF8STR: u8 = 48;
}

/// Native type and the constant and parameter contributions to an array length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MarshalAs {
    pub native: u8,
    pub size_const: Option<u32>,
    pub size_param: Option<u32>,
    pub array_subtype: Option<u32>,
}

impl MarshalAs {
    pub(crate) fn parse(blob: &[u8]) -> Option<MarshalAs> {
        let (&native, rest) = blob.split_first()?;
        let mut size_const = None;
        let mut size_param = None;
        let mut array_subtype = None;
        if matches!(native, ut::BYVALTSTR | ut::BYVALARRAY) {
            size_const = Some(cildec::read_compressed_u32(rest).ok()?.0);
        } else if native == ut::LPARRAY && !rest.is_empty() {
            let mut cursor = rest;
            let mut take = || {
                let (val, width) = cildec::read_compressed_u32(cursor).ok()?;
                cursor = &cursor[width..];
                Some(val)
            };
            // Element type (0x50 if unspecified), index, additive size, flags.
            // The final bit distinguishes explicit SizeParamIndex=0 from the
            // placeholder emitted by the compiler for a constant-only array.
            array_subtype = Some(take()?).filter(|&t| t != 0x50);
            size_param = take();
            size_const = take();
            if take().is_some_and(|flags| flags & 1 == 0) {
                size_param = None;
            }
            if !cursor.is_empty() {
                return None;
            }
        }
        Some(MarshalAs { native, size_const, size_param, array_subtype })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors() {
        assert_eq!(MarshalAs::parse(&[ut::U1]), Some(MarshalAs { native: ut::U1, size_const: None, size_param: None, array_subtype: None }));
        assert_eq!(MarshalAs::parse(&[ut::LPARRAY, 0x50, 1]).unwrap().size_param, Some(1));
        let fixed = MarshalAs::parse(&[ut::LPARRAY, ut::I2, 0, 0x81, 0, 0]).unwrap();
        assert_eq!((fixed.size_param, fixed.size_const), (None, Some(256)));
        let both = MarshalAs::parse(&[ut::LPARRAY, 0x50, 0, 3, 1]).unwrap();
        assert_eq!((both.size_param, both.size_const), (Some(0), Some(3)));
        assert_eq!(MarshalAs::parse(&[ut::LPARRAY, 0x50, 0x80]), None);
        assert_eq!(MarshalAs::parse(&[ut::BYVALTSTR, 0x20]).and_then(|m| m.size_const), Some(32));
        assert_eq!(MarshalAs::parse(&[ut::BYVALARRAY, 0x81, 0x00, ut::U1]).and_then(|m| m.size_const), Some(256));
        assert_eq!(MarshalAs::parse(&[]), None);
    }
}
