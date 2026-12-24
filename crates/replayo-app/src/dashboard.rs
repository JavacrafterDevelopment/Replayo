//! Clip & Recording Dashboard: a grid of large hover-to-scrub clip cards under month and day
//! headings, with instant filtering, favorites, rename/delete, adaptive Light/Dark/System theme,
//! and one-click FilmCraft opening.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align2, Button, Color32, ColorImage, CornerRadius, FontId, Id, Pos2, Rect, Response, RichText,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui,
    UiBuilder, Vec2,
};
use replayo_capture::CaptureStatus;
use replayo_core::filmstrip::{
    DEFAULT_FRAME_COUNT, Filmstrip, FilmstripFrame, generate_filmstrip_from_mp4, load_filmstrip,
    load_or_create_poster,
};
use replayo_core::library::{ClipEntry, ClipKind, ClipLibrary, ClipSection, ClipSort, group_clips};

use crate::theme::{ThemePalette, card_frame, format_duration, palette, semibold};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterTab {
    All,
    ClipsOnly,
    RecordingsOnly,
    FavoritesOnly,
}

pub enum DashboardAction {
    OpenInFilmcraft(Box<ClipEntry>),
    SaveClipNow,
    OpenCaptureStudio,
    ToggleFavorite(String),
    RenameClip(String, String),
    DeleteClip(String),
    OpenFolder(PathBuf),
    RefreshLibrary,
}

/// Clip previews kept loaded. One holds a still and 16 thumbnails, about 5 MB.
const MAX_LOADED_STRIPS: usize = 24;

/// The narrowest a card gets before the grid drops a column.
const MIN_CARD_WIDTH: f32 = 300.0;
const CARD_SPACING: f32 = 16.0;
const CARD_FOOTER_HEIGHT: f32 = 60.0;
const CARD_ACTION_WIDTH: f32 = 84.0;
const CARD_ROUNDING: u8 = 7;
const HEADING_HEIGHT: f32 = 44.0;
const CAPTION_HEIGHT: f32 = 32.0;

struct StripJob {
    clip_id: String,
    video_path: PathBuf,
    strip_path: PathBuf,
    poster_path: PathBuf,
    /// The moment of the video the still shows.
    poster_ms: u64,
}

/// What the loader sends back for a clip: its scrub frames first, then its sharper still.
enum PreviewReady {
    Strip(String, Option<Filmstrip>),
    Poster(String, FilmstripFrame),
}

/// The pictures of one clip on the grid.
#[derive(Default)]
struct ClipPreview {
    frames: Vec<TextureHandle>,
    poster: Option<TextureHandle>,
}

pub struct DashboardState {
    pub filter_tab: FilterTab,
    pub selected_game: Option<String>,
    pub search_query: String,
    pub sort: ClipSort,
    pub rename_target: Option<(String, String)>,
    pub confirm_delete: Option<String>,
    previews: HashMap<String, ClipPreview>,
    /// The frame each loaded clip was last on screen, to unload the ones scrolled away longest.
    last_shown: HashMap<String, u64>,
    requested: HashSet<String>,
    failed: HashSet<String>,
    job_tx: Sender<StripJob>,
    ready_rx: Receiver<PreviewReady>,
}

