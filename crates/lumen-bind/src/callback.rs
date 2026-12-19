//! A script function as a parameter, callable synchronously from every host ([`Callback`]).

use crate::convert::{FromArg, IntoRet};
use crate::desc::Slot;
use crate::host::Host;
use lumen_common::native::{Data, ErrorKind, NativeError, NativeResult};
use core::any::Any;
#[cfg(feature = "std")]
use core::cell::RefCell;
use alloc::{boxed::Box, vec::Vec};

/// Hosts that can call a script function from a native ([`Callback`] parameters).
pub trait CallHost: Host {
    /// Checks that `v` is callable, with the host's own argument error otherwise.
    fn check_callable(cx: &Self::Cx<'_>, v: &Self::Value, at: Slot) -> Result<(), Self::Error>;
    /// `f(*args)`: the first result (hosts with multiple results drop the rest).
    fn call_value(
        ctx: &mut Self::Ctx,
        f: &Self::Value,
        args: Vec<Self::Value>,
    ) -> Result<Self::Value, Self::Error>;
    /// A result as neutral data (an error for values [`Data`] cannot hold).
    fn to_data(ctx: &mut Self::Ctx, v: &Self::Value) -> Result<Data, Self::Error>;
}

/// A function argument the native calls while it runs (a JS function, a Python callable, a
/// Luau function), with neutral arguments and result. An error the script raises propagates
/// out of the native unchanged when the native returns it (`f.call(..)?`).
///
/// A native taking a `Callback` must not also take the host context (`&mut Ctx`): the call
/// needs the context itself.
pub struct Callback<'a> {
    call: Box<dyn Fn(&[Data]) -> NativeResult<Data> + 'a>,
}

impl Callback<'_> {
    pub fn call(&self, args: &[Data]) -> NativeResult<Data> {
        (self.call)(args)
    }
}

#[cfg(feature = "std")]
thread_local! {
    /// The host error a callback raised, while it travels out of the native as a
    /// [`NativeError`] (the host error type is the host's, so it waits here).
    static PENDING: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
}

#[cfg(feature = "std")]
fn with_pending<R>(f: impl FnOnce(&mut Option<Box<dyn Any>>) -> R) -> R {
    PENDING.with(|p| f(&mut p.borrow_mut()))
}

#[cfg(not(feature = "std"))]
struct Pending(core::cell::UnsafeCell<Option<Box<dyn Any>>>);

// SAFETY: no_std hosts run bindings on one thread, so the cell is never accessed concurrently.
#[cfg(not(feature = "std"))]
unsafe impl Sync for Pending {}

#[cfg(not(feature = "std"))]
static PENDING: Pending = Pending(core::cell::UnsafeCell::new(None));

#[cfg(not(feature = "std"))]
fn with_pending<R>(f: impl FnOnce(&mut Option<Box<dyn Any>>) -> R) -> R {
    // SAFETY: single-threaded (see `Pending`); `f` does not re-enter `with_pending`.
    f(unsafe { &mut *PENDING.0.get() })
}

const PENDING_KIND: ErrorKind = ErrorKind::Named("lumen_bind::callback_error");

fn park<H: Host>(e: H::Error) -> NativeError
{
    with_pending(|p| *p = Some(Box::new(e)));
    NativeError::new(PENDING_KIND, "error raised by a callback")
}

/// The host error a callback raised, if `e` carries one.
pub(crate) fn take_pending<H: Host>(e: &NativeError) -> Option<H::Error>
{
    if e.kind != PENDING_KIND {
        return None;
    }
    with_pending(|p| p.take())?.downcast::<H::Error>().ok().map(|b| *b)
}

impl<'a, H: CallHost> FromArg<'a, H> for Callback<'a>
{
    const CALLBACK: bool = true;

    fn from_arg(cx: &'a H::Cx<'_>, v: &'a H::Value, at: Slot) -> Result<Self, H::Error> {
        H::check_callable(cx, v, at)?;
        Ok(Callback {
            call: Box::new(move |args: &[Data]| {
                H::with_ctx(cx, |ctx| {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args {
                        vals.push(<Data as IntoRet<H>>::into_ret(a.clone(), ctx)?);
                    }
                    let r = H::call_value(ctx, v, vals)?;
                    H::to_data(ctx, &r)
                })
                .map_err(park::<H>)
            }),
        })
    }
}
