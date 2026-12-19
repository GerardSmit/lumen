//! The fields of class layouts, with those of their bases.
use super::{LayoutId, Module, Type};

impl Module {
    /// The layouts from the root base down to `id`. None when one is missing or they form a cycle.
    pub fn layout_chain(&self, id: LayoutId) -> Option<Vec<LayoutId>> {
        let mut chain = Vec::new();
        let mut next = Some(id);
        while let Some(at) = next {
            if chain.contains(&at) { return None; }
            chain.push(at);
            next = self.layouts.get(at)?.base;
        }
        chain.reverse();
        Some(chain)
    }

    /// Every field of a layout in slot order: the fields of the base come first. Empty when the
    /// layout is malformed, which [`Module::prepare`] rejects.
    pub fn layout_fields(&self, id: LayoutId) -> Vec<&(String, Type)> {
        let chain = self.layout_chain(id).unwrap_or_default();
        chain.into_iter().flat_map(|l| &self.layouts[l].fields).collect()
    }

    /// The slot and type of the field `name` in a layout.
    pub fn field_slot(&self, id: LayoutId, name: &[u8]) -> Option<(usize, Type)> {
        let fields = self.layout_fields(id);
        let slot = fields.iter().position(|(field, _)| field.as_bytes() == name)?;
        Some((slot, fields[slot].1))
    }
}
