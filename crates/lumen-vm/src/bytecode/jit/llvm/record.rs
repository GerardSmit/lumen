//! Borrowed C arrays of doubles for the leading record arguments.
//! The caller can lend the same array more than once.
//! Languages provide the meaning of field operations while their names and
//! type information are in scope. Addresses always come from the C caller.
use crate::bytecode::{Insn, Op};

/// Names in the C caller's order. No offsets from a hosted VM are retained.
pub struct RecordLayout {
    fields: Vec<String>,
    pub(super) params: usize,
}

impl RecordLayout {
    pub(super) fn new(fields: Vec<String>, params: usize) -> Result<Self, String> {
        if !(1..=usize::from(u8::MAX)).contains(&params) {
            return Err("expected 1 to 255 record parameters".into());
        }
        if fields.is_empty() || fields.len() > (i32::MAX as usize / 8) {
            return Err("invalid standalone record size".into());
        }
        let mut unique = std::collections::BTreeSet::new();
        for field in &fields {
            if field.is_empty()
                || !field.bytes().enumerate().all(|(i, b)| {
                    b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                })
                || !unique.insert(field)
            {
                return Err(format!("invalid or duplicate standalone field {field:?}"));
            }
        }
        Ok(Self { fields, params })
    }

    pub fn index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field == name)
    }

    /// Map ordinary shared-loop GetField and SetField operations by name.
    pub fn keyed<'a>(
        &self,
        i: &Insn,
        name: impl FnOnce(usize) -> Option<&'a str>,
    ) -> Option<RecordOp> {
        match i.op()? {
            Op::GetField => Some(RecordOp::Load {
                dst: i.a(),
                base: i.b(),
                field: self.index(name(i.k())?)?,
            }),
            Op::SetField => Some(RecordOp::Store {
                src: i.a(),
                base: i.b(),
                field: self.index(name(i.k())?)?,
            }),
            _ => None,
        }
    }

    pub(super) fn offset(&self, field: usize) -> Result<i32, String> {
        if field >= self.fields.len() {
            return Err("record field is outside the caller's layout".into());
        }
        Ok((field * 8) as i32)
    }
}

/// Access to a plain record. The compiler checks the base and value register
/// types and bounds the field index against the declared layout.
pub enum RecordOp {
    Load {
        dst: usize,
        base: usize,
        field: usize,
    },
    Store {
        src: usize,
        base: usize,
        field: usize,
    },
    /// A frontend-specific read of a by-reference record parameter.
    Borrow { dst: usize, base: usize },
}

pub(super) struct Binding<'a> {
    pub layout: &'a RecordLayout,
    pub mask: u64,
    pub access: &'a dyn Fn(&Insn, &RecordLayout) -> Option<RecordOp>,
}
