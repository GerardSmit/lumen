//! Platform and document fonts shared by CSS layout and Canvas.
use super::*;
use lumen_html::paint::{CanvasTextOptions, FontSpec, FontStyle, RasterFont, TextShaper};
use lumen_html_text::{FontProvider, FontSet, RegisteredFont};
use std::{cell::RefCell, ops::Deref, rc::Rc, sync::{Arc, OnceLock}};
#[cfg(feature = "image")]
use lumen_html_image::canvas::TextSource;

static CANVAS_FONTS: OnceLock<FontSet> = OnceLock::new();

pub(crate) enum CanvasFontSource {
    Static(&'static FontSet),
    Realm(Rc<FontSet>, Option<font_loading::WeakFontRealm>,RefCell<Rc<FontSet>>,RenderFontFallback),
}

impl Deref for CanvasFontSource {
    type Target = FontSet;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(fonts) => fonts,
            Self::Realm(fonts, _,_,_) => fonts,
        }
    }
}

pub(crate) enum RenderFontFallback {
    Static(&'static FontSet),
    Owned(Arc<FontSet>),
}
impl Deref for RenderFontFallback {
    type Target=FontSet;
    fn deref(&self)->&FontSet {match self {Self::Static(fonts)=>fonts,Self::Owned(fonts)=>fonts}}
}

impl CanvasFontSource {
    fn realm(fonts:Rc<FontSet>,owner:font_loading::WeakFontRealm,fallback:RenderFontFallback)->Self {
        owner.attach_display_owner();
        Self::Realm(fonts.clone(),Some(owner),RefCell::new(fonts),fallback)
    }

    fn refresh_fonts(&self)->Result<(), &'static str> {
        if let Self::Realm(_,Some(owner),current,fallback)=self {
            if let Some(fonts)=owner.refresh_render_font_set(fallback)? {
                if !Rc::ptr_eq(&fonts,&current.borrow()) {*current.borrow_mut()=fonts;}
            }
        }
        Ok(())
    }
    /// The font set a draw issued now uses, for operations that draw later.
    #[cfg(feature = "image")]
    pub(super) fn text_source(&self)->TextSource {
        let _=self.refresh_fonts();
        match self {
            Self::Static(fonts)=>TextSource::Static(*fonts),
            Self::Realm(_,_,current,_)=>TextSource::Shared(current.borrow().clone()),
        }
    }
    fn visit_fonts<R>(&self,visit:impl FnOnce(&FontSet)->R)->R {
        match self {Self::Static(fonts)=>visit(fonts),Self::Realm(_,_,current,_)=>visit(&current.borrow())}
    }
    fn with_fonts<R>(&self,visit:impl FnOnce(&FontSet)->R)->R {
        let _=self.refresh_fonts();self.visit_fonts(visit)
    }
    fn with_fonts_checked<R>(&self,visit:impl FnOnce(&FontSet)->R)->Result<R,&'static str> {
        self.refresh_fonts()?;Ok(self.visit_fonts(visit))
    }

    fn request_metric_font(&self,spec:&FontSpec) {
        if let Self::Realm(_,Some(owner),_,_)=self {owner.request_metric_font(spec);}
    }

    #[cfg(feature = "image")]
    pub(super) fn queue_demand_task(&self,ctx:&mut Ctx)->OpResult<()> {
        if let Self::Realm(_,Some(owner),_,_)=self {owner.queue_demand_task(ctx)?;}
        Ok(())
    }

    fn request_rendered_font(&self,text:&str,size:f32,spec:&FontSpec)->Result<(), &'static str> {
        if size.is_finite() && size>0.0 {
            if let Self::Realm(_,Some(owner),_,_)=self {owner.request_rendered_font(spec,text)?;}
        }
        Ok(())
    }

}

