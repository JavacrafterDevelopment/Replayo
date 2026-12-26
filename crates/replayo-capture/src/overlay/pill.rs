//! Draws a notice. Knows nothing about windows, so it can be looked at on any system.
#![cfg_attr(not(windows), allow(dead_code))]

use tiny_skia::{FillRule, Mask, Path, PathBuilder, Pixmap, Transform};

use super::draw::{
    CAP_HEIGHT, back_out, ease_in, ease_in_out, ease_out, fill, paint, rounded, stroke, text_outline,
};

// Sizes at 100% display scaling.
const SINGLE_HEIGHT: f32 = 44.0;
const DOUBLE_HEIGHT: f32 = 54.0;
const ICON_RADIUS: f32 = 11.0;
const TEXT_SIZE: f32 = 15.0;
const SUBTEXT_SIZE: f32 = 11.5;
const TEXT_LEFT: f32 = 42.0;
const TEXT_RIGHT: f32 = 20.0;
const MAX_GAME_NAME_CHARS: usize = 32;
/// Room for the shadow and the slide on every side.
const MARGIN: f32 = 20.0;
const SLIDE: f32 = 14.0;

// Moments of the animation, in seconds.
const POP: f32 = 0.22;
const EXPAND: (f32, f32) = (0.14, 0.50);
const CHECK: (f32, f32) = (0.24, 0.52);
const HOLD_UNTIL: f32 = 3.0;
const LEAVE: f32 = 0.30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A clip of this many seconds was recorded for `game_name`.
    Clip { seconds: u32, game_name: String },
    /// There was nothing to make a clip of.
    NothingToSave,
    /// The clip could not be written.
    Failed,
}

impl Notice {
    fn text(&self) -> String {
        match self {
            Self::Clip { seconds: 1, .. } => "Last second recorded".to_owned(),
            Self::Clip { seconds, .. } if *seconds >= 60 && *seconds % 60 == 0 => match seconds / 60 {
                1 => "Last minute recorded".to_owned(),
                minutes => format!("Last {minutes} minutes recorded"),
            },
            Self::Clip { seconds, .. } => format!("Last {seconds} seconds recorded"),
            Self::NothingToSave => "Nothing recorded yet".to_owned(),
            Self::Failed => "Clip could not be saved".to_owned(),
        }
    }

    fn game_subtitle(&self) -> Option<String> {
        match self {
            Self::Clip { game_name, .. } => {
                let trimmed = game_name.trim();
                (!trimmed.is_empty()).then(|| truncate_game_name(trimmed, MAX_GAME_NAME_CHARS))
            }
            Self::NothingToSave | Self::Failed => None,
        }
    }
}

fn truncate_game_name(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    let prefix: String = name.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{}...", prefix.trim_end())
}

/// A notice ready to be drawn at one display scale.
pub struct Pill {
    scale: f32,
    height: f32,
    text: Path,
    subtitle: Option<Path>,
    /// Width when fully open, without margins.
    open_width: f32,
    is_clip: bool,
}

impl Pill {
    pub const DURATION: f32 = HOLD_UNTIL + LEAVE;

    pub fn new(notice: Notice, scale: f32) -> Option<Self> {
        let subtitle_text = notice.game_subtitle();
        let (height, main_baseline, subtitle, sub_width) = match subtitle_text {
            Some(ref game) => {
                let main_base = 24.0;
                let sub_base = 40.5;
                let (sub_path, sub_w) = text_outline(game, SUBTEXT_SIZE, 0.0, sub_base)?;
                (DOUBLE_HEIGHT, main_base, Some(sub_path), sub_w)
            }
            None => {
                let base = (SINGLE_HEIGHT + TEXT_SIZE * CAP_HEIGHT) / 2.0;
                (SINGLE_HEIGHT, base, None, 0.0)
            }
        };
        let (text, text_width) = text_outline(&notice.text(), TEXT_SIZE, 0.0, main_baseline)?;
        Some(Self {
            scale,
            height,
            text,
            subtitle,
            open_width: TEXT_LEFT + text_width.max(sub_width) + TEXT_RIGHT,
            is_clip: matches!(notice, Notice::Clip { .. }),
        })
    }

