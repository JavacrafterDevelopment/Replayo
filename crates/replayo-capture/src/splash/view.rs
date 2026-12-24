//! Draws the start window. Knows nothing about windows, so it can be looked at on any system.
#![cfg_attr(not(windows), allow(dead_code))]

use tiny_skia::{FilterQuality, Path, Pixmap, PixmapPaint, Transform};

use super::Stage;
use crate::overlay::draw::{ease_in_out, ease_out, fill, rounded, stroke, text_outline};

const LOGO: &[u8] = include_bytes!("../../../../assets/replayo.png");

// Sizes at 100% display scaling.
pub const WIDTH: f32 = 300.0;
pub const HEIGHT: f32 = 340.0;
/// Room for the shadow on every side.
const MARGIN: f32 = 24.0;
const LOGO_SIZE: f32 = 96.0;
const BAR_WIDTH: f32 = 196.0;
const BAR_HEIGHT: f32 = 6.0;

const TEXT: [u8; 3] = [242, 242, 244];
const MUTED: [u8; 3] = [150, 150, 156];
const ACCENT: [u8; 3] = [236, 236, 240];

impl Stage {
    fn text(&self) -> (String, String) {
        match self {
            Self::CheckingForUpdates => ("Checking for updates".to_owned(), String::new()),
            Self::Downloading { version, done, total } => {
                let mb = |bytes: u64| (bytes as f64 / 1_048_576.0).round();
                let amount = match total {
                    Some(total) => format!("{} of {} MB", mb(*done), mb(*total)),
                    None => format!("{} MB", mb(*done)),
                };
                (format!("Downloading version {version}"), amount)
            }
            Self::Installing { version } => {
                (format!("Installing version {version}"), "This takes a few seconds".to_owned())
            }
            Self::RemovingOldCopy => (
                "Removing the old version".to_owned(),
                "Windows asks for permission one last time".to_owned(),
            ),
            Self::Starting => ("Starting".to_owned(), String::new()),
        }
    }

    /// Share of the work that is done, if it is known.
    fn share(&self) -> Option<f32> {
        match self {
            Self::Downloading { done, total: Some(total), .. } if *total > 0 => {
                Some((*done as f64 / *total as f64).min(1.0) as f32)
            }
            _ => None,
        }
    }
}

pub struct View {
    scale: f32,
    logo: Option<Pixmap>,
    version: String,
}

impl View {
    pub fn new(version: &str, scale: f32) -> Self {
        Self {
            scale,
            logo: Pixmap::decode_png(LOGO).ok().and_then(|logo| shrink(&logo, LOGO_SIZE * scale)),
            version: format!("v{version}"),
        }
    }

    /// Size of the picture in pixels.
    pub fn size(&self) -> (u32, u32) {
        let px = |v: f32| ((v + 2.0 * MARGIN) * self.scale).ceil() as u32;
        (px(WIDTH), px(HEIGHT))
    }

    /// The picture `t` seconds after the window opened. `shown_share` is where the bar stands.
    pub fn draw(&self, stage: &Stage, t: f32, shown_share: f32) -> Option<Pixmap> {
        let (w, h) = self.size();
        let mut picture = Pixmap::new(w, h)?;
        let alpha = ease_out(t / 0.25);
        if alpha <= 0.0 {
            return Some(picture);
        }
        let place = Transform::from_scale(self.scale, self.scale).pre_translate(MARGIN, MARGIN);
        for i in 1..=8 {
            let grow = i as f32 * 2.2;
            let shape = rounded(
                -grow,
                4.0 - grow,
                WIDTH + 2.0 * grow,
                HEIGHT + 2.0 * grow,
                16.0 + grow,
            )?;
            fill(&mut picture, &shape, [0, 0, 0], 0.04 * alpha, place);
        }
        let card = rounded(0.0, 0.0, WIDTH, HEIGHT, 16.0)?;
        fill(&mut picture, &card, [24, 24, 26], alpha, place);
        let rim = rounded(0.5, 0.5, WIDTH - 1.0, HEIGHT - 1.0, 15.5)?;
        stroke(&mut picture, &rim, [255, 255, 255], 0.09 * alpha, 1.0, place);

        self.draw_logo(&mut picture, t, alpha);

        let (title, detail) = stage.text();
        let dots = if stage.share().is_some() { "" } else { &"..."[..1 + (t * 2.5) as usize % 3] };
        // The dots must not move the words, so center the text as if all were there.
        let title_at = centered(&title, 16.0)?;
        fill(&mut picture, &text_outline(&format!("{title}{dots}"), 16.0, title_at, 212.0)?.0, TEXT, alpha, place);
        if !detail.is_empty() {
            line(&mut picture, &detail, 12.5, 236.0, MUTED, alpha, place)?;
        }

        self.draw_bar(&mut picture, stage, t, shown_share, alpha, place)?;
        line(&mut picture, &self.version, 11.5, 312.0, MUTED, 0.75 * alpha, place)?;
        Some(picture)
    }

