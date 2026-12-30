//! Draws glyphs of `COLR` version 1, which Swash cannot read.
//!
//! Fedora ships Noto Color Emoji in this format only. Swash 0.2 knows version 0, so
//! such a glyph would be an empty gap. This can go when Swash draws version 1:
//! <https://github.com/zed-industries/gpui/issues/86>.

use gpui_util::collections::FxHashMap;
use skrifa::{
    FontRef, GlyphId, MetadataProvider as _,
    color::{Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend, Transform},
    instance::{LocationRef, Size},
    metrics::BoundingBox,
    outline::{DrawSettings, OutlineGlyphCollection, OutlinePen},
    raw::{
        TableProvider as _,
        tables::colr::{Colr, Paint as FontPaint},
        types::Point as FontPoint,
    },
};
use swash::{
    scale::image::{Content, Image},
    zeno::{Placement, Vector},
};
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, Point, RadialGradient, Rect, Shader, SpreadMode, SweepGradient,
};

/// The palette entry that stands for the color of the text.
const FOREGROUND: u16 = 0xffff;
/// Swash draws the color of the text in a color glyph like this too.
const FOREGROUND_COLOR: [u8; 4] = [128, 128, 128, 255];
/// The largest side of a glyph image. A font can state any size for its glyphs.
const MAX_SIDE: f32 = 4096.0;
/// The most paints and color stops that drawing one glyph may visit. Noto Color
/// Emoji needs up to 9,990.
const MAX_VISITS: u64 = 1 << 16;
/// The most pixels that drawing one glyph may touch, if each visit touches the image.
const MAX_PIXEL_VISITS: u64 = 1 << 30;
/// The most memory for the layers and clips of one glyph at one time.
const MAX_BYTES: usize = 128 << 20;
/// Skrifa stops at this depth too.
const MAX_DEPTH: usize = 64;

/// Draws a glyph at `pixels_per_em`, moved by `offset` pixels.
///
/// Returns `None` if the glyph has no `COLR` version 1 data. The image has straight
/// alpha, like the ones of Swash.
pub(crate) fn render(
    font: &swash::FontRef<'_>,
    glyph_id: u16,
    pixels_per_em: f32,
    offset: Vector,
) -> Option<Image> {
    let font = FontRef::from_index(font.data, face_index(font.data, font.offset)?).ok()?;
    let glyph = font
        .color_glyphs()
        .get_with_format(GlyphId::from(glyph_id), ColorGlyphFormat::ColrV1)?;
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    if metrics.units_per_em == 0 {
        return None;
    }
    let visits = Visits::of_glyph(&font, GlyphId::from(glyph_id))?;
    let scale = pixels_per_em / f32::from(metrics.units_per_em);
    // The y axis of a font points up, and the one of an image down.
    let transform = tiny_skia::Transform::from_row(scale, 0.0, 0.0, -scale, offset.x, offset.y);
    let bounds = match glyph.bounding_box(LocationRef::default(), Size::unscaled()) {
        Some(clip_box) => Area::of(rect_path(clip_box).as_ref(), transform)?,
        None => {
            let mut measure = Measure {
                outlines: font.outline_glyphs(),
                transforms: vec![transform],
                clips: Vec::new(),
                layers: vec![(CompositeMode::SrcOver, Extent::Nothing)],
            };
            glyph.paint(LocationRef::default(), &mut measure).ok()?;
            match measure.layers.first()?.1 {
                Extent::Nothing => return None,
                Extent::Within(area) => area,
                Extent::Everything => Area::of(rect_path(metrics.bounds?).as_ref(), transform)?,
            }
        }
    };

    let (left, top) = (bounds.left, bounds.top);
    let (width, height) = (bounds.right - left, bounds.bottom - top);
    if !(1.0..=MAX_SIDE).contains(&width) || !(1.0..=MAX_SIDE).contains(&height) {
        return None;
    }
    let pixels = width as u64 * height as u64;
    if visits.saturating_mul(pixels) > MAX_PIXEL_VISITS {
        log::warn!("color glyph {glyph_id} is too complex for {width}x{height} pixels");
        return None;
    }

    let palettes = font.color_palettes();
    let mut painter = Painter {
        outlines: font.outline_glyphs(),
        palette: palettes.get(0),
        transforms: vec![transform.post_translate(-left, -top)],
        layers: vec![Layer {
            clips: Vec::new(),
            pixmap: Pixmap::new(width as u32, height as u32)?,
            blend_mode: BlendMode::SourceOver,
        }],
        has_failed: false,
    };
    if let Err(error) = glyph.paint(LocationRef::default(), &mut painter) {
        log::warn!("cannot draw color glyph {glyph_id}: {error}");
        return None;
    }
    if painter.has_failed {
        log::warn!("color glyph {glyph_id} needs too much memory");
        return None;
    }

    let mut image = Image::new();
    image.content = Content::Color;
    image.placement = Placement {
        left: left as i32,
        top: -top as i32,
        width: width as u32,
        height: height as u32,
    };
    image.data = painter
        .layers
        .into_iter()
        .next()?
        .pixmap
        .take_demultiplied();
    Some(image)
}