    /// Size of the picture in pixels.
    pub fn size(&self) -> (u32, u32) {
        let px = |v: f32| ((v + 2.0 * MARGIN) * self.scale).ceil() as u32;
        (px(self.open_width), px(self.height))
    }

    /// Whether the picture differs from one moment to the next.
    pub fn is_moving(t: f32) -> bool {
        !(CHECK.1..HOLD_UNTIL).contains(&t)
    }

    /// The picture `t` seconds after the notice appeared.
    pub fn draw(&self, t: f32) -> Option<Pixmap> {
        let (w, h) = self.size();
        let mut picture = Pixmap::new(w, h)?;
        let arrive = ease_out(t / POP);
        let leave = ease_in((t - HOLD_UNTIL) / LEAVE);
        let alpha = arrive * (1.0 - leave);
        if alpha <= 0.0 {
            return Some(picture);
        }
        let open = ease_in_out((t - EXPAND.0) / (EXPAND.1 - EXPAND.0));
        let width = self.height + (self.open_width - self.height) * open;
        // It grows towards the left from its right end, and comes from and leaves to the top.
        let left = MARGIN + self.open_width - width;
        let top = MARGIN - SLIDE * (1.0 - arrive + leave);
        let place = Transform::from_scale(self.scale, self.scale).pre_translate(left, top);

        for i in 1..=6 {
            let grow = i as f32 * 1.6;
            let height = self.height + 2.0 * grow;
            let shape =
                rounded(-grow, 2.0 - grow, width + 2.0 * grow, height, height / 2.0)?;
            fill(&mut picture, &shape, [0, 0, 0], 0.055 * alpha, place);
        }
        let shape = rounded(0.0, 0.0, width, self.height, self.height / 2.0)?;
        fill(&mut picture, &shape, [20, 20, 22], 0.95 * alpha, place);
        let rim = rounded(0.5, 0.5, width - 1.0, self.height - 1.0, (self.height - 1.0) / 2.0)?;
        stroke(&mut picture, &rim, [255, 255, 255], 0.14 * alpha, 1.0, place);

        self.draw_icon(&mut picture, t, alpha, place)?;

        // The text is uncovered by the growing pill.
        let text_alpha = alpha * ((open - 0.35) / 0.65).clamp(0.0, 1.0);
        let slide_in = place.pre_translate(TEXT_LEFT + 10.0 * (1.0 - open), 0.0);
        let mut inside = Mask::new(w, h)?;
        inside.fill_path(&shape, FillRule::Winding, true, place);
        let color = paint([245, 245, 247], text_alpha);
        picture.fill_path(&self.text, &color, FillRule::Winding, slide_in, Some(&inside));
        if let Some(subtitle) = &self.subtitle {
            let sub_color = paint([170, 174, 182], text_alpha);
            picture.fill_path(subtitle, &sub_color, FillRule::Winding, slide_in, Some(&inside));
        }
        Some(picture)
    }

    fn draw_icon(&self, picture: &mut Pixmap, t: f32, alpha: f32, place: Transform) -> Option<()> {
        let cx = self.height / 2.0;
        let cy = self.height / 2.0;
        let color = if self.is_clip { [34, 197, 94] } else { [239, 68, 68] };
        let pop = back_out(t / (POP * 1.6));
        let circle = PathBuilder::from_circle(cx, cy, (ICON_RADIUS * pop).max(0.1))?;
        fill(picture, &circle, color, alpha, place);

        let drawn = ease_out((t - CHECK.0) / (CHECK.1 - CHECK.0));
        if drawn <= 0.0 {
            return Some(());
        }
        let mut mark = PathBuilder::new();
        if self.is_clip {
            // A check mark that is drawn from its left end.
            let points = [(-4.6, 0.3), (-1.4, 3.5), (4.8, -3.2)];
            polyline(&mut mark, &points.map(|(x, y)| (cx + x, cy + y)), drawn);
        } else {
            polyline(&mut mark, &[(cx, cy - 5.0), (cx, cy + 1.4)], drawn);
            mark.move_to(cx, cy + 5.0);
            mark.line_to(cx, cy + 5.05);
        }
        stroke(picture, &mark.finish()?, [255, 255, 255], alpha, 2.3, place);
        Some(())
    }
}

