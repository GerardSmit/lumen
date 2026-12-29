//! Definitions of fields with a name that the program writes, as in a record that begins with a copy of another one.
//! Where the object has the field, or lacks it and nothing it inherits has a say, that is what a store does.
use super::{abi, Const, Intrinsic, Lower, Op, Rules, Service};

/// The fields that a copy of another record is expected to bring.
const COPIED: u32 = 6;

impl Lower<'_, '_, '_> {
    /// Room for what is copied into the new object `dst` right after the current instruction.
    pub(super) fn copied_room(&self, dst: usize) -> u32 {
        let mut same = vec![dst];
        for i in self.f.code[self.pc + 1..].iter().take(4) {
            match &i.op {
                Op::Copy { dst, src } if same.contains(src) => same.push(*dst),
                Op::Copy { .. } => {}
                Op::Library { id: Intrinsic::CopyProperties, args, .. } if args.first().is_some_and(|r| same.contains(r)) => return COPIED,
                _ => break,
            }
        }
        0
    }

    /// Define the field `key` of the object in `on` with the value of `src`.
    pub(super) fn define(&mut self, on: u32, key: u32, src: u32, enumerable: bool) -> Result<(), String> {
        let plain = enumerable && !self.cold() && !self.rules.has(Rules::FIELD_ROLES);
        let name = if plain { self.text_before(key as usize).filter(|name| ordinary(name)).cloned() } else { None };
        let Some(name) = name else {
            let own = self.text_before(key as usize).is_some_and(Const::is_own_name);
            return self.call(if own { Service::AddOwn } else { Service::Define }, on, key, src, u32::from(enumerable));
        };
        let (index, site) = (self.build.pool.add(&name), self.build.field_site(self.unit, self.pc));
        let (other, slow) = (self.b.create_block(), self.b.create_block());
        self.holds_text(key, &name, index, other);
        if name.is_own_name() {
            let added = self.add_or_replace(src, on, site, index, false)?;
            self.check(added, slow);
            self.or(slow, |l| {
                let scratch = l.request_field(site);
                l.call(Service::AddOwn, on, key, src, 1 | scratch << 1)
            })?;
            return self.or(other, |l| l.call(Service::AddOwn, on, key, src, 1));
        }
        let (at, open) = self.writable_slot(on, site, slow);
        if self.tag_of(src).is_some_and(|tag| tag >= abi::BOOL && tag < abi::REF) {
            self.store_scalar(at, src, slow);
        } else {
            self.replace_field(src, (at, open), slow)?;
        }
        self.or(slow, |l| {
            let added = l.add_field(src, on, site, index)?;
            let (ask, done) = (l.b.create_block(), l.b.create_block());
            l.b.brif(added, done, &[], ask, &[]);
            l.b.switch_to_block(ask);
            let scratch = l.request_field(site);
            l.call(Service::Define, on, key, src, 1 | scratch << 1)?;
            l.b.jump(done, &[]);
            l.b.switch_to_block(done);
            Ok(())
        })?;
        self.or(other, |l| l.call(Service::Define, on, key, src, 1))
    }
}

/// Whether a field of this name lies in a slot: not under a position, nor under a name of the runtime.
fn ordinary(name: &Const) -> bool {
    name.is_own_name() || matches!(name, Const::Text(name) if name.first().is_some_and(|c| *c != 0 && *c != b'-' && !c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_and_names_of_the_runtime_are_no_ordinary_names() {
        for name in ["x", "hand", "a1", "\0\u{10f800}\u{10fc00}x"] { assert!(ordinary(&Const::text(name))); }
        for name in ["", "0", "12", "-1", "\0proto", "\0#x"] { assert!(!ordinary(&Const::text(name))); }
        assert!(!ordinary(&Const::Num(1.0)));
    }
}
