//! What the shapes of ordinary objects tell of the values of their properties: which tags all those had that
//! an object of the shape ever had under a key ([`lumen_vm::table::Shape::seen`]). Compiled code does not
//! test for what never was there, and only writes a value of another tag through what tells the shape.
//!
//! Everything that gives an object a value or a shape tells here, but for objects of an
//! [odd](super::SHAPE_ODD) or owned shape, of which nothing is known.
use super::{Props, SHAPE_ODD};
#[cfg(feature = "jit")]
use super::Shape;
#[cfg(feature = "jit")]
use lumen_vm::{bytecode::jit::MayWrite, heap::Flag};

/// By the tag bits of a word, the bit of the tag of its value.
const BITS: [u16; 8] = [1 << 0, 1 << 1, 1 << 2, 1 << 3, 1 << 8, 1 << 9, 1 << 10, 1 << 11];
const UNDEFINED: u16 = BITS[0];
const NULL: u16 = BITS[2];
const BOOL: u16 = BITS[3];
const NUMBER: u16 = 1 << 4;
/// Beside that of numbers: there is one that is not the length of an array below 2^31.
#[cfg(feature = "jit")]
const BROKEN: u16 = 1 << MayWrite::BROKEN;
/// All bits.
#[cfg(feature = "jit")]
pub(crate) const ANY: u16 = 0xfff | BROKEN;
/// Compiled code relies on it that there are no others.
#[cfg(feature = "jit")]
const RELIED: u16 = 1 << 15;

const _: () = {
    let packs = [
        (crate::value::PACK_UNDEFINED, UNDEFINED), (crate::value::PACK_NULL, NULL), (crate::value::PACK_BOOL, BOOL),
        (crate::value::PACK_OBJ, BITS[7]), (crate::value::PACK_BIGINT, BITS[4]), (0, NUMBER),
    ];
    let mut k = 0;
    while k < packs.len() {
        assert!(bit_of(packs[k].0) == packs[k].1);
        k += 1;
    }
};

/// The bit of the tag of the value that `word` is of.
#[inline(always)]
const fn bit_of(word: u64) -> u16 {
    let top = (word >> 48) as u16;
    let k = (top & 0x7fff).wrapping_sub(0x7ff9);
    if k < 4 { BITS[(k | top >> 13 & 4) as usize] } else { NUMBER }
}

#[cfg(feature = "jit")]
impl Props {
    /// The shape that is told of the values.
    #[inline(always)]
    fn told(&self) -> Option<&Shape> {
        let odd = self.shape.get() & SHAPE_ODD != 0 || self.is_template();
        self.shape_rc.as_deref().filter(|shape| !odd && !shape.owned())
    }

    /// The bits of the value at `slot`, for [`Props::tell`] once there is another one.
    #[inline(always)]
    pub(super) fn bit_at(&self, slot: usize) -> u16 {
        let Some(word) = self.entries.word(slot).map(|word| word.bits()) else { return 0 };
        let bit = bit_of(word);
        let length = || slot == 0 && self.elem_mode.get() && lumen_vm::table::f64_exact_i32(f64::from_bits(word));
        if bit == NUMBER && !length() { NUMBER | BROKEN } else { bit }
    }

    /// The property at `slot`, whose value had the bits `was`, has another one.
    #[inline(always)]
    pub(super) fn tell(&self, slot: usize, was: u16) {
        let bit = self.bit_at(slot);
        if bit & !was != 0 {
            self.tell_of(slot, bit);
        }
    }

    #[inline(never)]
    fn tell_of(&self, slot: usize, bit: u16) {
        if let Some(node) = self.told().and_then(|shape| node_of(shape, slot)) {
            note(node, bit);
        }
    }

    /// The object got the last one of its named properties.
    #[inline(always)]
    pub(super) fn tell_last(&self) {
        if let Some(shape) = self.told() {
            note(shape, self.bit_at(shape.len() - 1));
        }
    }

    /// The object got its shape, or values for all of that.
    #[inline]
    pub(in crate::value) fn tell_all(&self) {
        let Some(shape) = self.told() else { return };
        // Code may write values of it without telling, which it found by their place.
        let more = if self.is_relied() { ANY } else { 0 };
        for (node, _) in shape.chain() {
            note(node, self.bit_at(node.len() - 1) | more);
        }
    }

    /// The number at `slot` is the length `len` now, and was a smaller one.
    #[inline(always)]
    pub(super) fn tell_length(&self, slot: usize, len: f64) {
        if len > i32::MAX.into() {
            self.tell_of(slot, NUMBER | BROKEN);
        }
    }

