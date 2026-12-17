//! Single-owner publication of a complete numeric module.
//!
//! The native caller re-resolves its stable Key at every replaceable
//! boundary. No direct code pointers or inline caches survive publication.
//! A closure or generator instead pins the generation it entered with.
//! The host owns state and chooses the safe point. This module does not
//! apply state migrations or roll back application side effects.

use super::{reserved, Error, Input, Inputs, Key, Kind, Limits, Module, Policy, Result};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::mem::{replace, size_of};

#[cfg(feature = "portable-generator")]
use super::{generator::Owner, Generator};

/// Dynamic storage limit. Callers must also provide stack space for the
/// slot and handles. The bounded retired table is reserved at install.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub bytes: usize,
    pub owners: usize,
    pub retired: usize,
}

impl Budget {
    /// Size of the preallocated descriptors for retired generations.
    pub fn table_bytes(self) -> Result<usize> {
        self.retired
            .checked_mul(size_of::<Installed>())
            .ok_or(Error::Budget)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub live: usize,
    pub retired: usize,
    pub retired_count: usize,
    pub table: usize,
    pub pinned_values: usize,
    pub owners: usize,
    pub staged: usize,
    pub peak: usize,
}

impl Usage {
    /// The table and value banks have disjoint ownership from module
    /// storage. Each is counted once, independent of how many pins exist.
    pub fn resident(self) -> usize {
        self.live + self.retired + self.table + self.pinned_values + self.staged
    }
}

struct Installed {
    module: Module,
    owners: usize,
}

struct Dispatch {
    current: Installed,
    retired: Vec<Installed>,
}

impl Dispatch {
    fn locate(&self, generation: u32) -> Option<&Module> {
        if self.current.module.generation == generation {
            Some(&self.current.module)
        } else {
            self.retired
                .iter()
                .find(|i| i.module.generation == generation)
                .map(|i| &i.module)
        }
    }
}

/// A slot is local to the VM owner. It grants no cross-thread execution.
pub struct Slot {
    dispatch: RefCell<Dispatch>,
    budget: Budget,
    usage: Cell<Usage>,
    borrows: Cell<usize>,
    entries: usize,
    limits: Limits,
    staging: usize,
}

fn within(used: usize, add: usize, budget: Budget) -> Result<usize> {
    used.checked_add(add)
        .filter(|&n| n <= budget.bytes)
        .ok_or(Error::Budget)
}

impl Slot {
    /// Decode the initial version and reserve the full retirement table.
    pub fn install(bytes: &[u8], policy: Policy<'_>, budget: Budget) -> Result<Self> {
        let input = Input::parse(bytes, policy)?;
        let table = budget.table_bytes()?;
        let peak = within(table, input.cost.staging()?, budget)?;
        let retired = reserved(budget.retired)?;
        let module = Module::decode(input, policy)?;
        let usage = Usage {
            table,
            peak,
            live: module.reserved_bytes(),
            ..Usage::default()
        };
        Ok(Self {
            dispatch: RefCell::new(Dispatch {
                current: Installed { module, owners: 0 },
                retired,
            }),
            budget,
            usage: Cell::new(usage),
            borrows: Cell::new(0),
            entries: policy.entries,
            limits: policy.limits,
            staging: policy.staging,
        })
    }

    pub fn generation(&self) -> u32 {
        self.dispatch.borrow().current.module.generation
    }

    pub fn usage(&self) -> Usage {
        self.usage.get()
    }

    /// Keep publication blocked while the embedding application has a
    /// raw native borrow. Staging and ordinary dispatch remain possible.
    #[must_use]
    pub fn native_borrow(&self) -> Result<Borrow<'_>> {
        self.borrows
            .set(self.borrows.get().checked_add(1).ok_or(Error::Budget)?);
        Ok(Borrow(self))
    }

    pub fn call(&self, key: Key, inputs: Inputs<'_>, frame: &mut [f64]) -> Result<f64> {
        self.dispatch
            .borrow()
            .current
            .module
            .call(key, inputs, frame)
    }

