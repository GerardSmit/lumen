//! Shared bitmap drawing core for DOM and offscreen canvases.
//! Paths, coverage, clipping and compositing use tiny-skia's rasterizer.
use super::{ImageError, Rgba8Image, MAX_IMAGE_BYTES, MAX_LAYER_BYTES};
use lumen_html::paint::{FontSpec, ShapedRun};
use lumen_html::paint::{CanvasTextOptions, RasterFont as FontProvider, GlyphOutlineCommand};
use std::{cell::RefCell, rc::Rc};

mod blit;
mod record;
pub use record::{
    canvas_stats, reset_canvas_stats, set_canvas_recording_enabled, set_canvas_recording_limits,
    trim_snapshot_pool,
    CanvasSource, CanvasStats, PremultipliedImage, SourceGeometry, TextSource,
};
use record::Recorder;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LinearGradient,
    Mask, MaskType, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapPaint, Point, RadialGradient,
    Rect, Shader, SpreadMode, Stroke, Transform,
};

pub use lumen_common::svg_path::{parse_svg_path,ParsedSvgPath};

/// Resize a straight-alpha raster image using tiny-skia's shared sampling
/// implementation. The result remains straight-alpha for ImageData and
/// image-source consumers.
pub fn resize_image(
    image: &Rgba8Image,
    width: u32,
    height: u32,
    quality: FilterQuality,
) -> Result<Rgba8Image, ImageError> {
    if image.width == 0 || image.height == 0 || width == 0 || height == 0 {
        return Err(ImageError::InvalidViewport);
    }
    let source = premultiplied_pixmap(image)?;
    let mut destination = Pixmap::new(width, height).ok_or(ImageError::TooLarge)?;
    let paint = PixmapPaint {
        quality,
        ..PixmapPaint::default()
    };
    destination.draw_pixmap(
        0,
        0,
        source.as_ref(),
        &paint,
        Transform::from_scale(
            width as f32 / image.width as f32,
            height as f32 / image.height as f32,
        ),
        None,
    );
    let mut pixels = Vec::with_capacity(pixel_bytes(width, height)?);
    for pixel in destination.pixels() {
        let straight = pixel.demultiply();
        pixels.extend_from_slice(&[
            straight.red(),
            straight.green(),
            straight.blue(),
            straight.alpha(),
        ]);
    }
    Ok(Rgba8Image {
        width,
        height,
        pixels,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageResizeQuality {
    Pixelated,
    Low,
    Medium,
    High,
}

pub fn resize_image_with_quality(
    image: &Rgba8Image,
    width: u32,
    height: u32,
    quality: ImageResizeQuality,
) -> Result<Rgba8Image, ImageError> {
    match quality {
        ImageResizeQuality::Low => resize_image(image, width, height, FilterQuality::Nearest),
        ImageResizeQuality::Medium => resize_image(image, width, height, FilterQuality::Bilinear),
        ImageResizeQuality::High => resize_image(image, width, height, FilterQuality::Bicubic),
        ImageResizeQuality::Pixelated => {
            let multiple = |target: u32, source: u32| -> Result<u32, ImageError> {
                let count = ((f64::from(target) / f64::from(source)).round() as u32).max(1);
                source.checked_mul(count).ok_or(ImageError::TooLarge)
            };
            let intermediate_width = multiple(width, image.width)?;
            let intermediate_height = multiple(height, image.height)?;
            let enlarged = resize_image(
                image,
                intermediate_width,
                intermediate_height,
                FilterQuality::Nearest,
            )?;
            if (intermediate_width, intermediate_height) == (width, height) {
                Ok(enlarged)
            } else {
                resize_image(&enlarged, width, height, FilterQuality::Bilinear)
            }
        }
    }
}

/// Resize RGBA channels independently for image sources whose alpha must stay
/// unpremultiplied during resampling. Normal Canvas resizes should use
/// `resize_image_with_quality`, which filters premultiplied colors.
pub fn resize_image_straight_with_quality(
    image: &Rgba8Image,
    width: u32,
    height: u32,
    quality: ImageResizeQuality,
) -> Result<Rgba8Image, ImageError> {
    if image.width == 0 || image.height == 0 || width == 0 || height == 0 {
        return Err(ImageError::InvalidViewport);
    }
    if image.pixels.len() != pixel_bytes(image.width, image.height)? {
        return Err(ImageError::InvalidViewport);
    }
    let source = image::RgbaImage::from_raw(image.width, image.height, image.pixels.clone())
        .ok_or(ImageError::InvalidViewport)?;
    let filter = match quality {
        ImageResizeQuality::Low | ImageResizeQuality::Pixelated => {
            image::imageops::FilterType::Nearest
        }
        ImageResizeQuality::Medium => image::imageops::FilterType::Triangle,
        ImageResizeQuality::High => image::imageops::FilterType::Lanczos3,
    };
    let output = image::imageops::resize(&source, width, height, filter);
    Ok(Rgba8Image {
        width,
        height,
        pixels: output.into_raw(),
    })
}

#[derive(Clone, Copy)]
pub enum CanvasGradientKind {
    Linear {
        start: [f32; 2],
        end: [f32; 2],
        transform: Transform,
    },
    Radial {
        start: [f32; 2],
        end: [f32; 2],
        start_radius: f32,
        end_radius: f32,
        transform: Transform,
    },
    Conic {
        center: [f32; 2],
        start_angle: f32,
        transform: Transform,
    },
}

#[derive(Clone, Copy)]
pub struct CanvasGradientStop {
    pub offset: f32,
    pub color: [u8; 4],
}

#[derive(Clone)]
pub struct CanvasGradient {
    pub kind: CanvasGradientKind,
    stops: Rc<RefCell<Vec<CanvasGradientStop>>>,
}

#[derive(Clone)]
pub struct CanvasPattern {
    pixmap: Rc<Pixmap>,
    transform: Rc<RefCell<Transform>>,
    repetition: CanvasPatternRepetition,
    source_transform: Transform,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CanvasPatternRepetition {
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

impl CanvasPattern {
    pub fn new(
        image: &Rgba8Image,
        repetition: CanvasPatternRepetition,
    ) -> Result<Self, ImageError> {
        Self::with_natural_size(image,repetition,f64::from(image.width),f64::from(image.height))
    }
    /// CSS pixel coordinates can differ from the original decoded pixel grid.
    /// Keep this source mapping separate from the mutable pattern transform.
    pub fn with_natural_size(image:&Rgba8Image,repetition:CanvasPatternRepetition,width:f64,height:f64)
        ->Result<Self,ImageError> {
        if width<=0.0 || height<=0.0 || !width.is_finite() || !height.is_finite(){return Err(ImageError::InvalidViewport);}
        Ok(Self {
            pixmap: Rc::new(premultiplied_pixmap(image)?),
            transform: Rc::new(RefCell::new(Transform::identity())),
            repetition,
            source_transform:Transform::from_scale((width/f64::from(image.width)) as f32,(height/f64::from(image.height)) as f32),
        })
    }
    pub fn set_transform(&self, transform: Transform) {
        *self.transform.borrow_mut() = transform;
    }
    pub fn transform(&self) -> Transform {
        *self.transform.borrow()
    }
    fn source_transform(&self)->Transform {self.transform().pre_concat(self.source_transform)}
    pub fn repetition(&self) -> CanvasPatternRepetition {
        self.repetition
    }
}

impl CanvasGradient {
    pub fn new(kind: CanvasGradientKind) -> Self {
        Self {
            kind,
            stops: Rc::new(RefCell::new(Vec::new())),
        }
    }
    pub(crate) fn new_reserved(kind:CanvasGradientKind,count:usize,max_bytes:usize)->Result<Self,ImageError> {
        let wrapper=2*core::mem::size_of::<usize>()+core::mem::size_of::<RefCell<Vec<CanvasGradientStop>>>();
        if count.checked_mul(core::mem::size_of::<CanvasGradientStop>()).and_then(|bytes|bytes.checked_add(wrapper)).is_none_or(|bytes|bytes>max_bytes) {return Err(ImageError::TooLarge);}
        let mut stops=Vec::new();stops.try_reserve_exact(count).map_err(|_|ImageError::TooLarge)?;
        if stops.capacity().checked_mul(core::mem::size_of::<CanvasGradientStop>()).and_then(|bytes|bytes.checked_add(wrapper)).is_none_or(|bytes|bytes>max_bytes) {return Err(ImageError::TooLarge);}
        Ok(Self{kind,stops:Rc::new(RefCell::new(stops))})
    }
    pub(crate) fn allocated_bytes(&self)->usize {
        2*core::mem::size_of::<usize>()+core::mem::size_of::<RefCell<Vec<CanvasGradientStop>>>()
            +self.stops.borrow().capacity()*core::mem::size_of::<CanvasGradientStop>()
    }
    pub fn add_color_stop(&self, offset: f32, color: [u8; 4]) -> Result<(), ()> {
        if !offset.is_finite() || !(0.0..=1.0).contains(&offset) {
            return Err(());
        }
        let mut stops = self.stops.borrow_mut();
        let index = stops.partition_point(|stop| stop.offset <= offset);
        stops.insert(index, CanvasGradientStop { offset, color });
        Ok(())
    }
    fn shader_with_budget(&self,alpha:f32,budget:Option<usize>)->Result<Option<Shader<'static>>,ImageError> {
        let borrowed=self.stops.borrow();
        if let Some(limit)=budget {
            let bytes=borrowed.len().checked_mul(core::mem::size_of::<CanvasGradientStop>()).ok_or(ImageError::TooLarge)?;
            if bytes>limit {return Err(ImageError::TooLarge);}
        }
        let mut original_stops=Vec::new();
        original_stops.try_reserve_exact(borrowed.len()).map_err(|_|ImageError::TooLarge)?;
        if budget.is_some_and(|limit|original_stops.capacity()*core::mem::size_of::<CanvasGradientStop>()>limit) {return Err(ImageError::TooLarge);}
        original_stops.extend_from_slice(&borrowed);drop(borrowed);
        let make_stops=|stops:Vec<CanvasGradientStop>|->Result<Vec<GradientStop>,ImageError> {
            let existing=stops.capacity().checked_mul(core::mem::size_of::<CanvasGradientStop>()).ok_or(ImageError::TooLarge)?;
            let capacity=stops.len().checked_add(2).ok_or(ImageError::TooLarge)?;
            let requested=capacity.checked_mul(core::mem::size_of::<GradientStop>()).ok_or(ImageError::TooLarge)?;
            if budget.is_some_and(|limit|existing.checked_add(requested).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
            let mut native=Vec::new();native.try_reserve_exact(capacity).map_err(|_|ImageError::TooLarge)?;
            if budget.is_some_and(|limit|native.capacity().checked_mul(core::mem::size_of::<GradientStop>()).and_then(|bytes|bytes.checked_add(existing)).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
            for stop in stops {let [r,g,b,a]=stop.color;native.push(GradientStop::new(stop.offset,Color::from_rgba8(r,g,b,(f32::from(a)*alpha).round()as u8)));}
            Ok(native)
        };
        if original_stops.is_empty() {
            return Ok(Some(Shader::SolidColor(Color::from_rgba8(0,0,0,0))));
        }
        let shader=match self.kind {
            CanvasGradientKind::Linear { start, end, .. } if start == end => {
                return Ok(Some(Shader::SolidColor(Color::from_rgba8(0,0,0,0))));
            }
            CanvasGradientKind::Conic { .. } => {
                return Ok(Some(Shader::SolidColor(Color::from_rgba8(0,0,0,0))));
            }
            CanvasGradientKind::Linear {
                start,
                end,
                transform,
            } => LinearGradient::new(
                Point::from_xy(start[0], start[1]),
                Point::from_xy(end[0], end[1]),
                make_stops(original_stops)?,
                SpreadMode::Pad,
                transform,
            ),
            CanvasGradientKind::Radial {
                start,
                end,
                start_radius,
                end_radius,
                transform,
            } => {
                let (start, end, radius, mapped) = if start_radius == 0.0 {
                    (start, end, end_radius, original_stops)
                } else if end_radius > start_radius {
                    let delta = end_radius - start_radius;
                    let focus = [
                        start[0] - start_radius / delta * (end[0] - start[0]),
                        start[1] - start_radius / delta * (end[1] - start[1]),
                    ];
                    let mut stops=original_stops;
                    for stop in &mut stops {stop.offset=(start_radius+stop.offset*delta)/end_radius;}
                    if budget.is_some_and(|limit|stops.capacity().checked_add(stops.len()).and_then(|slots|slots.checked_mul(core::mem::size_of::<CanvasGradientStop>())).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
                    stops.sort_by(|left, right| left.offset.total_cmp(&right.offset));
                    (focus, end, end_radius, stops)
                } else if start_radius > end_radius {
                    let delta = start_radius - end_radius;
                    let focus = [
                        end[0] - end_radius / delta * (start[0] - end[0]),
                        end[1] - end_radius / delta * (start[1] - end[1]),
                    ];
                    let mut stops=original_stops;
                    for stop in &mut stops {stop.offset=(end_radius+(1.0-stop.offset)*delta)/start_radius;}
                    if budget.is_some_and(|limit|stops.capacity().checked_add(stops.len()).and_then(|slots|slots.checked_mul(core::mem::size_of::<CanvasGradientStop>())).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
                    stops.sort_by(|left, right| left.offset.total_cmp(&right.offset));
                    (focus, start, start_radius, stops)
                } else {
                    return Ok(None);
                };
                RadialGradient::new(
                    Point::from_xy(start[0], start[1]),
                    Point::from_xy(end[0], end[1]),
                    radius,
                    make_stops(mapped)?,
                    SpreadMode::Pad,
                    transform,
                )
            }
        };
        if budget.is_some_and(|limit|shader.as_ref().is_some_and(|shader|shader.allocated_bytes()>limit)) {return Err(ImageError::TooLarge);}
        Ok(shader)
    }

    fn equal_radial_bitmap(&self,width:u32,height:u32)->Option<Pixmap> {
        self.equal_radial_bitmap_with_budget(width,height,None).ok().flatten()
    }
    fn equal_radial_bitmap_with_budget(&self,width:u32,height:u32,budget:Option<usize>)->Result<Option<Pixmap>,ImageError> {
        let transform = match &self.kind {
            CanvasGradientKind::Radial { start_radius, end_radius, transform, .. }
                if start_radius == end_radius => transform,
            CanvasGradientKind::Conic { transform, .. } => transform,
            _ => return Ok(None),
        };
        let Some(inverse)=transform.invert()else{return Ok(None);};
        let image_bytes=(width as usize).checked_mul(height as usize).and_then(|pixels|pixels.checked_mul(4)).ok_or(ImageError::TooLarge)?;
        let lookup_width=4096u32;let lookup_bytes=lookup_width as usize*4;
        let buffers=image_bytes.checked_add(lookup_bytes).ok_or(ImageError::TooLarge)?;
        let shader_budget=budget.map(|limit|limit.checked_sub(buffers).ok_or(ImageError::TooLarge)).transpose()?;
        if self.stops.borrow().is_empty() {
            if budget.is_some_and(|limit|image_bytes>limit){return Err(ImageError::TooLarge);}
            return Ok(Some(Pixmap::new(width,height).ok_or(ImageError::TooLarge)?));
        }
        let lookup_gradient=Self{kind:CanvasGradientKind::Linear{start:[0.0,0.0],end:[lookup_width as f32,0.0],transform:Transform::identity()},stops:self.stops.clone()};
        let Some(shader)=lookup_gradient.shader_with_budget(1.0,shader_budget)? else{return Ok(None);};
        let shader_bytes=shader.allocated_bytes();
        if budget.is_some_and(|limit|buffers.checked_add(shader_bytes).is_none_or(|bytes|bytes>limit)){return Err(ImageError::TooLarge);}
        let mut lookup=Pixmap::new(lookup_width,1).ok_or(ImageError::TooLarge)?;
        let paint=Paint{shader,..Paint::default()};
        let rect=Rect::from_xywh(0.0,0.0,lookup_width as f32,1.0).ok_or(ImageError::InvalidViewport)?;
        if let Some(limit)=budget {
            let remaining=limit.checked_sub(buffers).and_then(|bytes|bytes.checked_sub(shader_bytes)).ok_or(ImageError::TooLarge)?;
            let mut builder=tiny_skia::BoundedPathBuilder::new(remaining).map_err(|_|ImageError::TooLarge)?;
            builder.move_to(rect.left(),rect.top());builder.line_to(rect.right(),rect.top());builder.line_to(rect.right(),rect.bottom());builder.line_to(rect.left(),rect.bottom());builder.close();
            let path=builder.finish().map_err(|_|ImageError::TooLarge)?.ok_or(ImageError::InvalidViewport)?;
            let remaining=remaining.checked_sub(path.allocated_bytes()).ok_or(ImageError::TooLarge)?;
            lookup.fill_path_bounded(&path,&paint,FillRule::Winding,Transform::identity(),None,remaining).map_err(|_|ImageError::TooLarge)?;
        }else{lookup.fill_rect(rect,&paint,Transform::identity(),None);}
        drop(paint);
        let mut image=Pixmap::new(width,height).ok_or(ImageError::TooLarge)?;
        let lookup_at = |t: f32| lookup.pixels()[(t.clamp(0.0, 1.0) * (lookup_width - 1) as f32).round() as usize];
        match &self.kind {
            CanvasGradientKind::Conic { center, start_angle, .. } => {
                for y in 0..height {
                    for x in 0..width {
                        let mut point = Point::from_xy(x as f32 + 0.5, y as f32 + 0.5);
                        inverse.map_point(&mut point);
                        let angle = (point.y - center[1]).atan2(point.x - center[0]) - start_angle;
                        let t = angle.rem_euclid(core::f32::consts::TAU) / core::f32::consts::TAU;
                        image.pixels_mut()[y as usize * width as usize + x as usize] = lookup_at(t);
                    }
                }
            }
            CanvasGradientKind::Radial { start, end, start_radius, .. } => {
                let dx = end[0] - start[0];
                let dy = end[1] - start[1];
                let a = dx * dx + dy * dy;
                if *start_radius == 0.0 || a <= f32::EPSILON {
                    return Ok(Some(image));
                }
                let radius_squared = *start_radius * *start_radius;
                for y in 0..height {
                    for x in 0..width {
                        let mut point = Point::from_xy(x as f32 + 0.5, y as f32 + 0.5);
                        inverse.map_point(&mut point);
                        let qx = point.x - start[0];
                        let qy = point.y - start[1];
                        let b = -2.0 * (qx * dx + qy * dy);
                        let c = qx * qx + qy * qy - radius_squared;
                        let discriminant = b * b - 4.0 * a * c;
                        if !discriminant.is_finite() || discriminant < 0.0 {
                            continue;
                        }
                        let t = (-b + discriminant.sqrt()) / (2.0 * a);
                        if !t.is_finite() || t < 0.0 {
                            continue;
                        }
                        let index = (t.clamp(0.0, 1.0) * (lookup_width - 1) as f32).round() as u32;
                        let source = lookup.pixels()[index as usize];
                        image.pixels_mut()[y as usize * width as usize + x as usize] = source;
                    }
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(image))
    }
}

#[derive(Clone)]
pub struct DrawingState {
    pub transform: Transform,
    pub fill: [u8; 4],
    pub stroke: [u8; 4],
    pub alpha: f32,
    pub blend: BlendMode,
    pub line: Stroke,
    pub miter_limit: f64,
    pub line_dash: Vec<f32>,
    pub line_dash_offset: f64,
    pub image_smoothing: bool,
    pub smoothing_quality: SmoothingQuality,
    pub shadow_blend: Option<BlendMode>,
    pub shadow_color: [u8; 4],
    pub shadow_blur: f64,
    pub shadow_offset_x: f64,
    pub shadow_offset_y: f64,
    pub fill_gradient: Option<Box<CanvasGradient>>,
    pub stroke_gradient: Option<Box<CanvasGradient>>,
    pub fill_pattern: Option<Box<CanvasPattern>>,
    pub stroke_pattern: Option<Box<CanvasPattern>>,
    pub filter: Option<std::sync::Arc<CanvasFilter>>,
    clip: Option<std::sync::Arc<Mask>>,
}

/// A parsed `filter` value with the canonical text it serializes as.
pub struct CanvasFilter {
    pub operations: std::sync::Arc<[lumen_common::filter::FilterOperation]>,
    pub text: Box<str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothingQuality {
    Low,
    Medium,
    High,
}

impl DrawingState {
    pub fn image_filter_quality(&self) -> FilterQuality {
        match (self.image_smoothing, self.smoothing_quality) {
            (false, _) => FilterQuality::Nearest,
            (true, SmoothingQuality::High) => FilterQuality::Bicubic,
            (true, _) => FilterQuality::Bilinear,
        }
    }

    /// Stores the (already even-length) dash pattern and rebuilds the stroker's dash.
    pub fn set_line_dash(&mut self, pattern: Vec<f32>) {
        self.line_dash = pattern;
        self.apply_line_dash();
    }

    pub fn set_line_dash_offset(&mut self, offset: f64) {
        self.line_dash_offset = offset;
        self.apply_line_dash();
    }

    fn apply_line_dash(&mut self) {
        self.line.dash =
            tiny_skia::StrokeDash::new(self.line_dash.clone(), self.line_dash_offset as f32);
    }
}

impl Default for DrawingState {
    fn default() -> Self {
        Self {
            transform: Transform::identity(),
            fill: [0, 0, 0, 255],
            stroke: [0, 0, 0, 255],
            alpha: 1.0,
            blend: BlendMode::SourceOver,
            line: Stroke {
                width: 1.0,
                miter_limit: 10.0,
                ..Stroke::default()
            },
            miter_limit: 10.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            image_smoothing: true,
            smoothing_quality: SmoothingQuality::Low,
            shadow_blend: None,
            shadow_color: [0, 0, 0, 0],
            shadow_blur: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            fill_gradient: None,
            stroke_gradient: None,
            fill_pattern: None,
            stroke_pattern: None,
            filter: None,
            clip: None,
        }
    }
}

const MAX_CANVAS_SHADOW_BLUR: f64 = 128.0;

fn draw_canvas_shadow<F>(
    bitmap: &mut Option<Pixmap>,
    canvas_width: u32,
    canvas_height: u32,
    state: &DrawingState,
    source_transform: Transform,
    bounds: Rect,
    additional_reserved_bytes: usize,
    draw_source: F,
) -> Result<(), ImageError>
where
    F: FnOnce(&mut Pixmap, Transform),
{
    let shadow = state.shadow_color;
    if shadow[3] == 0
        || (state.shadow_blur == 0.0
            && state.shadow_offset_x == 0.0
            && state.shadow_offset_y == 0.0)
        || matches!(
            state.shadow_blend.unwrap_or(state.blend),
            BlendMode::Clear | BlendMode::Source
        )
    {
        return Ok(());
    }

    let blur = state.shadow_blur.min(MAX_CANVAS_SHADOW_BLUR) as f32;
    let padding = super::shadow::blur_padding(blur)? as f64;
    let (offset_x, offset_y) = (state.shadow_offset_x, state.shadow_offset_y);
    if !offset_x.is_finite()
        || !offset_y.is_finite()
        || offset_x.abs() > f64::from(f32::MAX)
        || offset_y.abs() > f64::from(f32::MAX)
    {
        return Ok(());
    }
    let left = (f64::from(bounds.x()) + offset_x - padding).floor();
    let top = (f64::from(bounds.y()) + offset_y - padding).floor();
    let right = (f64::from(bounds.x() + bounds.width()) + offset_x + padding).ceil();
    let bottom = (f64::from(bounds.y() + bounds.height()) + offset_y + padding).ceil();
    if ![left, top, right, bottom]
        .iter()
        .all(|value| value.is_finite())
    {
        return Ok(());
    }
    let x0 = left.max(0.0).min(f64::from(canvas_width)) as u32;
    let y0 = top.max(0.0).min(f64::from(canvas_height)) as u32;
    let x1 = right.max(0.0).min(f64::from(canvas_width)) as u32;
    let y1 = bottom.max(0.0).min(f64::from(canvas_height)) as u32;
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let width = x1 - x0;
    let height = y1 - y0;
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or(ImageError::TooLarge)?;
    // Preflight the complete temporary layer (source pixmap, alpha mask, blur
    // scratch, and any caller-owned cropped source) before allocating pixels.
    super::shadow::validate_blur_budget(
        width as usize,
        height as usize,
        blur,
        1.0,
        pixels
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(additional_reserved_bytes))
            .ok_or(ImageError::TooLarge)?,
    )?;
    let mut source = Pixmap::new(width, height).ok_or(ImageError::TooLarge)?;
    let transform =
        Transform::from_translate(offset_x as f32 - x0 as f32, offset_y as f32 - y0 as f32)
            .pre_concat(source_transform);
    draw_source(&mut source, transform);

    let mut mask = Mask::from_pixmap(source.as_ref(), MaskType::Alpha);
    super::shadow::blur_alpha_mask(
        mask.data_mut(),
        width as usize,
        height as usize,
        blur,
        1.0,
        pixels
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(additional_reserved_bytes))
            .ok_or(ImageError::TooLarge)?,
    )?;
    if let Some(clip) = state.clip.as_ref() {
        if clip.width() != canvas_width || clip.height() != canvas_height {
            return Err(ImageError::InvalidViewport);
        }
        for (index, alpha) in mask.data_mut().iter_mut().enumerate() {
            let x = x0 as usize + index % width as usize;
            let y = y0 as usize + index / width as usize;
            let clip_alpha = clip.data()[y * canvas_width as usize + x];
            *alpha = ((*alpha as u16 * clip_alpha as u16 + 127) / 255) as u8;
        }
    }

    // The blurred mask is local to this bounded layer, while `fill_rect` on
    // the canvas bitmap interprets masks in device coordinates. Tint and
    // composite the local layer first, then place that pixmap at its canvas
    // origin. Reuse the source allocation now that its alpha has been copied
    // into `mask`, so shadow rendering does not need a second full-size layer.
    source.fill(Color::TRANSPARENT);
    if let Some(rect) = Rect::from_xywh(0.0, 0.0, width as f32, height as f32) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(shadow[0], shadow[1], shadow[2], shadow[3]);
        source.fill_rect(rect, &paint, Transform::identity(), Some(&mask));
    }
    if let Some(bitmap) = bitmap.as_mut() {
        let paint = PixmapPaint {
            blend_mode: state.shadow_blend.unwrap_or(state.blend),
            quality: FilterQuality::Nearest,
            ..PixmapPaint::default()
        };
        bitmap.draw_pixmap(
            0,
            0,
            source.as_ref(),
            &paint,
            Transform::from_translate(x0 as f32, y0 as f32),
            None,
        );
    }
    Ok(())
}

fn draw_canvas_shadow_from_pixmap(
    bitmap: &mut Option<Pixmap>,
    canvas_width: u32,
    canvas_height: u32,
    state: &DrawingState,
    source: &Pixmap,
    origin_x: u32,
    origin_y: u32,
    opacity: f32,
    additional_reserved_bytes: usize,
) -> Result<(), ImageError> {
    let mut left = source.width();
    let mut top = source.height();
    let mut right = 0;
    let mut bottom = 0;
    let mut found = false;
    for (index, pixel) in source.pixels().iter().enumerate() {
        if pixel.alpha() == 0 {
            continue;
        }
        let x = index as u32 % source.width();
        let y = index as u32 / source.width();
        left = left.min(x);
        top = top.min(y);
        right = right.max(x + 1);
        bottom = bottom.max(y + 1);
        found = true;
    }
    if !found {
        return Ok(());
    }
    let Some(bounds) = Rect::from_xywh(
        (origin_x + left) as f32,
        (origin_y + top) as f32,
        (right - left) as f32,
        (bottom - top) as f32,
    ) else {
        return Ok(());
    };
    draw_canvas_shadow(
        bitmap,
        canvas_width,
        canvas_height,
        state,
        Transform::from_translate(origin_x as f32, origin_y as f32),
        bounds,
        additional_reserved_bytes,
        |target, transform| {
            let paint = PixmapPaint {
                blend_mode: BlendMode::SourceOver,
                opacity,
                ..PixmapPaint::default()
            };
            target.draw_pixmap(0, 0, source.as_ref(), &paint, transform, None);
        },
    )
}

fn cropped_alpha_mask(
    source: &Pixmap,
    style_clip: Option<&Mask>,
    source_origin_x: u32,
    source_origin_y: u32,
    viewport_width: u32,
    viewport_height: u32,
) -> Result<Option<(u32, u32, u32, u32, Mask)>, ImageError> {
    if style_clip
        .is_some_and(|clip| clip.width() != viewport_width || clip.height() != viewport_height)
        || source_origin_x.saturating_add(source.width()) > viewport_width
        || source_origin_y.saturating_add(source.height()) > viewport_height
    {
        return Err(ImageError::InvalidViewport);
    }
    let mut left = source.width();
    let mut top = source.height();
    let mut right = 0;
    let mut bottom = 0;
    for (index, pixel) in source.pixels().iter().enumerate() {
        let x = index as u32 % source.width();
        let y = index as u32 / source.width();
        let alpha = pixel.alpha();
        let alpha = style_clip.map_or(alpha, |clip| {
            let clip_index = (source_origin_y as usize + y as usize) * viewport_width as usize
                + source_origin_x as usize
                + x as usize;
            ((u16::from(alpha) * u16::from(clip.data()[clip_index]) + 127) / 255) as u8
        });
        if alpha != 0 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if right <= left || bottom <= top {
        return Ok(None);
    }
    let width = right - left;
    let height = bottom - top;
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or(ImageError::TooLarge)?;
    if pixels
        .checked_mul(5)
        .map_or(true, |bytes| bytes > MAX_LAYER_BYTES)
    {
        return Err(ImageError::TooLarge);
    }
    let mut alpha = Vec::new();
    alpha
        .try_reserve_exact(pixels)
        .map_err(|_| ImageError::TooLarge)?;
    for y in top..bottom {
        for x in left..right {
            let index = y as usize * source.width() as usize + x as usize;
            let value = source.pixels()[index].alpha();
            alpha.push(style_clip.map_or(value, |clip| {
                let clip_index = (source_origin_y as usize + y as usize) * viewport_width as usize
                    + source_origin_x as usize
                    + x as usize;
                ((u16::from(value) * u16::from(clip.data()[clip_index]) + 127) / 255) as u8
            }));
        }
    }
    let size = tiny_skia::IntSize::from_wh(width, height).ok_or(ImageError::TooLarge)?;
    let mask = Mask::from_vec(alpha, size).ok_or(ImageError::TooLarge)?;
    Ok(Some((left, top, width, height, mask)))
}

fn include_text_point(
    bounds: &mut Option<(f32, f32, f32, f32)>,
    transform: Transform,
    x: f32,
    y: f32,
) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let mut point = Point::from_xy(x, y);
    transform.map_point(&mut point);
    if !point.x.is_finite() || !point.y.is_finite() {
        return false;
    }
    match bounds {
        Some((left, top, right, bottom)) => {
            *left = left.min(point.x);
            *top = top.min(point.y);
            *right = right.max(point.x);
            *bottom = bottom.max(point.y);
        }
        None => *bounds = Some((point.x, point.y, point.x, point.y)),
    }
    true
}

fn include_text_rect(bounds: &mut Option<(f32, f32, f32, f32)>, rect: Rect) {
    let rect = (
        rect.x(),
        rect.y(),
        rect.x() + rect.width(),
        rect.y() + rect.height(),
    );
    match bounds {
        Some((left, top, right, bottom)) => {
            *left = left.min(rect.0);
            *top = top.min(rect.1);
            *right = right.max(rect.2);
            *bottom = bottom.max(rect.3);
        }
        None => *bounds = Some(rect),
    }
}

fn text_ink_bounds(
    font: &dyn FontProvider,
    run: &ShapedRun,
    size: f32,
    x: f32,
    baseline_y: f32,
    transform: Transform,
) -> Result<Option<(f32, f32, f32, f32)>, ImageError> {
    let mut bounds = None;
    let mut outlines_available = true;
    for glyph in run.glyphs.iter() {
        let outline = match font.outline_glyph(glyph.face, glyph.id, size * glyph.size_scale) {
            Ok(outline) if !outline.commands.is_empty() => outline,
            _ => {
                outlines_available = false;
                break;
            }
        };
        let mut include = |glyph_x: f32, glyph_y: f32| {
            include_text_point(
                &mut bounds,
                transform,
                x + glyph.x + glyph_x,
                baseline_y - glyph.y - glyph_y,
            )
        };
        for command in outline.commands {
            let valid = match command {
                GlyphOutlineCommand::MoveTo(x, y) | GlyphOutlineCommand::LineTo(x, y) => {
                    include(x, y)
                }
                GlyphOutlineCommand::QuadTo(x1, y1, x, y) => include(x1, y1) && include(x, y),
                GlyphOutlineCommand::CurveTo(x1, y1, x2, y2, x, y) => {
                    include(x1, y1) && include(x2, y2) && include(x, y)
                }
                GlyphOutlineCommand::Close => true,
            };
            if !valid {
                outlines_available = false;
                break;
            }
        }
        if !outlines_available {
            break;
        }
    }
    if outlines_available {
        if bounds.is_some() {
            return Ok(bounds);
        }
        // Spaces normally have no outline, but a provider may expose bitmap
        // glyphs only. Let the raster metrics decide whether any ink exists.
    }

    let mut bounds = None;
    for glyph in run.glyphs.iter() {
        let coverage = font
            .rasterize_glyph(glyph.face, glyph.id, size * glyph.size_scale)
            .map_err(ImageError::Font)?;
        if coverage.width == 0 || coverage.height == 0 {
            continue;
        }
        let expected_len = coverage
            .width
            .checked_mul(coverage.height)
            .ok_or(ImageError::TooLarge)?;
        if expected_len != coverage.alpha.len() {
            return Err(ImageError::InvalidViewport);
        }
        let width = i32::try_from(coverage.width).map_err(|_| ImageError::TooLarge)?;
        let height = i32::try_from(coverage.height).map_err(|_| ImageError::TooLarge)?;
        let left = ((x + glyph.x).round() as i32).saturating_add(coverage.x_min);
        let top = ((baseline_y - glyph.y).round() as i32)
            .saturating_sub(coverage.y_min)
            .saturating_sub(height);
        if let Some(rect) = Rect::from_xywh(left as f32, top as f32, width as f32, height as f32)
            .and_then(|rect| rect.transform(transform))
        {
            include_text_rect(&mut bounds, rect);
        }
    }
    Ok(bounds)
}

fn text_ink_region(
    bounds: Option<(f32, f32, f32, f32)>,
    transform: Transform,
    width: u32,
    height: u32,
) -> Result<Option<(u32, u32, u32, u32)>, ImageError> {
    let Some((left, top, right, bottom)) = bounds else {
        return Ok(None);
    };
    // Font rasterization can extend by a glyph pixel beyond vector bounds;
    // map that uncertainty through the affine transform, then allow one more
    // device pixel for bilinear glyph sampling.
    let margin_x = (transform.sx.abs() + transform.kx.abs()).max(1.0) + 1.0;
    let margin_y = (transform.ky.abs() + transform.sy.abs()).max(1.0) + 1.0;
    let left = (left - margin_x).floor().max(0.0).min(width as f32);
    let top = (top - margin_y).floor().max(0.0).min(height as f32);
    let right = (right + margin_x).ceil().max(0.0).min(width as f32);
    let bottom = (bottom + margin_y).ceil().max(0.0).min(height as f32);
    if ![left, top, right, bottom]
        .iter()
        .all(|value| value.is_finite())
    {
        return Ok(None);
    }
    let x0 = left as u32;
    let y0 = top as u32;
    let x1 = right as u32;
    let y1 = bottom as u32;
    if x1 <= x0 || y1 <= y0 {
        return Ok(None);
    }
    let region_width = x1 - x0;
    let region_height = y1 - y0;
    let scratch_pixels = usize::try_from(region_width)
        .ok()
        .and_then(|width| {
            usize::try_from(region_height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or(ImageError::TooLarge)?;
    if scratch_pixels
        .checked_mul(5)
        .map_or(true, |bytes| bytes > MAX_LAYER_BYTES)
    {
        return Err(ImageError::TooLarge);
    }
    Ok(Some((x0, y0, region_width, region_height)))
}

fn localized_text_transform(
    canvas_transform: Transform,
    width_transform: Transform,
    text_transform: Transform,
    origin_x: u32,
    origin_y: u32,
) -> Option<Transform> {
    // Subtract the integral ink-region origin before converting the composed
    // translation back to f32. Composing a large canvas translation first and
    // then canceling it can lose subpixel precision, making the same text
    // rasterize differently when moved to a larger canvas.
    let tx = f64::from(canvas_transform.sx) * f64::from(width_transform.tx)
        + f64::from(canvas_transform.kx) * f64::from(width_transform.ty)
        + f64::from(canvas_transform.tx)
        - f64::from(origin_x);
    let ty = f64::from(canvas_transform.ky) * f64::from(width_transform.tx)
        + f64::from(canvas_transform.sy) * f64::from(width_transform.ty)
        + f64::from(canvas_transform.ty)
        - f64::from(origin_y);
    if !tx.is_finite()
        || !ty.is_finite()
        || tx.abs() > f64::from(f32::MAX)
        || ty.abs() > f64::from(f32::MAX)
    {
        return None;
    }
    Some(Transform::from_row(
        text_transform.sx,
        text_transform.ky,
        text_transform.kx,
        text_transform.sy,
        tx as f32,
        ty as f32,
    ))
}

/// One bounded current bitmap, shared with the placeholder document owner.
/// It contains no language values, realm handles or drawing-context state.
#[derive(Default)]
pub struct CanvasPublication {
    pub generation: u64,
    pub image: Option<Rgba8Image>,
}
/// Transfer data for a context-free offscreen surface. A rendering context
/// cannot be transferred, so the receiving owner creates a fresh blank surface.
pub struct OffscreenCanvasTransfer {
    pub width: u64,
    pub height: u64,
    pub rtl: bool,
    pub origin_clean: bool,
    pub publication: Option<std::sync::Arc<std::sync::Mutex<CanvasPublication>>>,
}

pub struct CanvasSurface {
    width: u32,
    height: u32,
    bitmap: Option<Pixmap>,
    /// A non-empty canvas whose pixmap is not allocated yet: it reads as transparent black
    /// (or as `alias`) and is allocated by the first operation that draws.
    lazy: bool,
    /// While the pixmap is unallocated, the canvas shows exactly this image.
    alias: Option<CanvasSource>,
    recorder: Option<Box<Recorder>>,
    recording_enabled: bool,
    has_alpha: bool,
    replaying: bool,
    frozen: Option<Rc<DrawingState>>,
    source_cache: Option<(u64, std::sync::Weak<record::PremultipliedImage>)>,
    state: DrawingState,
    saved: Vec<DrawingState>,
    generation: u64,
    layers: Vec<CanvasLayer>,
}

struct CanvasLayer {
    filter: Option<std::sync::Arc<[lumen_common::filter::FilterOperation]>>,
    bitmap: Option<Pixmap>,
    state: DrawingState,
    saved_depth: usize,
}

impl CanvasSurface {
    pub fn new(width: u32, height: u32) -> Result<Self, ImageError> {
        pixel_bytes(width, height)?;
        Ok(Self {
            width,
            height,
            bitmap: None,
            lazy: width != 0 && height != 0,
            alias: None,
            recorder: None,
            recording_enabled: false,
            has_alpha: true,
            replaying: false,
            frozen: None,
            source_cache: None,
            state: DrawingState::default(),
            saved: Vec::new(),
            generation: 0,
            layers: Vec::new(),
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn state(&self) -> &DrawingState {
        &self.state
    }
    pub fn state_mut(&mut self) -> &mut DrawingState {
        self.frozen = None;
        &mut self.state
    }

    /// Setting either DOM bitmap dimension resets pixels and all drawing state,
    /// including when the new dimensions equal the previous ones.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), ImageError> {
        pixel_bytes(width, height)?;
        self.discard_recording(record::Discard::Reset);
        self.width = width;
        self.height = height;
        self.bitmap = None;
        self.lazy = width != 0 && height != 0;
        self.frozen = None;
        self.source_cache = None;
        self.state = DrawingState::default();
        self.saved.clear();
        self.layers.clear();
        self.changed();
        Ok(())
    }

    fn materialize(&mut self) -> Result<(), ImageError> {
        let _canvas = lumen_common::memcat::enter(lumen_common::memcat::CategoryTag::CANVAS);
        if self.lazy {
            let alias = self.alias.take();
            if let Some(record::CanvasSource::Premultiplied(image)) = &alias {
                if image.pixmap().width() == self.width && image.pixmap().height() == self.height {
                    record::count_materialized_alias();
                    self.bitmap = Some(record::pooled_copy(image.pixmap()));
                    self.lazy = false;
                    return Ok(());
                }
            }
            let aliased = alias.and_then(|source| source.pixels());
            self.bitmap = match aliased {
                Some(image) if image.width == self.width && image.height == self.height => {
                    record::count_materialized_alias();
                    Some(premultiplied_pixmap(&image)?)
                }
                _ => {
                    record::count_pixmap();
                    allocate(self.width, self.height)?
                }
            };
            self.lazy = false;
        }
        Ok(())
    }

    pub fn has_open_layers(&self) -> bool {
        !self.layers.is_empty()
    }
    pub fn restore_crosses_layer(&self) -> bool {
        self.layers.last().is_some_and(|layer| self.saved.len() <= layer.saved_depth)
    }
    pub fn layer_has_unmatched_save(&self) -> bool {
        self.layers.last().is_some_and(|layer| self.saved.len() > layer.saved_depth)
    }

    pub fn save(&mut self) {
        self.saved.push(self.state.clone());
    }
    pub fn restore(&mut self) -> bool {
        if self.layers.last().is_some_and(|layer| self.saved.len() <= layer.saved_depth) {
            return false;
        }
        if let Some(state) = self.saved.pop() {
            self.state = state;
            self.frozen = None;
            return true;
        }
        false
    }

    /// Isolate drawing in a bounded transparent bitmap. Open layers never
    /// become visible through the canvas's published bitmap.
    pub fn begin_layer(
        &mut self,
        filter: Option<std::sync::Arc<[lumen_common::filter::FilterOperation]>>,
    ) -> Result<(), ImageError> {
        let _canvas = lumen_common::memcat::enter(lumen_common::memcat::CategoryTag::CANVAS);
        let bytes = pixel_bytes(self.width, self.height)?;
        if self.layers.len() >= 64 || bytes.checked_mul(self.layers.len() + 2)
            .is_none_or(|bytes| bytes > MAX_IMAGE_BYTES) {
            return Err(ImageError::TooLarge);
        }
        self.flush();
        self.materialize()?;
        let bitmap = allocate(self.width, self.height)?;
        self.frozen = None;
        self.layers.push(CanvasLayer {
            filter,
            bitmap: std::mem::replace(&mut self.bitmap, bitmap),
            state: self.state.clone(),
            saved_depth: self.saved.len(),
        });
        self.state.alpha = 1.0;
        self.state.blend = BlendMode::SourceOver;
        self.state.shadow_color = [0, 0, 0, 0];
        self.state.filter = None;
        Ok(())
    }

    fn filter_active(&self) -> bool {
        self.state.filter.as_ref().is_some_and(|filter| !filter.operations.is_empty())
    }

    /// Applies an operation list to a premultiplied layer in place. The blur
    /// scale follows the current transform so filter lengths track the CTM.
    /// Only the layer's non-transparent bounds, grown by the filters' reach,
    /// are processed; the rest of a color or blur filter's output is transparent.
    fn filter_pixmap(
        &self,
        layer: &mut Pixmap,
        filters: &[lumen_common::filter::FilterOperation],
        transform: Transform,
    ) -> Result<(), ImageError> {
        let determinant = f64::from(transform.sx) * f64::from(transform.sy)
            - f64::from(transform.kx) * f64::from(transform.ky);
        let scale = determinant.abs().sqrt() as f32;
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let Some([x0, y0, x1, y1]) = filter_region(layer, filters, scale) else {
            return Ok(());
        };
        let width = layer.width() as usize;
        let region_width = x1 - x0;
        let region_height = y1 - y0;
        let mut image = Rgba8Image {
            width: region_width as u32,
            height: region_height as u32,
            pixels: Vec::with_capacity(region_width * region_height * 4),
        };
        let pixels = layer.pixels();
        for y in y0..y1 {
            for pixel in &pixels[y * width + x0..y * width + x1] {
                let c = pixel.demultiply();
                image.pixels.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
            }
        }
        crate::apply_filter_operations(
            &mut image,
            filters,
            scale,
            layer.data().len(),
            [x0 as i64, y0 as i64],
        )?;
        let filtered = premultiplied_pixmap(&image)?;
        let row_bytes = region_width * 4;
        let data = layer.data_mut();
        for (row, source) in filtered.data().chunks_exact(row_bytes).enumerate() {
            let at = ((y0 + row) * width + x0) * 4;
            data[at..at + row_bytes].copy_from_slice(source);
        }
        Ok(())
    }

    fn unbounded_blend(&self) -> bool {
        self.filter_active()
            || matches!(
            self.state.blend,
            BlendMode::Source
                | BlendMode::SourceIn
                | BlendMode::SourceOut
                | BlendMode::DestinationIn
                | BlendMode::DestinationAtop
        )
    }

    /// Operators whose result depends on the source even where it is transparent
    /// affect the whole clip region: draw the shape into an empty layer, then
    /// composite that layer over the entire canvas.
    fn composite_unbounded<R>(
        &mut self,
        mut draw: impl FnMut(&mut Self) -> Result<R, ImageError>,
    ) -> Result<R, ImageError> {
        self.materialize()?;
        let blend = self.state.blend;
        if self.filter_active() {
            let saved_shadow = std::mem::replace(&mut self.state.shadow_color, [0, 0, 0, 0]);
            let result = self.composite_unbounded_layer(blend, &mut draw);
            self.state.shadow_color = saved_shadow;
            return result;
        }
        let shadow_active = self.state.shadow_color[3] != 0
            && (self.state.shadow_blur != 0.0
                || self.state.shadow_offset_x != 0.0
                || self.state.shadow_offset_y != 0.0)
            && blend != BlendMode::Source;
        if !shadow_active {
            return self.composite_unbounded_layer(blend, &mut draw);
        }
        self.state.blend = BlendMode::Destination;
        self.state.shadow_blend = Some(BlendMode::SourceOver);
        let shadow = self.composite_unbounded_layer(blend, &mut draw);
        self.state.blend = blend;
        self.state.shadow_blend = None;
        shadow?;
        let saved_shadow = self.state.shadow_color;
        self.state.shadow_color = [0, 0, 0, 0];
        let result = self.composite_unbounded_layer(blend, &mut draw);
        self.state.shadow_color = saved_shadow;
        result
    }

    fn composite_unbounded_layer<R>(
        &mut self,
        blend: BlendMode,
        draw: &mut impl FnMut(&mut Self) -> Result<R, ImageError>,
    ) -> Result<R, ImageError> {
        let draw_blend = self.state.blend;
        let layer = allocate(self.width, self.height)?;
        let target = std::mem::replace(&mut self.bitmap, layer);
        let clip = self.state.clip.take();
        let filter = self.state.filter.take();
        if draw_blend != BlendMode::Destination {
            self.state.blend = BlendMode::SourceOver;
        }
        self.frozen = None;
        let result = draw(self);
        self.state.blend = draw_blend;
        self.state.clip = clip;
        self.state.filter = filter.clone();
        self.frozen = None;
        let mut layer = std::mem::replace(&mut self.bitmap, target);
        if result.is_ok() {
            if let (Some(filters), Some(layer)) = (filter.as_ref().map(|filter| &*filter.operations), layer.as_mut()) {
                if !filters.is_empty() {
                    self.filter_pixmap(layer, filters, self.state.transform)?;
                }
            }
        }
        if let (Some(target), Some(layer)) = (&mut self.bitmap, layer) {
            let paint = tiny_skia::PixmapPaint {
                opacity: 1.0,
                blend_mode: blend,
                quality: FilterQuality::Nearest,
            };
            if self.state.clip.is_some() || !blit::draw_at_offset(target, layer.as_ref(), 0, 0, 1.0, blend) {
                target.draw_pixmap(
                    0,
                    0,
                    layer.as_ref(),
                    &paint,
                    Transform::identity(),
                    self.state.clip.as_deref(),
                );
            }
            self.changed();
        }
        result
    }

    /// Composite a completed layer once with its entry alpha and blend mode,
    /// restoring entry state and discarding unmatched inner save calls. The
    /// entry state is restored even when filtering fails; the failed layer is
    /// then not composited and the error is returned beside the entry depth.
    pub fn end_layer(&mut self) -> Option<(usize, Result<(), ImageError>)> {
        let layer = self.layers.pop()?;
        let mut source = std::mem::replace(&mut self.bitmap, layer.bitmap);
        self.saved.truncate(layer.saved_depth);
        self.state = layer.state;
        self.frozen = None;
        let state_filter = self.state.filter.as_ref().map(|filter| filter.operations.clone());
        let mut outcome = Ok(());
        for filters in [layer.filter, state_filter].into_iter().flatten() {
            if let Some(source) = source.as_mut() {
                if !filters.is_empty() {
                    outcome = self.filter_pixmap(source, &filters, self.state.transform);
                    if outcome.is_err() {
                        break;
                    }
                }
            }
        }
        if outcome.is_ok() {
            if let (Some(target), Some(source)) = (&mut self.bitmap, source) {
                let paint = tiny_skia::PixmapPaint {
                    opacity: self.state.alpha,
                    blend_mode: self.state.blend,
                    quality: FilterQuality::Nearest,
                };
                target.draw_pixmap(0, 0, source.as_ref(), &paint,
                    Transform::identity(), self.state.clip.as_deref());
            }
        }
        self.changed();
        Some((layer.saved_depth, outcome))
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, width: f32, height: f32) -> Result<(), ImageError> {
        if !self.recording() {
            return self.rect(x, y, width, height, false);
        }
        if let Some(rect) = rectangle(x, y, width, height) {
            if self.opaque_fill_covers_canvas(rect) {
                self.discard_recording(record::Discard::Overdraw);
            }
            self.push(record::OpKind::FillRect(rect), 0);
        }
        Ok(())
    }
    pub fn clear_rect(&mut self, x: f32, y: f32, width: f32, height: f32) {
        if !self.recording() {
            let _ = self.rect(x, y, width, height, true);
            return;
        }
        let Some(rect) = rectangle(x, y, width, height) else {
            return;
        };
        if self.is_blank() {
            self.changed();
        } else if self.clear_covers_canvas(rect) {
            self.discard_recording(record::Discard::Overdraw);
            self.changed();
        } else {
            self.push(record::OpKind::ClearRect(rect), 0);
        }
    }

    /// Draw an RGBA image into the destination rectangle using the current
    /// canvas transform, clip, alpha, and composite operation.
    pub fn draw_image(
        &mut self,
        image: &Rgba8Image,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), ImageError> {
        self.flush();
        self.draw_image_legacy_impl(image, x, y, width, height)
    }

    /// Draw an image source whose bitmap was created with a specified alpha
    /// preprocessing mode. `premultiply_alpha=false` filters straight RGBA
    /// channels before the normal Canvas compositing conversion.
    pub fn draw_image_with_alpha_behavior(
        &mut self,
        image: &Rgba8Image,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        premultiply_alpha: bool,
    ) -> Result<(), ImageError> {
        self.flush();
        if premultiply_alpha {
            return self.draw_image_legacy_impl(image, x, y, width, height);
        }
        let transform = self.state.transform;
        let scale_x = transform.sx.hypot(transform.ky);
        let scale_y = transform.kx.hypot(transform.sy);
        let target_width = (width.abs() * scale_x).ceil();
        let target_height = (height.abs() * scale_y).ceil();
        if !target_width.is_finite()
            || !target_height.is_finite()
            || target_width > u32::MAX as f32
            || target_height > u32::MAX as f32
        {
            return Err(ImageError::TooLarge);
        }
        let target_width = (target_width as u32).max(1);
        let target_height = (target_height as u32).max(1);
        let filtered = if target_width == image.width && target_height == image.height {
            std::borrow::Cow::Borrowed(image)
        } else {
            std::borrow::Cow::Owned(resize_image_straight_with_quality(
                image,
                target_width,
                target_height,
                ImageResizeQuality::Medium,
            )?)
        };
        self.draw_image_legacy_impl(&filtered, x, y, width, height)
    }

    pub fn draw_image_crop_with_alpha_behavior(
        &mut self,
        image: &Rgba8Image,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        dx: f32,
        dy: f32,
        dw: f32,
        dh: f32,
        premultiply_alpha: bool,
    ) -> Result<(), ImageError> {
        if premultiply_alpha {
            return self.draw_image_crop(image, sx, sy, sw, sh, dx, dy, dw, dh);
        }
        self.flush();
        let Some(geometry) = crop_geometry(image.width, image.height, [sx, sy, sw, sh, dx, dy, dw, dh]) else {
            return Ok(());
        };
        let crop = crop_pixels(image, &geometry)?;
        self.draw_image_with_alpha_behavior(&crop, geometry.dx, geometry.dy, geometry.dw, geometry.dh, false)
    }

    fn draw_image_legacy_impl(
        &mut self,
        image: &Rgba8Image,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), ImageError> {
        self.draw_image_legacy_cached(image, None, x, y, width, height)
    }

    /// Draws a shared decoded image, reusing its premultiplied form across draws.
    pub(super) fn draw_image_legacy_shared(
        &mut self,
        image: &std::sync::Arc<Rgba8Image>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), ImageError> {
        self.draw_image_legacy_cached(image, Some(image), x, y, width, height)
    }

    fn draw_image_legacy_cached(
        &mut self,
        image: &Rgba8Image,
        shared: Option<&std::sync::Arc<Rgba8Image>>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), ImageError> {
        if ![x, y, width, height].iter().all(|v| v.is_finite()) || width == 0.0 || height == 0.0 {
            return Ok(());
        }
        if image.pixels.len() != pixel_bytes(image.width, image.height)? {
            return Err(ImageError::InvalidViewport);
        }
        if image.width == 0 || image.height == 0 {
            return Ok(());
        }
        let (x, width) = if width < 0.0 {
            (x + width, -width)
        } else {
            (x, width)
        };
        let (y, height) = if height < 0.0 {
            (y + height, -height)
        } else {
            (y, height)
        };
        if let Some(shared) = shared {
            return match premultiplied_view(shared)? {
                Premultiplied::Opaque => {
                    let view = tiny_skia::PixmapRef::from_bytes(&image.pixels, image.width, image.height)
                        .ok_or(ImageError::TooLarge)?;
                    self.draw_pixmap_source(view, x, y, width, height)
                }
                Premultiplied::Pixmap(source) => self.draw_pixmap_source((*source).as_ref(), x, y, width, height),
            };
        }
        let source = premultiplied_pixmap(image)?;
        self.draw_pixmap_source(source.as_ref(), x, y, width, height)
    }

    pub(super) fn draw_pixmap_source(
        &mut self,
        source: tiny_skia::PixmapRef<'_>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), ImageError> {
        let sx = width / source.width() as f32;
        let sy = height / source.height() as f32;
        let transform = self.state.transform;
        if self.unbounded_blend() {
            // Without a clip, filter or shadow, a whole-pixel draw composites
            // in one pass what the transparent layer would.
            let shadow = self.state.shadow_color[3] != 0
                && (self.state.shadow_blur != 0.0 || self.state.shadow_offset_x != 0.0 || self.state.shadow_offset_y != 0.0);
            let placed = Transform::from_row(sx * transform.sx, sx * transform.kx, sy * transform.ky, sy * transform.sy,
                transform.sx * x + transform.ky * y + transform.tx, transform.kx * x + transform.sy * y + transform.ty);
            if !self.filter_active() && !shadow && self.state.clip.is_none() {
                if let Some((dx, dy)) = whole_pixel_offset(placed) {
                    self.materialize()?;
                    if let Some(bitmap) = &mut self.bitmap {
                        if blit::composite_through_layer(bitmap, source, dx, dy, self.state.alpha, self.state.blend) {
                            self.changed();
                            return Ok(());
                        }
                    }
                }
            }
            return self.composite_unbounded(|surface| surface.draw_pixmap_source(source, x, y, width, height));
        }
        self.materialize()?;
        let destination_transform = |transform: Transform| {
            Transform::from_row(
                transform.sx * sx,
                transform.kx * sx,
                transform.ky * sy,
                transform.sy * sy,
                transform.sx * x + transform.ky * y + transform.tx,
                transform.kx * x + transform.sy * y + transform.ty,
            )
        };
        if let Some(bounds) =
            Rect::from_xywh(x, y, width, height).and_then(|rect| rect.transform(transform))
        {
            let shadow_paint = PixmapPaint {
                opacity: self.state.alpha,
                blend_mode: BlendMode::SourceOver,
                quality: FilterQuality::Bilinear,
            };
            draw_canvas_shadow(
                &mut self.bitmap,
                self.width,
                self.height,
                &self.state,
                transform,
                bounds,
                0,
                |target, shadow_transform| {
                    target.draw_pixmap(
                        0,
                        0,
                        source,
                        &shadow_paint,
                        destination_transform(shadow_transform),
                        None,
                    );
                },
            )?;
        }
        let paint = PixmapPaint {
            opacity: self.state.alpha,
            blend_mode: self.state.blend,
            quality: self.state.image_filter_quality(),
        };
        if let Some(bitmap) = &mut self.bitmap {
            let placed = destination_transform(transform);
            let whole_pixels = self.state.clip.is_none().then(|| whole_pixel_offset(placed)).flatten();
            if !whole_pixels.is_some_and(|(dx, dy)| blit::draw_at_offset(bitmap, source, dx, dy, paint.opacity, paint.blend_mode)) {
                bitmap.draw_pixmap(0, 0, source, &paint, placed, self.state.clip.as_deref());
            }
            self.changed();
        }
        Ok(())
    }

    /// Draws a source crop, clipping source coordinates to the image before
    /// scaling. Negative crop dimensions extend toward the preceding edge
    /// without flipping the sampled pixels.
    pub fn draw_image_crop(
        &mut self,
        image: &Rgba8Image,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        dx: f32,
        dy: f32,
        dw: f32,
        dh: f32,
    ) -> Result<(), ImageError> {
        self.flush();
        self.draw_image_crop_now(image, [sx, sy, sw, sh, dx, dy, dw, dh])
    }

    pub(super) fn draw_pixmap_geometry(&mut self, source: &Pixmap, geometry: record::SourceGeometry) -> Result<(), ImageError> {
        match geometry {
            record::SourceGeometry::Scaled { x, y, width, height } => {
                if ![x, y, width, height].iter().all(|v| v.is_finite()) || width == 0.0 || height == 0.0 {
                    return Ok(());
                }
                if source.width() == 0 || source.height() == 0 {
                    return Ok(());
                }
                let (x, width) = if width < 0.0 { (x + width, -width) } else { (x, width) };
                let (y, height) = if height < 0.0 { (y + height, -height) } else { (y, height) };
                self.draw_pixmap_source(source.as_ref(), x, y, width, height)
            }
            record::SourceGeometry::Crop { sx, sy, sw, sh, dx, dy, dw, dh } => {
                let rects = [sx, sy, sw, sh, dx, dy, dw, dh];
                if !rects.iter().all(|v| v.is_finite()) || sw == 0.0 || sh == 0.0 || dw == 0.0 || dh == 0.0 {
                    return Ok(());
                }
                let Some(crop) = crop_geometry(source.width(), source.height(), rects) else {
                    return Ok(());
                };
                if crop.width == 0 || crop.height == 0 {
                    return Ok(());
                }
                let rect = tiny_skia::IntRect::from_xywh(crop.x0 as i32, crop.y0 as i32, crop.width, crop.height)
                    .ok_or(ImageError::InvalidViewport)?;
                let cropped = source.clone_rect(rect).ok_or(ImageError::InvalidViewport)?;
                self.draw_pixmap_geometry(&cropped, record::SourceGeometry::Scaled { x: crop.dx, y: crop.dy, width: crop.dw, height: crop.dh })
            }
        }
    }

    fn draw_image_crop_now(&mut self, image: &Rgba8Image, rects: [f32; 8]) -> Result<(), ImageError> {
        if !rects.iter().all(|v| v.is_finite()) || rects[2] == 0.0 || rects[3] == 0.0 || rects[6] == 0.0 || rects[7] == 0.0 {
            return Ok(());
        }
        if image.pixels.len() != pixel_bytes(image.width, image.height)? {
            return Err(ImageError::InvalidViewport);
        }
        let Some(geometry) = crop_geometry(image.width, image.height, rects) else {
            return Ok(());
        };
        let crop = crop_pixels(image, &geometry)?;
        self.draw_image_legacy_impl(&crop, geometry.dx, geometry.dy, geometry.dw, geometry.dh)
    }

    /// Shapes and rasterizes one Canvas text run through the shared font
    /// provider. Glyph coverage is rasterized by `lumen-html-text`; tiny-skia
    /// applies the Canvas transform, clip, paint, and compositing state.
    pub fn fill_text(
        &mut self,
        font: &dyn FontProvider,
        text: &str,
        size: f32,
        font_spec: &FontSpec,
        rtl: bool,
        x: f32,
        scale_anchor_x: f32,
        baseline_y: f32,
        max_width: Option<f32>,
        options: &CanvasTextOptions,
    ) -> Result<f32, ImageError> {
        self.flush();
        if self.unbounded_blend() {
            return self.composite_unbounded(|surface| {
                surface.fill_text(font, text, size, font_spec, rtl, x, scale_anchor_x, baseline_y, max_width, options)
            });
        }
        if !x.is_finite() || !baseline_y.is_finite() || !size.is_finite() || size <= 0.0 {
            return Ok(0.0);
        }
        let run = font
            .shape_canvas_text(text, size, rtl, font_spec, options)
            .map_err(|_| ImageError::Font("text shaping failed"))?;
        if run.glyphs.is_empty() || self.width == 0 || self.height == 0 {
            return Ok(run.width);
        }
        self.materialize()?;
        let horizontal_scale = max_width
            .filter(|width| width.is_finite() && *width >= 0.0 && run.width > *width)
            .map_or(1.0, |width| width / run.width);
        if horizontal_scale <= 0.0 {
            return Ok(run.width);
        }
        let width_transform = Transform::from_row(
            horizontal_scale,
            0.0,
            0.0,
            1.0,
            scale_anchor_x * (1.0 - horizontal_scale),
            0.0,
        );
        let text_transform = self.state.transform.pre_concat(width_transform);
        let Some((origin_x, origin_y, region_width, region_height)) = text_ink_region(
            text_ink_bounds(font, &run, size, x, baseline_y, text_transform)?,
            text_transform,
            self.width,
            self.height,
        )?
        else {
            return Ok(run.width);
        };
        let mut glyphs = Pixmap::new(region_width, region_height).ok_or(ImageError::TooLarge)?;
        let Some(glyph_transform) = localized_text_transform(
            self.state.transform,
            width_transform,
            text_transform,
            origin_x,
            origin_y,
        ) else {
            return Ok(run.width);
        };
        let pixmap_paint = PixmapPaint {
            blend_mode: BlendMode::SourceOver,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        for glyph in run.glyphs.iter() {
            let coverage = font
                .rasterize_glyph(glyph.face, glyph.id, size * glyph.size_scale)
                .map_err(ImageError::Font)?;
            if coverage.width == 0 || coverage.height == 0 {
                continue;
            }
            let width = u32::try_from(coverage.width).map_err(|_| ImageError::TooLarge)?;
            let height = u32::try_from(coverage.height).map_err(|_| ImageError::TooLarge)?;
            let mut source = Pixmap::new(width, height).ok_or(ImageError::TooLarge)?;
            if source.data().len() / 4 != coverage.alpha.len() {
                return Err(ImageError::InvalidViewport);
            }
            for (pixel, alpha) in source
                .data_mut()
                .chunks_exact_mut(4)
                .zip(coverage.alpha.into_iter())
            {
                pixel.copy_from_slice(&[alpha, alpha, alpha, alpha]);
            }
            let left = ((x + glyph.x).round() as i32).saturating_add(coverage.x_min);
            let top = ((baseline_y - glyph.y).round() as i32)
                .saturating_sub(coverage.y_min)
                .saturating_sub(i32::try_from(coverage.height).map_err(|_| ImageError::TooLarge)?);
            glyphs.draw_pixmap(
                left,
                top,
                source.as_ref(),
                &pixmap_paint,
                glyph_transform,
                None,
            );
        }
        let gradient_image = self
            .state
            .fill_gradient
            .as_deref()
            .and_then(|gradient| gradient.equal_radial_bitmap(self.width, self.height));
        let paint = Self::paint(
            self.state.blend,
            self.state.alpha,
            self.state.fill,
            self.state.fill_gradient.as_deref(),
            self.state.fill_pattern.as_deref(),
            self.state.transform,
            gradient_image.as_ref(),
        );
        let pattern_clip = self.pattern_clip(self.state.fill_pattern.as_deref());
        if self.state.shadow_color[3] != 0
            && (self.state.shadow_blur != 0.0
                || self.state.shadow_offset_x != 0.0
                || self.state.shadow_offset_y != 0.0)
            && !matches!(self.state.blend, BlendMode::Clear | BlendMode::Source)
        {
            if let Some((left, top, width, height, shadow_mask)) = cropped_alpha_mask(
                &glyphs,
                pattern_clip.as_ref(),
                origin_x,
                origin_y,
                self.width,
                self.height,
            )? {
                let source_origin_x = origin_x.checked_add(left).ok_or(ImageError::TooLarge)?;
                let source_origin_y = origin_y.checked_add(top).ok_or(ImageError::TooLarge)?;
                let shadow_paint = Self::paint(
                    BlendMode::SourceOver,
                    self.state.alpha,
                    self.state.fill,
                    self.state.fill_gradient.as_deref(),
                    self.state.fill_pattern.as_deref(),
                    self.state.transform,
                    gradient_image.as_ref(),
                );
                let Some(mut source) = Pixmap::new(width, height) else {
                    return Err(ImageError::TooLarge);
                };
                let Some(source_rect) = Rect::from_xywh(
                    source_origin_x as f32,
                    source_origin_y as f32,
                    width as f32,
                    height as f32,
                ) else {
                    return Ok(run.width);
                };
                source.fill_rect(
                    source_rect,
                    &shadow_paint,
                    Transform::from_translate(-(source_origin_x as f32), -(source_origin_y as f32)),
                    Some(&shadow_mask),
                );
                let reserved_bytes = shadow_mask
                    .data()
                    .len()
                    .checked_add(source.data().len())
                    .and_then(|bytes| bytes.checked_add(glyphs.data().len()))
                    .and_then(|bytes| {
                        pattern_clip
                            .as_ref()
                            .map_or(Some(bytes), |clip| bytes.checked_add(clip.data().len()))
                    })
                    .and_then(|bytes| {
                        gradient_image.as_ref().map_or(Some(bytes), |gradient| {
                            bytes.checked_add(gradient.data().len())
                        })
                    })
                    .ok_or(ImageError::TooLarge)?;
                draw_canvas_shadow_from_pixmap(
                    &mut self.bitmap,
                    self.width,
                    self.height,
                    &self.state,
                    &source,
                    source_origin_x,
                    source_origin_y,
                    1.0,
                    reserved_bytes,
                )?;
            }
        }

        let mut mask = Mask::new(self.width, self.height).ok_or(ImageError::TooLarge)?;
        for (local_index, pixel) in glyphs.pixels().iter().enumerate() {
            let local_x = local_index as u32 % region_width;
            let local_y = local_index as u32 / region_width;
            let canvas_index = (origin_y as usize + local_y as usize) * self.width as usize
                + origin_x as usize
                + local_x as usize;
            mask.data_mut()[canvas_index] = pixel.alpha();
        }
        if let Some(clip) = pattern_clip.as_ref().or(self.state.clip.as_deref()) {
            for (coverage, clip_coverage) in mask.data_mut().iter_mut().zip(clip.data()) {
                *coverage = ((*coverage as u16 * *clip_coverage as u16 + 127) / 255) as u8;
            }
        }
        if let Some(bitmap) = &mut self.bitmap {
            if let Some(rect) = Rect::from_xywh(0.0, 0.0, self.width as f32, self.height as f32) {
                bitmap.fill_rect(rect, &paint, Transform::identity(), Some(&mask));
                self.changed();
            }
        }
        Ok(run.width)
    }

    /// Strokes shaped glyph outlines with the current canvas stroke style.
    /// The font provider supplies native vector contours; no bitmap dilation
    /// or synthetic outline approximation is used.
    pub fn stroke_text(
        &mut self,
        font: &dyn FontProvider,
        text: &str,
        size: f32,
        font_spec: &FontSpec,
        rtl: bool,
        origin_x: f32,
        scale_anchor_x: f32,
        baseline_y: f32,
        max_width: Option<f32>,
        options: &CanvasTextOptions,
    ) -> Result<f32, ImageError> {
        self.flush();
        if self.unbounded_blend() {
            return self.composite_unbounded(|surface| {
                surface.stroke_text(font, text, size, font_spec, rtl, origin_x, scale_anchor_x, baseline_y, max_width, options)
            });
        }
        if !origin_x.is_finite() || !baseline_y.is_finite() || !size.is_finite() || size <= 0.0 {
            return Ok(0.0);
        }
        let run = font
            .shape_canvas_text(text, size, rtl, font_spec, options)
            .map_err(|_| ImageError::Font("text shaping failed"))?;
        if run.glyphs.is_empty() || self.width == 0 || self.height == 0 {
            return Ok(run.width);
        }
        self.materialize()?;
        let horizontal_scale = max_width
            .filter(|width| width.is_finite() && *width >= 0.0 && run.width > *width)
            .map_or(1.0, |width| width / run.width);
        if horizontal_scale <= 0.0 {
            return Ok(run.width);
        }
        let mut builder = PathBuilder::new();
        for glyph in run.glyphs.iter() {
            let outline = font
                .outline_glyph(glyph.face, glyph.id, size * glyph.size_scale)
                .map_err(ImageError::Font)?;
            for command in outline.commands {
                let point = |glyph_x: f32, glyph_y: f32| {
                    (origin_x + glyph.x + glyph_x, baseline_y - glyph.y - glyph_y)
                };
                match command {
                    GlyphOutlineCommand::MoveTo(x, y) => {
                        let (x, y) = point(x, y);
                        builder.move_to(x, y);
                    }
                    GlyphOutlineCommand::LineTo(x, y) => {
                        let (x, y) = point(x, y);
                        builder.line_to(x, y);
                    }
                    GlyphOutlineCommand::QuadTo(x1, y1, x, y) => {
                        let (x1, y1) = point(x1, y1);
                        let (x, y) = point(x, y);
                        builder.quad_to(x1, y1, x, y);
                    }
                    GlyphOutlineCommand::CurveTo(x1, y1, x2, y2, x, y) => {
                        let (x1, y1) = point(x1, y1);
                        let (x2, y2) = point(x2, y2);
                        let (x, y) = point(x, y);
                        builder.cubic_to(x1, y1, x2, y2, x, y);
                    }
                    GlyphOutlineCommand::Close => builder.close(),
                }
            }
        }
        let Some(path) = builder.finish() else {
            return Ok(run.width);
        };
        let width_transform = Transform::from_row(
            horizontal_scale,
            0.0,
            0.0,
            1.0,
            scale_anchor_x * (1.0 - horizontal_scale),
            0.0,
        );
        let transform = self.state.transform.pre_concat(width_transform);
        let gradient_image = self
            .state
            .stroke_gradient
            .as_deref()
            .and_then(|gradient| gradient.equal_radial_bitmap(self.width, self.height));
        let paint = Self::paint(
            self.state.blend,
            self.state.alpha,
            self.state.stroke,
            self.state.stroke_gradient.as_deref(),
            self.state.stroke_pattern.as_deref(),
            transform,
            gradient_image.as_ref(),
        );
        let pattern_clip = self.pattern_clip(self.state.stroke_pattern.as_deref());
        if let Some(mut bounds) = path.bounds().transform(transform) {
            let scale_x = transform.sx.hypot(transform.ky);
            let scale_y = transform.kx.hypot(transform.sy);
            let outset = f64::from(self.state.line.width)
                * f64::from(scale_x.max(scale_y))
                * self.state.miter_limit.max(1.0)
                * 0.5;
            if outset.is_finite() && outset <= f64::from(f32::MAX) {
                let outset = outset as f32;
                if let Some(expanded) = Rect::from_xywh(
                    bounds.x() - outset,
                    bounds.y() - outset,
                    bounds.width() + outset * 2.0,
                    bounds.height() + outset * 2.0,
                ) {
                    bounds = expanded;
                }
            }
            let shadow_paint = Self::paint(
                BlendMode::SourceOver,
                self.state.alpha,
                self.state.stroke,
                self.state.stroke_gradient.as_deref(),
                self.state.stroke_pattern.as_deref(),
                transform,
                gradient_image.as_ref(),
            );
            let line = &self.state.line;
            draw_canvas_shadow(
                &mut self.bitmap,
                self.width,
                self.height,
                &self.state,
                transform,
                bounds,
                0,
                |source, shadow_transform| {
                    source.stroke_path(&path, &shadow_paint, line, shadow_transform, None)
                },
            )?;
        }
        if let Some(bitmap) = &mut self.bitmap {
            bitmap.stroke_path(
                &path,
                &paint,
                &self.state.line,
                transform,
                pattern_clip.as_ref().or(self.state.clip.as_deref()),
            );
            self.changed();
        }
        Ok(run.width)
    }

    pub fn measure_text(
        &self,
        font: &dyn FontProvider,
        text: &str,
        size: f32,
        font_spec: &FontSpec,
        rtl: bool,
        options: &CanvasTextOptions,
    ) -> Result<ShapedRun, ImageError> {
        font.shape_canvas_text(text, size, rtl, font_spec, options)
            .map_err(|_| ImageError::Font("text shaping failed"))
    }
    fn rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        clear: bool,
    ) -> Result<(), ImageError> {
        let Some(rect) = rectangle(x, y, width, height) else {
            return Ok(());
        };
        if !clear && self.unbounded_blend() {
            return self.composite_unbounded(|surface| surface.rect(x, y, width, height, false));
        }
        if clear && self.lazy && self.alias.is_none() {
            self.changed();
            return Ok(());
        }
        self.materialize()?;
        let gradient_image = if clear {
            None
        } else {
            self.state
                .fill_gradient
                .as_deref()
                .and_then(|gradient| gradient.equal_radial_bitmap(self.width, self.height))
        };
        if !clear {
            if let Some(bounds) = rect.transform(self.state.transform) {
                let source_paint = Self::paint(
                    BlendMode::SourceOver,
                    self.state.alpha,
                    self.state.fill,
                    self.state.fill_gradient.as_deref(),
                    self.state.fill_pattern.as_deref(),
                    self.state.transform,
                    gradient_image.as_ref(),
                );
                draw_canvas_shadow(
                    &mut self.bitmap,
                    self.width,
                    self.height,
                    &self.state,
                    self.state.transform,
                    bounds,
                    0,
                    |source, transform| source.fill_rect(rect, &source_paint, transform, None),
                )?;
            }
        }
        let paint = if clear {
            // DestinationOut with an opaque source applies the clip coverage
            // to destination alpha, including partially covered edge pixels.
            Paint {
                blend_mode: BlendMode::DestinationOut,
                ..Paint::default()
            }
        } else {
            Self::paint(
                self.state.blend,
                self.state.alpha,
                self.state.fill,
                self.state.fill_gradient.as_deref(),
                self.state.fill_pattern.as_deref(),
                self.state.transform,
                gradient_image.as_ref(),
            )
        };
        let pattern_clip = if clear {
            None
        } else {
            self.pattern_clip(self.state.fill_pattern.as_deref())
        };
        if let Some(bitmap) = &mut self.bitmap {
            bitmap.fill_rect(
                rect,
                &paint,
                self.state.transform,
                pattern_clip.as_ref().or(self.state.clip.as_deref()),
            );
            self.changed();
        }
        Ok(())
    }

    pub fn fill_path(&mut self, path: &Path, rule: FillRule) -> Result<(), ImageError> {
        if self.recording() {
            self.push(record::OpKind::FillPath(path.clone(), rule), record::path_bytes(path));
            return Ok(());
        }
        self.fill_path_now(path, rule)
    }

    pub fn stroke_path(&mut self, path: &Path) -> Result<(), ImageError> {
        if self.recording() {
            self.push(record::OpKind::StrokePath(path.clone()), record::path_bytes(path));
            return Ok(());
        }
        self.stroke_path_now(path)
    }

    fn fill_path_now(&mut self, path: &Path, rule: FillRule) -> Result<(), ImageError> {
        if self.unbounded_blend() {
            return self.composite_unbounded(|surface| surface.fill_path_now(path, rule));
        }
        self.materialize()?;
        let gradient_image = self
            .state
            .fill_gradient
            .as_deref()
            .and_then(|gradient| gradient.equal_radial_bitmap(self.width, self.height));
        if let Some(bounds) = path.bounds().transform(self.state.transform) {
            let source_paint = Self::paint(
                BlendMode::SourceOver,
                self.state.alpha,
                self.state.fill,
                self.state.fill_gradient.as_deref(),
                self.state.fill_pattern.as_deref(),
                self.state.transform,
                gradient_image.as_ref(),
            );
            draw_canvas_shadow(
                &mut self.bitmap,
                self.width,
                self.height,
                &self.state,
                self.state.transform,
                bounds,
                0,
                |source, transform| source.fill_path(path, &source_paint, rule, transform, None),
            )?;
        }
        let paint = Self::paint(
            self.state.blend,
            self.state.alpha,
            self.state.fill,
            self.state.fill_gradient.as_deref(),
            self.state.fill_pattern.as_deref(),
            self.state.transform,
            gradient_image.as_ref(),
        );
        let pattern_clip = self.pattern_clip(self.state.fill_pattern.as_deref());
        if let Some(bitmap) = &mut self.bitmap {
            bitmap.fill_path(
                path,
                &paint,
                rule,
                self.state.transform,
                pattern_clip.as_ref().or(self.state.clip.as_deref()),
            );
            self.changed();
        }
        Ok(())
    }
    pub(crate) fn clip_alpha(&self)->Option<&[u8]> {self.state.clip.as_deref().map(Mask::data)}

    pub(crate) fn source_path_bounded(&mut self,path:&Path,rule:FillRule,stroke:bool,max_bytes:usize)->Result<(),ImageError> {
        self.flush();
        if self.state.shadow_color[3]!=0 || self.state.fill_pattern.is_some() || self.state.stroke_pattern.is_some() {return Err(ImageError::InvalidViewport);}
        self.materialize()?;
        let gradient=if stroke{self.state.stroke_gradient.as_deref()}else{self.state.fill_gradient.as_deref()};
        let custom=gradient.map(|gradient|gradient.equal_radial_bitmap_with_budget(self.width,self.height,Some(max_bytes))).transpose()?.flatten();
        let remaining=max_bytes.checked_sub(custom.as_ref().map_or(0,|bitmap|bitmap.data().len())).ok_or(ImageError::TooLarge)?;
        let paint=Self::paint_with_budget(self.state.blend,self.state.alpha,if stroke{self.state.stroke}else{self.state.fill},gradient,None,self.state.transform,custom.as_ref(),Some(remaining))?;
        let remaining=remaining.checked_sub(paint.shader.allocated_bytes()).ok_or(ImageError::TooLarge)?;
        if let Some(bitmap)=&mut self.bitmap {
            if stroke {bitmap.stroke_path_bounded(path,&paint,&self.state.line,self.state.transform,self.state.clip.as_deref(),remaining).map_err(|_|ImageError::TooLarge)?;}
            else{bitmap.fill_path_bounded(path,&paint,rule,self.state.transform,self.state.clip.as_deref(),remaining).map_err(|_|ImageError::TooLarge)?;}
        }
        drop(paint);self.changed();Ok(())
    }

    fn stroke_path_now(&mut self, path: &Path) -> Result<(), ImageError> {
        if self.unbounded_blend() {
            return self.composite_unbounded(|surface| surface.stroke_path_now(path));
        }
        self.materialize()?;
        let gradient_image = self
            .state
            .stroke_gradient
            .as_deref()
            .and_then(|gradient| gradient.equal_radial_bitmap(self.width, self.height));
        if let Some(mut bounds) = path.bounds().transform(self.state.transform) {
            let transform = self.state.transform;
            let scale_x = transform.sx.hypot(transform.ky);
            let scale_y = transform.kx.hypot(transform.sy);
            let outset = f64::from(self.state.line.width)
                * f64::from(scale_x.max(scale_y))
                * self.state.miter_limit.max(1.0)
                * 0.5;
            if outset.is_finite() && outset <= f64::from(f32::MAX) {
                let outset = outset as f32;
                if let Some(expanded) = Rect::from_xywh(
                    bounds.x() - outset,
                    bounds.y() - outset,
                    bounds.width() + outset * 2.0,
                    bounds.height() + outset * 2.0,
                ) {
                    bounds = expanded;
                }
            }
            let source_paint = Self::paint(
                BlendMode::SourceOver,
                self.state.alpha,
                self.state.stroke,
                self.state.stroke_gradient.as_deref(),
                self.state.stroke_pattern.as_deref(),
                self.state.transform,
                gradient_image.as_ref(),
            );
            let line = &self.state.line;
            draw_canvas_shadow(
                &mut self.bitmap,
                self.width,
                self.height,
                &self.state,
                self.state.transform,
                bounds,
                0,
                |source, transform| source.stroke_path(path, &source_paint, line, transform, None),
            )?;
        }
        let paint = Self::paint(
            self.state.blend,
            self.state.alpha,
            self.state.stroke,
            self.state.stroke_gradient.as_deref(),
            self.state.stroke_pattern.as_deref(),
            self.state.transform,
            gradient_image.as_ref(),
        );
        let pattern_clip = self.pattern_clip(self.state.stroke_pattern.as_deref());
        if let Some(bitmap) = &mut self.bitmap {
            bitmap.stroke_path(
                path,
                &paint,
                &self.state.line,
                self.state.transform,
                pattern_clip.as_ref().or(self.state.clip.as_deref()),
            );
            self.changed();
        }
        Ok(())
    }
    pub fn clip_path(&mut self, path: &Path, rule: FillRule) {
        self.frozen = None;
        if let Some(clip) = &mut self.state.clip {
            std::sync::Arc::make_mut(clip).intersect_path(path, rule, true, self.state.transform);
        } else if let Some(mut clip) = Mask::new(self.width, self.height) {
            clip.fill_path(path, rule, true, self.state.transform);
            self.state.clip = Some(std::sync::Arc::new(clip));
        }
    }

    /// Intersect the current clip with the union of the supplied transformed
    /// paths. SVG clipPath children contribute a logical OR before ancestor
    /// clip regions are intersected.
    pub fn clip_paths_union(&mut self,paths:&[(&Path,FillRule,Transform)])->Result<(),ImageError> {
        self.clip_paths_union_with_budget(paths,None)
    }
    pub(crate) fn clip_paths_union_bounded(&mut self,paths:&[(&Path,FillRule,Transform)],max_bytes:usize)->Result<(),ImageError> {
        self.clip_paths_union_with_budget(paths,Some(max_bytes))
    }
    fn clip_paths_union_with_budget(&mut self,paths:&[(&Path,FillRule,Transform)],budget:Option<usize>)->Result<(),ImageError> {
        let pixels=(self.width as usize).checked_mul(self.height as usize).ok_or(ImageError::TooLarge)?;
        let rgba=pixels.checked_mul(4).ok_or(ImageError::TooLarge)?;
        let existing=self.state.clip.as_ref().map_or(0,|clip|clip.data().len());
        if budget.is_some_and(|limit|rgba.checked_add(existing).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
        let mut pixmap=Pixmap::new(self.width,self.height).ok_or(ImageError::TooLarge)?;
        let occupied=pixmap.data().len().checked_add(existing).ok_or(ImageError::TooLarge)?;
        let scan_budget=budget.map(|limit|limit.checked_sub(occupied).ok_or(ImageError::TooLarge)).transpose()?;
        let mut paint = Paint::default();
        paint.set_color(Color::WHITE);
        for (path, rule, transform) in paths {
            if let Some(limit)=scan_budget {pixmap.fill_path_bounded(path,&paint,*rule,*transform,None,limit).map_err(|_|ImageError::TooLarge)?;}
            else{pixmap.fill_path(path,&paint,*rule,*transform,None);}
        }
        if budget.is_some_and(|limit|occupied.checked_add(pixels).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
        let union=Mask::from_pixmap(pixmap.as_ref(),tiny_skia::MaskType::Alpha);
        drop(pixmap);
        let combined = if let Some(existing) = self.state.clip.as_ref() {
            if budget.is_some_and(|limit|existing.data().len().checked_add(union.data().len()).and_then(|bytes|bytes.checked_add(pixels)).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
            let mut data=Vec::new();data.try_reserve_exact(pixels).map_err(|_|ImageError::TooLarge)?;
            if budget.is_some_and(|limit|existing.data().len().checked_add(union.data().len()).and_then(|bytes|bytes.checked_add(data.capacity())).is_none_or(|bytes|bytes>limit)) {return Err(ImageError::TooLarge);}
            for (left,right) in existing.data().iter().zip(union.data()) {data.push(((u16::from(*left)*u16::from(*right)+127)/255)as u8);}
            Mask::from_vec(
                data,
                tiny_skia::IntSize::from_wh(self.width, self.height)
                    .ok_or(ImageError::InvalidViewport)?,
            )
            .ok_or(ImageError::InvalidViewport)?
        } else {
            union
        };
        self.frozen = None;
        self.state.clip = Some(std::sync::Arc::new(combined));
        Ok(())
    }

    /// Snapshot in the straight-alpha format used by ImageData and HTML images.
    pub fn snapshot(&mut self) -> Rgba8Image {
        let _canvas = lumen_common::memcat::enter(lumen_common::memcat::CategoryTag::CANVAS);
        self.flush();
        let mut pixels = Vec::new();
        let published = self.layers.first().map_or(&self.bitmap, |layer| &layer.bitmap);
        if let Some(bitmap) = published {
            // Snapshots are bounded owned raster payloads. Reserve precisely
            // their RGBA storage, including sub-eight-byte images, so a caller's
            // admitted pixel lease also covers the actual Vec capacity.
            pixels.reserve_exact(bitmap.data().len());
            for pixel in bitmap.pixels() {
                // Opaque and transparent pixels, most of a canvas, need no
                // division: `demultiply` keeps the first and zeroes the second.
                match pixel.alpha() {
                    0 => pixels.extend_from_slice(&[0; 4]),
                    255 => pixels.extend_from_slice(&[pixel.red(), pixel.green(), pixel.blue(), 255]),
                    _ => {
                        let c = pixel.demultiply();
                        pixels.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
                    }
                }
            }
        } else if self.lazy {
            let aliased = self.alias.as_ref().and_then(CanvasSource::pixels);
            pixels.reserve_exact(self.width as usize * self.height as usize * 4);
            match aliased {
                Some(image) if image.width == self.width && image.height == self.height => {
                    record::count_alias_read();
                    pixels.extend(image.pixels.chunks_exact(4).flat_map(stored_pixel));
                }
                _ => pixels.resize(self.width as usize * self.height as usize * 4, 0),
            }
        }
        Rgba8Image {
            width: self.width,
            height: self.height,
            pixels,
        }
    }

    /// Clears the bitmap for `transferToImageBitmap` without resetting the
    /// context's drawing state.
    pub fn clear_bitmap(&mut self) {
        self.discard_recording(record::Discard::Cleared);
        if self.bitmap.is_some() {
            self.bitmap = None;
            self.lazy = self.width != 0 && self.height != 0;
        }
        self.alias = None;
        self.changed();
    }

    /// Pixel reads bypass the transform and clip. Samples outside the bitmap
    /// are transparent black, as required by ImageData readback.
    pub fn read_pixels(
        &mut self,
        x: i64,
        y: i64,
        width: u32,
        height: u32,
    ) -> Result<Rgba8Image, ImageError> {
        self.flush();
        let bytes = pixel_bytes(width, height)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(bytes)
            .map_err(|_| ImageError::TooLarge)?;
        pixels.resize(bytes, 0);
        let mut output = Rgba8Image {
            width,
            height,
            pixels,
        };
        let aliased = if self.bitmap.is_none() && self.lazy {
            self.alias
                .as_ref()
                .and_then(CanvasSource::pixels)
                .filter(|image| image.width == self.width && image.height == self.height)
        } else {
            None
        };
        if let Some(image) = aliased {
            record::count_alias_read();
            for row in 0..height {
                for col in 0..width {
                    let sx = x.saturating_add(i64::from(col));
                    let sy = y.saturating_add(i64::from(row));
                    if sx < 0 || sy < 0 || sx >= i64::from(self.width) || sy >= i64::from(self.height) {
                        continue;
                    }
                    let source = (sy as usize * self.width as usize + sx as usize) * 4;
                    let offset = (row as usize * width as usize + col as usize) * 4;
                    output.pixels[offset..offset + 4].copy_from_slice(&stored_pixel(&image.pixels[source..source + 4]));
                }
            }
        } else if let Some(bitmap) = &self.bitmap {
            for row in 0..height {
                for col in 0..width {
                    let sx = x.saturating_add(i64::from(col));
                    let sy = y.saturating_add(i64::from(row));
                    if sx < 0
                        || sy < 0
                        || sx >= i64::from(self.width)
                        || sy >= i64::from(self.height)
                    {
                        continue;
                    }
                    let c = bitmap.pixels()[sy as usize * self.width as usize + sx as usize]
                        .demultiply();
                    let offset = (row as usize * width as usize + col as usize) * 4;
                    output.pixels[offset..offset + 4].copy_from_slice(&[
                        c.red(),
                        c.green(),
                        c.blue(),
                        c.alpha(),
                    ]);
                }
            }
        }
        Ok(output)
    }

    /// Direct pixel replacement bypasses alpha, compositing, transform and clip.
    pub fn write_pixels(&mut self, image: &Rgba8Image, x: i32, y: i32) -> Result<(), ImageError> {
        self.write_pixels_region(
            image,
            i64::from(x),
            i64::from(y),
            0,
            0,
            image.width,
            image.height,
        )
    }

    /// Copy a source rectangle directly, without compositing, transform, or clip.
    /// The source and destination are clipped without allocating intermediate pixels.
    pub fn write_pixels_region(
        &mut self,
        image: &Rgba8Image,
        destination_x: i64,
        destination_y: i64,
        source_x: u32,
        source_y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), ImageError> {
        self.flush();
        self.write_pixels_region_now(image, destination_x, destination_y, source_x, source_y, width, height)
    }

    fn write_pixels_region_now(
        &mut self,
        image: &Rgba8Image,
        destination_x: i64,
        destination_y: i64,
        source_x: u32,
        source_y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), ImageError> {
        if image.pixels.len() != pixel_bytes(image.width, image.height)? {
            return Err(ImageError::InvalidViewport);
        }
        let source_right = source_x
            .checked_add(width)
            .ok_or(ImageError::InvalidViewport)?;
        let source_bottom = source_y
            .checked_add(height)
            .ok_or(ImageError::InvalidViewport)?;
        if source_right > image.width || source_bottom > image.height {
            return Err(ImageError::InvalidViewport);
        }
        if width == 0 || height == 0 {
            return Ok(());
        }
        let first_col = if destination_x < 0 {
            u32::try_from(destination_x.saturating_neg()).unwrap_or(u32::MAX)
        } else {
            0
        };
        let first_row = if destination_y < 0 {
            u32::try_from(destination_y.saturating_neg()).unwrap_or(u32::MAX)
        } else {
            0
        };
        let end_col = i64::from(width).min(i64::from(self.width) - destination_x);
        let end_row = i64::from(height).min(i64::from(self.height) - destination_y);
        if i64::from(first_col) >= end_col || i64::from(first_row) >= end_row {
            return Ok(());
        }
        let end_col = u32::try_from(end_col).map_err(|_| ImageError::InvalidViewport)?;
        let end_row = u32::try_from(end_row).map_err(|_| ImageError::InvalidViewport)?;
        let mut changed = false;
        self.materialize()?;
        if let Some(bitmap) = &mut self.bitmap {
            for row in first_row..end_row {
                for col in first_col..end_col {
                    let dx = destination_x + i64::from(col);
                    let dy = destination_y + i64::from(row);
                    let source_col = source_x + col;
                    let source_row = source_y + row;
                    let offset =
                        (source_row as usize * image.width as usize + source_col as usize) * 4;
                    let c = &image.pixels[offset..offset + 4];
                    bitmap.pixels_mut()[dy as usize * self.width as usize + dx as usize] =
                        tiny_skia::ColorU8::from_rgba(c[0], c[1], c[2], c[3]).premultiply();
                    changed = true;
                }
            }
        }
        if changed {
            self.changed();
        }
        Ok(())
    }

    fn paint<'a>(
        blend: BlendMode,
        alpha: f32,
        color: [u8; 4],
        gradient: Option<&CanvasGradient>,
        pattern: Option<&'a CanvasPattern>,
        canvas_transform: Transform,
        custom_gradient: Option<&'a Pixmap>,
    ) ->Paint<'a> {
        Self::paint_with_budget(blend,alpha,color,gradient,pattern,canvas_transform,custom_gradient,None)
            .unwrap_or_else(|_|Paint{blend_mode:blend,shader:Shader::SolidColor(Color::from_rgba8(0,0,0,0)),..Paint::default()})
    }
    fn paint_with_budget<'a>(
        blend: BlendMode,
        alpha: f32,
        color: [u8; 4],
        gradient: Option<&CanvasGradient>,
        pattern: Option<&'a CanvasPattern>,
        canvas_transform: Transform,
        custom_gradient: Option<&'a Pixmap>,
        budget:Option<usize>,
    ) ->Result<Paint<'a>,ImageError> {
        let mut paint = Paint {
            blend_mode: blend,
            ..Paint::default()
        };
        if let Some(gradient) = custom_gradient {
            paint.shader = Pattern::new(
                gradient.as_ref(),
                SpreadMode::Pad,
                FilterQuality::Nearest,
                alpha,
                Transform::identity(),
            );
        } else if let Some(gradient) = gradient {
            paint.shader=gradient.shader_with_budget(alpha,budget)?.unwrap_or_else(||Shader::SolidColor(Color::from_rgba8(0,0,0,0)));
        } else if let Some(pattern) = pattern {
            paint.shader = Pattern::new(
                pattern.pixmap.as_ref().as_ref(),
                SpreadMode::Repeat,
                FilterQuality::Bilinear,
                alpha,
                canvas_transform.pre_concat(pattern.source_transform()),
            );
        } else {
            paint.set_color_rgba8(
                color[0],
                color[1],
                color[2],
                (f32::from(color[3]) * alpha).round() as u8,
            );
        }
        Ok(paint)
    }

    fn pattern_clip(&self, pattern: Option<&CanvasPattern>) -> Option<Mask> {
        let pattern = pattern?;
        if pattern.repetition == CanvasPatternRepetition::Repeat {
            return None;
        }
        let transform = self.state.transform.pre_concat(pattern.source_transform());
        let inverse = transform.invert()?;
        let mut viewport = [
            Point::from_xy(0.0, 0.0),
            Point::from_xy(self.width as f32, 0.0),
            Point::from_xy(self.width as f32, self.height as f32),
            Point::from_xy(0.0, self.height as f32),
        ];
        inverse.map_points(&mut viewport);
        let min_x = viewport
            .iter()
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min);
        let max_x = viewport
            .iter()
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max);
        let min_y = viewport
            .iter()
            .map(|point| point.y)
            .fold(f32::INFINITY, f32::min);
        let max_y = viewport
            .iter()
            .map(|point| point.y)
            .fold(f32::NEG_INFINITY, f32::max);
        if ![min_x, max_x, min_y, max_y]
            .iter()
            .all(|value| value.is_finite())
        {
            return None;
        }
        let (left, top, right, bottom) = match pattern.repetition {
            CanvasPatternRepetition::Repeat => unreachable!(),
            CanvasPatternRepetition::RepeatX => (min_x, 0.0, max_x, pattern.pixmap.height() as f32),
            CanvasPatternRepetition::RepeatY => (0.0, min_y, pattern.pixmap.width() as f32, max_y),
            CanvasPatternRepetition::NoRepeat => (
                0.0,
                0.0,
                pattern.pixmap.width() as f32,
                pattern.pixmap.height() as f32,
            ),
        };
        if right <= left || bottom <= top {
            return None;
        }
        let mut builder = PathBuilder::new();
        builder.move_to(left, top);
        builder.line_to(right, top);
        builder.line_to(right, bottom);
        builder.line_to(left, bottom);
        builder.close();
        let path = builder.finish()?;
        let size = tiny_skia::IntSize::from_wh(self.width, self.height)?;
        let mut mask = if let Some(clip) = &self.state.clip {
            Mask::from_vec(clip.data().to_vec(), size)?
        } else {
            Mask::from_vec(
                vec![u8::MAX; self.width as usize * self.height as usize],
                size,
            )?
        };
        mask.intersect_path(&path, FillRule::Winding, true, transform);
        Some(mask)
    }
    fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
}

/// The part of a source image a nine-argument `drawImage` reads, and where it lands: the crop is
/// clipped to the image and the destination shrinks by the same proportions.
struct CropGeometry {
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
    dx: f32,
    dy: f32,
    dw: f32,
    dh: f32,
}

fn crop_geometry(image_width: u32, image_height: u32, rects: [f32; 8]) -> Option<CropGeometry> {
    let [sx, sy, sw, sh, dx, dy, dw, dh] = rects;
    if !rects.iter().all(|value| value.is_finite()) || sw == 0.0 || sh == 0.0 || dw == 0.0 || dh == 0.0 {
        return None;
    }
    let left = sx.min(sx + sw).max(0.0);
    let top = sy.min(sy + sh).max(0.0);
    let right = sx.max(sx + sw).min(image_width as f32);
    let bottom = sy.max(sy + sh).min(image_height as f32);
    if right <= left || bottom <= top {
        return None;
    }
    let x0 = left.floor() as u32;
    let y0 = top.floor() as u32;
    let x1 = right.ceil().min(image_width as f32) as u32;
    let y1 = bottom.ceil().min(image_height as f32) as u32;
    let source_width = sw.abs();
    let source_height = sh.abs();
    let left_ratio = ((left - sx.min(sx + sw)) / source_width).clamp(0.0, 1.0);
    let top_ratio = ((top - sy.min(sy + sh)) / source_height).clamp(0.0, 1.0);
    let right_ratio = ((right - sx.min(sx + sw)) / source_width).clamp(0.0, 1.0);
    let bottom_ratio = ((bottom - sy.min(sy + sh)) / source_height).clamp(0.0, 1.0);
    Some(CropGeometry {
        x0,
        y0,
        width: x1 - x0,
        height: y1 - y0,
        dx: dx + dw * left_ratio,
        dy: dy + dh * top_ratio,
        dw: dw * (right_ratio - left_ratio),
        dh: dh * (bottom_ratio - top_ratio),
    })
}

fn crop_pixels(image: &Rgba8Image, geometry: &CropGeometry) -> Result<Rgba8Image, ImageError> {
    let mut crop = Rgba8Image {
        width: geometry.width,
        height: geometry.height,
        pixels: vec![0; pixel_bytes(geometry.width, geometry.height)?],
    };
    let bytes = geometry.width as usize * 4;
    for row in 0..geometry.height {
        let source = ((geometry.y0 + row) as usize * image.width as usize + geometry.x0 as usize) * 4;
        let destination = row as usize * bytes;
        crop.pixels[destination..destination + bytes].copy_from_slice(&image.pixels[source..source + bytes]);
    }
    Ok(crop)
}

/// What a canvas reads back for a straight-alpha pixel it was given: the pixel as stored
/// premultiplied, then demultiplied again.
fn stored_pixel(pixel: &[u8]) -> [u8; 4] {
    let alpha = pixel[3];
    let premultiplied = tiny_skia::PremultipliedColorU8::from_rgba(
        premultiply_channel(pixel[0], alpha),
        premultiply_channel(pixel[1], alpha),
        premultiply_channel(pixel[2], alpha),
        alpha,
    );
    premultiplied.map_or([0; 4], |color| {
        let color = color.demultiply();
        [color.red(), color.green(), color.blue(), color.alpha()]
    })
}

fn premultiply_channel(channel: u8, alpha: u8) -> u8 {
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

enum Premultiplied {
    /// Every pixel is opaque, so the straight pixels are already premultiplied.
    Opaque,
    Pixmap(Rc<Pixmap>),
}

struct PremultipliedEntry {
    source: std::sync::Weak<Rgba8Image>,
    view: Premultiplied,
    bytes: usize,
    tick: u64,
}

// Large enough for a few full-viewport images drawn every frame (swift.org's
// hero draws five of about 4.4 MB each); below that the cache thrashes and
// every draw premultiplies its image again.
const PREMULTIPLIED_CACHE_BYTES: usize = lumen_common::budget::retained(64 * 1024 * 1024);
const PREMULTIPLIED_CACHE_ENTRIES: usize = 64;

#[derive(Default)]
struct PremultipliedCache {
    entries: Vec<PremultipliedEntry>,
    bytes: usize,
    tick: u64,
}

thread_local! {
    static PREMULTIPLIED: RefCell<PremultipliedCache> = RefCell::new(PremultipliedCache::default());
}

impl PremultipliedCache {
    fn drop_dead(&mut self) {
        let mut freed = 0;
        self.entries.retain(|entry| {
            let alive = entry.source.strong_count() > 0;
            if !alive {
                freed += entry.bytes;
            }
            alive
        });
        self.bytes -= freed;
    }
}

/// The premultiplied form of a shared decoded image. It is kept while the decoded image is alive
/// (its entry is dropped once the last strong reference goes) within a fixed byte budget, so it
/// never outlives the decoded-image cache's eviction by more than one lookup. Fully opaque images
/// need no copy at all.
fn premultiplied_view(image: &std::sync::Arc<Rgba8Image>) -> Result<Premultiplied, ImageError> {
    let pointer = std::sync::Arc::as_ptr(image);
    let found = PREMULTIPLIED.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.tick += 1;
        let tick = cache.tick;
        let entry = cache.entries.iter_mut().find(|entry| std::ptr::eq(entry.source.as_ptr(), pointer) && entry.source.strong_count() > 0)?;
        entry.tick = tick;
        Some(match &entry.view {
            Premultiplied::Opaque => Premultiplied::Opaque,
            Premultiplied::Pixmap(pixmap) => Premultiplied::Pixmap(pixmap.clone()),
        })
    });
    if let Some(view) = found {
        return Ok(view);
    }
    if image.pixels.len() != pixel_bytes(image.width, image.height)? {
        return Err(ImageError::InvalidViewport);
    }
    let opaque = image.pixels.chunks_exact(4).all(|pixel| pixel[3] == u8::MAX);
    let view = if opaque { Premultiplied::Opaque } else { Premultiplied::Pixmap(Rc::new(premultiplied_pixmap(image)?)) };
    let bytes = match &view {
        Premultiplied::Opaque => 0,
        Premultiplied::Pixmap(pixmap) => pixmap.data().len(),
    };
    if bytes > PREMULTIPLIED_CACHE_BYTES {
        return Ok(view);
    }
    let cached = match &view {
        Premultiplied::Opaque => Premultiplied::Opaque,
        Premultiplied::Pixmap(pixmap) => Premultiplied::Pixmap(pixmap.clone()),
    };
    PREMULTIPLIED.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.drop_dead();
        while !cache.entries.is_empty()
            && (cache.bytes + bytes > PREMULTIPLIED_CACHE_BYTES || cache.entries.len() >= PREMULTIPLIED_CACHE_ENTRIES)
        {
            let oldest = cache.entries.iter().enumerate().min_by_key(|(_, entry)| entry.tick).map(|(index, _)| index).expect("non-empty");
            let removed = cache.entries.swap_remove(oldest);
            cache.bytes -= removed.bytes;
        }
        cache.tick += 1;
        let tick = cache.tick;
        cache.bytes += bytes;
        cache.entries.push(PremultipliedEntry { source: std::sync::Arc::downgrade(image), view: cached, bytes, tick });
    });
    Ok(view)
}

/// The pixel rectangle `[x0, y0, x1, y1)` a filter chain can touch: the
/// layer's non-transparent bounds grown by every operation's reach, clamped
/// to the layer. `None` when nothing is drawn. Operations whose reach is not
/// known (resource filters) or invalid ones select the whole layer.
fn filter_region(
    layer: &Pixmap,
    filters: &[lumen_common::filter::FilterOperation],
    scale: f32,
) -> Option<[usize; 4]> {
    use lumen_common::filter::FilterOperation as F;
    let width = layer.width() as usize;
    let height = layer.height() as usize;
    let mut min_x = usize::MAX;
    let mut max_x = 0;
    let mut min_y = usize::MAX;
    let mut max_y = 0;
    for (y, row) in layer.pixels().chunks_exact(width).enumerate() {
        let Some(first) = row.iter().position(|pixel| pixel.alpha() != 0) else {
            continue;
        };
        let last = row.iter().rposition(|pixel| pixel.alpha() != 0).unwrap_or(first);
        min_x = min_x.min(first);
        max_x = max_x.max(last);
        min_y = min_y.min(y);
        max_y = y;
    }
    if min_x == usize::MAX {
        return None;
    }
    let full = Some([0, 0, width, height]);
    let mut margin = 4usize;
    for filter in filters {
        let reach = match filter {
            F::Color(_) => Some(0),
            F::Blur(sigma) => crate::filter_blur_padding(*sigma, scale).ok(),
            F::DropShadow(shadow) => crate::filter_blur_padding(shadow.sigma, scale).ok().and_then(|padding| {
                let offset = shadow.offset[0].abs().max(shadow.offset[1].abs()) * scale;
                if offset.is_finite() {
                    padding.checked_add(offset.ceil() as usize)
                } else {
                    None
                }
            }),
            F::Url(_) | F::Resource(_) => None,
        };
        match reach.and_then(|reach| margin.checked_add(reach)) {
            Some(total) => margin = total,
            None => return full,
        }
    }
    Some([
        min_x.saturating_sub(margin),
        min_y.saturating_sub(margin),
        max_x.saturating_add(margin).saturating_add(1).min(width),
        max_y.saturating_add(margin).saturating_add(1).min(height),
    ])
}

pub fn premultiplied_pixmap(image: &Rgba8Image) -> Result<Pixmap, ImageError> {
    let _canvas = lumen_common::memcat::enter(lumen_common::memcat::CategoryTag::CANVAS);
    if image.pixels.len() != pixel_bytes(image.width, image.height)? {
        return Err(ImageError::InvalidViewport);
    }
    let mut premultiplied = Vec::with_capacity(image.pixels.len());
    for pixel in image.pixels.chunks_exact(4) {
        premultiplied.extend_from_slice(&[
            premultiply_channel(pixel[0], pixel[3]),
            premultiply_channel(pixel[1], pixel[3]),
            premultiply_channel(pixel[2], pixel[3]),
            pixel[3],
        ]);
    }
    let size =
        tiny_skia::IntSize::from_wh(image.width, image.height).ok_or(ImageError::TooLarge)?;
    Pixmap::from_vec(premultiplied, size).ok_or(ImageError::TooLarge)
}

/// The whole-pixel offset a transform places a pixmap at, when it only
/// translates it by whole pixels (so each pixel samples exactly one texel).
fn whole_pixel_offset(transform: Transform) -> Option<(i64, i64)> {
    let whole = |value: f32| value.is_finite() && value.fract() == 0.0 && value.abs() < 1.0e9;
    (transform.sx == 1.0 && transform.sy == 1.0 && transform.kx == 0.0 && transform.ky == 0.0 && whole(transform.tx) && whole(transform.ty))
        .then(|| (transform.tx as i64, transform.ty as i64))
}

fn allocate(width: u32, height: u32) -> Result<Option<Pixmap>, ImageError> {
    let _canvas = lumen_common::memcat::enter(lumen_common::memcat::CategoryTag::CANVAS);
    pixel_bytes(width, height)?;
    if width == 0 || height == 0 {
        return Ok(None);
    }
    Pixmap::new(width, height)
        .map(Some)
        .ok_or(ImageError::TooLarge)
}

fn pixel_bytes(width: u32, height: u32) -> Result<usize, ImageError> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(ImageError::TooLarge)?;
    if bytes > MAX_IMAGE_BYTES as u64 {
        return Err(ImageError::TooLarge);
    }
    Ok(bytes as usize)
}

fn rectangle(x: f32, y: f32, width: f32, height: f32) -> Option<Rect> {
    if ![x, y, width, height].iter().all(|v| v.is_finite()) {
        return None;
    }
    Rect::from_xywh(
        x.min(x + width),
        y.min(y + height),
        width.abs(),
        height.abs(),
    )
}

#[cfg(test)]
mod record_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{LineCap, LineJoin, PathBuilder};

    #[test]
    fn specification_pattern_natural_size_survives_user_transform_replacement() {
        let image=Rgba8Image{width:2,height:2,pixels:vec![0,128,0,255].repeat(4)};
        let pattern=CanvasPattern::with_natural_size(&image,CanvasPatternRepetition::NoRepeat,1.0,1.0).unwrap();
        assert_eq!(pattern.transform(),Transform::identity());
        let mut canvas=CanvasSurface::new(4,2).unwrap();
        canvas.state_mut().fill_pattern=Some(Box::new(pattern.clone()));
        canvas.fill_rect(0.0,0.0,4.0,2.0).unwrap();
        let pixels=canvas.snapshot().pixels;
        assert_eq!(&pixels[..4],&[0,128,0,255]);assert_eq!(&pixels[4..8],&[0,0,0,0]);
        pattern.set_transform(Transform::from_translate(2.0,0.0));
        canvas.clear_rect(0.0,0.0,4.0,2.0);
        canvas.fill_rect(0.0,0.0,4.0,2.0).unwrap();
        let pixels=canvas.snapshot().pixels;
        assert_eq!(&pixels[..4],&[0,0,0,0]);assert_eq!(&pixels[8..12],&[0,128,0,255]);assert_eq!(&pixels[12..16],&[0,0,0,0]);
    }

    #[test]
    fn state_clip_transform_clear_and_resize_affect_real_pixels() {
        let mut canvas = CanvasSurface::new(4, 2).unwrap();
        canvas.state_mut().fill = [255, 0, 0, 255];
        canvas.fill_rect(0.0, 0.0, 4.0, 2.0).unwrap();
        canvas.save();
        let path = PathBuilder::from_rect(Rect::from_xywh(1.0, 0.0, 1.0, 2.0).unwrap());
        canvas.clip_path(&path, FillRule::Winding);
        canvas.state_mut().transform = Transform::from_translate(1.0, 0.0);
        canvas.clear_rect(0.0, 0.0, 2.0, 2.0);
        assert_eq!(&canvas.snapshot().pixels[4..8], &[0, 0, 0, 0]);
        assert_eq!(&canvas.snapshot().pixels[8..12], &[255, 0, 0, 255]);
        canvas.restore();
        canvas.fill_rect(2.0, 1.0, -1.0, -1.0).unwrap();
        assert_eq!(&canvas.snapshot().pixels[4..8], &[255, 0, 0, 255]);
        canvas.resize(4, 2).unwrap();
        assert!(canvas.snapshot().pixels.iter().all(|byte| *byte == 0));
        assert_eq!(canvas.state().fill, [0, 0, 0, 255]);
    }

    #[test]
    fn pixel_operations_ignore_drawing_state_and_pad_outside_bounds() {
        let mut canvas = CanvasSurface::new(2, 1).unwrap();
        canvas.state_mut().alpha = 0.0;
        canvas.state_mut().transform = Transform::from_translate(100.0, 100.0);
        canvas
            .write_pixels(
                &Rgba8Image {
                    width: 2,
                    height: 1,
                    pixels: vec![255, 0, 0, 255, 0, 0, 255, 255],
                },
                -1,
                0,
            )
            .unwrap();
        assert_eq!(
            canvas.read_pixels(-1, 0, 3, 1).unwrap().pixels,
            [0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0]
        );
    }

    #[test]
    fn canvas_layers_isolate_nested_drawing_and_restore_state() {
        let mut canvas = CanvasSurface::new(2, 1).unwrap();
        canvas.state_mut().fill = [128, 0, 128, 255];
        canvas.fill_rect(0.0, 0.0, 1.0, 1.0).unwrap();
        canvas.state_mut().alpha = 0.5;
        canvas.begin_layer(None).unwrap();
        canvas.state_mut().fill = [255, 0, 0, 255];
        canvas.fill_rect(1.0, 0.0, 1.0, 1.0).unwrap();
        assert_eq!(canvas.snapshot().pixels, [128, 0, 128, 255, 0, 0, 0, 0]);
        assert!(!canvas.restore(), "restore must not cross a layer boundary");
        canvas.begin_layer(None).unwrap();
        canvas.state_mut().fill = [0, 255, 0, 255];
        canvas.fill_rect(1.0, 0.0, 1.0, 1.0).unwrap();
        assert_eq!(canvas.end_layer().map(|(depth, result)| (depth, result.is_ok())), Some((0, true)));
        assert_eq!(canvas.snapshot().pixels, [128, 0, 128, 255, 0, 0, 0, 0]);
        assert_eq!(canvas.end_layer().map(|(depth, result)| (depth, result.is_ok())), Some((0, true)));
        assert_eq!(canvas.snapshot().pixels, [128, 0, 128, 255, 0, 255, 0, 128]);
        assert_eq!(canvas.state().fill, [128, 0, 128, 255]);
        assert_eq!(canvas.state().alpha, 0.5);
        assert_eq!(canvas.end_layer(), None);
        for _ in 0..64 { canvas.begin_layer(None).unwrap(); }
        assert!(canvas.begin_layer(None).is_err());
        canvas.resize(2, 1).unwrap();
        assert_eq!(canvas.end_layer(), None);
        assert_eq!(canvas.snapshot().pixels, [0; 8]);
    }

    #[test]
    fn source_over_uses_premultiplied_alpha_and_exports_straight_pixels() {
        let mut canvas = CanvasSurface::new(1, 1).unwrap();
        canvas.state_mut().fill = [255, 0, 0, 128];
        canvas.fill_rect(0.0, 0.0, 1.0, 1.0).unwrap();
        assert_eq!(canvas.snapshot().pixels, [255, 0, 0, 128]);
        canvas.state_mut().fill = [0, 0, 255, 128];
        canvas.fill_rect(0.0, 0.0, 1.0, 1.0).unwrap();
        let pixel = canvas.snapshot().pixels;
        assert!((i32::from(pixel[0]) - 85).abs() <= 1);
        assert!((i32::from(pixel[2]) - 170).abs() <= 1);
        assert!((i32::from(pixel[3]) - 192).abs() <= 1);
        assert!(CanvasSurface::new(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn image_blits_scale_and_use_canvas_compositing_state() {
        let mut canvas = CanvasSurface::new(2, 1).unwrap();
        canvas
            .draw_image(
                &Rgba8Image {
                    width: 1,
                    height: 1,
                    pixels: vec![0, 0, 255, 255],
                },
                1.0,
                0.0,
                1.0,
                1.0,
            )
            .unwrap();
        assert_eq!(canvas.snapshot().pixels, [0, 0, 0, 0, 0, 0, 255, 255]);
        canvas.state_mut().alpha = 0.5;
        canvas
            .draw_image(
                &Rgba8Image {
                    width: 1,
                    height: 1,
                    pixels: vec![255, 0, 0, 255],
                },
                0.0,
                0.0,
                2.0,
                1.0,
            )
            .unwrap();
        assert_eq!(&canvas.snapshot().pixels[0..4], &[255, 0, 0, 128]);
    }

    #[test]
    fn gradient_shaders_use_ordered_stops_and_are_saved_with_drawing_state() {
        let gradient = CanvasGradient::new(CanvasGradientKind::Linear {
            start: [0.0, 0.0],
            end: [4.0, 0.0],
            transform: Transform::identity(),
        });
        gradient.add_color_stop(1.0, [0, 0, 255, 255]).unwrap();
        gradient.add_color_stop(0.0, [255, 0, 0, 255]).unwrap();
        let mut canvas = CanvasSurface::new(4, 1).unwrap();
        canvas.state_mut().fill_gradient = Some(Box::new(gradient));
        canvas.fill_rect(0.0, 0.0, 4.0, 1.0).unwrap();
        let pixels = canvas.snapshot().pixels;
        assert!(pixels[0] > pixels[2]);
        assert!(pixels[12] < pixels[14]);
        canvas.save();
        canvas.state_mut().fill_gradient = None;
        canvas.state_mut().fill = [0, 255, 0, 255];
        canvas.restore();
        assert!(canvas.state().fill_gradient.is_some());
    }

    #[test]
    fn pixmap_is_allocated_by_the_first_draw_and_untouched_canvases_read_transparent() {
        let mut canvas = CanvasSurface::new(4, 3).unwrap();
        assert!(canvas.bitmap.is_none() && canvas.lazy);
        assert!(canvas.read_pixels(0, 0, 4, 3).unwrap().pixels.iter().all(|byte| *byte == 0));
        let snapshot = canvas.snapshot();
        assert_eq!((snapshot.width, snapshot.height, snapshot.pixels.len()), (4, 3, 48));
        assert!(snapshot.pixels.iter().all(|byte| *byte == 0));
        let generation = canvas.generation();
        canvas.clear_rect(0.0, 0.0, 4.0, 3.0);
        canvas.clear_bitmap();
        assert!(canvas.bitmap.is_none() && canvas.lazy, "clearing a blank canvas allocates nothing");
        assert!(canvas.generation() > generation);

        canvas.fill_rect(0.0, 0.0, 1.0, 1.0).unwrap();
        assert!(canvas.bitmap.is_some() && !canvas.lazy);
        assert_eq!(canvas.read_pixels(0, 0, 2, 1).unwrap().pixels, vec![0, 0, 0, 255, 0, 0, 0, 0]);

        canvas.resize(2, 2).unwrap();
        assert!(canvas.bitmap.is_none() && canvas.lazy);
        assert!(canvas.snapshot().pixels.iter().all(|byte| *byte == 0));
        canvas.resize(0, 5).unwrap();
        assert!(!canvas.lazy && canvas.snapshot().pixels.is_empty());
    }

    #[test]
    fn writing_pixels_and_layers_allocate_the_pixmap_first() {
        let mut canvas = CanvasSurface::new(2, 1).unwrap();
        let source = Rgba8Image { width: 1, height: 1, pixels: vec![10, 20, 30, 255] };
        canvas.write_pixels(&source, 1, 0).unwrap();
        assert_eq!(canvas.read_pixels(0, 0, 2, 1).unwrap().pixels, vec![0, 0, 0, 0, 10, 20, 30, 255]);

        let mut canvas = CanvasSurface::new(2, 1).unwrap();
        canvas.begin_layer(None).unwrap();
        canvas.fill_rect(0.0, 0.0, 1.0, 1.0).unwrap();
        canvas.end_layer().unwrap().1.unwrap();
        assert_eq!(canvas.read_pixels(0, 0, 1, 1).unwrap().pixels, vec![0, 0, 0, 255]);
    }

    #[test]
    fn canvas_state_properties_save_restore_and_resize_with_the_bitmap() {
        let mut canvas = CanvasSurface::new(4, 3).unwrap();
        assert_eq!(canvas.state().line.line_cap, LineCap::Butt);
        assert_eq!(canvas.state().line.line_join, LineJoin::Miter);
        assert_eq!(canvas.state().miter_limit, 10.0);
        assert_eq!(canvas.state().shadow_color, [0, 0, 0, 0]);
        assert_eq!(canvas.state().shadow_blur, 0.0);
        assert_eq!(canvas.state().shadow_offset_x, 0.0);
        assert_eq!(canvas.state().shadow_offset_y, 0.0);
        assert_eq!(canvas.state().shadow_offset_x, 0.0);
        assert_eq!(canvas.state().shadow_offset_y, 0.0);

        canvas.save();
        let state = canvas.state_mut();
        state.line.line_cap = LineCap::Square;
        state.line.line_join = LineJoin::Bevel;
        state.miter_limit = 3.5;
        state.line.miter_limit = 3.5;
        state.shadow_color = [7, 11, 13, 127];
        state.shadow_blur = 4.0;
        state.shadow_offset_x = -2.0;
        state.shadow_offset_y = 5.0;
        canvas.restore();
        assert_eq!(canvas.state().line.line_cap, LineCap::Butt);
        assert_eq!(canvas.state().line.line_join, LineJoin::Miter);
        assert_eq!(canvas.state().miter_limit, 10.0);
        assert_eq!(canvas.state().shadow_color, [0, 0, 0, 0]);
        assert_eq!(canvas.state().shadow_blur, 0.0);

        let state = canvas.state_mut();
        state.line.line_cap = LineCap::Round;
        state.line.line_join = LineJoin::Round;
        state.miter_limit = 2.0;
        state.shadow_color = [255, 0, 0, 255];
        state.shadow_offset_x = 1.0;
        canvas.resize(4, 3).unwrap();
        assert_eq!(canvas.state().line.line_cap, LineCap::Butt);
        assert_eq!(canvas.state().line.line_join, LineJoin::Miter);
        assert_eq!(canvas.state().miter_limit, 10.0);
        assert_eq!(canvas.state().shadow_color, [0, 0, 0, 0]);
        assert_eq!(canvas.state().shadow_blur, 0.0);
        assert_eq!(canvas.state().shadow_offset_x, 0.0);
        assert_eq!(canvas.state().shadow_offset_y, 0.0);
    }

    #[test]
    fn canvas_text_scratch_region_tracks_transforms_and_enforces_budget() {
        assert_eq!(
            text_ink_region(
                Some((10.25, 20.75, 30.5, 42.25)),
                Transform::identity(),
                100,
                100,
            )
            .unwrap(),
            Some((8, 18, 25, 27))
        );
        assert_eq!(
            text_ink_region(
                Some((10.25, 20.75, 30.5, 42.25)),
                Transform::from_scale(3.0, 3.0),
                100,
                100,
            )
            .unwrap(),
            Some((6, 16, 29, 31))
        );
        assert_eq!(
            text_ink_region(
                Some((-8.25, 5.5, 2.25, 10.5)),
                Transform::identity(),
                100,
                100,
            )
            .unwrap(),
            Some((0, 3, 5, 10))
        );
        assert_eq!(
            text_ink_region(
                Some((50.2, 50.2, 51.2, 51.2)),
                Transform::from_skew(5.0, 0.0),
                100,
                100,
            )
            .unwrap(),
            Some((43, 48, 16, 6))
        );
        let width_transform = Transform::from_row(0.8, 0.0, 0.0, 1.0, 3.125, 0.0);
        let small_transform = Transform::from_row(1.0, 0.25, 0.5, 1.0, 16.0, 8.0);
        let large_transform = Transform::from_row(1.0, 0.25, 0.5, 1.0, 1016.0, 1008.0);
        let small_local = localized_text_transform(
            small_transform,
            width_transform,
            small_transform.pre_concat(width_transform),
            20,
            12,
        )
        .unwrap();
        let large_local = localized_text_transform(
            large_transform,
            width_transform,
            large_transform.pre_concat(width_transform),
            1020,
            1012,
        )
        .unwrap();
        assert_eq!(small_local, large_local);
        assert!(matches!(
            text_ink_region(
                Some((10.0, 10.0, 2050.0, 2050.0)),
                Transform::identity(),
                3000,
                3000,
            ),
            Err(ImageError::TooLarge)
        ));
    }

    #[test]
    fn canvas_shadows_render_for_rects_and_images_with_alpha_and_clearrect_ignores_them() {
        let mut canvas = CanvasSurface::new(10, 4).unwrap();
        {
            let state = canvas.state_mut();
            state.fill = [255, 0, 0, 255];
            state.shadow_color = [0, 0, 255, 255];
            state.shadow_offset_x = 3.0;
        }
        canvas.fill_rect(1.0, 1.0, 2.0, 2.0).unwrap();
        let pixel = |image: &Rgba8Image, x: usize, y: usize| {
            let offset = (y * image.width as usize + x) * 4;
            [
                image.pixels[offset],
                image.pixels[offset + 1],
                image.pixels[offset + 2],
                image.pixels[offset + 3],
            ]
        };
        let image = canvas.snapshot();
        assert_eq!(pixel(&image, 1, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(&image, 4, 1), [0, 0, 255, 255]);

        let mut image_canvas = CanvasSurface::new(8, 3).unwrap();
        {
            let state = image_canvas.state_mut();
            state.shadow_color = [0, 0, 255, 255];
            state.shadow_offset_x = 3.0;
        }
        image_canvas
            .draw_image(
                &Rgba8Image {
                    width: 1,
                    height: 1,
                    pixels: vec![255, 0, 0, 128],
                },
                1.0,
                1.0,
                1.0,
                1.0,
            )
            .unwrap();
        let image = image_canvas.snapshot();
        assert_eq!(pixel(&image, 4, 1), [0, 0, 255, 128]);

        let mut cleared = CanvasSurface::new(8, 3).unwrap();
        {
            let state = cleared.state_mut();
            state.shadow_color = [0, 0, 255, 255];
            state.shadow_offset_x = 3.0;
        }
        cleared.clear_rect(1.0, 1.0, 1.0, 1.0);
        assert!(cleared
            .snapshot()
            .pixels
            .iter()
            .all(|channel| *channel == 0));
    }

    #[test]
    fn canvas_shadow_blur_spreads_alpha_and_uses_shadow_color() {
        let mut canvas = CanvasSurface::new(16, 8).unwrap();
        {
            let state = canvas.state_mut();
            state.fill = [255, 0, 0, 128];
            state.shadow_color = [0, 255, 0, 255];
            state.shadow_blur = 4.0;
            state.shadow_offset_x = 4.0;
        }
        canvas.fill_rect(5.0, 3.0, 1.0, 1.0).unwrap();
        let image = canvas.snapshot();
        let pixel = |x: usize, y: usize| {
            let offset = (y * 16 + x) * 4;
            [
                image.pixels[offset],
                image.pixels[offset + 1],
                image.pixels[offset + 2],
                image.pixels[offset + 3],
            ]
        };
        let source_pixel = pixel(5, 3);
        // The translucent source is drawn over the blurred shadow tail at its
        // own position, so source-over slightly raises alpha and lets some
        // shadow color contribute beneath the red fill.
        assert!(source_pixel[0] > source_pixel[1]);
        assert!(source_pixel[1] > 0);
        assert!(source_pixel[2] == 0);
        assert!(source_pixel[3] > 128 && source_pixel[3] < 255);
        assert!(pixel(9, 3)[1] > 0);
        assert!(pixel(9, 3)[3] > 0);
        assert!(pixel(9, 3)[0] == 0);
        assert!(pixel(8, 3)[3] >= pixel(11, 3)[3]);
    }

    #[test]
    fn svg_path_parser_handles_relative_smooth_and_elliptical_commands() {
        let parsed = parse_svg_path(
            "M2 3 l8 0 h2 v4 C12 9 12 10 11 11 s-2 2 -3 1 Q6 11 5 12 t-2 1 A3 2 25 0 1 2 3 z",
        )
        .unwrap();
        assert!(parsed.path.is_some());
        assert_eq!(parsed.current, (2.0, 3.0));
        assert_eq!(parsed.subpath_start, (2.0, 3.0));
        assert!(parse_svg_path("M0,0 L1,,2").is_err());
        assert!(parse_svg_path("L0 0").is_err());
        assert!(parse_svg_path("M0 0 A1 1 0 2 0 4 4").is_err());
        let move_only = parse_svg_path("M12 14").unwrap();
        assert!(move_only.path.is_none());
        assert_eq!(move_only.current, (12.0, 14.0));
    }
}