/// The number of the face whose table directory is at `offset`.
fn face_index(data: &[u8], offset: u32) -> Option<u32> {
    if !data.starts_with(b"ttcf") {
        return Some(0);
    }
    let number = |at: usize| {
        let bytes = data.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    (0..number(8)?).find(|&index| number(12 + 4 * index as usize) == Some(offset))
}

/// Counts what drawing a glyph visits. The paints of a glyph can share their children, so
/// a small font can ask for endless work, and Skrifa limits only the depth.
struct Visits<'a> {
    colr: Colr<'a>,
    known: FxHashMap<usize, u64>,
}

impl<'a> Visits<'a> {
    /// Returns `None` for more than `MAX_VISITS`, and for paints that cannot be read.
    fn of_glyph(font: &FontRef<'a>, glyph_id: GlyphId) -> Option<u64> {
        let colr = font.colr().ok()?;
        let (paint, _) = colr.v1_base_glyph(glyph_id).ok()??;
        let mut visits = Visits {
            colr,
            known: FxHashMap::default(),
        };
        visits.of(&paint, 0)
    }

    fn of(&mut self, paint: &FontPaint<'a>, depth: usize) -> Option<u64> {
        // A cycle ends here too.
        if depth >= MAX_DEPTH {
            return None;
        }
        let id = paint.offset_data().as_ref().as_ptr() as usize;
        if let Some(&visits) = self.known.get(&id) {
            return Some(visits);
        }
        let depth = depth + 1;
        let children = match paint {
            FontPaint::ColrLayers(layers) => {
                let first = layers.first_layer_index() as usize;
                let mut visits = 0;
                for index in first..first.checked_add(usize::from(layers.num_layers()))? {
                    let (layer, _) = self.colr.v1_layer(index).ok()?;
                    visits += self.of(&layer, depth)?;
                    if visits > MAX_VISITS {
                        return None;
                    }
                }
                visits
            }
            FontPaint::Solid(_) | FontPaint::VarSolid(_) => 0,
            FontPaint::LinearGradient(paint) => paint.color_line().ok()?.num_stops().into(),
            FontPaint::VarLinearGradient(paint) => paint.color_line().ok()?.num_stops().into(),
            FontPaint::RadialGradient(paint) => paint.color_line().ok()?.num_stops().into(),
            FontPaint::VarRadialGradient(paint) => paint.color_line().ok()?.num_stops().into(),
            FontPaint::SweepGradient(paint) => paint.color_line().ok()?.num_stops().into(),
            FontPaint::VarSweepGradient(paint) => paint.color_line().ok()?.num_stops().into(),
            // Skrifa first tries to draw the glyph and its paint in one step, and visits
            // the paint again if that is not possible.
            FontPaint::Glyph(paint) => 2 * self.of(&paint.paint().ok()?, depth)?,
            FontPaint::ColrGlyph(paint) => {
                let glyph_id = GlyphId::from(paint.glyph_id());
                let (paint, _) = self.colr.v1_base_glyph(glyph_id).ok()??;
                self.of(&paint, depth)?
            }
            FontPaint::Transform(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarTransform(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::Translate(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarTranslate(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::Scale(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarScale(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::ScaleAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarScaleAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::ScaleUniform(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarScaleUniform(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::ScaleUniformAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarScaleUniformAroundCenter(paint) => {
                self.of(&paint.paint().ok()?, depth)?
            }
            FontPaint::Rotate(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarRotate(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::RotateAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarRotateAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::Skew(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarSkew(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::SkewAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::VarSkewAroundCenter(paint) => self.of(&paint.paint().ok()?, depth)?,
            FontPaint::Composite(paint) => {
                self.of(&paint.backdrop_paint().ok()?, depth)?
                    + self.of(&paint.source_paint().ok()?, depth)?
            }
        };
        let visits = children + 1;
        if visits > MAX_VISITS {
            return None;
        }
        self.known.insert(id, visits);
        Some(visits)
    }
}

/// A part of the image, in whole pixels. Two shapes that only touch can still share a pixel
/// that both cover in part.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Area {
    fn of(path: Option<&Path>, transform: tiny_skia::Transform) -> Option<Self> {
        let bounds = path?.clone().transform(transform)?.bounds();
        Some(Self {
            left: bounds.left().floor(),
            top: bounds.top().floor(),
            right: bounds.right().ceil(),
            bottom: bounds.bottom().ceil(),
        })
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let area = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (area.left < area.right && area.top < area.bottom).then_some(area)
    }

    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// What a part of a glyph draws on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Extent {
    Nothing,
    Within(Area),
    Everything,
}

impl Extent {
    fn intersection(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, _) | (_, Self::Nothing) => Self::Nothing,
            (Self::Everything, extent) | (extent, Self::Everything) => extent,
            (Self::Within(one), Self::Within(other)) => {
                one.intersection(other).map_or(Self::Nothing, Self::Within)
            }
        }
    }

    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, extent) | (extent, Self::Nothing) => extent,
            (Self::Everything, _) | (_, Self::Everything) => Self::Everything,
            (Self::Within(one), Self::Within(other)) => Self::Within(one.union(other)),
        }
    }

    /// What is left after `source` goes onto this one.
    fn compose(self, source: Self, mode: CompositeMode) -> Self {
        match mode {
            CompositeMode::Clear => Self::Nothing,
            CompositeMode::Src | CompositeMode::SrcOut | CompositeMode::DestAtop => source,
            CompositeMode::Dest | CompositeMode::DestOut | CompositeMode::SrcAtop => self,
            CompositeMode::SrcIn | CompositeMode::DestIn => self.intersection(source),
            _ => self.union(source),
        }
    }
}

/// Finds what a glyph without a clip box draws on.
struct Measure<'a> {
    outlines: OutlineGlyphCollection<'a>,
    transforms: Vec<tiny_skia::Transform>,
    /// Each one has all the ones below it in it.
    clips: Vec<Extent>,
    /// The first one is the image.
    layers: Vec<(CompositeMode, Extent)>,
}

impl Measure<'_> {
    fn push_clip(&mut self, path: Option<&Path>) {
        let transform = self.transforms.last().copied().unwrap_or_default();
        let clip = Area::of(path, transform).map_or(Extent::Nothing, Extent::Within);
        self.clips.push(clip.intersection(self.clip()));
    }

    fn clip(&self) -> Extent {
        self.clips.last().copied().unwrap_or(Extent::Everything)
    }
}

impl ColorPainter for Measure<'_> {
    fn push_transform(&mut self, transform: Transform) {
        let below = self.transforms.last().copied().unwrap_or_default();
        self.transforms.push(below.pre_concat(convert(transform)));
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        let path = outline(&self.outlines, glyph_id);
        self.push_clip(path.as_ref());
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox) {
        self.push_clip(rect_path(clip_box).as_ref());
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, _: Brush<'_>) {
        let clip = self.clip();
        if let Some((_, extent)) = self.layers.last_mut() {
            *extent = extent.union(clip);
        }
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        self.layers.push((mode, Extent::Nothing));
    }

    fn pop_layer(&mut self) {
        if self.layers.len() > 1
            && let Some((mode, source)) = self.layers.pop()
            && let Some((_, below)) = self.layers.last_mut()
        {
            *below = below.compose(source, mode);
        }
    }
}

fn rect_path(rect: BoundingBox) -> Option<Path> {
    Rect::from_ltrb(rect.x_min, rect.y_min, rect.x_max, rect.y_max).map(PathBuilder::from_rect)
}

fn outline(outlines: &OutlineGlyphCollection<'_>, glyph_id: GlyphId) -> Option<Path> {
    let mut pen = Pen(PathBuilder::new());
    outlines
        .get(glyph_id)?
        .draw(
            DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
            &mut pen,
        )
        .ok()?;
    pen.0.finish()
}

struct Layer {
    pixmap: Pixmap,
    /// The clips since the layer began, each one with all the ones below it in it. The ones
    /// from before count once, when the layer goes onto the one below it. Otherwise they
    /// would make a soft edge thinner with each layer.
    clips: Vec<Mask>,
    /// How the layer goes onto the one below it.
    blend_mode: BlendMode,
}

struct Painter<'a> {
    outlines: OutlineGlyphCollection<'a>,
    palette: Option<skrifa::color::ColorPalette<'a>>,
    /// Each one maps font units to pixels, with all the ones below it in it.
    transforms: Vec<tiny_skia::Transform>,
    /// The first one is the image.
    layers: Vec<Layer>,
    /// The glyph needs too much memory, so nothing more is drawn. Skrifa cannot be
    /// stopped, but `Visits` limits what it still does.
    has_failed: bool,
}

impl Painter<'_> {
    fn transform(&self) -> tiny_skia::Transform {
        self.transforms.last().copied().unwrap_or_default()
    }

    /// Returns the size of the image if there is memory for one more layer or clip.
    fn reserve(&mut self) -> Option<(u32, u32)> {
        let image = &self.layers.first()?.pixmap;
        let (width, height) = (image.width(), image.height());
        let pixels = width as usize * height as usize;
        // A layer has four bytes for each pixel, and a clip one.
        let clips: usize = self.layers.iter().map(|layer| layer.clips.len()).sum();
        let bytes = (self.layers.len() * 4 + clips + 4) * pixels;
        self.has_failed |= bytes > MAX_BYTES;
        (!self.has_failed).then_some((width, height))
    }

    /// A clip without a path lets nothing through.
    fn push_clip(&mut self, path: Option<&Path>) {
        let Some(mut mask) = self
            .reserve()
            .and_then(|(width, height)| Mask::new(width, height))
        else {
            self.has_failed = true;
            return;
        };
        let transform = self.transform();
        let Some(layer) = self.layers.last_mut() else {
            return;
        };
        if let Some(path) = path {
            mask.fill_path(path, FillRule::Winding, true, transform);
            if let Some(below) = layer.clips.last() {
                for (value, below) in mask.data_mut().iter_mut().zip(below.data()) {
                    *value = (u16::from(*value) * u16::from(*below) / 255) as u8;
                }
            }
        }
        layer.clips.push(mask);
    }

    fn color(&self, palette_index: u16, alpha: f32) -> Color {
        let [red, green, blue, own_alpha] = if palette_index == FOREGROUND {
            FOREGROUND_COLOR
        } else {
            self.palette
                .as_ref()
                .and_then(|palette| palette.colors().get(usize::from(palette_index)))
                .map_or([0; 4], |color| {
                    [color.red, color.green, color.blue, color.alpha]
                })
        };
        let mut color = Color::from_rgba8(red, green, blue, own_alpha);
        color.apply_opacity(alpha);
        color
    }

    /// The specification asks for gradients and composition in linear light with
    /// premultiplied alpha. Chromium and Pango use the sRGB values as they are and straight
    /// alpha, like `tiny_skia`, and fonts are drawn to look right there. So this does too.
    fn stops(&self, stops: &[ColorStop]) -> Vec<Stop> {
        stops
            .iter()
            .map(|stop| (stop.offset, self.color(stop.palette_index, stop.alpha)))
            .collect()
    }

    fn shader(&self, brush: Brush<'_>, transform: tiny_skia::Transform) -> Option<Shader<'static>> {
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => Some(Shader::SolidColor(self.color(palette_index, alpha))),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => LinearGradient::new(
                point(p0),
                point(p1),
                gradient_stops(self.stops(color_stops)),
                spread_mode(extend),
                transform,
            ),
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                let mut stops = self.stops(color_stops);
                let (start, end) = without_negative_radii((c0, r0), (c1, r1), &mut stops, extend)?;
                RadialGradient::new(
                    point(start.0),
                    start.1,
                    point(end.0),
                    end.1,
                    gradient_stops(stops),
                    spread_mode(extend),
                    transform,
                )
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                let (start_angle, end_angle) = sweep_angles(start_angle, end_angle);
                // Skrifa gives clockwise angles, and so does `tiny_skia` when the y
                // axis points down.
                SweepGradient::new(
                    Point::from_xy(c0.x, -c0.y),
                    start_angle,
                    end_angle,
                    gradient_stops(self.stops(color_stops)),
                    spread_mode(extend),
                    transform.pre_scale(1.0, -1.0),
                )
            }
        }
    }