impl TextShaper for CanvasFontSource {
    fn glyph_cell_bounds(&self,face:u64,id:u16,size:f32)->Option<lumen_html::paint::Rect> {self.with_fonts(|fonts|fonts.glyph_cell_bounds(face,id,size))}
    fn first_available_font_metric(&self, spec: &FontSpec, metric: lumen_html::paint::FontMetric) -> Option<Option<f32>> {
        self.request_metric_font(spec);
        self.with_fonts(|fonts| fonts.first_available_font_metric(spec, metric))
    }
    fn generation(&self)->u64 {self.with_fonts(|fonts|fonts.generation())}
    fn glyph_ink_bounds(&self,glyph:&lumen_html::paint::Glyph,size:f32)->Option<lumen_html::paint::Rect> {self.with_fonts(|fonts|fonts.glyph_ink_bounds(glyph,size))}
    fn shape(&self,text:&str,size:f32)->Result<lumen_html::paint::ShapedRun,()> {self.request_rendered_font(text,size,&FontSpec::default()).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape(text,size)).map_err(|_|())?}
    fn shape_directional(&self,text:&str,size:f32,rtl:bool)->Result<lumen_html::paint::ShapedRun,()> {self.request_rendered_font(text,size,&FontSpec::default()).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_directional(text,size,rtl)).map_err(|_|())?}
    fn shape_styled(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec)->Result<lumen_html::paint::ShapedRun,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_styled(text,size,rtl,spec)).map_err(|_|())?}
    fn shape_resolved(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec)->Result<lumen_html::paint::ShapedRun,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_resolved(text,size,rtl,spec)).map_err(|_|())?}
    fn shape_styled_with_cluster_advances(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec)->Result<Option<lumen_html::paint::ShapedRunWithClusterAdvances>,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_styled_with_cluster_advances(text,size,rtl,spec)).map_err(|_|())?}
    fn shape_resolved_with_cluster_advances(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec)->Result<Option<lumen_html::paint::ShapedRunWithClusterAdvances>,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_resolved_with_cluster_advances(text,size,rtl,spec)).map_err(|_|())?}
    fn shape_styled_context(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec,language:Option<&str>)->Result<lumen_html::paint::ShapedRun,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_styled_context(text,size,rtl,spec,language)).map_err(|_|())?}
    fn shape_resolved_context(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec,language:Option<&str>)->Result<lumen_html::paint::ShapedRun,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_resolved_context(text,size,rtl,spec,language)).map_err(|_|())?}
    fn shape_resolved_context_with_cluster_advances(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec,language:Option<&str>)->Result<Option<lumen_html::paint::ShapedRunWithClusterAdvances>,()> {self.request_rendered_font(text,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_resolved_context_with_cluster_advances(text,size,rtl,spec,language)).map_err(|_|())?}
    fn shape_resolved_segment_with_cluster_advances(&self,text:&str,source:std::ops::Range<usize>,size:f32,rtl:bool,spec:&FontSpec,language:Option<&str>)->Result<Option<lumen_html::paint::ShapedRunWithClusterAdvances>,()> {let piece=text.get(source.clone()).ok_or(())?;self.request_rendered_font(piece,size,spec).map_err(|_|())?;self.with_fonts_checked(|fonts|fonts.shape_resolved_segment_with_cluster_advances(text,source,size,rtl,spec,language)).map_err(|_|())?}
    fn ascent(&self,size:f32)->f32 {self.with_fonts(|fonts|fonts.ascent(size))}
    fn line_height(&self,size:f32)->f32 {self.with_fonts(|fonts|fonts.line_height(size))}
    fn underline_metrics(&self,size:f32)->(f32,f32) {self.with_fonts(|fonts|fonts.underline_metrics(size))}
    fn strike_metrics(&self,size:f32)->(f32,f32) {self.with_fonts(|fonts|fonts.strike_metrics(size))}
    fn ascent_styled(&self,size:f32,spec:&FontSpec)->f32 {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.ascent_styled(size,spec))}
    fn line_height_styled(&self,size:f32,spec:&FontSpec)->f32 {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.line_height_styled(size,spec))}
    fn normal_line_height_styled(&self,size:f32,spec:&FontSpec)->f32 {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.normal_line_height_styled(size,spec))}
    fn underline_metrics_styled(&self,size:f32,spec:&FontSpec)->(f32,f32) {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.underline_metrics_styled(size,spec))}
    fn strike_metrics_styled(&self,size:f32,spec:&FontSpec)->(f32,f32) {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.strike_metrics_styled(size,spec))}
    fn primary_character_widths_styled(&self,size:f32,spec:&FontSpec)->Option<lumen_html::paint::PrimaryCharacterWidths> {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.primary_character_widths_styled(size,spec))}
    fn font_unit_metrics_styled(&self,size:f32,spec:&FontSpec,vertical:bool,upright_zero:bool)->lumen_html::paint::FontUnitMetrics {
        self.request_metric_font(spec);
        self.with_fonts(|fonts|fonts.font_unit_metrics_styled(size,spec,vertical,upright_zero))
    }
    fn font_relative_metrics_styled(&self,size:f32,spec:&FontSpec)->lumen_html::paint::FontRelativeMetrics {self.request_metric_font(spec);self.with_fonts(|fonts|fonts.font_relative_metrics_styled(size,spec))}
}

