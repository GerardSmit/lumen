//! Literal tokens are bound during translation or image loading. The first
//! executed ldstr resolves its exact UTF-16 content. Unreached instructions
//! keep metadata only, including error messages on cold paths.

use super::{chars_of, R};
use crate::metadata::AsmId;
use crate::runtime::{RtExc, Runtime};
use crate::value::Value;
use cildec::UserStringToken;
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

/// A #US token is meaningful only in its defining assembly. Retain the
/// original pair when a callee is spliced into another assembly's body.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Literal {
    pub asm: AsmId,
    pub token: UserStringToken,
}

/// The immutable managed string is its own key. Do not retain a second
/// copy of every literal's contents for the lifetime of the runtime.
struct Interned(Value);

impl Borrow<[u16]> for Interned {
    fn borrow(&self) -> &[u16] {
        chars_of(&self.0).expect("only strings can be interned")
    }
}

impl PartialEq for Interned {
    fn eq(&self, other: &Self) -> bool {
        <Self as Borrow<[u16]>>::borrow(self) == <Self as Borrow<[u16]>>::borrow(other)
    }
}

impl Eq for Interned {}

impl Hash for Interned {
    fn hash<H: Hasher>(&self, state: &mut H) {
        <Self as Borrow<[u16]>>::borrow(self).hash(state);
    }
}

#[derive(Default)]
pub(super) struct Pool {
    interned: HashSet<Interned>,
    #[cfg(feature = "frozen-literals")]
    pub(super) frozen: crate::heap::FrozenStrings,
    ids: HashMap<Literal, u32>,
    // Null means unresolved. Both caches own strong references. No raw
    // pointers to managed data survive a callback or collection.
    slots: Vec<(Literal, Value)>,
}

impl Runtime {
    pub(crate) fn bind_literal(&mut self, literal: Literal) -> Result<u32, String> {
        let pool = &mut self.objs.strings;
        if let Some(&id) = pool.ids.get(&literal) {
            return Ok(id);
        }
        let assembly = self.ts.universe.get(literal.asm);
        if assembly.user_string_entry(literal.token).is_none() {
            return Err("invalid user string token".into());
        }
        let id = u32::try_from(pool.slots.len()).map_err(|_| "too many string literals")?;
        pool.slots.push((literal, Value::Null));
        pool.ids.insert(literal, id);
        Ok(id)
    }

    pub(crate) fn literal_key(&self, id: u32) -> Option<Literal> {
        Some(self.objs.strings.slots.get(id as usize)?.0)
    }

    #[inline]
    pub(crate) fn cached_literal(&self, id: u32) -> Option<&Value> {
        let v = &self.objs.strings.slots.get(id as usize)?.1;
        (!v.is_null()).then_some(v)
    }

    pub(crate) fn load_literal(&mut self, id: u32) -> R<Value> {
        if let Some(v) = self.cached_literal(id) {
            return Ok(v.clone());
        }
        let Some(key) = self.literal_key(id) else {
            return self.bad_program("unknown user string");
        };
        let assembly = self.ts.universe.get(key.asm);
        let Some(entry) = assembly.user_string_entry(key.token) else {
            return self.bad_program("invalid user string token");
        };
        // CLI strings are sequences of UTF-16 code units. Going through
        // Rust str would collapse distinct unpaired surrogates to U+FFFD.
        let units: Vec<_> = entry.code_units().collect();
        let value = self.intern_chars(&units, |rt| rt.string_from_units(&units, Some(key.asm)))?;
        self.objs.strings.slots[id as usize].1 = value.clone();
        Ok(value)
    }

    fn intern_chars(&mut self, chars: &[u16], make: impl FnOnce(&mut Self) -> R<Value>) -> R<Value> {
        if let Some(value) = self.objs.strings.interned.get(chars) {
            return Ok(value.0.clone());
        }
        let value = make(self)?;
        self.objs.strings.interned.insert(Interned(value.clone()));
        Ok(value)
    }

    /// The canonical managed object for this sequence of code units.
    pub fn intern_u16(&mut self, chars: &[u16]) -> R<Value> {
        self.intern_chars(chars, |rt| rt.new_string_u16(chars))
    }

    pub fn intern(&mut self, s: &str) -> R<Value> {
        self.intern_u16(&s.encode_utf16().collect::<Vec<_>>())
    }

    /// String.Intern must return the supplied object on first insertion.
    pub(crate) fn intern_instance(&mut self, s: &Value) -> R<Value> {
        let Some(chars) = chars_of(s) else {
            return Err(self.exc(RtExc::Other {
                type_name: "System.ArgumentNullException".into(),
                message: "Value cannot be null. (Parameter 'str')".into(),
            }));
        };
        self.intern_chars(chars, |_| Ok(s.clone()))
    }

    pub(crate) fn interned_instance(&self, s: &Value) -> Option<Value> {
        self.objs.strings.interned.get(chars_of(s)?).map(|key| key.0.clone())
    }
}
