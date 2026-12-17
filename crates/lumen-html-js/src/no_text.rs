//! CSS can still resolve font-independent lengths and media queries. There
//! is no font registry to initialize or consult in this configuration.
use super::{DomRealm, OpResult, Rc};
use lumen_html::paint::NoFonts;

pub(crate) type CanvasFontSource = NoFonts;

pub(crate) fn realm_font_source(_: &Rc<DomRealm>) -> OpResult<CanvasFontSource> {
    Ok(NoFonts)
}

pub(crate) fn initialized_realm_font_source(_: &Rc<DomRealm>) -> OpResult<Option<CanvasFontSource>> {
    Ok(None)
}
