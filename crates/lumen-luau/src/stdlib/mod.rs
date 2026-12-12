//! The standard library, every native declared through `lumen_bind`.
//!
//! Not here (they need the dispatch loop): `pcall`, `xpcall`, `coroutine.*`, `getfenv` /
//! `setfenv`, `debug.*`, `os.*`, `require`, `loadstring`. What the loop has to provide for them:
//! - `pcall(f, ...)`: a protected boundary that catches the `LuauError` of `Runtime::call_into`,
//!   unwinds the frames above it and returns `false, err.value`; yielding across it needs a
//!   continuation frame (Luau's `luaB_pcallcont`).
//! - `xpcall(f, h, ...)`: as `pcall`, but runs `h(err)` at the error point, before unwinding (so
//!   `debug.traceback` sees the failing frames); an error inside `h` is `"error in error
//!   handling"`.
//! - `coroutine.*`: a frame stack per `ObjKind::Thread` (`lumen_vm` exec coroutines) with
//!   resume / yield, status, `wrap` (errors propagate with position), `isyieldable`, `running`
//!   and `close`.
//! - `error(msg, level)` positions: `Runtime::where_hook`.

#[allow(clippy::module_inception)]
pub mod base;
#[allow(clippy::module_inception)]
pub mod bit32;
#[allow(clippy::module_inception)]
pub mod buffer;
#[allow(clippy::module_inception)]
pub mod math;
pub mod pack;
#[allow(clippy::module_inception)]
pub mod string;
pub mod table;
#[allow(clippy::module_inception)]
pub mod utf8;
#[allow(clippy::module_inception)]
pub mod vector;

use crate::bind::{install_module, Luau};
use crate::error::LResult;
use crate::obj::{new_native, table_mut};
use crate::runtime::Runtime;
use crate::value::Value;
use lumen_bind::Host;

/// Open the base library: its functions as globals, `_G`, `_VERSION`, and the generators
/// `pairs` / `ipairs` return.
pub fn open_base(rt: &mut Runtime) -> LResult<()> {
    install_module::<base::base::Module>(rt, None)?;
    rt.set_global("_G", Value::Table(rt.globals.clone()));
    rt.set_global("_VERSION", Value::str("Luau"));
    let next = rt.get_global("next");
    let inext = new_native("inext", Luau::entry::<base::inext::Op>(), Vec::new());
    let mut reg = table_mut(&rt.registry);
    reg.set_str("next", next);
    reg.set_str("inext", inext);
    Ok(())
}

/// Open every library this crate provides.
pub fn open_all(rt: &mut Runtime) {
    let r: LResult<()> = (|| {
        open_base(rt)?;
        string::open(rt)?;
        math::open(rt)?;
        install_module::<bit32::bit32::Module>(rt, Some("bit32"))?;
        install_module::<table::table_lib::Module>(rt, Some("table"))?;
        install_module::<utf8::utf8::Module>(rt, Some("utf8"))?;
        install_module::<buffer::buffer::Module>(rt, Some("buffer"))?;
        vector::open(rt)?;
        Ok(())
    })();
    if let Err(e) = r {
        panic!("opening the Luau standard library failed: {e}");
    }
}
