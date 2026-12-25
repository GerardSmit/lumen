//! The guard for reading a TypedArray's `length` / `byteLength` / `byteOffset` / `buffer`
//! without calling the %TypedArray.prototype% getter: valid only while the lookup would reach the
//! realm's intrinsic accessor, i.e. no own property, no prototype on the way shadowing the key,
//! and the accessor's getter not replaced. Anything else takes the ordinary [[Get]].
use super::Interp;
use crate::eval::fastpaths::SlotCache;
use crate::value::{Exotic, Gc, Object, Value};
use std::cell::{Cell, RefCell};
#[cfg(feature = "jit")]
use std::sync::atomic::AtomicU32;

/// The meta keys, in the index order the guard takes.
pub(crate) const TA_META_KEYS: [&str; 4] = ["length", "byteLength", "byteOffset", "buffer"];

/// `extra_protos` names under which `builtins::typedarray` registers the intrinsic getters.
pub(crate) const TA_META_GETTERS: [&str; 4] = [
    "%TypedArray.prototype.length getter%",
    "%TypedArray.prototype.byteLength getter%",
    "%TypedArray.prototype.byteOffset getter%",
    "%TypedArray.prototype.buffer getter%",
];

/// Prototype levels searched: a kind prototype (or a class's prototype), then up to two more.
const DEPTH: usize = 3;

#[derive(Default)]
pub(crate) struct TaMetaCaches {
    /// The intrinsic getters last seen (held, so their addresses can't be reused while cached).
    getters: RefCell<Option<[Gc; 4]>>,
    /// Their addresses (0 until first use), for the one-compare hit path.
    addrs: [Cell<usize>; 4],
    /// Per key: whether the instance has it as an own property (expected absent).
    own: [SlotCache; 4],
    /// Per key, per prototype level: where (or whether) the key lives under that level's shape.
    slots: [[SlotCache; DEPTH]; 4],
    /// All that were given out: compiled code and the element window name them by address.
    #[cfg(feature = "jit")]
    proofs: RefCell<Vec<KeptProof>>,
}

/// What shows compiled code that `length` of a TypedArray without own properties is its element
/// count: that it has the prototype `proto`, and that both flags read 1.
#[cfg(feature = "jit")]
#[repr(C)]
pub(crate) struct LengthProof {
    pub(crate) proto: usize,
    /// Of `proto`, which has no `length`, and of its prototype, which has the intrinsic accessor
    /// (see `Gc::watch`).
    pub(crate) same: [*const AtomicU32; 2],
}

// SAFETY: only addresses, which are read where the objects live.
#[cfg(feature = "jit")]
unsafe impl Sync for LengthProof {}

#[cfg(feature = "jit")]
struct KeptProof {
    proof: Box<LengthProof>,
    flags: [lumen_vm::heap::Flag; 2],
    _protos: [Gc; 2],
}

/// The proof no TypedArray has.
#[cfg(feature = "jit")]
pub(crate) static NO_PROOF: LengthProof = LengthProof { proto: 1, same: [&ENDED, &ENDED] };
#[cfg(feature = "jit")]
static ENDED: AtomicU32 = AtomicU32::new(0);

impl Interp {
    /// The index of `key` in [`TA_META_KEYS`].
    #[inline]
    pub(crate) fn ta_meta_index(key: &str) -> Option<usize> {
        match key {
            "length" => Some(0),
            "byteLength" => Some(1),
            "byteOffset" => Some(2),
            "buffer" => Some(3),
            _ => None,
        }
    }

    /// Whether `[[Get]]` of meta key `k` on the TypedArray `ta` (its borrowed object) resolves to
    /// the intrinsic getter, so the value can be computed directly. Pure: reads only.
    #[inline]
    pub(crate) fn ta_meta_intrinsic(&self, ta: &Object, k: usize) -> bool {
        let key = TA_META_KEYS[k];
        if self.ta_meta.own[k].get(&ta.props, key).is_some() {
            return false;
        }
        let mut cur: Option<&Gc> = ta.proto.as_ref();
        for depth in 0..DEPTH {
            let Some(p) = cur else {
                return false;
            };
            // SAFETY: pure reads; nothing below can borrow mutably.
            let Ok(b) = (unsafe { p.try_borrow_unguarded() }) else {
                return false;
            };
            if !b.ic_plain.get() || !matches!(b.exotic, Exotic::None) {
                return false;
            }
            if let Some(prop) = self.ta_meta.slots[k][depth].get(&b.props, key) {
                return prop.accessor()
                    && matches!(prop.getter(), Some(Value::Obj(g)) if self.is_ta_meta_getter(g, k));
            }
            cur = b.proto.as_ref();
        }
        false
    }

