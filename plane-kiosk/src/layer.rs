//! A transparent picture that text and icons are drawn on with the processor.

use harfrust::{Feature, ShapeOptions, ShaperData, ShaperInstance, Tag, UnicodeBuffer};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{GlyphId, MetadataProvider};
use tiny_skia::{FillRule, Mask, PathBuilder, Pixmap, Transform};

const FONT: &[u8] = include_bytes!("../assets/SchibstedGrotesk.ttf");
/// How far below the top of a line its baseline is, as a part of the font size.
const BASELINE: f32 = 0.859;
/// The text colour, #fff8f0, as blue, green and red.
const FOREGROUND: [u32; 3] = [0xf0, 0xf8, 0xff];
const SHADOW: f32 = 0.45;

#[derive(Clone, Copy)]
pub struct Style {
    pub size: f32,
    pub weight: f32,
    /// Extra space after every character, as a part of the font size.
    pub tracking: f32,
    pub alpha: f32,
    /// Makes digits equally wide, so that they don't shift as they change.
    pub tabular: bool,
}

/// Pixels are blue, green, red and alpha, with the colours already multiplied
/// by alpha.
pub struct Layer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
    rem: f32,
    /// Real pixels per laid out one, across and down. Sizes and positions given
    /// to the methods are laid out ones.
    scale: (f32, f32),
}

impl Layer {
    /// A layer that gets darker towards the bottom, so that text stands out.
    /// `width` and `height` are in real pixels.
    pub fn shaded(width: u32, height: u32, rem: f32, scale: (f32, f32)) -> Self {
        let alpha = |y: u32| (0x4d * (2 * y + 1) / (2 * height)) as u8;
        let pixels = (0..height).flat_map(|y| std::iter::repeat_n([0, 0, 0, alpha(y)], width as usize)).collect();
        Layer { width, height, pixels, rem, scale }
    }

    /// Draws a line of text with its top left corner at `x`, `y`.
    pub fn text(&mut self, text: &str, style: Style, x: f32, y: f32) {
        let Some(mut line) = Line::shape(text, style) else { return };
        let pad = self.shadow_reach() as f32;
        let (across, down) = self.scale;
        // Whole pixels for the mask's corner; the rest shifts the outlines.
        let (x, y) = (x * across, y * down);
        let (left, top) = ((x - pad).floor(), (y - pad).floor());
        line.outline.dy = BASELINE * style.size;
        let path = line.draw();
        let size = (line.width * across + 2.0 * pad + 2.0, style.size * 1.3 * down + 2.0 * pad);
        let Some(mut mask) = Mask::new(size.0.ceil() as u32, size.1.ceil() as u32) else { return };
        if let Some(path) = path {
            let transform = Transform::from_scale(across, down).post_translate(x - left, y - top);
            mask.fill_path(&path, FillRule::Winding, true, transform);
            self.stamp(mask.data(), mask.width(), left as i32, top as i32, style.alpha);
        }
    }

    pub fn rectangle(&mut self, x: f32, y: f32, width: f32, height: f32, alpha: f32) {
        let (across, down) = self.scale;
        let (x, y) = (x * across, y * down);
        let (width, height) = ((width * across).round().max(1.0) as usize, (height * down).round().max(1.0) as usize);
        let pad = self.shadow_reach();
        let (columns, rows) = (width + 2 * pad, height + 2 * pad);
        let mut mask = vec![0; columns * rows];
        for row in mask.chunks_exact_mut(columns).skip(pad).take(height) {
            row[pad..pad + width].fill(255);
        }
        self.stamp(&mask, columns as u32, x.round() as i32 - pad as i32, y.round() as i32 - pad as i32, alpha);
    }

    /// Draws an icon in the text colour, `size` pixels wide and high.
    pub fn icon(&mut self, svg: &[u8], x: f32, y: f32, size: f32) {
        let options = resvg::usvg::Options::default();
        let Ok(tree) = resvg::usvg::Tree::from_data(svg, &options, &resvg::usvg::Resolvers::default()) else { return };
        let pad = self.shadow_reach();
        let (across, down) = self.scale;
        let padded = |side: f32| side.ceil() as u32 + 2 * pad as u32;
        let columns = padded(size * across);
        let Some(mut icon) = Pixmap::new(columns, padded(size * down)) else { return };
        let scale = size / tree.size().width();
        let transform = Transform::from_scale(scale * across, scale * down).post_translate(pad as f32, pad as f32);
        resvg::render(&tree, transform, &mut icon.as_mut());
        let mask: Vec<u8> = icon.pixels().iter().map(|pixel| pixel.alpha()).collect();
        let corner = |at: f32| at.round() as i32 - pad as i32;
        self.stamp(&mask, columns, corner(x * across), corner(y * down), 1.0);
    }

