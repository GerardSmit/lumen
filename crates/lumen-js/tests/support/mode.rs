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