    /// [`LengthProof`] of the TypedArray `ta`, [`NO_PROOF`] if there is none.
    #[cfg(feature = "jit")]
    pub(crate) fn ta_length_proof(&self, ta: &Object) -> *const LengthProof {
        self.find_length_proof(ta).unwrap_or(&NO_PROOF)
    }

    #[cfg(feature = "jit")]
    fn find_length_proof(&self, ta: &Object) -> Option<*const LengthProof> {
        let first = ta.proto.as_ref()?;
        let mut proofs = self.ta_meta.proofs.borrow_mut();
        let holds = |p: &&KeptProof| p.proof.proto == Gc::as_ptr(first) as usize && p.flags.iter().all(|f| f.holds());
        if let Some(p) = proofs.iter().rev().find(holds) {
            return Some(&*p.proof);
        }
        let second = {
            let b = first.try_borrow().ok()?;
            if b.props.slot_of(TA_META_KEYS[0]).is_some() {
                return None;
            }
            b.proto.clone()?
        };
        if second.try_borrow().ok()?.props.slot_of(TA_META_KEYS[0]).is_none() || !self.ta_meta_intrinsic(ta, 0) {
            return None;
        }
        let flags = [first.watch()?, second.watch()?];
        let proof = Box::new(LengthProof {
            proto: Gc::as_ptr(first) as usize,
            same: [flags[0].at(), flags[1].at()].map(|p| p as *const AtomicU32),
        });
        let at: *const LengthProof = &*proof;
        proofs.push(KeptProof { proof, flags, _protos: [first.clone(), second] });
        Some(at)
    }

    /// The field `name` of the TypedArray `o`, when reading it runs only the intrinsic getter.
    #[inline]
    pub(crate) fn view_field(&self, o: &Gc, name: &str) -> Option<Value> {
        // SAFETY: pure reads; nothing below can borrow mutably.
        let b = unsafe { o.try_borrow_unguarded() }.ok()?;
        if b.ic_plain.get() || !matches!(b.exotic, Exotic::None) {
            return None;
        }
        let k = Self::ta_meta_index(name)?;
        let info = self.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
        if !self.ta_meta_intrinsic(b, k) {
            return None;
        }
        let len = self.ta_len(info);
        Some(match k {
            0 => Value::Num(len.unwrap_or(0) as f64),
            1 => Value::Num((len.unwrap_or(0) * info.kind.elsize()) as f64),
            2 => Value::Num(len.map_or(0, |_| info.offset) as f64),
            _ => self.ta_buffer.get(&(Gc::as_ptr(o) as usize)).cloned()?,
        })
    }

    /// `length` of the Array, TypedArray or `arguments` `o` where nothing on the way of the read can run code.
    pub(crate) fn plain_length(&self, o: &Gc) -> Option<Value> {
        // SAFETY: pure reads; nothing below can borrow mutably.
        let b = unsafe { o.try_borrow_unguarded() }.ok()?;
        match b.exotic {
            Exotic::Array if b.ic_plain.get() => b.props.length_property().filter(|p| !p.accessor()).map(|p| p.value()),
            Exotic::Arguments => b.props.get("length").filter(|p| !p.accessor()).map(|p| p.value()),
            Exotic::None if !b.ic_plain.get() => {
                let n = crate::builtins::typedarray::win_len(o)?;
                #[cfg(feature = "jit")]
                if crate::builtins::typedarray::win_length_proved(b) {
                    return Some(Value::Num(n as f64));
                }
                self.ta_meta_intrinsic(b, 0).then_some(Value::Num(n as f64))
            }
            _ => None,
        }
    }

    /// Whether `g` is the current realm's intrinsic getter for meta key `k`.
    #[inline]
    fn is_ta_meta_getter(&self, g: &Gc, k: usize) -> bool {
        Gc::as_ptr(g) as usize == self.ta_meta.addrs[k].get() || self.ta_meta_refresh(g, k)
    }

    /// First use, or another realm's intrinsics (or a replaced getter): re-read them.
    #[inline(never)]
    fn ta_meta_refresh(&self, g: &Gc, k: usize) -> bool {
        let fresh: Option<Vec<Gc>> = TA_META_GETTERS
            .iter()
            .map(|n| self.extra_protos.get(n).cloned())
            .collect();
        let Some(fresh) = fresh.and_then(|v| <[Gc; 4]>::try_from(v).ok()) else {
            return false;
        };
        let hit = Gc::ptr_eq(&fresh[k], g);
        for (a, f) in self.ta_meta.addrs.iter().zip(&fresh) {
            a.set(Gc::as_ptr(f) as usize);
        }
        *self.ta_meta.getters.borrow_mut() = Some(fresh);
        hit
    }
}
