//! Calling conventions internal to one LLVM module. No exported C ABI type
//! depends on a host CPU or on a backend's aggregate classification.
use super::Module;
use lumen_codegen::ir::{Signature, Type};

#[derive(Clone, Default)]
pub(super) struct Abi {
    pub pointers: Vec<usize>,
    pub align: std::collections::BTreeMap<usize, u32>,
    pub pointer_result: Option<u32>,
    /// Disjoint ranges of scalar arguments packed into one LLVM register.
    pub packs: Vec<(usize, usize)>,
    pub vector_return: bool,
}

impl Abi {
    pub fn private(
        module: &Module,
        sig: &Signature,
        pointers: &[usize],
        values: &[(usize, usize)],
    ) -> Result<Self, String> {
        let simd = module.register_vectors();
        let mut abi = Abi {
            pointers: pointers.to_vec(),
            vector_return: simd && vector(&sig.results),
            ..Self::default()
        };
        let mut end = 0;
        for &(start, count) in values {
            if count == 0 || start < end || start > sig.params.len() || count > sig.params.len() - start
                || pointers.iter().any(|i| (start..start + count).contains(i))
            {
                return Err("invalid or overlapping LLVM value parameter".into());
            }
            end = start + count;
            if simd {
                let lanes = &sig.params[start..end];
                if vector(lanes) {
                    abi.packs.push((start, count));
                } else if count > 4 && count.is_multiple_of(4)
                    && lanes.chunks_exact(4).all(vector)
                {
                    for i in (start..end).step_by(4) {
                        abi.packs.push((i, 4));
                    }
                }
            }
        }
        Ok(abi)
    }

    /// The physical argument index and, for packed arguments, its lane.
    pub fn argument(&self, index: usize) -> (u32, Option<u64>) {
        let mut physical = index;
        for &(start, len) in &self.packs {
            if index < start {
                break;
            }
            if index < start + len {
                let lane = index - start;
                return ((physical - lane) as u32, Some(lane as u64));
            }
            physical -= len - 1;
        }
        (physical as u32, None)
    }
}

fn vector(types: &[Type]) -> bool {
    (2..=4).contains(&types.len())
        && types.iter().all(|t| *t == types[0])
        && types[0].bits() * types.len() as u32 <= 128
}
