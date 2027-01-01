//! A host may carry conservative guard hints from one run to the next.
//! A key collision can only make the compiler relax speculation. Neither
//! type information nor executable code is accepted from a profile.

use super::Home;
use crate::bytecode::{fingerprint::Fnv, image, Lang, Proto};
use lumen_common::image::wire::{Reader, Writer};
use lumen_common::image::{saved::Saved, version_bytes};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::Hasher;
use std::rc::{Rc, Weak};

/// Maximum encoded bytes accepted or produced by a recording.
pub const MAX_BYTES: usize = 64 * 1024;
const MAX_FUNCTIONS: usize = 1024;
const MAX_SITES: usize = 8192;
const PER_FUNCTION: usize = 64;
const MAX_WORDS: usize = 1 << 20;
const FORMAT: &str = "jit-guards";
const VERSION: u64 = 1;
const MAX_LEVEL: u8 = 3;

/// Keys and sites are sorted for deterministic output, regardless of the
/// order in which the background compiler finished its jobs.
#[derive(Default)]
struct Table {
    functions: BTreeMap<u64, Vec<(u32, u8)>>,
    sites: usize,
}

impl Table {
    fn note(&mut self, key: u64, pc: u32, level: u8) {
        if pc as usize >= MAX_WORDS || !(1..=MAX_LEVEL).contains(&level) {
            return;
        }
        let full = self.sites >= MAX_SITES;
        let entries = if self.functions.len() >= MAX_FUNCTIONS || full {
            let Some(entries) = self.functions.get_mut(&key) else { return };
            entries
        } else {
            self.functions.entry(key).or_default()
        };
        match entries.binary_search_by_key(&pc, |e| e.0) {
            Ok(i) => entries[i].1 = entries[i].1.max(level),
            Err(i) if !full && entries.len() < PER_FUNCTION => {
                entries.insert(i, (pc, level));
                self.sites += 1;
            }
            Err(_) => {}
        }
    }

    fn read(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_BYTES {
            return Err("oversized JIT profile");
        }
        let body = Saved::read(bytes, FORMAT, image::fingerprint(VERSION), version_bytes(env!("CARGO_PKG_VERSION")))?;
        let mut r = Reader::new(body);
        let functions = r.count()?;
        if functions > MAX_FUNCTIONS {
            return Err("too many JIT profile functions");
        }
        let mut table = Self::default();
        for _ in 0..functions {
            let key = r.u64_le()?;
            if table.functions.last_key_value().is_some_and(|(&prev, _)| key <= prev) {
                return Err("unordered JIT profile functions");
            }
            let count = r.count()?;
            if !(1..=PER_FUNCTION).contains(&count) || table.sites + count > MAX_SITES {
                return Err("invalid JIT profile site count");
            }
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let (pc, level) = (r.u32()?, r.u8()?);
                if pc as usize >= MAX_WORDS || entries.last().is_some_and(|&(prev, _)| pc <= prev)
                    || !(1..=MAX_LEVEL).contains(&level)
                {
                    return Err("invalid JIT profile site");
                }
                entries.push((pc, level));
            }
            table.sites += count;
            table.functions.insert(key, entries);
        }
        if !r.is_empty() {
            return Err("trailing JIT profile data");
        }
        Ok(table)
    }

    fn encode(&self) -> Vec<u8> {
        if self.sites == 0 {
            return Vec::new();
        }
        let mut w = Writer::new();
        w.usize(self.functions.len());
        for (&key, entries) in &self.functions {
            w.u64_le(key);
            w.usize(entries.len());
            for &(pc, level) in entries {
                w.uv(pc.into());
                w.u8(level);
            }
        }
        wrap(&w.finish())
    }
}

fn wrap(body: &[u8]) -> Vec<u8> {
    let saved = Saved {
        language: FORMAT,
        fingerprint: image::fingerprint(VERSION),
        lumen_version: version_bytes(env!("CARGO_PKG_VERSION")),
        body,
    };
    saved.encode().ok().filter(|b| b.len() <= MAX_BYTES).unwrap_or_default()
}