    fn pop_layer(&mut self) {
        // The first layer is the image and stays.
        if self.has_failed || self.layers.len() < 2 {
            return;
        }
        let (Some(layer), Some(below)) = (self.layers.pop(), self.layers.last_mut()) else {
            return;
        };
        below.pixmap.draw_pixmap(
            0,
            0,
            layer.pixmap.as_ref(),
            &PixmapPaint {
                blend_mode: layer.blend_mode,
                ..PixmapPaint::default()
            },
            tiny_skia::Transform::identity(),
            below.clips.last(),
        );
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, transform: Transform) {
        self.transforms
            .push(self.transform().pre_concat(convert(transform)));
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        let path = outline(&self.outlines, glyph_id);
        self.push_clip(path.as_ref());
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox) {
        self.push_clip(rect_path(clip_box).as_ref());
    }

    fn pop_clip(&mut self) {
        if let Some(layer) = self.layers.last_mut() {
            layer.clips.pop();
        }
    }

    fn fill(&mut self, brush: Brush<'_>) {
        if self.has_failed {
            return;
        }
        let Some(shader) = self.shader(brush, self.transform()) else {
            return;
        };
        let Some(layer) = self.layers.last_mut() else {
            return;
        };
        let (width, height) = (layer.pixmap.width() as f32, layer.pixmap.height() as f32);
        if let Some(all) = Rect::from_xywh(0.0, 0.0, width, height) {
            layer.pixmap.fill_rect(
                all,
                &Paint {
                    shader,
                    ..Paint::default()
                },
                tiny_skia::Transform::identity(),
                layer.clips.last(),
            );
        }
    }

