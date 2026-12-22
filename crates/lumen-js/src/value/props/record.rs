//! What a native that takes or gives `{x, y, z}` as numbers reads of an object.
use super::Props;

#[cfg(all(test, feature = "embed", feature = "compiler"))]
mod tests;

impl Props {
    #[inline]
    pub(crate) fn float_at(&self, slot: usize) -> Option<f64> {
        let word = self.entries.word(slot)?;
        if self.computed(slot) { None } else { word.as_num() }
    }
}
