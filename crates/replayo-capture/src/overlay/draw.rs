//! Shapes, text and timing curves for the small windows Replayo draws itself.
#![cfg_attr(not(windows), allow(dead_code))]

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

const FONT: &[u8] =
    include_bytes!("../../../../vendor/filmcraft/assets/fonts/Inter-SemiBold.ttf");
/// Height of the font's capital letters in relation to its size.
pub const CAP_HEIGHT: f32 = 0.727;

/// A rectangle with corners of radius `r`.
pub fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    // Distance of the control points that makes a curve look like a quarter circle.
    const ROUND: f32 = 0.552_285;
    let bounds = Rect::from_xywh(x, y, w, h)?;
    let k = r * (1.0 - ROUND);
    let (right, bottom) = (bounds.right(), bounds.bottom());
    let mut path = PathBuilder::new();
    path.move_to(x + r, y);
    path.line_to(right - r, y);
    path.cubic_to(right - k, y, right, y + k, right, y + r);
    path.line_to(right, bottom - r);
    path.cubic_to(right, bottom - k, right - k, bottom, right - r, bottom);
    path.line_to(x + r, bottom);
    path.cubic_to(x + k, bottom, x, bottom - k, x, bottom - r);
    path.line_to(x, y + r);
    path.cubic_to(x, y + k, x + k, y, x + r, y);
    path.close();
    path.finish()
}

pub fn paint([r, g, b]: [u8; 3], alpha: f32) -> Paint<'static> {
    let mut paint = Paint::default();
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    paint.set_color(Color::from_rgba8(r, g, b, a));
    paint
}

pub fn fill(picture: &mut Pixmap, path: &Path, color: [u8; 3], alpha: f32, place: Transform) {
    picture.fill_path(path, &paint(color, alpha), FillRule::Winding, place, None);
}

pub fn stroke(
    picture: &mut Pixmap,
    path: &Path,
    color: [u8; 3],
    alpha: f32,
    width: f32,
    place: Transform,
) {
    let line = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    picture.stroke_path(path, &paint(color, alpha), &line, place, None);
}

/// The outline of `text` starting at `x` on `baseline`, and its width.
pub fn text_outline(text: &str, size: f32, x: f32, baseline: f32) -> Option<(Path, f32)> {
    let font = FontRef::new(FONT).ok()?;
    let size = Size::new(size);
    let glyphs = font.outline_glyphs();
    let widths = font.glyph_metrics(size, LocationRef::default());
    let mut pen = Pen { path: PathBuilder::new(), x, baseline };
    let fallback = font.charmap().map('?');
    for c in text.chars() {
        let Some(id) = font.charmap().map(c).or(fallback) else {
            continue;
        };
        if let Some(glyph) = glyphs.get(id) {
            let _ = glyph.draw(DrawSettings::unhinted(size, LocationRef::default()), &mut pen);
        }
        if let Some(advance) = widths.advance_width(id) {
            pen.x += advance;
        }
    }
    Some((pen.path.finish()?, pen.x - x))
}

/// Turns glyph outlines, whose y axis points up, into a path.
struct Pen {
    path: PathBuilder,
    x: f32,
    baseline: f32,
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.x + x, self.baseline - y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.x + x, self.baseline - y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.path
            .quad_to(self.x + cx, self.baseline - cy, self.x + x, self.baseline - y);
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        self.path.cubic_to(
            self.x + ax,
            self.baseline - ay,
            self.x + bx,
            self.baseline - by,
            self.x + x,
            self.baseline - y,
        );
    }
    fn close(&mut self) {
        self.path.close();
    }
}

pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

pub fn ease_in(t: f32) -> f32 {
    t.clamp(0.0, 1.0).powi(3)
}

pub fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (2.0 - 2.0 * t).powi(3) / 2.0 }
}

/// Ends slightly past its goal and settles there.
pub fn back_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    1.0 + 2.2 * t * t * t + 1.2 * t * t
}