/// Adds the first `share` of a line through `points`.
fn polyline(path: &mut PathBuilder, points: &[(f32, f32)], share: f32) {
    let lengths: Vec<f32> =
        points.windows(2).map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1)).collect();
    let mut left = lengths.iter().sum::<f32>() * share;
    path.move_to(points[0].0, points[0].1);
    for (pair, length) in points.windows(2).zip(lengths) {
        let part = (left / length).min(1.0);
        path.line_to(
            pair[0].0 + (pair[1].0 - pair[0].0) * part,
            pair[0].1 + (pair[1].1 - pair[0].1) * part,
        );
        left -= length;
        if left <= 0.0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(seconds: u32, game: &str) -> Notice {
        Notice::Clip {
            seconds,
            game_name: game.to_owned(),
        }
    }

    #[test]
    fn says_how_much_was_recorded_and_game_name() {
        assert_eq!(clip(30, "VALORANT").text(), "Last 30 seconds recorded");
        assert_eq!(clip(30, "VALORANT").game_subtitle().as_deref(), Some("VALORANT"));
        assert_eq!(clip(1, "Minecraft").text(), "Last second recorded");
        assert_eq!(clip(60, "CS2").text(), "Last minute recorded");
        assert_eq!(clip(90, "CS2").text(), "Last 90 seconds recorded");
        assert_eq!(clip(180, "CS2").text(), "Last 3 minutes recorded");
        assert_eq!(clip(30, "   ").game_subtitle(), None);
        assert_eq!(Notice::NothingToSave.game_subtitle(), None);
    }

    #[test]
    fn truncates_long_game_names_and_handles_special_chars() {
        let long = clip(30, "A Very Long Game Title That Exceeds The Pill Width Limit");
        let sub = long.game_subtitle().unwrap();
        assert!(sub.ends_with("..."));
        assert!(sub.chars().count() <= MAX_GAME_NAME_CHARS);
        let pill = Pill::new(clip(30, "Game™ ® 🎮"), 1.0).unwrap();
        assert!(pill.subtitle.is_some());
        assert!(pill.draw(1.0).is_some());
    }

    #[test]
    fn appears_stays_and_leaves_nothing_behind() {
        for scale in [1.0, 1.5, 2.0] {
            let pill = Pill::new(clip(30, "VALORANT"), scale).unwrap();
            let ink = |t: f32| -> u64 {
                pill.draw(t).unwrap().pixels().iter().map(|p| u64::from(p.alpha())).sum()
            };
            assert_eq!(ink(0.0), 0);
            assert!(ink(0.2) > 0 && ink(1.0) > 2 * ink(0.2));
            assert_eq!(ink(1.0), ink(2.5));
            assert_eq!(ink(Pill::DURATION), 0);

            // The shadow ends inside the picture instead of being cut off.
            let still = pill.draw(1.0).unwrap();
            let (w, h) = (still.width(), still.height());
            for x in 0..w {
                assert_eq!(still.pixel(x, 0).unwrap().alpha(), 0);
                assert_eq!(still.pixel(x, h - 1).unwrap().alpha(), 0);
            }
        }
    }

    /// Writes pictures of the animation: `REPLAYO_PILL_DIR=/tmp/pill cargo test pill_pictures`.
    #[test]
    fn pill_pictures() {
        let Ok(dir) = std::env::var("REPLAYO_PILL_DIR") else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        for (name, notice) in [
            ("clip", clip(30, "VALORANT")),
            ("empty", Notice::NothingToSave),
        ] {
            let pill = Pill::new(notice, 2.0).unwrap();
            for ms in [80, 180, 280, 360, 450, 1000, 3150] {
                let picture = pill.draw(ms as f32 / 1000.0).unwrap();
                picture.save_png(format!("{dir}/{name}-{ms:04}.png")).unwrap();
            }
        }
    }
}
