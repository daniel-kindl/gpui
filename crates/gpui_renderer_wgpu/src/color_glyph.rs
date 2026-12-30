//! Draws glyphs of `COLR` version 1, which Swash cannot read.
//!
//! Fedora ships Noto Color Emoji in this format only. Swash 0.2 knows version 0, so
//! such a glyph would be an empty gap. This can go when Swash draws version 1:
//! <https://github.com/zed-industries/gpui/issues/86>.

use skrifa::{
    FontRef, GlyphId, MetadataProvider as _,
    color::{Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend, Transform},
    instance::{LocationRef, Size},
    metrics::BoundingBox,
    outline::{DrawSettings, OutlineGlyphCollection, OutlinePen},
    raw::types::Point as FontPoint,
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
    let scale = pixels_per_em / f32::from(metrics.units_per_em);
    let bounds = glyph
        .bounding_box(LocationRef::default(), Size::unscaled())
        .or(metrics.bounds)?;

    // The y axis of a font points up, and the one of an image down.
    let left = (bounds.x_min * scale + offset.x).floor();
    let right = (bounds.x_max * scale + offset.x).ceil();
    let top = (-bounds.y_max * scale + offset.y).floor();
    let bottom = (-bounds.y_min * scale + offset.y).ceil();
    let (width, height) = (right - left, bottom - top);
    if !(1.0..=MAX_SIDE).contains(&width) || !(1.0..=MAX_SIDE).contains(&height) {
        return None;
    }

    let palettes = font.color_palettes();
    let mut painter = Painter {
        outlines: font.outline_glyphs(),
        palette: palettes.get(0),
        transforms: vec![tiny_skia::Transform::from_row(
            scale,
            0.0,
            0.0,
            -scale,
            offset.x - left,
            offset.y - top,
        )],
        clips: Vec::new(),
        layers: vec![Layer {
            pixmap: Pixmap::new(width as u32, height as u32)?,
            blend_mode: BlendMode::SourceOver,
        }],
    };
    if let Err(error) = glyph.paint(LocationRef::default(), &mut painter) {
        log::warn!("cannot draw color glyph {glyph_id}: {error}");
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

struct Layer {
    pixmap: Pixmap,
    /// How the layer goes onto the one below it.
    blend_mode: BlendMode,
}

struct Painter<'a> {
    outlines: OutlineGlyphCollection<'a>,
    palette: Option<skrifa::color::ColorPalette<'a>>,
    /// Each one maps font units to pixels, with all the ones below it in it.
    transforms: Vec<tiny_skia::Transform>,
    /// Each one has all the ones below it in it.
    clips: Vec<Mask>,
    /// The first one is the image.
    layers: Vec<Layer>,
}

impl Painter<'_> {
    fn transform(&self) -> tiny_skia::Transform {
        self.transforms.last().copied().unwrap_or_default()
    }

    fn outline(&self, glyph_id: GlyphId) -> Option<Path> {
        let mut pen = Pen(PathBuilder::new());
        self.outlines
            .get(glyph_id)?
            .draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut pen,
            )
            .ok()?;
        pen.0.finish()
    }

    /// A clip without a path lets nothing through.
    fn push_clip(&mut self, path: Option<&Path>) {
        let Some(size) = self.layers.first().map(|layer| &layer.pixmap) else {
            return;
        };
        let Some(mut mask) = Mask::new(size.width(), size.height()) else {
            return;
        };
        if let Some(path) = path {
            let transform = self.transform();
            mask.fill_path(path, FillRule::Winding, true, transform);
            if let Some(below) = self.clips.last() {
                for (value, below) in mask.data_mut().iter_mut().zip(below.data()) {
                    *value = (u16::from(*value) * u16::from(*below) / 255) as u8;
                }
            }
        }
        self.clips.push(mask);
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
                let (start, end) = cut_negative_radii((c0, r0), (c1, r1), &mut stops)?;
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
        if self.layers.len() < 2 {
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
            self.clips.last(),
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
        let path = self.outline(glyph_id);
        self.push_clip(path.as_ref());
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox) {
        let path = Rect::from_ltrb(
            clip_box.x_min,
            clip_box.y_min,
            clip_box.x_max,
            clip_box.y_max,
        )
        .map(PathBuilder::from_rect);
        self.push_clip(path.as_ref());
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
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
                self.clips.last(),
            );
        }
    }

    fn fill_glyph(
        &mut self,
        glyph_id: GlyphId,
        brush_transform: Option<Transform>,
        brush: Brush<'_>,
    ) {
        let transform = self.transform();
        let brush_transform = brush_transform.map_or(transform, |brush_transform| {
            transform.pre_concat(convert(brush_transform))
        });
        let Some(path) = self.outline(glyph_id) else {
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
                self.clips.last(),
            );
        }
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        let Some(pixmap) = self
            .layers
            .first()
            .and_then(|layer| Pixmap::new(layer.pixmap.width(), layer.pixmap.height()))
        else {
            return;
        };
        self.layers.push(Layer {
            pixmap,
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

/// Cuts off the part of a gradient whose circles have a radius below zero, which
/// Skrifa leaves to the painter. The stops go from 0 to 1 before and after.
///
/// Returns `None` if nothing is left.
fn cut_negative_radii(
    start: Circle,
    end: Circle,
    stops: &mut Vec<Stop>,
) -> Option<(Circle, Circle)> {
    if start.1 >= 0.0 && end.1 >= 0.0 {
        return Some((start, end));
    }
    if start.1 <= 0.0 && end.1 <= 0.0 {
        return None;
    }
    // Where the radius is zero, between 0 and 1.
    let zero = start.1 / (start.1 - end.1);
    let center = FontPoint::new(
        start.0.x + (end.0.x - start.0.x) * zero,
        start.0.y + (end.0.y - start.0.y) * zero,
    );
    let color = color_at(stops, zero)?;
    if start.1 < 0.0 {
        stops.retain(|stop| stop.0 > zero);
        for stop in stops.iter_mut() {
            stop.0 = (stop.0 - zero) / (1.0 - zero);
        }
        stops.insert(0, (0.0, color));
        Some(((center, 0.0), end))
    } else {
        stops.retain(|stop| stop.0 < zero);
        for stop in stops.iter_mut() {
            stop.0 /= zero;
        }
        stops.push((1.0, color));
        Some((start, (center, 0.0)))
    }
}

fn color_at(stops: &[Stop], position: f32) -> Option<Color> {
    let after = stops.partition_point(|stop| stop.0 <= position);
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

        let moved = image('F');
        assert_pixel(&moved, 25, 50, EMPTY);
        // Straight alpha: the color is not multiplied with it.
        assert_pixel(&moved, 75, 50, [0, 255, 0, 128]);
    }

    #[test]
    fn cuts_circles_with_a_radius_below_zero() {
        // The color line goes from -500 to 500 font units, so its middle is in the center.
        let radial = image('G');
        assert_pixel(&radial, 50, 50, [127, 0, 128, 255]);
        assert_pixel(&radial, 75, 50, [191, 0, 64, 255]);
        assert_pixel(&radial, 50, 99, RED);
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