impl DashboardState {
    pub fn new(ctx: &egui::Context) -> Self {
        let (job_tx, job_rx) = channel::<StripJob>();
        let (ready_tx, ready_rx) = channel::<PreviewReady>();
        let wake = ctx.clone();

        let _ = thread::Builder::new()
            .name("replayo-strip-loader".to_owned())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let loaded = load_filmstrip(&job.strip_path).ok().or_else(|| {
                        if job.video_path.exists() {
                            generate_filmstrip_from_mp4(
                                &job.video_path,
                                &job.strip_path,
                                DEFAULT_FRAME_COUNT,
                            )
                            .ok()
                        } else {
                            None
                        }
                    });
                    let _ = ready_tx.send(PreviewReady::Strip(job.clip_id.clone(), loaded));
                    wake.request_repaint();
                    if let Ok(poster) =
                        load_or_create_poster(&job.video_path, &job.poster_path, job.poster_ms)
                    {
                        let _ = ready_tx.send(PreviewReady::Poster(job.clip_id, poster));
                        wake.request_repaint();
                    }
                }
            });

        Self {
            filter_tab: FilterTab::All,
            selected_game: None,
            search_query: String::new(),
            sort: ClipSort::Newest,
            rename_target: None,
            confirm_delete: None,
            previews: HashMap::new(),
            last_shown: HashMap::new(),
            requested: HashSet::new(),
            failed: HashSet::new(),
            job_tx,
            ready_rx,
        }
    }

    pub fn invalidate_clip(&mut self, clip_id: &str) {
        self.previews.remove(clip_id);
        self.last_shown.remove(clip_id);
        self.requested.remove(clip_id);
        self.failed.remove(clip_id);
    }

    fn poll_ready_previews(&mut self, ctx: &egui::Context) {
        let load = |name: String, frame: &FilmstripFrame| {
            let size = [frame.width as usize, frame.height as usize];
            let image = ColorImage::from_rgba_unmultiplied(size, &frame.rgba);
            ctx.load_texture(name, image, TextureOptions::LINEAR)
        };
        while let Ok(msg) = self.ready_rx.try_recv() {
            match msg {
                // A clip unloaded or deleted since it was asked for stays unloaded.
                PreviewReady::Strip(id, _) | PreviewReady::Poster(id, _)
                    if !self.requested.contains(&id) => {}
                PreviewReady::Strip(id, Some(strip)) if !strip.frames.is_empty() => {
                    let frames = strip.frames.iter().enumerate();
                    self.previews.entry(id.clone()).or_default().frames = frames
                        .map(|(i, frame)| load(format!("clip_{id}_{i}"), frame))
                        .collect();
                }
                PreviewReady::Strip(id, _) => {
                    self.failed.insert(id);
                }
                PreviewReady::Poster(id, poster) => {
                    let texture = load(format!("clip_{id}_poster"), &poster);
                    self.previews.entry(id).or_default().poster = Some(texture);
                }
            }
        }
    }

    /// Loads the preview of a clip that is on screen.
    fn note_shown(&mut self, clip: &ClipEntry, frame: u64) {
        self.last_shown.insert(clip.id.clone(), frame);
        self.ensure_strip_requested(clip);
    }

    /// Unloads the previews that have been off screen longest once more than
    /// [`MAX_LOADED_STRIPS`] are loaded; they load again when scrolled back to.
    fn unload_hidden_strips(&mut self, frame: u64) {
        let excess = self.previews.len().saturating_sub(MAX_LOADED_STRIPS);
        if excess == 0 {
            return;
        }
        let mut hidden: Vec<(u64, String)> = self
            .previews
            .keys()
            .map(|id| (self.last_shown.get(id).copied().unwrap_or(0), id.clone()))
            .filter(|(shown, _)| *shown != frame)
            .collect();
        hidden.sort_unstable();
        for (_, id) in hidden.into_iter().take(excess) {
            self.invalidate_clip(&id);
        }
    }

    fn ensure_strip_requested(&mut self, clip: &ClipEntry) {
        if !self.requested.insert(clip.id.clone()) {
            return;
        }
        let _ = self.job_tx.send(StripJob {
            clip_id: clip.id.clone(),
            video_path: clip.video_path.clone(),
            strip_path: clip.filmstrip_path.clone(),
            poster_path: clip.poster_path(),
            poster_ms: clip.duration_ms / 2,
        });
    }
}

