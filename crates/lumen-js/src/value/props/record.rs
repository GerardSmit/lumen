//! What a native that takes or gives `{x, y, z}` as numbers reads of an object.
use super::Props;

#[cfg(all(test, feature = "embed", feature = "compiler"))]
mod tests;

impl Props {
    #[inline]
    pub(crate) fn float_at(&self, slot: usize) -> Option<f64> {
        self.data_packed(slot)?.as_num()
    }
}
