//! Runs a script without the JIT, with functions compiled when they are hot, and with all of them compiled
//! at load.

use super::common::on_stack;
use lumen_common::stack::MAIN_THREAD_STACK_SIZE;
use lumen_luau::{LResult, Runtime, Value};
use lumen_vm::bytecode::jit::JitMode;
use std::sync::{Mutex, PoisonError};

/// `p(...)` adds a line to what the script returns, `short(e)` is an error's text without its place.
const PRE: &str = r##"local out = {}
local function p(...) local t = {} for i = 1, select("#", ...) do t[i] = tostring((select(i, ...))) end out[#out + 1] = table.concat(t, " ") end
local function short(e) return (tostring(e):gsub("^[^:]*:", "")) end
"##;
const POST: &str = r#"
return table.concat(out, "\n")
"#;

#[derive(Clone, Copy, Debug)]
enum Mode {
    Off,
    Hot,
    AtLoad,
}

/// The JIT mode is of the process, so one script runs at a time.
static JIT: Mutex<()> = Mutex::new(());

pub fn plain(rt: &mut Runtime, source: &str) -> LResult<Value> {
    rt.load(source.as_bytes(), "=test")
}

/// Run the script that `load` loads in every mode and compare its lines with what the reference printed.
#[track_caller]
pub fn each_mode(source: &str, want: &str, load: impl Fn(&mut Runtime, &str) -> LResult<Value> + Copy + Send + 'static) {
    let source = format!("{PRE}{source}{POST}");
    let _jit = JIT.lock().unwrap_or_else(PoisonError::into_inner);
    for mode in [Mode::Off, Mode::Hot, Mode::AtLoad] {
        JitMode::set_process_default(match mode {
            Mode::Off => Some(JitMode::Off),
            Mode::Hot => Some(JitMode::On),
            Mode::AtLoad => None,
        });
        let source = source.clone();
        let got = on_stack(MAIN_THREAD_STACK_SIZE, move || {
            let mut rt = Runtime::new();
            #[cfg(feature = "jit")]
            {
                rt.native_all = matches!(mode, Mode::AtLoad);
            }
            let main = load(&mut rt, &source).unwrap_or_else(|e| panic!("{}", e.message()));
            match rt.run_main(main, &[]).unwrap_or_else(|e| panic!("{mode:?}: {}", e.message())).as_slice() {
                [Value::Str(s)] => String::from_utf8_lossy(s).into_owned(),
                other => panic!("{mode:?}: {other:?}"),
            }
        });
        JitMode::set_process_default(None);
        assert_eq!(got, want, "{mode:?}");
    }
}