pub fn show_dashboard(
    ui: &mut Ui,
    state: &mut DashboardState,
    library: &ClipLibrary,
    capture_status: &CaptureStatus,
) -> Option<DashboardAction> {
    state.poll_ready_previews(ui.ctx());
    let mut action = None;

    let kind_filter = match state.filter_tab {
        FilterTab::All | FilterTab::FavoritesOnly => None,
        FilterTab::ClipsOnly => Some(ClipKind::Clip),
        FilterTab::RecordingsOnly => Some(ClipKind::Recording),
    };
    let fav_only = state.filter_tab == FilterTab::FavoritesOnly;
    let clips = library.filtered(
        kind_filter,
        fav_only,
        state.selected_game.as_deref(),
        &state.search_query,
        state.sort,
    );

    show_filter_toolbar(ui, state, library, clips.len(), &mut action);
    ui.add_space(6.0);

    if clips.is_empty() {
        show_empty_library_card(ui, library.clips.is_empty(), capture_status, &mut action);
        return action;
    }

    let sections = group_clips(&clips, state.sort);
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            let grid = GridSize::for_width(ui.available_width());
            let (rows, height) = grid_rows(&sections, grid);
            ui.set_height(height);
            let origin = ui.min_rect().min;
            for row in &rows {
                if row.top < viewport.bottom() && row.top + row.height(grid) > viewport.top() {
                    show_grid_row(ui, state, row, origin, grid, &mut action);
                }
            }
        });
    state.unload_hidden_strips(ui.ctx().cumulative_frame_nr());

    action
}

/// The columns and card size of the grid at its current width.
#[derive(Clone, Copy)]
struct GridSize {
    columns: usize,
    card: Vec2,
}

impl GridSize {
    fn for_width(available: f32) -> Self {
        let available = available.max(MIN_CARD_WIDTH);
        let fitting = ((available + CARD_SPACING) / (MIN_CARD_WIDTH + CARD_SPACING)).floor();
        let columns = (fitting as usize).clamp(1, 5);
        let gaps = CARD_SPACING * (columns - 1) as f32;
        let width = ((available - gaps) / columns as f32).floor();
        Self {
            columns,
            card: Vec2::new(width, (width * 0.62).round() + CARD_FOOTER_HEIGHT),
        }
    }

    fn column_x(self, column: usize) -> f32 {
        column as f32 * (self.card.x + CARD_SPACING)
    }
}

/// The day and game written above the first card of a group.
struct Caption<'a> {
    column: usize,
    title: &'a str,
    detail: &'a str,
}

enum RowContent<'a> {
    Heading(&'a str),
    Cards {
        captions: Vec<Caption<'a>>,
        clips: Vec<&'a ClipEntry>,
    },
}

struct GridRow<'a> {
    top: f32,
    content: RowContent<'a>,
}

impl GridRow<'_> {
    fn height(&self, grid: GridSize) -> f32 {
        match &self.content {
            RowContent::Heading(_) => HEADING_HEIGHT,
            RowContent::Cards { captions, .. } if captions.is_empty() => grid.card.y,
            RowContent::Cards { .. } => CAPTION_HEIGHT + grid.card.y,
        }
    }
}

/// Places the cards of `sections` in rows, and returns those with their total height. Groups
/// follow each other within a row, so a day with one clip does not leave the rest of it empty.
fn grid_rows<'a>(sections: &'a [ClipSection<'a>], grid: GridSize) -> (Vec<GridRow<'a>>, f32) {
    let mut rows = Vec::new();
    let mut top = 0.0;
    let mut push = |content: RowContent<'a>, gap: f32| {
        let row = GridRow { top, content };
        top += row.height(grid) + gap;
        rows.push(row);
    };
    for section in sections {
        if let Some(heading) = &section.heading {
            push(RowContent::Heading(heading), 0.0);
        }
        let mut captions = Vec::new();
        let mut clips = Vec::with_capacity(grid.columns);
        for group in &section.groups {
            for (i, clip) in group.clips.iter().enumerate() {
                if i == 0 && !group.title.is_empty() {
                    captions.push(Caption {
                        column: clips.len(),
                        title: &group.title,
                        detail: &group.detail,
                    });
                }
                clips.push(*clip);
                if clips.len() == grid.columns {
                    let content = RowContent::Cards {
                        captions: std::mem::take(&mut captions),
                        clips: std::mem::take(&mut clips),
                    };
                    push(content, CARD_SPACING);
                }
            }
        }
        if !clips.is_empty() {
            push(RowContent::Cards { captions, clips }, CARD_SPACING);
        }
    }
    (rows, top)
}

