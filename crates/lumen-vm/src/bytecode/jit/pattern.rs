//! Machine code for the patterns of `lumen_common::regex`, for every language that matches with them.

mod emit;
#[cfg(test)]
mod tests;

use super::{dump_target, generate, log, log_enabled, JitMode};
use emit::Links;
use crate::exec::native::{self, Loaded, Payload};
use lumen_codegen::opt::OptLevel;
use lumen_common::regex::form::Form;
use lumen_common::regex::native::{Entry, Maker, Native, Width};
use std::cell::OnceCell;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// The steps a pattern takes without code before it gets some.
const STEPS: u32 = 1000;

/// What makes the code of the patterns of a program that is compiled as `mode` says.
pub fn maker(mode: JitMode) -> Option<Maker> {
    Some(match mode {
        _ if !native::has_backend() => return None,
        JitMode::Off | JitMode::LeafLoops | JitMode::AotOnly => return None,
        JitMode::Eager => Maker { make: make_now, steps: 0 },
        JitMode::Background if native::worker::available() => Maker { make: make_there, steps: STEPS },
        JitMode::On | JitMode::Background | JitMode::Traces => Maker { make: make_now, steps: STEPS },
    })
}

/// What a compile leaves. The code knows where the sets of the form are.
struct Made {
    payload: Payload,
    tables: Box<[u8]>,
    form: Box<Form>,
}

fn config() -> native::Config {
    native::config(16, None, native::wasm_host())
}

fn compile(form: Box<Form>, width: Width) -> Result<Made, String> {
    let start = Instant::now();
    let (func, tables) = emit::build(&form, width, &Links { helpers: 0, tables: None })?;
    let (insts, built) = (func.insts.len(), start.elapsed());
    let name = if dump_target().is_some() { "pattern" } else { "" };
    let payload = generate(func, &config(), name, OptLevel::Fast, false, &|| true)?;
    if log_enabled() {
        let bytes = native::code_bytes(&payload).len();
        let (built, all) = (built.as_micros(), start.elapsed().as_micros());
        log(format_args!("pattern: {insts} instructions built in {built} us, {bytes} bytes in {} us", all - built));
    }
    Ok(Made { payload, tables, form })
}

/// The function for the pattern `form` in a program that is compiled ahead of time, and its tables. The code has them
/// under the symbol `tables`, and calls the helpers of the runtime by the ids of `helpers`: `native::grow` and
/// `native::poll`, one after the other.
#[cfg(feature = "aot-dynamic-lowering")]
pub(in crate::bytecode::jit) fn ahead(form: &Form, width: Width, helpers: u32, tables: u32) -> Result<(lumen_codegen::Function, Box<[u8]>), String> {
    emit::build(form, width, &Links { helpers: helpers - emit::GROW, tables: Some(tables) })
}

/// The code of a pattern where it runs.
struct Code {
    entry: Entry,
    tables: Box<[u8]>,
    _form: Box<Form>,
    _loaded: Loaded,
}

fn load(made: Made, width: Width) -> Result<Code, String> {
    let loaded = native::load(made.payload, &config(), &|id, _| emit::helper(id, width), &mut |_| false)?;
    // SAFETY: the function was built with this signature.
    let entry = unsafe { std::mem::transmute::<usize, Entry>(loaded.entry) };
    Ok(Code { entry, tables: made.tables, _form: made.form, _loaded: loaded })
}

/// Where a compile leaves its result.
type Place = OnceLock<Mutex<Option<Result<Made, String>>>>;

struct Pattern {
    width: Width,
    made: Arc<Place>,
    code: OnceCell<Option<Code>>,
}

impl Native for Pattern {
    fn ready(&self) -> Option<Option<(Entry, *const u8)>> {
        if self.code.get().is_none() {
            let made = self.made.get()?.lock().unwrap_or_else(PoisonError::into_inner).take()?;
            let code = made.and_then(|made| load(made, self.width));
            if let (Err(e), true) = (&code, log_enabled()) {
                log(format_args!("pattern: not compiled: {e}"));
            }
            let _ = self.code.set(code.ok());
        }
        Some(self.code.get()?.as_ref().map(|c| (c.entry, c.tables.as_ptr())))
    }
}

fn make_now(form: Form, width: Width) -> Option<Box<dyn Native>> {
    let made = Arc::new(Place::from(Mutex::new(Some(compile(Box::new(form), width)))));
    Some(Box::new(Pattern { width, made, code: OnceCell::new() }))
}

fn make_there(form: Form, width: Width) -> Option<Box<dyn Native>> {
    let made = Arc::new(Place::new());
    let (to, form) = (made.clone(), Box::new(form));
    let job = move || {
        let _ = to.set(Mutex::new(Some(compile(form, width))));
    };
    if let Err(job) = native::worker::send(Box::new(job), 0) {
        job();
    }
    Some(Box::new(Pattern { width, made, code: OnceCell::new() }))
}
