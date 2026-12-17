//! ECMA-335 II.23.3. Reflection and interop read the same attribute
//! representation. Planning a native call never runs an attribute constructor.

pub(crate) struct Named<'a> {
    pub field: bool,
    pub tag: u8,
    #[cfg(any(feature = "interop", test))]
    pub enum_name: Option<&'a str>,
    pub name: &'a str,
}

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// The prologue is part of every serialized custom attribute.
    pub(crate) fn new(bytes: &'a [u8]) -> Option<Self> {
        let mut r = Self { bytes, pos: 0 };
        (r.u16()? == 1).then_some(r)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.bytes.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pos == self.bytes.len()
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    pub(crate) fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|s| u16::from_le_bytes([s[0], s[1]]))
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
    }

    /// A SerString distinguishes a null value from a malformed blob.
    pub(crate) fn string(&mut self) -> Option<Option<&'a str>> {
        if self.bytes.get(self.pos) == Some(&0xff) {
            self.pos += 1;
            return Some(None);
        }
        let (len, width) = cildec::read_compressed_u32(self.bytes.get(self.pos..)?).ok()?;
        self.pos += width;
        Some(Some(std::str::from_utf8(self.take(len as usize)?).ok()?))
    }

    pub(crate) fn member_kind(&mut self) -> Option<bool> {
        match self.u8()? {
            0x53 => Some(true),
            0x54 => Some(false),
            _ => None,
        }
    }

    pub(crate) fn named(&mut self) -> Option<Named<'a>> {
        let field = self.member_kind()?;
        let tag = self.u8()?;
        // The serialized enum type precedes the member name even in
        // runtimes without the callback marshaller.
        let _enum_name = if tag == 0x55 { Some(self.string()??) } else { None };
        Some(Named {
            field,
            tag,
            #[cfg(any(feature = "interop", test))]
            enum_name: _enum_name,
            name: self.string()??,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Reader;

    #[test]
    fn prologue_null_empty_and_truncated_arguments() {
        assert!(Reader::new(&[2, 0]).is_none());
        let mut r = Reader::new(&[1, 0, 0xff, 0, 0x53, 0x55, 1, b'E', 1, b'M', 0x80]).unwrap();
        assert_eq!(r.string(), Some(None));
        assert_eq!(r.string(), Some(Some("")));
        let named = r.named().unwrap();
        assert_eq!((named.field, named.enum_name, named.name), (true, Some("E"), "M"));
        assert!(r.string().is_none());
        assert!(Reader::new(&[1, 0, 0x53, 0x55, 0xff]).unwrap().named().is_none());
    }
}