fn show_grid_row(
    ui: &mut Ui,
    state: &mut DashboardState,
    row: &GridRow<'_>,
    origin: Pos2,
    grid: GridSize,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let top = origin.y + row.top;
    let (captions, clips) = match &row.content {
        RowContent::Heading(text) => {
            ui.painter().text(
                Pos2::new(origin.x + 2.0, top + HEADING_HEIGHT * 0.5),
                Align2::LEFT_CENTER,
                text,
                semibold(ui.ctx(), 19.0),
                pal.text_primary,
            );
            return;
        }
        RowContent::Cards { captions, clips } => (captions, clips),
    };

    for (i, caption) in captions.iter().enumerate() {
        let end = captions.get(i + 1).map_or(clips.len(), |next| next.column);
        let left = grid.column_x(caption.column);
        let mut job = LayoutJob {
            wrap: TextWrapping::truncate_at_width(grid.column_x(end) - CARD_SPACING - left),
            ..LayoutJob::default()
        };
        let title = TextFormat::simple(semibold(ui.ctx(), 15.0), pal.text_primary);
        job.append(caption.title, 0.0, title);
        let detail = TextFormat::simple(FontId::proportional(14.0), pal.text_secondary);
        job.append(caption.detail, 8.0, detail);
        let galley = ui.painter().layout_job(job);
        let at = Pos2::new(
            origin.x + left + 2.0,
            top + (CAPTION_HEIGHT - 4.0 - galley.size().y) * 0.5,
        );
        ui.painter().galley(at, galley, pal.text_primary);
    }

    let cards_top = if captions.is_empty() { top } else { top + CAPTION_HEIGHT };
    for (column, clip) in clips.iter().enumerate() {
        let min = Pos2::new(origin.x + grid.column_x(column), cards_top);
        show_clip_card(ui, state, clip, Rect::from_min_size(min, grid.card), action);
    }
}

fn show_filter_toolbar(
    ui: &mut Ui,
    state: &mut DashboardState,
    library: &ClipLibrary,
    shown: usize,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());

    ui.horizontal_wrapped(|ui| {
        for (tab, label) in [
            (FilterTab::All, "All Media"),
            (FilterTab::ClipsOnly, "Replay Clips"),
            (FilterTab::RecordingsOnly, "Full Recordings"),
            (FilterTab::FavoritesOnly, "Favorites"),
        ] {
            let active = state.filter_tab == tab;
            let btn = Button::new(
                RichText::new(label)
                    .size(12.5)
                    .strong()
                    .color(if active {
                        Color32::WHITE
                    } else {
                        pal.text_secondary
                    }),
            )
            .fill(if active {
                pal.accent_violet
            } else {
                pal.bg_card
            })
            .stroke(Stroke::new(
                1.0,
                if active {
                    pal.accent_violet
                } else {
                    pal.border_subtle
                },
            ))
            .corner_radius(CornerRadius::same(7));
            if ui.add(btn).clicked() {
                state.filter_tab = tab;
            }
        }

        ui.add_space(8.0);
        let games = library.games();
        let selected_label = state.selected_game.as_deref().unwrap_or("All Games");
        egui::ComboBox::from_id_salt("dash_game_filter")
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(state.selected_game.is_none(), "All Games")
                    .clicked()
                {
                    state.selected_game = None;
                }
                for g in games {
                    let is_sel = state.selected_game.as_deref() == Some(g.as_str());
                    if ui.selectable_label(is_sel, &g).clicked() {
                        state.selected_game = Some(g);
                    }
                }
            });

        egui::ComboBox::from_id_salt("dash_sort")
            .selected_text(match state.sort {
                ClipSort::Newest => "Newest first",
                ClipSort::Oldest => "Oldest first",
                ClipSort::Longest => "Longest",
                ClipSort::GameAsc => "By Game",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.sort, ClipSort::Newest, "Newest first");
                ui.selectable_value(&mut state.sort, ClipSort::Oldest, "Oldest first");
                ui.selectable_value(&mut state.sort, ClipSort::Longest, "Longest");
                ui.selectable_value(&mut state.sort, ClipSort::GameAsc, "By Game");
            });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("Refresh").color(pal.text_secondary))
                        .fill(pal.bg_card)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(7)),
                )
                .clicked()
            {
                *action = Some(DashboardAction::RefreshLibrary);
            }
            let room = ui.available_width();
            ui.add(
                egui::TextEdit::singleline(&mut state.search_query)
                    .desired_width(room.min(210.0))
                    .hint_text("Search clips or games..."),
            );
            // The narrowest window has no room for the count beside the filters.
            if room > 300.0 {
                let count = if shown == 1 { "1 item".to_owned() } else { format!("{shown} items") };
                ui.label(RichText::new(count).size(12.5).color(pal.text_muted));
            }
        });
    });
}

