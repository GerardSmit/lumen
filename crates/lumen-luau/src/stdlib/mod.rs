//! The standard library, every native declared through `lumen_bind`. `pcall` and `xpcall` are
//! built-in bytecode (`lang`), so coroutines yield across them; `coroutine`, `debug` and the
//! environment functions (`env`) work on the dispatch loop's threads and frames.

#[allow(clippy::module_inception)]
pub mod base;
#[allow(clippy::module_inception)]
pub mod bit32;
#[allow(clippy::module_inception)]
pub mod buffer;
pub mod coroutine;
pub mod debug;
pub mod env;
pub mod lua;
pub mod os;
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
    let inext = new_native("inext", Luau::entry::<base::inext::Op>().call, Vec::new());
    rt.next_fn = next.as_obj().cloned();
    rt.inext_fn = inext.as_obj().cloned();
    let mut reg = table_mut(&rt.registry);
    reg.set_str("next", next);
    reg.set_str("inext", inext);
    drop(reg);
    crate::lang::open_protected(rt);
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
        install_module::<env::env::Module>(rt, None)?;
        install_module::<coroutine::coroutine::Module>(rt, Some("coroutine"))?;
        crate::lang::open_coroutine(rt);
        install_module::<debug::debug::Module>(rt, Some("debug"))?;
        install_module::<os::os::Module>(rt, Some("os"))?;
        install_module::<crate::class::classlib::Module>(rt, Some("class"))?;
        vector::open(rt)?;
        Ok(())
    })();
    if let Err(e) = r {
        panic!("opening the Luau standard library failed: {e}");
    }
}
