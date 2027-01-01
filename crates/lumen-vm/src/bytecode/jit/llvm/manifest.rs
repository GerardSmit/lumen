//! Target requirements for a completed whole-program lowering.
use super::Compiler;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct RuntimeManifest {
    pub version: u32,
    pub abi: &'static str,
    /// Direct Cargo features of lumen-vm with defaults disabled, including the ABI base.
    pub features: Vec<&'static str>,
    /// Dynamic ABI IDs reachable through direct calls, native values or runtime delegation.
    /// Sorted numerically so equivalent programs share the same dispatcher build.
    pub intrinsics: Vec<u32>,
    /// Optional records the loader must accept, see `aot_abi::dynamic::image_requirements`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<u32>,
    pub requirements: RuntimeRequirements,
}

#[derive(Debug, Serialize)]
pub struct RuntimeRequirements {
    pub heap: bool,
    pub gc: bool,
    pub interpreter: bool,
    pub jit: bool,
}

impl Compiler {
    /// Call after adding the program and before consuming the compiler to emit code.
    /// Heap geometry and additional services required by the host belong to the embedder.
    pub fn runtime_manifest(&self) -> RuntimeManifest {
        let managed = !self.output_only();
        let mut features = self.runtime_features.clone();
        if managed { features.insert("aot-dynamic-base"); }
        RuntimeManifest {
            version: 1,
            abi: if managed { "managed" } else { "output" },
            features: features.into_iter().collect(),
            intrinsics: self.runtime_intrinsics.iter().copied().collect(),
            image: managed.then_some(self.runtime_image),
            requirements: RuntimeRequirements { heap: managed, gc: managed, interpreter: false, jit: false },
        }
    }
}