/// One clip: its picture (scrubbed by moving the mouse across it), and below it the title, game
/// and file size beside the Edit button.
fn show_clip_card(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    card: Rect,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let id = Id::unique(("clip_card", &clip.id));
    let picture = card.with_max_y(card.bottom() - CARD_FOOTER_HEIGHT);
    let footer = card.with_min_y(picture.bottom());
    state.note_shown(clip, ui.ctx().cumulative_frame_nr());

    ui.painter().rect_filled(card, CARD_ROUNDING, pal.bg_card);
    let resp = ui
        .interact(picture, id.with("picture"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.context_menu(|ui| clip_menu(ui, state, clip, action));
    let hover_t = resp
        .hover_pos()
        .map(|pos| ((pos.x - picture.left()) / picture.width()).clamp(0.0, 1.0));
    let waiting = if state.failed.contains(&clip.id) { "No preview" } else { "Loading preview..." };
    draw_picture(ui, picture, hover_t, state.previews.get(&clip.id), clip, waiting);
    let hovered = ui.rect_contains_pointer(card);
    if resp.clicked() {
        *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
    }
    show_picture_buttons(ui, state, clip, picture, hovered, action);
    show_footer(ui, state, clip, footer, action);

    let border = if hovered { pal.accent_violet } else { pal.border_subtle };
    ui.painter().rect_stroke(card, CARD_ROUNDING, Stroke::new(1.0, border), StrokeKind::Inside);
}

/// The part of a `source`-sized picture that fills `target` without stretching it.
fn cover_uv(source: Vec2, target: Vec2) -> Rect {
    let scale = (target.x / source.x.max(1.0)).max(target.y / source.y.max(1.0));
    let shown = target / (source * scale).max(Vec2::splat(1.0));
    Rect::from_center_size(Pos2::new(0.5, 0.5), shown.min(Vec2::splat(1.0)))
}

const ON_PICTURE: Color32 = Color32::from_rgba_premultiplied(9, 10, 13, 205);

fn draw_picture(
    ui: &Ui,
    rect: Rect,
    hover_t: Option<f32>,
    preview: Option<&ClipPreview>,
    clip: &ClipEntry,
    waiting: &str,
) {
    let pal = palette(ui.ctx());
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let rounding = CornerRadius {
        nw: CARD_ROUNDING,
        ne: CARD_ROUNDING,
        sw: 0,
        se: 0,
    };
    painter.rect_filled(rect, rounding, pal.media_backdrop);

    let frames = preview.map(|p| p.frames.as_slice()).unwrap_or_default();
    let still = preview.and_then(|p| p.poster.as_ref()).or(frames.get(frames.len() / 2));
    let shown = match hover_t {
        Some(t) if !frames.is_empty() => {
            frames.get((t * (frames.len() - 1) as f32).round() as usize)
        }
        _ => still,
    };
    if let Some(texture) = shown {
        let picture = egui::epaint::RectShape::filled(rect, rounding, Color32::WHITE)
            .with_texture(texture.id(), cover_uv(texture.size_vec2(), rect.size()));
        painter.add(picture);
    } else {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            waiting,
            FontId::proportional(12.5),
            Color32::from_rgb(165, 177, 200),
        );
    }

    let secs = clip.duration_ms as f32 / 1000.0;
    let length = match hover_t {
        Some(t) => format!("{} / {}", format_duration(secs * t), format_duration(secs)),
        None => format_duration(secs),
    };
    picture_badge(ui, &painter, rect.right_bottom() - Vec2::splat(10.0), Align2::RIGHT_BOTTOM, &length);
    if clip.kind == ClipKind::Recording {
        picture_badge(ui, &painter, rect.left_top() + Vec2::splat(10.0), Align2::LEFT_TOP, "Recording");
    }
    if let Some(t) = hover_t {
        let line = rect.with_min_y(rect.bottom() - 3.0);
        painter.rect_filled(line, 0.0, Color32::from_white_alpha(60));
        painter.rect_filled(
            line.with_max_x(line.left() + line.width() * t),
            0.0,
            pal.accent_violet,
        );
    }
}

fn picture_badge(ui: &Ui, painter: &egui::Painter, at: Pos2, anchor: Align2, text: &str) {
    let galley =
        painter.layout_no_wrap(text.to_owned(), semibold(ui.ctx(), 12.5), Color32::WHITE);
    let rect = anchor.anchor_size(at, galley.size() + Vec2::new(14.0, 8.0));
    painter.rect_filled(rect, 6.0, ON_PICTURE);
    painter.galley(rect.center() - galley.size() * 0.5, galley, Color32::WHITE);
}

/// The favorite star and the menu button over the picture's top right corner. A clip that is not
/// a favorite shows them only under the mouse.
fn show_picture_buttons(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    picture: Rect,
    hovered: bool,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let id = Id::unique(("clip_card", &clip.id));
    let size = Vec2::splat(28.0);
    let slot = |n: f32| {
        let right_top = picture.right_top() + Vec2::new(-10.0 - n * 34.0, 10.0);
        Rect::from_min_size(right_top - Vec2::new(size.x, 0.0), size)
    };

    let menu_open = egui::Popup::is_id_open(ui.ctx(), id.with("menu_popup"));
    if hovered || menu_open {
        let resp = picture_button(ui, slot(0.0), id.with("menu"), "Clip options");
        for dx in [-5.0, 0.0, 5.0] {
            let dot = resp.rect.center() + Vec2::new(dx, 0.0);
            ui.painter().circle_filled(dot, 1.7, Color32::WHITE);
        }
        egui::Popup::menu(&resp)
            .id(id.with("menu_popup"))
            .show(|ui| clip_menu(ui, state, clip, action));
    }
    if hovered || menu_open || clip.favorite {
        let resp = picture_button(ui, slot(1.0), id.with("favorite"), "Favorite");
        draw_star(ui, resp.rect.center(), clip.favorite, pal.accent_amber);
        if resp.clicked() {
            *action = Some(DashboardAction::ToggleFavorite(clip.id.clone()));
        }
    }
}

fn picture_button(ui: &Ui, rect: Rect, id: Id, name: &'static str) -> Response {
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let fill = if resp.hovered() { Color32::from_rgb(62, 66, 80) } else { ON_PICTURE };
    ui.painter().rect_filled(rect, 6.0, fill);
    resp
}

fn draw_star(ui: &Ui, center: Pos2, filled: bool, color: Color32) {
    let point = |i: usize, radius: f32| {
        let angle = std::f32::consts::PI * (i as f32 / 5.0 - 0.5);
        center + Vec2::angled(angle) * radius
    };
    let outline: Vec<Pos2> =
        (0..10).map(|i| point(i, if i % 2 == 0 { 7.5 } else { 3.4 })).collect();
    if filled {
        // Five kites from the center: the outline is not convex, so it cannot be filled at once.
        for tip in (0..10).step_by(2) {
            let kite = vec![center, outline[(tip + 9) % 10], outline[tip], outline[tip + 1]];
            ui.painter().add(Shape::convex_polygon(kite, color, Stroke::NONE));
        }
    }
    let line = if filled { color } else { Color32::WHITE };
    ui.painter().add(Shape::closed_line(outline, Stroke::new(1.3, line)));
}

fn clip_menu(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    action: &mut Option<DashboardAction>,
) {
    ui.set_min_width(170.0);
    if ui.button("Edit in FilmCraft").clicked() {
        *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
        ui.close();
    }
    let favorite = if clip.favorite { "Remove from favorites" } else { "Add to favorites" };
    if ui.button(favorite).clicked() {
        *action = Some(DashboardAction::ToggleFavorite(clip.id.clone()));
        ui.close();
    }
    if ui.button("Rename").clicked() {
        state.confirm_delete = None;
        state.rename_target = Some((clip.id.clone(), clip.title.clone()));
        ui.close();
    }
    if ui.button("Open folder").clicked() {
        *action = Some(DashboardAction::OpenFolder(clip.folder.clone()));
        ui.close();
    }
    ui.separator();
    if ui.button("Delete").clicked() {
        state.rename_target = None;
        state.confirm_delete = Some(clip.id.clone());
        ui.close();
    }
}

fn show_footer(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    footer: Rect,
    action: &mut Option<DashboardAction>,
) {
    let inner = footer.shrink2(Vec2::new(12.0, 0.0));
    if state.rename_target.as_ref().is_some_and(|(id, _)| *id == clip.id) {
        footer_row(ui, inner, |ui| show_rename(ui, state, clip, action));
    } else if state.confirm_delete.as_deref() == Some(clip.id.as_str()) {
        footer_row(ui, inner, |ui| show_delete_question(ui, state, clip, action));
    } else {
        show_details(ui, clip, footer, action);
    }
}

fn footer_row(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    let mut row = ui.new_child(UiBuilder::new().max_rect(rect).layout(layout));
    row.set_clip_rect(rect.intersect(ui.clip_rect()));
    add(&mut row);
}

fn small_action(label: &str, color: Color32, fill: Color32) -> Button<'static> {
    Button::new(RichText::new(label).size(12.5).color(color)).fill(fill).corner_radius(6)
}