    fn fill_glyph(
        &mut self,
        glyph_id: GlyphId,
        brush_transform: Option<Transform>,
        brush: Brush<'_>,
    ) {
        if self.has_failed {
            return;
        }
        let transform = self.transform();
        let brush_transform = brush_transform.map_or(transform, |brush_transform| {
            transform.pre_concat(convert(brush_transform))
        });
        let Some(path) = outline(&self.outlines, glyph_id) else {
            return;
        };
        let Some(shader) = self.shader(brush, brush_transform) else {
            return;
        };
        // `fill_path` draws the shader in the space of the path.
        let Some(path) = path.transform(transform) else {
            return;
        };
        if let Some(layer) = self.layers.last_mut() {
            layer.pixmap.fill_path(
                &path,
                &Paint {
                    shader,
                    ..Paint::default()
                },
                FillRule::Winding,
                tiny_skia::Transform::identity(),
                layer.clips.last(),
            );
        }
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        let Some(pixmap) = self
            .reserve()
            .and_then(|(width, height)| Pixmap::new(width, height))
        else {
            self.has_failed = true;
            return;
        };
        self.layers.push(Layer {
            pixmap,
            clips: Vec::new(),
            blend_mode: blend_mode(composite_mode),
        });
    }

    fn pop_layer(&mut self) {
        Painter::pop_layer(self);
    }
}