    /// Code writes over the value at `slot` without telling.
    pub(crate) fn open_slot(&self, slot: usize) {
        self.tell_of(slot, ANY);
    }
}

#[cfg(not(feature = "jit"))]
impl Props {
    #[inline(always)]
    pub(super) fn bit_at(&self, _: usize) -> u16 {
        0
    }

    #[inline(always)]
    pub(super) fn tell(&self, _: usize, _: u16) {}

    #[inline(always)]
    pub(super) fn tell_length(&self, _: usize, _: f64) {}

    #[inline(always)]
    pub(super) fn tell_last(&self) {}

    #[inline(always)]
    pub(in crate::value) fn tell_all(&self) {}
}

/// The shape on the way to `shape` that added the key of `slot`.
#[cfg(feature = "jit")]
fn node_of(shape: &Shape, slot: usize) -> Option<&Shape> {
    let up = shape.len().checked_sub(slot + 1)?;
    shape.chain().nth(up).map(|(node, _)| node)
}

#[cfg(feature = "jit")]
#[inline(always)]
fn note(node: &Shape, bits: u16) {
    if node.seen.get() & bits != bits {
        widen(node, bits);
    }
}

#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn widen(node: &Shape, bits: u16) {
    let seen = node.seen.get();
    node.seen.set((seen | bits) & ANY);
    if seen & RELIED != 0 {
        lumen_vm::heap::changed_at(node.seen.as_ptr() as usize);
    }
}

/// The tags of the values that code may write under a key without telling.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Seen {
    pub tags: u16,
    /// No other ones are there for as long as the unit's flag is on.
    pub steady: bool,
    /// Where they are noted, for code that does not rely on there being no more.
    at: usize,
}

#[cfg(feature = "jit")]
impl Seen {
    pub(crate) const ANY: Seen = Seen { tags: ANY, steady: false, at: 0 };
    /// Nothing was looked up.
    pub(crate) const NONE: Seen = Seen { tags: 0, steady: false, at: 0 };

    pub(crate) fn may_write(self) -> MayWrite {
        MayWrite { tags: self.bits(), whole: self.whole(), now: if self.at == 0 { Vec::new() } else { vec![self.at] } }
    }

    /// The bits of the tags, all there are for [`Seen::ANY`].
    pub(crate) fn bits(self) -> u64 {
        if self.tags == ANY { u64::MAX } else { (self.tags & !BROKEN).into() }
    }

    /// All numbers are integers of 32 bits, and none negative zero.
    pub(crate) fn whole(self) -> bool {
        self.tags & BROKEN == 0
    }

    /// What the last key of `node`, which stays, tells code that rests on `flag`.
    fn of(node: &Shape, flag: Option<&Flag>) -> Seen {
        let tags = node.seen.get() & ANY;
        let at = node.seen.as_ptr() as usize;
        let plain = tags & !(NUMBER | BROKEN | BOOL) == 0;
        // Of others the code would still have to test for each.
        let count = (tags & !BROKEN).count_ones();
        let few = count == 1 || count == 2 && (plain || tags & (UNDEFINED | NULL) != 0);
        if tags == 0 || few && flag.is_none() {
            return Seen { tags, steady: false, at };
        }
        if few && flag.is_some_and(|flag| lumen_vm::heap::rely_at(at, flag)) {
            node.seen.set(tags | RELIED);
            return Seen { tags, steady: true, at: 0 };
        }
        note(node, ANY);
        Seen::ANY
    }

    /// What there is to know of the values at `slot` of the objects of the shape `id`.
    pub(crate) fn at(id: u32, slot: u32, flag: Option<&Flag>) -> Option<Seen> {
        super::shapes::jit_shared_shape(id)?;
        let shape = super::shapes::shape_by_id(id)?;
        node_of(&shape, slot as usize).map(|node| Seen::of(node, flag))
    }

    /// The same of all slots, in order.
    pub(crate) fn all(id: u32, flag: Option<&Flag>) -> Option<Vec<Seen>> {
        super::shapes::jit_shared_shape(id)?;
        let shape = super::shapes::shape_by_id(id)?;
        let mut all: Vec<Seen> = shape.chain().map(|(node, _)| Seen::of(node, flag)).collect();
        all.reverse();
        Some(all)
    }

    /// Give `put` the slots of the shape `id` with the bits noted for each.
    pub(crate) fn noted(id: u32, mut put: impl FnMut(usize, u16)) {
        if let Some(shape) = super::shapes::shape_by_id(id) {
            shape.chain().for_each(|(node, _)| put(node.len() - 1, node.seen.get() & ANY));
        }
    }
}
