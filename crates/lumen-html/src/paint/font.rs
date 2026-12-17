//! Platform-independent painter and shaper contract. The shaping engine and
//! font files are optional and live in lumen-html-text.
use super::{FontSpec, ShapedRun, TextShaper};
use alloc::vec::Vec;

/// Rasterization access for glyphs produced by a shaper.
///
/// A face value of zero is the compatibility path for a provider with one default face. Shapers
/// that select among multiple faces put each selected face's stable identity on the glyph.
pub trait RasterFont: TextShaper {
    fn rasterize_glyph(&self, face: u64, id: u16, size: f32)
        -> Result<GlyphCoverage, &'static str>;

    fn shape_canvas_text(
        &self,
        text: &str,
        size: f32,
        rtl: bool,
        font: &FontSpec,
        options: &CanvasTextOptions,
    ) -> Result<ShapedRun, &'static str>;

    /// Returns the native vector outline used for stroked Canvas text.
    fn outline_glyph(&self, face: u64, id: u16, size: f32) -> Result<GlyphOutline, &'static str>;

    /// Resolve a glyph face value to the stable identity used by raster caches.
    fn face_key(&self, face: u64) -> Result<u64, &'static str>;
}

/// A surface can paint shapes and images without a font engine. Keep the
/// CSS em box for layout, but never claim to have shaped or drawn glyphs.
pub struct NoFonts;

impl TextShaper for NoFonts {
    fn shape(&self, text: &str, _: f32) -> Result<ShapedRun, ()> {
        if !text.is_empty() { return Err(()); }
        Ok(ShapedRun { glyphs: Default::default(), width: 0.0 })
    }

    fn ascent(&self, size: f32) -> f32 { 0.8 * size }
    fn line_height(&self, size: f32) -> f32 { size }
}

impl RasterFont for NoFonts {
    fn rasterize_glyph(&self, _: u64, _: u16, _: f32) -> Result<GlyphCoverage, &'static str> {
        Err("text rendering unavailable")
    }

    fn shape_canvas_text(
        &self, text: &str, size: f32, _: bool, _: &FontSpec, _: &CanvasTextOptions,
    ) -> Result<ShapedRun, &'static str> {
        self.shape(text, size).map_err(|_| "text rendering unavailable")
    }

    fn outline_glyph(&self, _: u64, _: u16, _: f32) -> Result<GlyphOutline, &'static str> {
        Err("text rendering unavailable")
    }

    fn face_key(&self, _: u64) -> Result<u64, &'static str> {
        Err("text rendering unavailable")
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CanvasFontKerning {
    #[default]
    Auto,
    Normal,
    None,
}

pub use super::FontVariantCaps as CanvasFontVariantCaps;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CanvasTextRendering {
    #[default]
    Auto,
    OptimizeSpeed,
    OptimizeLegibility,
    GeometricPrecision,
}

/// Canvas text controls shared by shaping, measurement, and raster backends.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CanvasTextOptions {
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub font_kerning: CanvasFontKerning,
    pub font_variant_caps: CanvasFontVariantCaps,
    pub text_rendering: CanvasTextRendering,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlyphOutlineCommand {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CurveTo(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlyphOutline {
    pub commands: Vec<GlyphOutlineCommand>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GlyphCoverage {
    pub x_min: i32,
    pub y_min: i32,
    pub width: usize,
    pub height: usize,
    pub alpha: Vec<u8>,
}