impl FontProvider for CanvasFontSource {
    fn first_available_metric(&self,font:&FontSpec,metric:lumen_html::paint::FontMetric)->Option<f32> {
        self.request_metric_font(font);self.with_fonts(|fonts|fonts.first_available_metric(font,metric))
    }
    fn registrations(&self)->Option<Vec<lumen_html_text::FontRegistration>> {self.with_fonts(|fonts|fonts.registrations())}
    fn shape_cache_stats(&self)->lumen_html_text::ShapeCacheStats {self.with_fonts(|fonts|fonts.shape_cache_stats())}
}

impl RasterFont for CanvasFontSource {
    fn rasterize_glyph(&self,face:u64,id:u16,size:f32)->Result<lumen_html_text::GlyphCoverage, &'static str> {self.with_fonts_checked(|fonts|fonts.rasterize_glyph(face,id,size)).and_then(|result|result)}
    fn outline_glyph(&self,face:u64,id:u16,size:f32)->Result<lumen_html_text::GlyphOutline, &'static str> {self.with_fonts_checked(|fonts|fonts.outline_glyph(face,id,size)).and_then(|result|result)}
    fn face_key(&self,face:u64)->Result<u64, &'static str> {self.with_fonts_checked(|fonts|fonts.face_key(face)).and_then(|result|result)}
    fn shape_canvas_text(&self,text:&str,size:f32,rtl:bool,spec:&FontSpec,options:&CanvasTextOptions)->Result<lumen_html::paint::ShapedRun, &'static str> {
        self.request_rendered_font(text,size,spec)?;
        self.with_fonts_checked(|fonts|fonts.shape_canvas_text(text,size,rtl,spec,options)).and_then(|result|result)
    }
}

#[cfg(feature = "image")]
pub(super) fn canvas_node_font_source(ctx:&mut Ctx,realm:Option<&Rc<DomRealm>>,node:Option<NodeId>)->OpResult<CanvasFontSource> {
    if let (Some(realm),Some(node))=(realm,node) {
        let (owner,_)=realm.resolve_adopted_node(node);
        canvas_font_source(ctx,Some(&owner))
    } else {canvas_font_source(ctx,realm)}
}

#[cfg(feature = "image")]
fn canvas_font_source(ctx: &mut Ctx, realm: Option<&Rc<DomRealm>>) -> OpResult<CanvasFontSource> {
    let Some(realm) = realm else {
        if let Some(worker) = ctx.op_state().get::<Rc<font_loading::WorkerFontContext>>().cloned() {
            let fonts = worker.canvas_font_set(default_fonts()?)
                .map_err(|error| OpError::new("InvalidStateError", error))?;
            return Ok(CanvasFontSource::realm(fonts,font_loading::WeakFontRealm::Worker(Rc::downgrade(&worker)),RenderFontFallback::Static(default_fonts()?)));
        }
        return Ok(CanvasFontSource::Static(default_fonts()?));
    };
    realm_font_source(realm)
}