fn show_rename(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let cancel = ui.add(small_action("Cancel", pal.text_secondary, pal.bg_elevated)).clicked()
        || ui.input(|i| i.key_pressed(egui::Key::Escape));
    let save = ui.add(small_action("Save", Color32::WHITE, pal.accent_violet)).clicked();
    let Some((_, title)) = state.rename_target.as_mut() else {
        return;
    };
    let edit_id = Id::unique(("clip_rename", &clip.id));
    let first = ui.ctx().memory(|m| m.focused() != Some(edit_id)) && !ui.ctx().data(|d| d.get_temp(edit_id).unwrap_or(false));
    let edit = egui::TextEdit::singleline(title).id(edit_id).desired_width(ui.available_width());
    let edit = ui.add(edit);
    if first {
        ui.ctx().data_mut(|d| d.insert_temp(edit_id, true));
        edit.request_focus();
    }
    let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if cancel {
        state.rename_target = None;
    } else if save || entered {
        let title = std::mem::take(title);
        state.rename_target = None;
        *action = Some(DashboardAction::RenameClip(clip.id.clone(), title));
    } else {
        return;
    }
    ui.ctx().data_mut(|d| d.remove::<bool>(edit_id));
}

fn show_delete_question(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    if ui.add(small_action("Keep", pal.text_primary, pal.bg_elevated)).clicked() {
        state.confirm_delete = None;
    }
    if ui.add(small_action("Delete", Color32::WHITE, pal.accent_crimson)).clicked() {
        state.confirm_delete = None;
        *action = Some(DashboardAction::DeleteClip(clip.id.clone()));
    }
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.label(RichText::new("Delete this clip?").size(13.0).color(pal.text_primary));
    });
}

