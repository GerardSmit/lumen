//! Engine configurations for comparing semantics across available tiers.

use lumen_js::{bytecode::Tier, Engine};

#[derive(Clone, Copy, Debug, Default)]
pub enum Mode {
    Interp,
    #[cfg_attr(not(feature = "jit"), default)]
    Bytecode,
    #[cfg(feature = "jit")]
    #[default]
    Hot,
    #[cfg(feature = "jit")]
    Eager,
}

/// Runs `f` with the stack that a program has.
#[allow(dead_code)]
pub fn on_program_stack(f: impl FnOnce() + Send) {
    std::thread::scope(|s| {
        let thread = std::thread::Builder::new().stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE);
        if let Err(e) = thread.spawn_scoped(s, f).unwrap().join() {
            std::panic::resume_unwind(e);
        }
    });
}

impl Mode {
    pub fn engine(self, threshold: u32) -> Engine {
        let mut engine = Engine::new();
        engine.set_tier(match self {
            Self::Interp => Tier::Interp,
            _ => Tier::Bytecode,
        });
        engine.set_tier_threshold(threshold);
        #[cfg(feature = "jit")]
        engine.set_jit_mode(match self {
            Self::Interp | Self::Bytecode => lumen_js::JitMode::Disabled,
            Self::Hot => lumen_js::JitMode::Hot,
            Self::Eager => lumen_js::JitMode::Eager,
        });
        engine
    }
}