    /// How far a shadow extends from what casts it, in pixels.
    fn shadow_reach(&self) -> usize {
        2 * self.shadow_radius() + self.shadow_drop() + 1
    }

    fn shadow_radius(&self) -> usize {
        (0.12 * self.rem).ceil() as usize
    }

    fn shadow_drop(&self) -> usize {
        (0.12 * self.rem).round() as usize
    }

    /// Puts a shape on the layer in the text colour, with a soft shadow below.
    fn stamp(&mut self, mask: &[u8], columns: u32, left: i32, top: i32, alpha: f32) {
        let columns = columns as usize;
        let mut shadow = vec![0; mask.len()];
        let drop = self.shadow_drop() * columns;
        shadow[drop..].copy_from_slice(&mask[..mask.len() - drop]);
        let rows = mask.len() / columns;
        // Two box blurs come close to a Gaussian one.
        for _ in 0..2 {
            shadow = transpose(&blur_rows(&shadow, columns, self.shadow_radius()), columns);
            shadow = transpose(&blur_rows(&shadow, rows, self.shadow_radius()), rows);
        }

        let (strength, shade) = ((alpha * 256.0) as u32, (alpha * SHADOW * 256.0) as u32);
        for (i, (&shape, &shadow)) in mask.iter().zip(&shadow).enumerate() {
            if shape == 0 && shadow == 0 {
                continue;
            }
            let (x, y) = (left + (i % columns) as i32, top + (i / columns) as i32);
            if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
                continue;
            }
            let pixel = &mut self.pixels[(y as u32 * self.width + x as u32) as usize];
            cover(pixel, [0; 3], u32::from(shadow) * shade >> 8);
            cover(pixel, FOREGROUND, u32::from(shape) * strength >> 8);
        }
    }
}

/// Lays a colour over a pixel. `alpha` is out of 255.
fn cover(pixel: &mut [u8; 4], color: [u32; 3], alpha: u32) {
    let keep = 255 - alpha;
    for (channel, color) in pixel.iter_mut().zip([color[0], color[1], color[2], 255]) {
        *channel = ((color * alpha + u32::from(*channel) * keep + 127) / 255) as u8;
    }
}

/// The width a line of text takes up.
pub fn text_width(text: &str, style: Style) -> f32 {
    Line::shape(text, style).map_or(0.0, |line| line.width)
}

/// Text turned into positioned glyphs.
struct Line {
    style: Style,
    glyphs: Vec<(u32, f32)>,
    width: f32,
    outline: Outline,
}

impl Line {
    fn shape(text: &str, style: Style) -> Option<Self> {
        let font = harfrust::FontRef::new(FONT).ok()?;
        let data = ShaperData::new(&font);
        let instance = ShaperInstance::from_variations(&font, [("wght", style.weight)]);
        let shaper = data.shaper(&font).instance(Some(&instance)).build();
        let scale = style.size / shaper.units_per_em() as f32;
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let features = [Feature::new(Tag::new(b"tnum"), u32::from(style.tabular), ..)];
        let shaped = shaper.shape(buffer, ShapeOptions::new().features(&features));

        let mut width = 0.0;
        let mut glyphs = Vec::new();
        for (glyph, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            glyphs.push((glyph.glyph_id, width));
            width += position.x_advance as f32 * scale + style.tracking * style.size;
        }
        Some(Line { style, glyphs, width, outline: Outline::default() })
    }

    fn draw(&mut self) -> Option<tiny_skia::Path> {
        let font = skrifa::FontRef::new(FONT).ok()?;
        let location = font.axes().location([("wght", self.style.weight)]);
        let outlines = font.outline_glyphs();
        let left = self.outline.dx;
        for (glyph, x) in &self.glyphs {
            self.outline.dx = left + x;
            // Spaces have no outline.
            if let Some(outline) = outlines.get(GlyphId::new(*glyph)) {
                let settings = DrawSettings::unhinted(Size::new(self.style.size), LocationRef::from(&location));
                outline.draw(settings, &mut self.outline).ok()?;
            }
        }
        std::mem::take(&mut self.outline.path).finish()
    }
}

/// Fonts have y going up, images have it going down.
#[derive(Default)]
struct Outline {
    path: PathBuilder,
    dx: f32,
    dy: f32,
}

impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.dx + x, self.dy - y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.dx + x, self.dy - y);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.path.quad_to(self.dx + cx, self.dy - cy, self.dx + x, self.dy - y);
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let (dx, dy) = (self.dx, self.dy);
        self.path.cubic_to(dx + ax, dy - ay, dx + bx, dy - by, dx + x, dy - y);
    }

    fn close(&mut self) {
        self.path.close();
    }
}

fn blur_rows(pixels: &[u8], width: usize, radius: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len());
    let window = 2 * radius as u32 + 1;
    for row in pixels.chunks_exact(width) {
        let at = |x: usize| u32::from(row.get(x).copied().unwrap_or(0));
        let mut sum: u32 = (0..radius).map(at).sum();
        for x in 0..width {
            sum += at(x + radius);
            out.push((sum / window) as u8);
            if let Some(leaving) = x.checked_sub(radius) {
                sum -= at(leaving);
            }
        }
    }
    out
}

fn transpose(pixels: &[u8], width: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len());
    for x in 0..width {
        out.extend(pixels[x..].iter().step_by(width));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLE: Style = Style { size: 100.0, weight: 500.0, tracking: 0.0, alpha: 1.0, tabular: true };

    #[test]
    fn digits_are_equally_wide() {
        assert_eq!(text_width("11", STYLE), text_width("08", STYLE));
        assert!(text_width("11", Style { tabular: false, ..STYLE }) < text_width("11", STYLE));
    }

    #[test]
    fn tracking_follows_every_character() {
        let spaced = text_width("ABC", Style { tracking: 0.1, ..STYLE });
        assert!((spaced - text_width("ABC", STYLE) - 30.0).abs() < 0.01);
    }

    #[test]
    fn text_is_opaque_and_stays_inside_the_layer() {
        let mut layer = Layer::shaded(200, 100, 16.0, (1.0, 1.0));
        layer.text("888", STYLE, 0.0, -20.0);
        layer.text("888", STYLE, 150.0, 60.0);
        assert!(layer.pixels.contains(&[0xf0, 0xf8, 0xff, 0xff]));
        // Colours can't exceed alpha in a premultiplied image.
        assert!(layer.pixels.iter().all(|p| p[..3].iter().all(|c| *c <= p[3])));
    }

    #[test]
    fn everything_is_squeezed_alike() {
        // The rows and columns with anything opaque on them.
        let extent = |scale: (f32, f32), draw: &dyn Fn(&mut Layer)| {
            let mut layer = Layer::shaded(300, 300, 16.0, scale);
            draw(&mut layer);
            let solid: Vec<usize> = (0..300 * 300).filter(|i| layer.pixels[*i][2] > 200).collect();
            let columns = solid.iter().map(|i| i % 300);
            (columns.clone().min().unwrap(), columns.max().unwrap(), solid[0] / 300, solid[solid.len() - 1] / 300)
        };
        let icon = include_bytes!("../assets/icons/cloudy.svg");
        let text = |layer: &mut Layer| layer.text("8", STYLE, 40.0, 80.0);
        let rectangle = |layer: &mut Layer| layer.rectangle(40.0, 80.0, 60.0, 100.0, 1.0);
        let cloud = |layer: &mut Layer| layer.icon(icon, 40.0, 80.0, 120.0);
        for draw in [&text as &dyn Fn(&mut Layer), &rectangle, &cloud] {
            let (left, right, top, bottom) = extent((1.0, 1.0), draw);
            let squeezed = extent((1.0, 0.75), draw);
            let near = |a: usize, b: f32| (a as f32 - b).abs() <= 2.0;
            assert_eq!((squeezed.0, squeezed.1), (left, right));
            assert!(near(squeezed.2, top as f32 * 0.75) && near(squeezed.3, bottom as f32 * 0.75), "{squeezed:?}");
        }
    }

    #[test]
    fn shade_gets_darker_downwards() {
        let layer = Layer::shaded(1, 100, 16.0, (1.0, 1.0));
        assert_eq!((layer.pixels[0], layer.pixels[99]), ([0, 0, 0, 0], [0, 0, 0, 0x4c]));
    }

    #[test]
    fn blur_spreads_evenly() {
        assert_eq!(blur_rows(&[0, 0, 90, 0, 0], 5, 1), [0, 30, 30, 30, 0]);
        assert_eq!(blur_rows(&[90, 0, 0, 0, 0], 5, 1), [30, 30, 0, 0, 0]);
        assert_eq!(transpose(&[1, 2, 3, 4, 5, 6], 3), [1, 4, 2, 5, 3, 6]);
    }
}