pub(crate) fn realm_font_source(realm: &Rc<DomRealm>) -> OpResult<CanvasFontSource> {
    if !realm
        .font_loading
        .has_canvas_font_source()
        .map_err(|error| OpError::new("InvalidStateError", error))?
    {
        let source=CanvasFontSource::Static(default_fonts()?);
        realm.font_loading.canvas_font_source_initialized.set(true);
        return Ok(source);
    }
    let key = {
        let mut session = realm.session.borrow_mut();
        let generation = session.font_face_generation().map_err(|error| {
            OpError::new("InvalidStateError", format!("font stylesheet: {error:?}"))
        })?;
        (generation, session.media_environment())
    };
    if realm.font_loading.canvas_css_key.get() != Some(key) {
        let css_faces = {
            let mut session = realm.session.borrow_mut();
            let environment = session.media_environment();
            let mut faces = session.font_faces().map_err(|error| {
                OpError::new("InvalidStateError", format!("font stylesheet: {error:?}"))
            })?;
            faces.retain(|face| face.applies(environment));
            faces
        };
        realm.font_loading.replace_document_css_faces(&css_faces)?;
        realm.font_loading.canvas_css_key.set(Some(key));
    }
    let document_base = realm.base_url();
    let descriptor_query = {
        let mut session = realm.session.borrow_mut();
        let root = session.document().root();
        session.query_container_context(root).map_err(|error| OpError::new("InvalidStateError", format!("font descriptor query context: {error:?}")))?
    };
    let installed=realm.font_loading.render_fallback.borrow().clone();
    let fallback = match installed {
        Some(fonts) => RenderFontFallback::Owned(fonts),
        None => RenderFontFallback::Static(default_fonts()?),
    };
    let fonts = realm.font_loading
        .canvas_font_set_with_query(&fallback, &document_base, descriptor_query)
        .map_err(|error| OpError::new("InvalidStateError", error))?;
    realm.font_loading.canvas_font_source_initialized.set(true);
    Ok(CanvasFontSource::realm(fonts, font_loading::WeakFontRealm::Document(Rc::downgrade(realm)), fallback))
}

/// Host renderers may supply their existing platform registry and an already
/// captured document view without re-entering the Session during shaping.
pub(crate) fn render_font_source_from_snapshot(realm:&Rc<DomRealm>,fallback:Arc<FontSet>,
    rules:&[lumen_html::css::FontFaceRule],document_base:&str,query:lumen_html::css::ContainerUnitContext)->OpResult<CanvasFontSource> {
    realm.font_loading.replace_document_css_faces(rules)?;
    *realm.font_loading.render_fallback.borrow_mut()=Some(fallback.clone());
    let fonts=realm.font_loading.canvas_font_set_with_query(&fallback,document_base,query)
        .map_err(|error|OpError::new("InvalidStateError",error))?;
    realm.font_loading.canvas_font_source_initialized.set(true);
    Ok(CanvasFontSource::realm(fonts,font_loading::WeakFontRealm::Document(Rc::downgrade(realm)),
        RenderFontFallback::Owned(fallback)))
}

pub(crate) fn initialized_realm_font_source(realm:&Rc<DomRealm>)->OpResult<Option<CanvasFontSource>> {
    if realm.font_loading.canvas_font_source_initialized.get(){realm_font_source(realm).map(Some)}
    else{Ok(None)}
}

pub(crate) fn default_fonts() -> OpResult<&'static FontSet> {
    try_canvas_fallback_fonts().map_err(|error| OpError::new("InvalidStateError", error))
}

#[cfg(all(test, feature = "bundled-fonts"))]
pub(crate) fn canvas_fallback_fonts() -> &'static FontSet {
    try_canvas_fallback_fonts().expect("test font assets installed")
}

/// Preserve default_faces' retry semantics when the host sets the font
/// directory after creating the realm.
pub(crate) fn try_canvas_fallback_fonts() -> Result<&'static FontSet, &'static str> {
    if let Some(fonts) = CANVAS_FONTS.get() { return Ok(fonts); }
    let defaults = lumen_html_text::default_faces()?;
    let (mono, sans, sans_bold) = (&defaults.mono, &defaults.sans, &defaults.sans_bold);
    let mut faces = Vec::new();
    for family in ["monospace", "Inconsolata"] {
        faces.push(RegisteredFont {
            family: Arc::from(family),
            weight: 400,
            stretch: 100.0,
            style: FontStyle::Normal,
            face: mono.clone(),
        });
    }
    for family in ["sans-serif", "serif", "Liberation Sans"] {
        faces.push(RegisteredFont {
            family: Arc::from(family),
            weight: 400,
            stretch: 100.0,
            style: FontStyle::Normal,
            face: sans.clone(),
        });
        faces.push(RegisteredFont {
            family: Arc::from(family),
            weight: 700,
            stretch: 100.0,
            style: FontStyle::Normal,
            face: sans_bold.clone(),
        });
    }
    let set = FontSet::new(faces)?;
    Ok(CANVAS_FONTS.get_or_init(|| set))
}