thread_local! {
    static ACTIVE: RefCell<Weak<RefCell<Table>>> = const { RefCell::new(Weak::new()) };
}

/// Collect relaxed guard sites on this thread. Dropping the recording
/// discards it. No prototype, language value or executable memory is pinned.
#[must_use]
pub struct Recording {
    table: Rc<RefCell<Table>>,
    previous: Weak<RefCell<Table>>,
}

/// Start with an optional previous profile. An empty, malformed, incompatible
/// or oversized image starts a fresh recording. Storage is owned by the host.
pub fn begin(bytes: &[u8]) -> Recording {
    let table = Rc::new(RefCell::new(Table::read(bytes).unwrap_or_default()));
    let previous = ACTIVE.replace(Rc::downgrade(&table));
    Recording { table, previous }
}

impl Recording {
    /// End the recording and return its bounded image, empty if there are no hints.
    pub fn finish(self) -> Vec<u8> {
        self.table.borrow().encode()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let _ = ACTIVE.try_with(|active| {
            let mut slot = active.borrow_mut();
            if slot.ptr_eq(&Rc::downgrade(&self.table)) {
                *slot = std::mem::take(&mut self.previous);
            }
        });
    }
}

fn active() -> Option<Rc<RefCell<Table>>> {
    ACTIVE.try_with(|slot| slot.borrow().upgrade()).ok().flatten()
}

/// Only immutable instruction words and frame shape enter the key. Use
/// the original words even while a breakpoint patches the running copy.
fn key<L: Lang>(p: &Proto<L>, code: &[u32]) -> u64 {
    let mut h = Fnv::default();
    h.write(std::any::type_name::<L>().as_bytes());
    h.write(&[p.nparams, p.nupvals, p.vararg as u8, p.bind as u8]);
    h.write(&p.max_stack.to_le_bytes());
    h.write(&p.ic_count.to_le_bytes());
    h.write(&(p.consts.len() as u64).to_le_bytes());
    h.write(&(p.protos.len() as u64).to_le_bytes());
    for word in code {
        h.write(&word.to_le_bytes());
    }
    h.finish()
}

impl Home {
    pub(in crate::bytecode::jit) fn preload<L: Lang>(&self, p: &Proto<L>, code: &[u32]) {
        self.attach(code.len(), || key(p, code), |pc| p.is_start(pc));
    }

    /// The prototype verifier marks instruction starts. A saved word offset
    /// alone could refer to an auxiliary word or be past the end of the code.
    fn attach(&self, words: usize, key: impl FnOnce() -> u64, is_start: impl Fn(usize) -> bool) {
        if self.profile.get().is_some() || !(1..=MAX_WORDS).contains(&words) {
            return;
        }
        let Some(table) = active() else { return };
        self.profile.get_or_init(|| {
            let key = key();
            if let Some(entries) = table.borrow().functions.get(&key) {
                for &(pc, level) in entries {
                    if (pc as usize) < words && is_start(pc as usize) {
                        self.raise(pc, level);
                    }
                }
            }
            key
        });
    }