fn show_details(
    ui: &mut Ui,
    clip: &ClipEntry,
    footer: Rect,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let edit = footer.with_min_x(footer.right() - CARD_ACTION_WIDTH);
    let text = footer.with_max_x(edit.left()).shrink2(Vec2::new(12.0, 0.0));

    let painter = ui.painter();
    let line = |text: &str, font: FontId, color: Color32, width: f32| {
        let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
        job.wrap = TextWrapping::truncate_at_width(width);
        painter.layout_job(job)
    };
    let title = line(&clip.title, semibold(ui.ctx(), 14.0), pal.text_primary, text.width());
    let title_at = Pos2::new(text.left(), footer.center().y - 1.0 - title.size().y);
    painter.galley(title_at, title, pal.text_primary);

    let icon = Rect::from_min_size(Pos2::new(text.left(), footer.center().y + 4.0), Vec2::splat(17.0));
    draw_game_icon(ui, icon, &clip.game_name, pal);
    let details = format!("{} · {}", clip.game_name, clip.formatted_size());
    let details = line(&details, FontId::proportional(12.5), pal.text_secondary, text.width() - 23.0);
    let details_at = Pos2::new(icon.right() + 6.0, icon.center().y - details.size().y * 0.5);
    painter.galley(details_at, details, pal.text_secondary);

    let resp = ui
        .interact(edit, Id::unique(("clip_card", &clip.id, "edit")), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Edit in FilmCraft");
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Edit"));
    let (fill, color) = if resp.hovered() {
        (pal.accent_violet, Color32::WHITE)
    } else {
        (pal.bg_card_alt, pal.text_primary)
    };
    let rounding = CornerRadius {
        se: CARD_ROUNDING,
        ..CornerRadius::ZERO
    };
    ui.painter().rect_filled(edit, rounding, fill);
    let label = ui.painter().layout_no_wrap("Edit".to_owned(), semibold(ui.ctx(), 14.0), color);
    let left = edit.center().x - (label.size().x + 22.0) * 0.5;
    let label_at = Pos2::new(left, edit.center().y - label.size().y * 0.5);
    let pencil = Pos2::new(left + label.size().x + 15.0, edit.center().y);
    ui.painter().galley(label_at, label, color);
    draw_pencil(ui, pencil, color);
    if resp.clicked() {
        *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
    }
}

fn draw_pencil(ui: &Ui, center: Pos2, color: Color32) {
    let at = |x: f32, y: f32| center + Vec2::new(x, y);
    let outline = vec![at(-6.0, 6.0), at(-5.0, 2.0), at(3.0, -6.0), at(6.0, -3.0), at(-2.0, 5.0)];
    ui.painter().add(Shape::closed_line(outline, Stroke::new(1.4, color)));
    ui.painter().line_segment([at(1.0, -4.0), at(4.0, -1.0)], Stroke::new(1.4, color));
}

/// A colored tile with the game's initial, in a color of its own for each game.
fn draw_game_icon(ui: &Ui, rect: Rect, game: &str, pal: ThemePalette) {
    let colors = [
        pal.accent_violet,
        pal.accent_crimson,
        pal.accent_green,
        pal.accent_discord,
        pal.accent_amber,
        pal.accent_cyan,
    ];
    let sum: usize = game.bytes().map(|b| usize::from(b.to_ascii_lowercase())).sum();
    ui.painter().rect_filled(rect, 4.0, colors[sum % colors.len()]);
    let initial = game.chars().find(|c| c.is_alphanumeric()).unwrap_or('?');
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial.to_uppercase(),
        semibold(ui.ctx(), 11.0),
        Color32::WHITE,
    );
}

fn show_empty_library_card(
    ui: &mut Ui,
    completely_empty: bool,
    status: &CaptureStatus,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    ui.add_space(24.0);
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            let title = if completely_empty {
                "Your Replayo library is ready for your first highlight"
            } else {
                "No clips match your current filters"
            };
            ui.label(
                RichText::new(title)
                    .size(17.0)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Press Save Clip (default F8) to save the last {}s with isolated audio tracks for your open apps, or Record (default F9) for a full session.",
                    status.target_buffer_secs
                ))
                .color(pal.text_secondary),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        Button::new(
                            RichText::new("Save Instant Clip Now")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(pal.accent_violet)
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked()
                {
                    *action = Some(DashboardAction::SaveClipNow);
                }
                if ui
                    .add(
                        Button::new(
                            RichText::new("Open Capture Studio").color(pal.text_primary),
                        )
                        .fill(pal.bg_elevated)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked()
                {
                    *action = Some(DashboardAction::OpenCaptureStudio);
                }
            });
            ui.add_space(12.0);
        });
    });
}