    fn draw_logo(&self, picture: &mut Pixmap, t: f32, alpha: f32) {
        let Some(logo) = &self.logo else {
            return;
        };
        // Breathes slowly, so that it is clear that Replayo is still working.
        let breath = 1.0 + 0.03 * (t * 2.4).sin();
        let entry = 0.85 + 0.15 * ease_out(t / 0.45);
        let size = LOGO_SIZE * self.scale * breath * entry;
        let factor = size / logo.width() as f32;
        let x = (MARGIN + WIDTH / 2.0) * self.scale - size / 2.0;
        let y = (MARGIN + 112.0) * self.scale - size / 2.0;
        let paint = PixmapPaint {
            opacity: alpha,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        let place = Transform::from_translate(x, y).pre_scale(factor, factor);
        picture.draw_pixmap(0, 0, logo.as_ref(), &paint, place, None);
    }

    fn draw_bar(
        &self,
        picture: &mut Pixmap,
        stage: &Stage,
        t: f32,
        share: f32,
        alpha: f32,
        place: Transform,
    ) -> Option<()> {
        let place = place.pre_translate((WIDTH - BAR_WIDTH) / 2.0, 262.0);
        let bar = |from: f32, to: f32| {
            let width = ((to - from) * BAR_WIDTH).max(BAR_HEIGHT);
            rounded(from * (BAR_WIDTH - BAR_HEIGHT), 0.0, width.min(BAR_WIDTH), BAR_HEIGHT, BAR_HEIGHT / 2.0)
        };
        fill(picture, &bar(0.0, 1.0)?, [255, 255, 255], 0.11 * alpha, place);
        if stage.share().is_some() {
            fill(picture, &bar(0.0, share.clamp(0.0, 1.0))?, ACCENT, alpha, place);
        } else {
            // A piece that wanders from one end to the other and back.
            let there = (t * 0.7).fract() * 2.0;
            let at = ease_in_out(if there > 1.0 { 2.0 - there } else { there });
            fill(picture, &bar(at * 0.7, at * 0.7 + 0.3)?, ACCENT, 0.9 * alpha, place);
        }
        Some(())
    }
}

/// Where a line of text begins to stand in the middle of the window.
fn centered(text: &str, size: f32) -> Option<f32> {
    Some((WIDTH - text_outline(text, size, 0.0, 0.0)?.1) / 2.0)
}

fn line(
    picture: &mut Pixmap,
    text: &str,
    size: f32,
    baseline: f32,
    color: [u8; 3],
    alpha: f32,
    place: Transform,
) -> Option<()> {
    let outline: Path = text_outline(text, size, centered(text, size)?, baseline)?.0;
    fill(picture, &outline, color, alpha, place);
    Some(())
}

/// Halves the picture until it is less than twice as large as needed: drawing a much larger one
/// skips pixels and looks jagged.
fn shrink(picture: &Pixmap, size: f32) -> Option<Pixmap> {
    let mut picture = picture.clone();
    while picture.width() as f32 >= size * 2.0 {
        let mut half = Pixmap::new(picture.width() / 2, picture.height() / 2)?;
        let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
        half.draw_pixmap(0, 0, picture.as_ref(), &paint, Transform::from_scale(0.5, 0.5), None);
        picture = half;
    }
    Some(picture)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloading(done: u64) -> Stage {
        Stage::Downloading { version: "0.3.4".into(), done, total: Some(80 << 20) }
    }

    #[test]
    fn tells_how_far_the_download_is() {
        assert_eq!(downloading(40 << 20).text().1, "40 of 80 MB");
        assert_eq!(downloading(40 << 20).share(), Some(0.5));
        assert_eq!(Stage::Starting.share(), None);
    }

    #[test]
    fn draws_every_stage() {
        let view = View::new("0.3.3", 1.25);
        assert!(view.logo.is_some());
        let stages = [
            Stage::CheckingForUpdates,
            downloading(1 << 20),
            Stage::Installing { version: "0.3.4".into() },
            Stage::RemovingOldCopy,
            Stage::Starting,
        ];
        let dir = std::env::var("REPLAYO_PILL_DIR").ok();
        let large = View::new("0.3.3", 2.0);
        for (i, stage) in stages.iter().enumerate() {
            let picture = view.draw(stage, 1.0, 0.0).unwrap();
            assert_eq!(picture.pixel(0, 0).unwrap().alpha(), 0);
            assert_eq!(picture.pixel(picture.width() / 2, picture.height() / 2).unwrap().alpha(), 255);
            // Pictures to look at: `REPLAYO_PILL_DIR=/tmp/pill cargo test`.
            if let Some(dir) = &dir {
                std::fs::create_dir_all(dir).unwrap();
                let picture = large.draw(stage, 1.0 + i as f32 * 0.3, 0.42).unwrap();
                picture.save_png(format!("{dir}/splash-{i}.png")).unwrap();
            }
        }
    }
}