    pub(super) fn record_wear(&self, pc: u32, level: u8) {
        if let Some(&key) = self.profile.get() {
            if let Some(table) = active() {
                table.borrow_mut().note(key, pc, level);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{decode_core, Op};

    #[test]
    fn round_trip_only_relaxes_verified_sites_of_the_matching_function() {
        let recording = begin(&[]);
        let h = Home::default();
        h.attach(10, || 7, |_| true);
        h.wear(0, 2);
        h.wear(0, 1);
        h.wear(1, 1);
        h.wear(2, 3);
        h.wear(4, 4);
        h.wear(5, 0);
        h.wear(9, 2);
        h.wear(super::super::ALL_WAYS, 1);
        let bytes = recording.finish();
        let table = Table::read(&bytes).unwrap();
        assert_eq!(table.functions[&7], [(0, 2), (1, 1), (2, 3), (9, 2)]);
        let recording = begin(&bytes);
        let other = Home::default();
        other.attach(10, || 8, |_| unreachable!());
        assert!(other.worn().is_empty());
        // The middle word looks like a valid opcode but belongs to LoadKX.
        let code = [Op::LoadKX as u32, Op::Nop as u32, Op::Return as u32];
        let second = decode_core(&code, 0).unwrap().len as usize;
        assert_eq!(second, 2);
        let next = Home::default();
        next.attach(code.len(), || 7, |pc| {
            assert!(pc < code.len());
            pc == 0 || pc == second
        });
        assert_eq!(&*next.worn(), &[(0, 2), (2, 3)]);
        next.attach(code.len(), || unreachable!(), |_| unreachable!());
        assert_eq!(recording.finish(), bytes);
    }

    #[test]
    fn inactive_and_oversized_functions_do_not_compute_a_key_or_record() {
        let h = Home::default();
        h.attach(1, || unreachable!(), |_| unreachable!());
        let recording = begin(&[]);
        for words in [0, MAX_WORDS + 1] {
            h.attach(words, || unreachable!(), |_| unreachable!());
        }
        h.wear(0, 1);
        assert!(recording.finish().is_empty());
        assert_eq!(&*h.worn(), &[(0, 1)]);
    }

    #[test]
    fn damaged_or_invalid_profiles_are_discarded_as_a_whole() {
        let mut table = Table::default();
        table.note(1, 0, 1);
        let mut bytes = table.encode();
        assert!(begin(&bytes[..bytes.len() - 1]).finish().is_empty());
        *bytes.last_mut().unwrap() ^= 1;
        assert!(begin(&bytes).finish().is_empty());
        assert!(begin(&vec![0; MAX_BYTES + 1]).finish().is_empty());
        for (pc, level) in [(0, 1), (1, 0), (1, 4), (MAX_WORDS, 1)] {
            let mut w = Writer::new();
            w.usize(1);
            w.u64_le(1);
            w.usize(2);
            w.usize(0);
            w.u8(1);
            w.usize(pc);
            w.u8(level);
            assert!(begin(&wrap(&w.finish())).finish().is_empty());
        }
    }

    #[test]
    fn full_profiles_still_merge_existing_sites_and_fit_in_the_image() {
        let mut table = Table::default();
        for key in 0..=MAX_FUNCTIONS {
            table.note(key as u64, 0, 1);
        }
        assert_eq!(table.functions.len(), MAX_FUNCTIONS);
        for key in 0..MAX_FUNCTIONS {
            for pc in 1..=PER_FUNCTION {
                table.note(key as u64, (MAX_WORDS - pc) as u32, 1);
            }
            if table.sites == MAX_SITES {
                break;
            }
        }
        assert_eq!(table.functions[&0].len(), PER_FUNCTION);
        assert_eq!(table.sites, MAX_SITES);
        table.note(0, 0, 3);
        let bytes = table.encode();
        assert!(bytes.len() <= MAX_BYTES);
        let restored = Table::read(&bytes).unwrap();
        assert_eq!(restored.sites, MAX_SITES);
        assert_eq!(restored.functions[&0][0], (0, 3));
    }

    #[test]
    fn nested_recordings_restore_the_previous_thread_local_session() {
        let outer = begin(&[]);
        let h = Home::default();
        h.attach(7, || 11, |_| true);
        let inner = begin(&[]);
        h.wear(5, 1);
        assert_eq!(Table::read(&inner.finish()).unwrap().functions[&11], [(5, 1)]);
        h.wear(6, 2);
        assert_eq!(Table::read(&outer.finish()).unwrap().functions[&11], [(6, 2)]);
        assert!(active().is_none());
    }
}