struct Pen(PathBuilder);

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

type Circle = (FontPoint<f32>, f32);
/// The place on the color line, from 0 to 1, and the color there.
type Stop = (f32, Color);

/// Changes the circles and the stops of a gradient so that no circle has a radius below
/// zero, which Skrifa leaves to the painter. What the gradient shows stays the same. The
/// stops go from 0 to 1 before and after.
///
/// Returns `None` if the gradient shows nothing.
fn without_negative_radii(
    start: Circle,
    end: Circle,
    stops: &mut Vec<Stop>,
    extend: Extend,
) -> Option<(Circle, Circle)> {
    if start.1 >= 0.0 && end.1 >= 0.0 {
        return Some((start, end));
    }
    let growth = end.1 - start.1;
    if growth == 0.0 {
        return None;
    }
    let circle_at = |position: f32| {
        let center = FontPoint::new(
            start.0.x + (end.0.x - start.0.x) * position,
            start.0.y + (end.0.y - start.0.y) * position,
        );
        (center, (start.1 + growth * position).max(0.0))
    };
    // Where the radius is zero.
    let zero = -start.1 / growth;

    // A color line that repeats looks the same some whole periods further on.
    let period = match extend {
        Extend::Repeat => 1.0,
        Extend::Reflect => 2.0,
        _ => {
            return Some(if growth > 0.0 {
                let color = color_at(stops, zero, |stop| stop.0 <= zero)?;
                // The line begins at the circle with no radius. If that is after the last
                // stop, only the last color is left.
                let last = zero.max(0.0) + 1.0;
                let last = if zero < 1.0 { 1.0 } else { last };
                stops.retain(|stop| stop.0 > zero);
                for stop in stops.iter_mut() {
                    stop.0 = (stop.0 - zero) / (last - zero);
                }
                stops.insert(0, (0.0, color));
                if stops.len() == 1 {
                    stops.push((1.0, color));
                }
                (circle_at(zero), circle_at(last))
            } else {
                let color = color_at(stops, zero, |stop| stop.0 < zero)?;
                let first = if zero > 0.0 { 0.0 } else { zero - 1.0 };
                stops.retain(|stop| stop.0 < zero);
                for stop in stops.iter_mut() {
                    stop.0 = (stop.0 - first) / (zero - first);
                }
                stops.push((1.0, color));
                if stops.len() == 1 {
                    stops.insert(0, (0.0, color));
                }
                (circle_at(first), circle_at(zero))
            });
        }
    };
    let shift = if growth > 0.0 {
        (zero / period).ceil() * period
    } else {
        -((1.0 - zero) / period).ceil() * period
    };
    Some((circle_at(shift), circle_at(shift + 1.0)))
}

/// The color between the last stop that `is_before` and the next one. If several stops are at
/// `position`, `is_before` says which side of them counts.
fn color_at(stops: &[Stop], position: f32, is_before: impl Fn(&Stop) -> bool) -> Option<Color> {
    let after = stops.partition_point(is_before);
    let (Some(from), Some(to)) = (after.checked_sub(1).map(|ix| stops[ix]), stops.get(after))
    else {
        return stops.get(after).or(stops.last()).map(|stop| stop.1);
    };
    let part = (position - from.0) / (to.0 - from.0);
    let mix = |from: f32, to: f32| from + (to - from) * part;
    Color::from_rgba(
        mix(from.1.red(), to.1.red()),
        mix(from.1.green(), to.1.green()),
        mix(from.1.blue(), to.1.blue()),
        mix(from.1.alpha(), to.1.alpha()),
    )
}

/// `tiny_skia` 0.12 leaves out both the scale and the start of a sweep when one of them
/// changes nothing, so a sweep of 0 to 180 degrees would go all the way around. A
/// hundredth of a degree keeps both.
fn sweep_angles(start: f32, end: f32) -> (f32, f32) {
    const NUDGE: f32 = 0.01;
    let starts_at_zero = start == 0.0;
    let is_whole_turn = end - start == 360.0;
    match (starts_at_zero, is_whole_turn) {
        (true, false) => (-NUDGE, end),
        (false, true) => (start, end + NUDGE),
        (true, true) | (false, false) => (start, end),
    }
}