    /// Reserve a pin and a bank of binary64 values before allocating the
    /// bank. If construction later fails, the local Pin releases both.
    fn pin(&self, count: usize) -> Result<Pin<'_>> {
        let mut usage = self.usage();
        if usage.owners >= self.budget.owners {
            return Err(Error::Budget);
        }
        let bytes = count.checked_mul(size_of::<f64>()).ok_or(Error::Budget)?;
        let total = within(usage.resident(), bytes, self.budget)?;
        let mut dispatch = self.dispatch.try_borrow_mut().map_err(|_| Error::Busy)?;
        let current = &mut dispatch.current;
        current.owners += 1;
        usage.owners += 1;
        usage.pinned_values += bytes;
        usage.peak = usage.peak.max(total);
        self.usage.set(usage);
        Ok(Pin {
            slot: self,
            generation: current.module.generation,
            bytes,
        })
    }

    /// A bound closure keeps its value captures and its original definition.
    /// Fresh closures bind to the current version.
    pub fn bind(&self, key: Key, captures: &[f64]) -> Result<Closure<'_>> {
        let (_, sig) = self.dispatch.borrow().current.module.describe(key)?;
        if sig.kind != Kind::Function {
            return Err(Error::Entry);
        }
        if sig.captures as usize != captures.len() {
            return Err(Error::Arguments);
        }
        let pin = self.pin(captures.len())?;
        let mut bank = reserved(captures.len())?;
        bank.extend_from_slice(captures);
        Ok(Closure { pin, key, bank })
    }

    #[cfg(feature = "portable-generator")]
    pub fn generator(&self, key: Key, inputs: Inputs<'_>) -> Result<Generator<'_>> {
        let (_, sig) = self.dispatch.borrow().current.module.describe(key)?;
        if sig.kind != Kind::Generator {
            return Err(Error::Entry);
        }
        let pin = self.pin(sig.frame as usize)?;
        Generator::new(Owner::Version(pin), key, inputs)
    }

    /// Own the incoming arrays without updating any callable entry.
    /// The simultaneous input and decoded storage are budgeted before
    /// allocating. The producer's buffer may be released after this call.
    pub fn stage(&self, bytes: &[u8]) -> Result<Pending<'_>> {
        let mut usage = self.usage();
        if usage.staged != 0 {
            return Err(Error::Busy);
        }
        let dispatch = self.dispatch.borrow();
        let current = &dispatch.current.module;
        let policy = Policy {
            identity: current.identity,
            services: current.services,
            dependencies: &current.dependencies,
            entries: self.entries,
            limits: self.limits,
            staging: self.staging,
        };
        let input = Input::parse(bytes, policy)?;
        if input.generation <= current.generation {
            return Err(Error::Stale);
        }
        if input.services != current.services {
            return Err(Error::Incompatible);
        }
        let total = within(usage.resident(), input.cost.staging()?, self.budget)?;
        // Track the highest simultaneous reservation even if the body
        // comparison or bytecode verifier rejects this replacement.
        usage.peak = usage.peak.max(total);
        self.usage.set(usage);
        let module = Module::decode(input, policy)?;
        if current.entries.len() != module.entries.len() {
            return Err(Error::Incompatible);
        }
        for (old, new) in current.entries.iter().zip(&module.entries) {
            if old.function != new.function || old.signature != new.signature {
                return Err(Error::Incompatible);
            }
            // This codec replaces all bodies together, including private
            // ones. Never infer identity from equality of byte sequences.
            if new.version <= old.version {
                return Err(Error::Stale);
            }
        }
        usage.staged = module.reserved_bytes();
        self.usage.set(usage);
        Ok(Pending {
            slot: self,
            next: Some(module),
        })
    }
}

/// A host-visible lifetime guard. Dropping every guard allows the next
/// explicit safe point. Nothing publishes merely because a guard ends.
pub struct Borrow<'a>(&'a Slot);

impl Drop for Borrow<'_> {
    fn drop(&mut self) {
        self.0.borrows.set(self.0.borrows.get() - 1);
    }
}

/// At most one private replacement can be staged per slot.
#[must_use = "dropping a staged version discards it"]
pub struct Pending<'a> {
    slot: &'a Slot,
    next: Option<Module>,
}

impl Pending<'_> {
    /// The host must choose a boundary between application calls and
    /// register every outstanding raw borrow. Failure discards this
    /// candidate, leaving all previous entries callable.
    pub fn publish_at_safe_point(mut self) -> Result<u32> {
        let slot = self.slot;
        if slot.borrows.get() != 0 {
            return Err(Error::Busy);
        }
        let mut dispatch = slot.dispatch.try_borrow_mut().map_err(|_| Error::Busy)?;
        if dispatch.current.owners != 0 && dispatch.retired.len() >= slot.budget.retired {
            return Err(Error::Budget);
        }
        let module = self.next.take().ok_or(Error::Stale)?;
        let generation = module.generation;
        // No fallible work follows. The preallocated table cannot grow.
        let old = replace(&mut dispatch.current, Installed { module, owners: 0 });
        let mut usage = slot.usage();
        if old.owners != 0 {
            usage.retired += usage.live;
            usage.retired_count += 1;
            dispatch.retired.push(old);
        }
        usage.live = usage.staged;
        usage.staged = 0;
        slot.usage.set(usage);
        Ok(generation)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.next.is_some() {
            let mut usage = self.slot.usage();
            usage.staged = 0;
            self.slot.usage.set(usage);
        }
    }
}

pub(super) struct Pin<'a> {
    slot: &'a Slot,
    generation: u32,
    bytes: usize,
}

impl Pin<'_> {
    pub(super) fn with<T>(&self, f: impl FnOnce(&Module) -> Result<T>) -> Result<T> {
        // Only internal, non-reentrant numeric calls borrow the table.
        let dispatch = self.slot.dispatch.borrow();
        f(dispatch.locate(self.generation).ok_or(Error::Stale)?)
    }
}

impl Drop for Pin<'_> {
    fn drop(&mut self) {
        let mut dispatch = self.slot.dispatch.borrow_mut();
        let mut usage = self.slot.usage();
        usage.owners -= 1;
        usage.pinned_values -= self.bytes;
        if dispatch.current.module.generation == self.generation {
            dispatch.current.owners -= 1;
        } else if let Some(i) = dispatch
            .retired
            .iter()
            .position(|v| v.module.generation == self.generation)
        {
            let retired = &mut dispatch.retired[i];
            retired.owners -= 1;
            if retired.owners == 0 {
                usage.retired -= retired.module.reserved_bytes();
                usage.retired_count -= 1;
                dispatch.retired.swap_remove(i);
            }
        }
        self.slot.usage.set(usage);
    }
}

/// Binary64 closure bound to the generation active when bind was called.
pub struct Closure<'a> {
    pin: Pin<'a>,
    key: Key,
    bank: Vec<f64>,
}

impl Closure<'_> {
    pub fn generation(&self) -> u32 {
        self.pin.generation
    }

    pub fn call(&self, arguments: &[f64], state: &[f64], frame: &mut [f64]) -> Result<f64> {
        let inputs = Inputs {
            arguments,
            captures: &self.bank,
            state,
        };
        self.pin.with(|module| module.call(self.key, inputs, frame))
    }
}

#[cfg(all(test, feature = "portable-package-builder"))]
mod tests;
