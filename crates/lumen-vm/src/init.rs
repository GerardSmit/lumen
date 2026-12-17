//! Per-module (or per-closed-type) initialization on the owner thread.
//!
//! The language adapter decides where to place each call, which bindings
//! are visible during an import cycle, and how to represent an error. This
//! primitive never starts dependencies eagerly. The failure value must be
//! stable while cached, e.g. an adapter-owned rooted exception ID.
use core::cell::Cell;
#[cfg(feature = "aot-init")]
use core::ffi::c_void;

const NEW: u32 = 0;
const RUNNING: u32 = 1;
const DONE: u32 = 2;
const FAILED: u32 = 3;

pub const INVALID: u32 = 0x4c000210;
pub const UNINITIALIZED: u32 = 0x4c000211;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    /// ECMAScript module evaluation or precise CLI type initialization.
    Sticky,
    /// Python removes a failed module from the import cache.
    Retry,
}

/// Zero-initialized storage is valid. An initializer may recursively call a
/// dependency which sees this module in progress. Do not retain an exclusive
/// borrow across the callback or reset a slot during initialization.
#[repr(C)]
#[derive(Default)]
pub struct Guard {
    state: Cell<u32>,
    failure: Cell<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Access {
    Ready,
    Partial,
}

impl Guard {
    pub const fn new() -> Self {
        Self { state: Cell::new(NEW), failure: Cell::new(0) }
    }

    /// Claim initialization without holding a borrow across a scheduler turn.
    /// The caller receiving `None` owns the work and must call [`Guard::finish`]
    /// exactly once, including on failure. During that interval the language
    /// decides whether an observer of `Partial` can proceed or needs to wait.
    pub fn begin(&self, policy: Failure) -> Result<Option<Access>, u32> {
        match self.state.get() {
            DONE => return Ok(Some(Access::Ready)),
            RUNNING => return Ok(Some(Access::Partial)),
            FAILED if policy == Failure::Sticky => return Err(self.failure.get()),
            NEW | FAILED => {}
            _ => return Err(INVALID),
        }
        self.state.set(RUNNING);
        Ok(None)
    }

    /// Publish the owner's result. Zero denotes success. A stale completion
    /// outside an active initialization cannot change a cached result.
    pub fn finish(&self, error: u32) -> Result<Access, u32> {
        if self.state.get() != RUNNING {
            return Err(INVALID);
        }
        self.failure.set(error);
        if error == 0 {
            self.state.set(DONE);
            Ok(Access::Ready)
        } else {
            self.state.set(FAILED);
            Err(error)
        }
    }

    pub fn run(&self, policy: Failure, body: impl FnOnce() -> u32) -> Result<Access, u32> {
        match self.begin(policy)? {
            Some(access) => Ok(access),
            None => self.finish(body()),
        }
    }

    /// The caller checks its *own* binding's initialization bit. A cyclic
    /// module can contain both an initialized and an uninitialized binding.
    pub fn read(&self, initialized: bool) -> Result<(), u32> {
        match self.state.get() {
            FAILED => Err(self.failure.get()),
            DONE | RUNNING if initialized => Ok(()),
            _ => Err(UNINITIALIZED),
        }
    }
}

#[cfg(feature = "aot-init")]
pub type Body = unsafe extern "C" fn(*mut c_void) -> u32;

/// # Safety
/// `guard` points to a zero-initialized, aligned Guard owned by this thread.
/// The context and nonunwinding function remain valid for the entire call.
/// The caller uses the same policy for all accesses to a given guard. On
/// retry, the body starts with fresh language-level storage.
#[cfg(feature = "aot-init")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_initialize(
    guard: *const Guard, retry: u32, body: Option<Body>, context: *mut c_void,
) -> u32 {
    let (Some(guard), Some(body)) = (guard.as_ref(), body) else { return INVALID };
    let policy = match retry {
        0 => Failure::Sticky,
        1 => Failure::Retry,
        _ => return INVALID,
    };
    guard.run(policy, || body(context)).err().unwrap_or(0)
}

/// # Safety
/// See `lumen_v1_initialize`. No pointer is stored by this function.
#[cfg(feature = "aot-init")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_binding(guard: *const Guard, initialized: u32) -> u32 {
    let Some(guard) = guard.as_ref() else { return INVALID };
    guard.read(initialized != 0).err().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_cycle_observes_partial_bindings_and_dependency_order() {
        let a = Guard::new();
        let b = Guard::new();
        let mut order = 0;
        assert_eq!(a.read(false), Err(UNINITIALIZED));
        let result = a.run(Failure::Sticky, || {
            order = 1;
            let dependency = b.run(Failure::Sticky, || {
                order = 10 * order + 2;
                assert_eq!(a.run(Failure::Sticky, || panic!()), Ok(Access::Partial));
                assert_eq!(a.read(true), Ok(()));
                assert_eq!(a.read(false), Err(UNINITIALIZED));
                0
            });
            assert_eq!(dependency, Ok(Access::Ready));
            order = 10 * order + 3;
            0
        });
        assert_eq!(result, Ok(Access::Ready));
        assert_eq!(a.run(Failure::Sticky, || panic!()), Ok(Access::Ready));
        assert_eq!(order, 123);
    }

    #[test]
    fn suspended_owner_publishes_once_and_preserves_retry_policy() {
        let g = Guard::new();
        assert_eq!(g.finish(0), Err(INVALID));
        assert_eq!(g.begin(Failure::Retry), Ok(None));
        assert_eq!(g.run(Failure::Retry, || panic!()), Ok(Access::Partial));
        assert_eq!(g.read(false), Err(UNINITIALIZED));
        assert_eq!(g.finish(19), Err(19));
        assert_eq!(g.finish(0), Err(INVALID));
        assert_eq!(g.read(true), Err(19));
        assert_eq!(g.begin(Failure::Retry), Ok(None));
        assert_eq!(g.begin(Failure::Retry), Ok(Some(Access::Partial)));
        assert_eq!(g.finish(0), Ok(Access::Ready));
        assert_eq!(g.finish(23), Err(INVALID));
        assert_eq!(g.begin(Failure::Retry), Ok(Some(Access::Ready)));

        let sticky = Guard::new();
        assert_eq!(sticky.begin(Failure::Sticky), Ok(None));
        assert_eq!(sticky.finish(47), Err(47));
        assert_eq!(sticky.run(Failure::Sticky, || panic!()), Err(47));
    }

    #[test]
    fn sticky_failure_and_retry() {
        let cli = Guard::new();
        assert_eq!(cli.run(Failure::Sticky, || 23), Err(23));
        assert_eq!(cli.run(Failure::Sticky, || panic!()), Err(23));
        assert_eq!(cli.read(true), Err(23));
        let py = Guard::new();
        assert_eq!(py.run(Failure::Retry, || 17), Err(17));
        assert_eq!(py.run(Failure::Retry, || 0), Ok(Access::Ready));
        assert_eq!(py.run(Failure::Retry, || panic!()), Ok(Access::Ready));
    }
}
