//! Reads in the typed body with one way only: a miss leaves for the general body at the same instruction, which
//! fills the caches and comes back at the next turn of a loop. Nothing that runs here after such a read has to
//! expect that a call changed something, so what one read proved about an object holds for the next one.
use super::*;
use super::super::following_field;
use crate::ir::Op;

impl<'f> Lower<'_, 'f, '_> {
    /// The value of the field that is read at the current instruction, when it is a number of `kind`. None when
    /// this read has no such way.
    pub(super) fn straight_field(&mut self, dst: u32, kind: Kind, vacant: bool, bail: Block) -> Result<Option<Value>, String> {
        let Op::GetField { on, name, called: false, .. } = &self.f.code[self.pc].op else { return Ok(None) };
        if self.cold() || kind != Kind::Num || self.rules.has(Rules::FIELD_ROLES) || self.slot_of(*on as u32, name).is_some()
            || !matches!(name, Const::Text(_)) { return Ok(None); }
        let site = self.build.field_site(self.unit, self.pc);
        let at = self.cached_slot(*on as u32, site, false, bail);
        let v = self.number_word(at, bail);
        if !vacant && !self.known_plain(dst) { self.vacate(dst)?; }
        Ok(Some(v))
    }

    fn number_word(&mut self, at: Value, bail: Block) -> Value {
        let (tag, number) = (self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32), self.int(abi::NUM));
        let fits = self.b.icmp(IntCC::Eq, tag, number);
        self.b.guard(fits, bail);
        self.b.load(MemKind::F64, at, abi::BITS_OFFSET as i32)
    }

    /// Read an element of a list at a known number into the register `dst`, whatever it holds. Whether this
    /// element read has such a way.
    pub(super) fn straight_element(&mut self, dst: u32, on: u32, key: (Value, Kind), bail: Block) -> Result<bool, String> {
        if self.cold() || self.pc + 1 >= self.f.code.len() { return Ok(false); }
        let index = index_word(&mut self.b, key, bail);
        let index = self.element_position(index, self.rules.index(), bail);
        let view = self.view(on, bail);
        self.even(view, true, bail);
        let at = self.word_element(view, index, false, bail);
        if following_field(self.f, self.pc, &self.ends).is_some() { self.nested_read(dst, at)?; }
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let hole = self.int(abi::HOLE);
        let present = self.b.icmp(IntCC::Ne, tag, hole);
        self.b.guard(present, bail);
        let (head, bits) = self.retained_word(at, tag);
        if !self.known_plain(dst) { self.vacate(dst)?; }
        self.put_word(dst, head, bits);
        self.known.remove(&dst);
        Ok(true)
    }
}
