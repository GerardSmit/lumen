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
    /// A result as a number, by the conversion that the arithmetic of the language does.
    fn number(ctx: &mut Self::Ctx, v: &Self::Value) -> Result<f64, Self::Error>;
    /// Whether the language takes a result for true.
    fn truth(ctx: &mut Self::Ctx, v: &Self::Value) -> Result<bool, Self::Error>;
}

/// The arguments of a [`Callback`]: a slice of [`Data`], or a tuple of values with types.
pub trait CallArgs {
    fn count(&self) -> usize;
    fn each(&self, give: &mut dyn FnMut(Data));
}

impl CallArgs for [Data] {
    fn count(&self) -> usize { self.len() }
    fn each(&self, give: &mut dyn FnMut(Data)) { self.iter().cloned().for_each(give) }
}

macro_rules! call_args {
    ($($($name:ident $at:tt)*;)+) => {$(
        impl<$($name: Into<Data> + Clone),*> CallArgs for ($($name,)*) {
            fn count(&self) -> usize { <[usize]>::len(&[$($at),*]) }
            #[allow(unused_variables)]
            fn each(&self, give: &mut dyn FnMut(Data)) { $(give(self.$at.clone().into());)* }
        }
    )+};
}
call_args! { ; A 0; A 0 B 1; A 0 B 1 C 2; A 0 B 1 C 2 D 3; }

/// What a [`Callback`] gives back: [`Data`], `f64` ([`CallHost::number`]), `bool` ([`CallHost::truth`]), or `()` for a
/// result nobody looks at.
pub trait CallResult: Sized {
    fn of<H: CallHost>(ctx: &mut H::Ctx, v: &H::Value) -> Result<Self, H::Error>;
}

impl CallResult for Data {
    fn of<H: CallHost>(ctx: &mut H::Ctx, v: &H::Value) -> Result<Self, H::Error> {
        H::to_data(ctx, v)
    }
}
impl CallResult for f64 {
    fn of<H: CallHost>(ctx: &mut H::Ctx, v: &H::Value) -> Result<Self, H::Error> {
        H::number(ctx, v)
    }
}
impl CallResult for bool {
    fn of<H: CallHost>(ctx: &mut H::Ctx, v: &H::Value) -> Result<Self, H::Error> {
        H::truth(ctx, v)
    }
}
impl CallResult for () {
    fn of<H: CallHost>(_: &mut H::Ctx, _: &H::Value) -> Result<Self, H::Error> {
        Ok(())
    }
}

/// A function argument the native calls while it runs (a JS function, a Python callable, a
/// Luau function), with neutral arguments and result. An error the script raises propagates
/// out of the native unchanged when the native returns it (`f.call(..)?`).
///
/// `Callback<'_, (f64, u32), f64>` has arguments and a result with types; `f.call((x, i))?` is then a number.
/// `#[op(inline)]` needs those.
///
/// A native taking a `Callback` must not also take the host context (`&mut Ctx`): the call
/// needs the context itself.
pub struct Callback<'a, A: ?Sized = [Data], R = Data> {
    call: Box<dyn Fn(&A) -> NativeResult<R> + 'a>,
}

impl<'a, A: ?Sized, R> Callback<'a, A, R> {
    /// A callback that is a Rust closure, for a call of the native from Rust.
    pub fn new(call: impl Fn(&A) -> NativeResult<R> + 'a) -> Self {
        Self { call: Box::new(call) }
    }
}

impl Callback<'_> {
    pub fn call(&self, args: &[Data]) -> NativeResult<Data> {
        (self.call)(args)
    }
}

impl<A: CallArgs, R> Callback<'_, A, R> {
    pub fn call(&self, args: A) -> NativeResult<R> {
        (self.call)(&args)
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

impl<'a, H: CallHost, A: CallArgs + ?Sized + 'a, R: CallResult + 'a> FromArg<'a, H> for Callback<'a, A, R>
{
    const CALLBACK: bool = true;

    fn from_arg(cx: &'a H::Cx<'_>, v: &'a H::Value, at: Slot) -> Result<Self, H::Error> {
        H::check_callable(cx, v, at)?;
        Ok(Callback {
            call: Box::new(move |args: &A| {
                H::with_ctx(cx, |ctx| {
                    let (mut vals, mut failed) = (Vec::with_capacity(args.count()), None);
                    args.each(&mut |a| match <Data as IntoRet<H>>::into_ret(a, ctx) {
                        Ok(a) => vals.push(a),
                        Err(e) => { failed.get_or_insert(e); }
                    });
                    if let Some(e) = failed { return Err(e); }
                    let r = H::call_value(ctx, v, vals)?;
                    R::of::<H>(ctx, &r)
                })
                .map_err(park::<H>)
            }),
        })
    }
}