fn gradient_stops(stops: Vec<Stop>) -> Vec<GradientStop> {
    stops
        .into_iter()
        .map(|(position, color)| GradientStop::new(position, color))
        .collect()
}

fn point(point: FontPoint<f32>) -> Point {
    Point::from_xy(point.x, point.y)
}

fn convert(transform: Transform) -> tiny_skia::Transform {
    tiny_skia::Transform::from_row(
        transform.xx,
        transform.yx,
        transform.xy,
        transform.yy,
        transform.dx,
        transform.dy,
    )
}

fn spread_mode(extend: Extend) -> SpreadMode {
    match extend {
        Extend::Repeat => SpreadMode::Repeat,
        Extend::Reflect => SpreadMode::Reflect,
        _ => SpreadMode::Pad,
    }
}

fn blend_mode(mode: CompositeMode) -> BlendMode {
    match mode {
        CompositeMode::Clear => BlendMode::Clear,
        CompositeMode::Src => BlendMode::Source,
        CompositeMode::Dest => BlendMode::Destination,
        CompositeMode::DestOver => BlendMode::DestinationOver,
        CompositeMode::SrcIn => BlendMode::SourceIn,
        CompositeMode::DestIn => BlendMode::DestinationIn,
        CompositeMode::SrcOut => BlendMode::SourceOut,
        CompositeMode::DestOut => BlendMode::DestinationOut,
        CompositeMode::SrcAtop => BlendMode::SourceAtop,
        CompositeMode::DestAtop => BlendMode::DestinationAtop,
        CompositeMode::Xor => BlendMode::Xor,
        CompositeMode::Plus => BlendMode::Plus,
        CompositeMode::Screen => BlendMode::Screen,
        CompositeMode::Overlay => BlendMode::Overlay,
        CompositeMode::Darken => BlendMode::Darken,
        CompositeMode::Lighten => BlendMode::Lighten,
        CompositeMode::ColorDodge => BlendMode::ColorDodge,
        CompositeMode::ColorBurn => BlendMode::ColorBurn,
        CompositeMode::HardLight => BlendMode::HardLight,
        CompositeMode::SoftLight => BlendMode::SoftLight,
        CompositeMode::Difference => BlendMode::Difference,
        CompositeMode::Exclusion => BlendMode::Exclusion,
        CompositeMode::Multiply => BlendMode::Multiply,
        CompositeMode::HslHue => BlendMode::Hue,
        CompositeMode::HslSaturation => BlendMode::Saturation,
        CompositeMode::HslColor => BlendMode::Color,
        CompositeMode::HslLuminosity => BlendMode::Luminosity,
        // `SrcOver`, and what a later version may add.
        _ => BlendMode::SourceOver,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestColorV1.ttf");
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const EMPTY: [u8; 4] = [0; 4];

    /// The glyph of `name` with 100 pixels for each em.
    fn image(name: char) -> Image {
        let font = swash::FontRef::from_index(FONT, 0).unwrap();
        render(&font, font.charmap().map(name), 100.0, Vector::ZERO).unwrap()
    }

    #[track_caller]
    fn assert_pixel(image: &Image, x: usize, y: usize, expected: [u8; 4]) {
        let start = (y * image.placement.width as usize + x) * 4;
        let pixel = &image.data[start..start + 4];
        let is_near = pixel
            .iter()
            .zip(expected)
            .all(|(&value, expected)| value.abs_diff(expected) <= 8);
        assert!(is_near, "({x}, {y}) is {pixel:?}, not {expected:?}");
    }

    #[test]
    fn places_the_image_on_the_baseline() {
        for name in ['A', 'B'] {
            let placement = image(name).placement;
            assert_eq!(
                (
                    placement.left,
                    placement.top,
                    placement.width,
                    placement.height
                ),
                (0, 100, 100, 100),
                "{name}"
            );
        }
    }

    #[test]
    fn draws_layers_the_right_way_up() {
        let image = image('A');
        assert_pixel(&image, 25, 25, RED);
        assert_pixel(&image, 75, 25, GREEN);
        assert_pixel(&image, 25, 75, BLUE);
        assert_pixel(&image, 75, 75, EMPTY);
    }

    #[test]
    fn draws_gradients() {
        let linear = image('B');
        assert_pixel(&linear, 1, 50, [251, 0, 4, 255]);
        assert_pixel(&linear, 50, 10, [127, 0, 128, 255]);
        assert_pixel(&linear, 98, 50, [4, 0, 251, 255]);

        let radial = image('C');
        assert_pixel(&radial, 50, 50, RED);
        assert_pixel(&radial, 75, 50, [127, 0, 128, 255]);
        assert_pixel(&radial, 50, 99, BLUE);
    }

    #[test]
    fn draws_a_sweep_counterclockwise_from_the_right() {
        let sweep = image('D');
        assert_pixel(&sweep, 98, 48, RED);
        assert_pixel(&sweep, 50, 2, [127, 0, 128, 255]);
        assert_pixel(&sweep, 2, 48, BLUE);
        assert_pixel(&sweep, 50, 98, BLUE);
        assert_pixel(&sweep, 98, 52, BLUE);
    }

    #[test]
    fn draws_a_sweep_that_covers_the_lower_half() {
        let sweep = image('H');
        assert_pixel(&sweep, 2, 52, RED);
        assert_pixel(&sweep, 50, 98, [127, 0, 128, 255]);
        assert_pixel(&sweep, 98, 52, BLUE);
        assert_pixel(&sweep, 50, 2, RED);
    }

    #[test]
    fn keeps_the_scale_and_the_start_of_each_sweep() {
        for (start, end) in [(0.0, 180.0), (90.0, 450.0), (90.0, 180.0), (0.0, 360.0)] {
            let (nudged_start, nudged_end) = sweep_angles(start, end);
            assert!((nudged_start - start).abs() < 0.02 && (nudged_end - end).abs() < 0.02);
            let is_scaled = nudged_end - nudged_start != 360.0;
            assert_eq!(is_scaled, nudged_start != 0.0, "{start} to {end}");
        }
    }

    #[test]
    fn composes_and_moves() {
        let composed = image('E');
        assert_pixel(&composed, 25, 50, RED);
        assert_pixel(&composed, 75, 50, EMPTY);

        // The edge is in the middle of a pixel, and the layers do not make it thinner.
        let soft = image('R');
        assert_pixel(&soft, 49, 50, GREEN);
        assert_pixel(&soft, 50, 50, [0, 255, 0, 128]);
        assert_pixel(&soft, 51, 50, EMPTY);

        let moved = image('F');
        assert_pixel(&moved, 25, 50, EMPTY);
        // Straight alpha: the color is not multiplied with it.
        assert_pixel(&moved, 75, 50, [0, 255, 0, 128]);
    }

    #[test]
    fn draws_a_whole_turn_from_the_top() {
        let sweep = image('I');
        assert_pixel(&sweep, 48, 2, RED);
        assert_pixel(&sweep, 2, 50, [191, 0, 64, 255]);
        assert_pixel(&sweep, 50, 98, [127, 0, 128, 255]);
        assert_pixel(&sweep, 98, 51, [64, 0, 191, 255]);
        assert_pixel(&sweep, 75, 25, RED);
    }

    #[test]
    fn draws_circles_with_a_radius_below_zero() {
        // The color line goes from -500 to 500 font units, so its middle is in the center.
        let half = image('G');
        assert_pixel(&half, 50, 50, [127, 0, 128, 255]);
        assert_pixel(&half, 75, 50, [191, 0, 64, 255]);
        assert_pixel(&half, 50, 99, RED);

        let after = image('J');
        assert_pixel(&after, 50, 50, RED);
        assert_pixel(&after, 75, 50, RED);

        // One ring is 250 font units wide.
        let repeated = image('K');
        assert_pixel(&repeated, 50, 50, [124, 0, 131, 255]);
        assert_pixel(&repeated, 60, 50, [20, 0, 235, 255]);
        assert_pixel(&repeated, 65, 50, [224, 0, 31, 255]);
        assert_pixel(&repeated, 90, 50, [224, 0, 31, 255]);

        let reflected = image('L');
        assert_pixel(&reflected, 50, 50, [124, 0, 131, 255]);
        assert_pixel(&reflected, 60, 50, [20, 0, 235, 255]);
        assert_pixel(&reflected, 65, 50, [31, 0, 224, 255]);
        assert_pixel(&reflected, 90, 50, [224, 0, 31, 255]);
    }

    #[test]
    fn keeps_what_a_shrinking_gradient_shows() {
        let color = |red| Color::from_rgba(red, 0.0, 0.0, 1.0).unwrap();
        let at = |x: f32| FontPoint::new(x, 0.0);
        let line = || vec![(0.0, color(0.0)), (1.0, color(1.0))];
        // The radius is zero in the middle.
        let circles = ((at(0.0), 5.0), (at(10.0), -5.0));

        let mut stops = line();
        let result = without_negative_radii(circles.0, circles.1, &mut stops, Extend::Pad);
        assert_eq!(result, Some(((at(0.0), 5.0), (at(5.0), 0.0))));
        assert_eq!(stops, [(0.0, color(0.0)), (1.0, color(0.5))]);

        for (extend, start, end) in [
            (Extend::Repeat, (at(-10.0), 15.0), (at(0.0), 5.0)),
            (Extend::Reflect, (at(-20.0), 25.0), (at(-10.0), 15.0)),
        ] {
            let mut stops = line();
            let result = without_negative_radii(circles.0, circles.1, &mut stops, extend);
            assert_eq!(result, Some((start, end)), "{extend:?}");
            assert_eq!(stops, line());
        }

        // Two stops at the place of the cut: the color on the side that stays counts.
        let hard = || {
            vec![
                (0.0, color(1.0)),
                (0.5, color(1.0)),
                (0.5, color(0.0)),
                (1.0, color(0.0)),
            ]
        };
        let mut stops = hard();
        without_negative_radii(circles.0, circles.1, &mut stops, Extend::Pad).unwrap();
        assert_eq!(stops, [(0.0, color(1.0)), (1.0, color(1.0))]);
        let mut stops = hard();
        without_negative_radii((at(0.0), -5.0), (at(10.0), 5.0), &mut stops, Extend::Pad).unwrap();
        assert_eq!(stops, [(0.0, color(0.0)), (1.0, color(0.0))]);

        // Before the first stop there is only its color.
        let mut stops = line();
        let below =
            without_negative_radii((at(0.0), -5.0), (at(10.0), -15.0), &mut stops, Extend::Pad);
        assert_eq!(below, Some(((at(-15.0), 10.0), (at(-5.0), 0.0))));
        assert_eq!(stops, [(0.0, color(0.0)), (1.0, color(0.0))]);

        let same =
            without_negative_radii((at(0.0), -5.0), (at(10.0), -5.0), &mut stops, Extend::Pad);
        assert_eq!(same, None);
    }

    #[test]
    fn makes_room_for_what_a_glyph_without_a_clip_box_draws() {
        let moved = image('M');
        assert_eq!((moved.placement.left, moved.placement.width), (100, 50));
        assert_pixel(&moved, 25, 50, GREEN);

        // Its source has no bounds, but it shows only where the backdrop is.
        let composed = image('Q');
        assert_eq!(
            (composed.placement.left, composed.placement.width),
            (100, 50)
        );
        assert_pixel(&composed, 25, 50, GREEN);
    }

    #[test]
    fn keeps_a_pixel_that_two_shapes_share() {
        // One ends and the other begins in the middle of pixel 50, so each covers half.
        let shared = image('S');
        assert_eq!((shared.placement.left, shared.placement.width), (50, 1));
        assert_pixel(&shared, 0, 50, [0, 255, 0, 64]);
    }

    #[test]
    fn measures_each_kind_of_composition() {
        let area = |left, right| {
            Extent::Within(Area {
                left,
                top: 0.0,
                right,
                bottom: 1.0,
            })
        };
        let (backdrop, source) = (area(0.0, 2.0), area(1.0, 3.0));
        for (mode, expected) in [
            (CompositeMode::Clear, Extent::Nothing),
            (CompositeMode::Src, source),
            (CompositeMode::SrcOut, source),
            (CompositeMode::DestAtop, source),
            (CompositeMode::Dest, backdrop),
            (CompositeMode::DestOut, backdrop),
            (CompositeMode::SrcAtop, backdrop),
            (CompositeMode::SrcIn, area(1.0, 2.0)),
            (CompositeMode::DestIn, area(1.0, 2.0)),
            (CompositeMode::SrcOver, area(0.0, 3.0)),
            (CompositeMode::Xor, area(0.0, 3.0)),
            (CompositeMode::Multiply, area(0.0, 3.0)),
        ] {
            assert_eq!(backdrop.compose(source, mode), expected, "{mode:?}");
        }
        assert_eq!(
            backdrop.compose(Extent::Everything, CompositeMode::SrcOver),
            Extent::Everything
        );
        assert_eq!(
            backdrop.compose(area(5.0, 6.0), CompositeMode::SrcIn),
            Extent::Nothing
        );
    }

    #[test]
    fn refuses_endless_work() {
        let font = swash::FontRef::from_index(FONT, 0).unwrap();
        for name in ['N', 'O'] {
            assert!(render(&font, font.charmap().map(name), 100.0, Vector::ZERO).is_none());
        }
    }

    #[test]
    fn refuses_layers_that_need_too_much_memory() {
        assert_pixel(&image('P'), 50, 50, GREEN);
        let font = swash::FontRef::from_index(FONT, 0).unwrap();
        assert!(render(&font, font.charmap().map('P'), 3000.0, Vector::ZERO).is_none());
    }

    #[test]
    fn leaves_other_glyphs_to_swash() {
        let font = swash::FontRef::from_index(FONT, 0).unwrap();
        assert!(render(&font, font.charmap().map('m'), 100.0, Vector::ZERO).is_none());

        let version_0 = include_bytes!("../../gpui/test_fonts/GpuiTestColor.ttf");
        let font = swash::FontRef::from_index(version_0, 0).unwrap();
        assert!(render(&font, font.charmap().map('A'), 100.0, Vector::ZERO).is_none());
    }

    #[test]
    fn refuses_a_size_that_no_image_can_have() {
        let font = swash::FontRef::from_index(FONT, 0).unwrap();
        for size in [0.0, 1e9, f32::NAN, f32::INFINITY] {
            assert!(render(&font, font.charmap().map('A'), size, Vector::ZERO).is_none());
        }
    }
}
