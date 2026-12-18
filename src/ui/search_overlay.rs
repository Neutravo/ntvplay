use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use async_channel::{Receiver, Sender};
use gpui::{
    App, BoxShadow, Context, Corners, Entity, KeyDownEvent, ListAlignment, ListState, MouseButton,
    Point, RenderImage, ScrollStrategy, Size, UniformListScrollHandle, Window, canvas, div, list,
    prelude::*, px, rgb, rgba, uniform_list,
};
use image::Frame;

use crate::backend::library::is_safe_cover_id;
use crate::backend::models::{PlaybackStatus, Track};
use crate::backend::palette::decode_bounded_image;
use crate::fonts::UI_FONT_FAMILY;
use crate::ui::bottom_strip::format_duration;
use crate::ui::grouping::{
    ArtistGroup, BrowseTab, DiscographyLayout, DiscographyRow, FlatAlbumEntry, LibrarySearchIndex,
    build_discography_layout, flatten_albums_for_tab, group_tracks_by_artist_and_album,
};
use crate::ui::stage::ImmersiveStageView;

const GRID_COLUMNS: usize = 3;
const MAX_CACHED_THUMBS: usize = 128;
const THUMB_MAX_DIM: u32 = 220;

/// Bounded, non-blocking cover thumbnail cache for search results.
/// Decodes and resizes album covers on a single dedicated background thread and evicts
/// displaced `RenderImage`s via `window.drop_image(...)` to keep GPU atlas VRAM O(1).
pub struct CoverThumbCache {
    entries: HashMap<String, Option<Arc<RenderImage>>>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
    pending_drops: Vec<Arc<RenderImage>>,
    decode_tx: Sender<String>,
}

pub type DecodedThumb = (String, Option<Arc<RenderImage>>);

impl CoverThumbCache {
    pub fn spawn(covers_dir: PathBuf) -> (Self, Receiver<DecodedThumb>) {
        let (decode_tx, decode_rx) = async_channel::bounded::<String>(64);
        let (done_tx, done_rx) = async_channel::bounded::<DecodedThumb>(64);

        let _ = thread::Builder::new()
            .name("search-cover-thumbs".to_string())
            .spawn(move || {
                while let Ok(cover_id) = decode_rx.recv_blocking() {
                    let img = load_cover_thumbnail(&covers_dir, &cover_id);
                    if done_tx.send_blocking((cover_id, img)).is_err() {
                        break;
                    }
                }
            });

        (
            Self {
                entries: HashMap::with_capacity(MAX_CACHED_THUMBS),
                order: VecDeque::with_capacity(MAX_CACHED_THUMBS),
                in_flight: HashSet::new(),
                pending_drops: Vec::new(),
                decode_tx,
            },
            done_rx,
        )
    }

    /// Returns a cached thumbnail immediately, or queues a non-blocking decode if unseen.
    pub fn get_or_request(&mut self, cover_id: &str) -> Option<Arc<RenderImage>> {
        if let Some(cached) = self.entries.get(cover_id) {
            return cached.clone();
        }
        if !self.in_flight.contains(cover_id) {
            if self.decode_tx.try_send(cover_id.to_string()).is_ok() {
                self.in_flight.insert(cover_id.to_string());
            }
        }
        None
    }

    pub fn insert_decoded(&mut self, cover_id: String, image: Option<Arc<RenderImage>>) {
        self.in_flight.remove(&cover_id);
        if let std::collections::hash_map::Entry::Occupied(mut occupied) =
            self.entries.entry(cover_id.clone())
        {
            if let Some(old) = occupied.insert(image) {
                self.pending_drops.push(old);
            }
            return;
        }
        while self.order.len() >= MAX_CACHED_THUMBS {
            if let Some(evicted_key) = self.order.pop_front() {
                if let Some(Some(old_img)) = self.entries.remove(&evicted_key) {
                    self.pending_drops.push(old_img);
                }
            } else {
                break;
            }
        }
        self.order.push_back(cover_id.clone());
        self.entries.insert(cover_id, image);
    }

    pub fn gc_atlas(&mut self, window: &mut Window) {
        for img in self.pending_drops.drain(..) {
            let _ = window.drop_image(img);
        }
    }
}

fn load_cover_thumbnail(covers_dir: &std::path::Path, cover_id: &str) -> Option<Arc<RenderImage>> {
    if !is_safe_cover_id(cover_id) {
        return None;
    }
    let path = covers_dir.join(cover_id);
    if !path.is_file() {
        return None;
    }
    let decoded = decode_bounded_image(&path, THUMB_MAX_DIM * 2)?;
    let resized = if decoded.width() > THUMB_MAX_DIM || decoded.height() > THUMB_MAX_DIM {
        decoded.resize_to_fill(
            THUMB_MAX_DIM,
            THUMB_MAX_DIM,
            image::imageops::FilterType::Triangle,
        )
    } else {
        decoded
    };
    let mut bgra = resized.to_rgba8();
    for px in bgra.pixels_mut() {
        px.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![Frame::new(bgra)])))
}

/// Complete state for the virtualized instant Search Overlay (`SearchOverlayView`).
pub struct SearchOverlayState {
    pub is_open: bool,
    pub opened_at: Option<Instant>,
    pub query: String,
    pub active_tab: BrowseTab,
    pub selected_index: usize,

    pub index: LibrarySearchIndex,
    pub groups: Arc<Vec<ArtistGroup>>,
    pub flat_albums: Arc<Vec<FlatAlbumEntry>>,
    pub discography: Arc<DiscographyLayout>,

    pub discography_list: ListState,
    pub artists_scroll: UniformListScrollHandle,
    pub albums_scroll: UniformListScrollHandle,
    pub thumbs: CoverThumbCache,
}

impl SearchOverlayState {
    pub fn new(tracks: Vec<Track>, covers_dir: PathBuf) -> (Self, Receiver<DecodedThumb>) {
        let (thumbs, thumb_rx) = CoverThumbCache::spawn(covers_dir);
        let mut state = Self {
            is_open: false,
            opened_at: None,
            query: String::new(),
            active_tab: BrowseTab::Discography,
            selected_index: 0,
            index: LibrarySearchIndex::from_tracks(tracks),
            groups: Arc::new(Vec::new()),
            flat_albums: Arc::new(Vec::new()),
            discography: Arc::new(DiscographyLayout::default()),
            discography_list: ListState::new(0, ListAlignment::Top, px(240.0)),
            artists_scroll: UniformListScrollHandle::new(),
            albums_scroll: UniformListScrollHandle::new(),
            thumbs,
        };
        state.recompute_results();
        (state, thumb_rx)
    }

    pub fn update_library(&mut self, tracks: Vec<Track>) {
        self.index = LibrarySearchIndex::from_tracks(tracks);
        self.recompute_results();
    }

    pub fn apply_library_index(&mut self, index: LibrarySearchIndex) {
        self.index = index;
        self.recompute_results();
    }

    pub fn open_with_initial(&mut self, initial_query: Option<&str>) {
        if !self.is_open {
            self.is_open = true;
            self.opened_at = Some(Instant::now());
        }
        if let Some(q) = initial_query {
            self.query = q.to_string();
            self.recompute_results();
        }
    }

    pub fn close_and_clear(&mut self) {
        self.is_open = false;
        self.opened_at = None;
        if !self.query.is_empty() {
            self.query.clear();
            self.recompute_results();
        }
    }

    pub fn set_query(&mut self, next: String) {
        if self.query == next {
            return;
        }
        self.query = next;
        self.recompute_results();
    }

    pub fn set_tab(&mut self, tab: BrowseTab) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.selected_index = 0;
        self.scroll_selected_into_view();
    }

    pub fn navigable_count(&self) -> usize {
        match self.active_tab {
            BrowseTab::Discography => self.discography.nav_tracks.len(),
            BrowseTab::Artists => self.groups.len(),
            BrowseTab::Albums => self.flat_albums.len(),
        }
    }

    pub fn recompute_results(&mut self) {
        let filtered = self.index.filter(&self.query);
        let groups = group_tracks_by_artist_and_album(&filtered, &self.query);
        let flat_albums = flatten_albums_for_tab(&groups, &self.query);
        let discography = build_discography_layout(&groups);
        let row_count = discography.rows.len();

        self.groups = Arc::new(groups);
        self.flat_albums = Arc::new(flat_albums);
        self.discography = Arc::new(discography);
        self.discography_list.reset(row_count);
        self.selected_index = 0;
        self.artists_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.albums_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub fn move_selection(&mut self, delta: isize) {
        let count = self.navigable_count();
        if count == 0 {
            self.selected_index = 0;
            return;
        }
        let next = (self.selected_index as isize + delta).clamp(0, (count - 1) as isize) as usize;
        if next != self.selected_index {
            self.selected_index = next;
            self.scroll_selected_into_view();
        }
    }

    pub fn scroll_selected_into_view(&self) {
        let count = self.navigable_count();
        if count == 0 {
            return;
        }
        let idx = self.selected_index.min(count - 1);
        match self.active_tab {
            BrowseTab::Discography => {
                if let Some(&row_ix) = self.discography.nav_to_row_ix.get(idx) {
                    self.discography_list.scroll_to_reveal_item(row_ix);
                }
            }
            BrowseTab::Artists => {
                let grid_row = idx / GRID_COLUMNS;
                self.artists_scroll
                    .scroll_to_item(grid_row, ScrollStrategy::Nearest);
            }
            BrowseTab::Albums => {
                let grid_row = idx / GRID_COLUMNS;
                self.albums_scroll
                    .scroll_to_item(grid_row, ScrollStrategy::Nearest);
            }
        }
    }

    /// Evaluates the 240 ms cubic-out top-down entry animation envelope (0.0 -> 1.0).
    pub fn entry_progress(&self) -> f32 {
        let Some(opened_at) = self.opened_at else {
            return 1.0;
        };
        let raw = (opened_at.elapsed().as_secs_f32() / 0.24).clamp(0.0, 1.0);
        1.0 - (1.0 - raw).powi(3)
    }

    /// Returns whether the search bar's blinking caret should currently be visible.
    pub fn caret_visible(&self) -> bool {
        let elapsed_ms = self
            .opened_at
            .map(|t| t.elapsed().as_millis())
            .unwrap_or(0);
        (elapsed_ms / 520).is_multiple_of(2)
    }
}

/// Deletes the last word from a search query string (used by `Ctrl + Backspace`).
pub fn pop_last_word(s: &mut String) {
    while s.ends_with(char::is_whitespace) {
        s.pop();
    }
    while let Some(c) = s.chars().last() {
        if c.is_whitespace() {
            break;
        }
        s.pop();
    }
}

/// Handles all keyboard navigation and live text editing while `SearchOverlay` is open.
pub fn handle_search_key_down(
    stage: &mut ImmersiveStageView,
    event: &KeyDownEvent,
    cx: &mut Context<ImmersiveStageView>,
) {
    let ks = &event.keystroke;
    let ctrl_or_meta = ks.modifiers.control || ks.modifiers.platform;
    let key = ks.key.as_str();

    // Ctrl + Left / Right switches tabs (DISCOGRAPHY <-> ARTISTS <-> ALBUMS)
    if ctrl_or_meta && key == "right" {
        let next = stage.search.active_tab.next();
        stage.search.set_tab(next);
        cx.notify();
        return;
    }
    if ctrl_or_meta && key == "left" {
        let prev = stage.search.active_tab.prev();
        stage.search.set_tab(prev);
        cx.notify();
        return;
    }

    // Ctrl + V pastes clipboard text into search query
    if ctrl_or_meta && key.eq_ignore_ascii_case("v") {
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                let sanitized: String = text
                    .chars()
                    .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
                    .collect();
                if !sanitized.is_empty() {
                    let mut next = stage.search.query.clone();
                    next.push_str(&sanitized);
                    stage.search.set_query(next);
                    cx.notify();
                }
            }
        }
        return;
    }

    // Ctrl + U clears the entire search query
    if ctrl_or_meta && key.eq_ignore_ascii_case("u") {
        stage.search.set_query(String::new());
        cx.notify();
        return;
    }

    // List/Grid navigation
    match key {
        "down" => {
            stage.search.move_selection(1);
            cx.notify();
            return;
        }
        "up" => {
            stage.search.move_selection(-1);
            cx.notify();
            return;
        }
        "pagedown" => {
            let step = if stage.search.active_tab == BrowseTab::Discography { 10 } else { 9 };
            stage.search.move_selection(step);
            cx.notify();
            return;
        }
        "pageup" => {
            let step = if stage.search.active_tab == BrowseTab::Discography { -10 } else { -9 };
            stage.search.move_selection(step);
            cx.notify();
            return;
        }
        "enter" if !ctrl_or_meta && !ks.modifiers.alt => {
            stage.activate_selected_search_item(cx);
            return;
        }
        "backspace" => {
            let mut next = stage.search.query.clone();
            if ctrl_or_meta {
                pop_last_word(&mut next);
            } else {
                next.pop();
            }
            stage.search.set_query(next);
            cx.notify();
            return;
        }
        "escape" => {
            stage.search.close_and_clear();
            cx.notify();
            return;
        }
        _ => {}
    }

    // Printable character entry (letters, digits, spaces, accents, Option/AltGr symbols like @, #, €)
    let allow_char = !ks.modifiers.platform && (!ks.modifiers.control || ks.modifiers.alt);
    if allow_char {
        let typed = if let Some(ref kc) = ks.key_char {
            if !kc.is_empty() && !kc.chars().all(|c| c.is_control()) {
                Some(kc.as_str())
            } else {
                None
            }
        } else if key == "space" && !ks.modifiers.control && !ks.modifiers.alt {
            Some(" ")
        } else {
            None
        };

        if let Some(ch) = typed {
            let mut next = stage.search.query.clone();
            next.push_str(ch);
            stage.search.set_query(next);
            cx.notify();
        }
    }
}

/// Helper that paints an `Arc<RenderImage>` with object-fit: cover and rounded corners.
fn render_cover_canvas(cover: Option<Arc<RenderImage>>, radius: f32, placeholder_glyph: &'static str, glyph_px: f32) -> impl IntoElement {
    if let Some(img) = cover {
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let sz = img.size(0);
                let iw = (sz.width.0 as f32).max(1.0);
                let ih = (sz.height.0 as f32).max(1.0);
                let bw = f32::from(bounds.size.width).max(1.0);
                let bh = f32::from(bounds.size.height).max(1.0);
                let scale = (bw / iw).max(bh / ih);
                let dw = iw * scale;
                let dh = ih * scale;
                let dx = f32::from(bounds.origin.x) + (bw - dw) * 0.5;
                let dy = f32::from(bounds.origin.y) + (bh - dh) * 0.5;
                let draw_bounds = gpui::Bounds {
                    origin: Point {
                        x: px(dx),
                        y: px(dy),
                    },
                    size: Size {
                        width: px(dw),
                        height: px(dh),
                    },
                };
                let _ = window.paint_image(
                    bounds,
                    draw_bounds,
                    Corners::all(px(radius)),
                    0.0,
                    img.clone(),
                    0,
                    false,
                );
            },
        )
        .size_full()
        .into_any_element()
    } else {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(glyph_px))
            .text_color(rgba(0x737373cc))
            .child(placeholder_glyph)
            .into_any_element()
    }
}

/// Renders the centered, animated, virtualized Search Overlay (`DISCOGRAPHY` / `ARTISTS` / `ALBUMS`).
pub fn render_search_overlay(
    stage: &ImmersiveStageView,
    viewport_h: f32,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let ease = stage.search.entry_progress();
    let backdrop_alpha = (ease * 188.0).round() as u8;
    let card_alpha = (ease * 242.0).round() as u8;
    let slide_top = 36.0 - (1.0 - ease) * 52.0;
    let max_card_h = (viewport_h - 72.0).max(360.0);

    let active_tab = stage.search.active_tab;
    let query = stage.search.query.clone();
    let caret_on = stage.search.caret_visible();
    let total_results_label = match active_tab {
        BrowseTab::Discography => {
            let tracks = stage.search.discography.nav_tracks.len();
            let artists = stage.search.groups.len();
            format!("{artists} artists · {tracks} tracks")
        }
        BrowseTab::Artists => {
            let n = stage.search.groups.len();
            format!("{n} artists")
        }
        BrowseTab::Albums => {
            let n = stage.search.flat_albums.len();
            format!("{n} albums")
        }
    };

    let has_results = !stage.search.groups.is_empty();
    let view: Entity<ImmersiveStageView> = cx.entity().clone();

    div()
        .id("search-overlay-backdrop")
        .font_family(UI_FONT_FAMILY)
        .absolute()
        .inset_0()
        .flex()
        .items_start()
        .justify_center()
        .pt(px(slide_top))
        .pb(px(32.0))
        .px(px(28.0))
        .bg(rgba(u32::from(backdrop_alpha)))
        // Block wheel events from passing through to stage smoke speed
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        // Clicking outside the modal closes and clears search
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.search.close_and_clear();
                cx.notify();
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .id("search-overlay-card")
                .w_full()
                .max_w(px(1160.0))
                .h(px(max_card_h))
                .flex()
                .flex_col()
                .rounded(px(18.0))
                .bg(rgba(0x0a0a0c00 | u32::from(card_alpha)))
                .border_1()
                .border_color(rgba(0xffffff22))
                .shadow(vec![
                    BoxShadow::new(px(0.0), px(28.0), rgba(0x000000c8))
                        .blur_radius(px(64.0))
                        .spread_radius(px(-6.0)),
                ])
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                // 1. Embedded Instant Search Bar (Alegreya Sans, large clear typography)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(16.0))
                        .px(px(28.0))
                        .py(px(18.0))
                        .border_b_1()
                        .border_color(rgba(0xffffff1e))
                        .flex_shrink_0()
                        .child(
                            div()
                                .text_size(px(28.0))
                                .text_color(rgba(0xa3a3a3ff))
                                .child("⌕"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(34.0))
                                .line_height(px(42.0))
                                .child(if query.is_empty() {
                                    div()
                                        .flex()
                                        .items_center()
                                        .child(if caret_on {
                                            div()
                                                .w(px(2.5))
                                                .h(px(32.0))
                                                .mr(px(4.0))
                                                .bg(rgb(0xffffff))
                                                .rounded(px(1.0))
                                        } else {
                                            div().w(px(2.5)).h(px(32.0)).mr(px(4.0))
                                        })
                                        .child(
                                            div()
                                                .text_color(rgba(0x737373ff))
                                                .child("Search artists, albums or tracks..."),
                                        )
                                } else {
                                    div()
                                        .flex()
                                        .items_center()
                                        .text_color(rgb(0xffffff))
                                        .child(query.clone())
                                        .child(if caret_on {
                                            div()
                                                .w(px(2.5))
                                                .h(px(32.0))
                                                .ml(px(3.0))
                                                .bg(rgb(0xffffff))
                                                .rounded(px(1.0))
                                        } else {
                                            div().w(px(2.5)).h(px(32.0)).ml(px(3.0))
                                        })
                                }),
                        )
                        .when(!query.is_empty(), |bar| {
                            bar.child(
                                div()
                                    .id("search-clear-btn")
                                    .w(px(38.0))
                                    .h(px(38.0))
                                    .rounded(px(999.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(22.0))
                                    .text_color(rgba(0xa3a3a3ff))
                                    .hover(|s| s.bg(rgba(0xffffff1a)).text_color(rgb(0xffffff)))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.search.set_query(String::new());
                                            cx.notify();
                                        }),
                                    )
                                    .child("✕"),
                            )
                        }),
                )
                // 2. Centered View Tabs: DISCOGRAPHY / ARTISTS / ALBUMS + Count Badge
                .child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(28.0))
                        .py(px(14.0))
                        .border_b_1()
                        .border_color(rgba(0xffffff18))
                        .flex_shrink_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .p(px(5.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xffffff0f))
                                .border_1()
                                .border_color(rgba(0xffffff1a))
                                .children(BrowseTab::ALL.into_iter().map(|tab| {
                                    let is_active = tab == active_tab;
                                    let mut btn = div()
                                        .id(("search-tab", tab as usize))
                                        .px(px(24.0))
                                        .py(px(7.0))
                                        .rounded(px(999.0))
                                        .text_size(px(26.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.search.set_tab(tab);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tab.label());
                                    if is_active {
                                        btn = btn.bg(rgb(0xffffff)).text_color(rgb(0x09090b));
                                    } else {
                                        btn = btn
                                            .text_color(rgb(0xd4d4d8))
                                            .hover(|s| s.text_color(rgb(0xffffff)));
                                    }
                                    btn
                                })),
                        )
                        .when(has_results, |hdr| {
                            hdr.child(
                                div()
                                    .absolute()
                                    .right(px(28.0))
                                    .text_size(px(17.0))
                                    .text_color(rgba(0xa1a1aaff))
                                    .child(total_results_label),
                            )
                        }),
                )
                // 3. Virtualized Content Viewport
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                        .px(px(28.0))
                        .py(px(18.0))
                        .overflow_hidden()
                        .child(if !has_results {
                            div()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(28.0))
                                .text_color(rgba(0xa3a3a3ff))
                                .child("No matching tracks found")
                                .into_any_element()
                        } else {
                            match active_tab {
                                BrowseTab::Discography => {
                                    render_discography_list(stage, view).into_any_element()
                                }
                                BrowseTab::Artists => {
                                    render_artists_grid(stage, view).into_any_element()
                                }
                                BrowseTab::Albums => {
                                    render_albums_grid(stage, view).into_any_element()
                                }
                            }
                        }),
                )
                // 4. Subtle Footer Keyboard Legend
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(28.0))
                        .py(px(10.0))
                        .border_t_1()
                        .border_color(rgba(0xffffff14))
                        .bg(rgba(0x00000044))
                        .text_size(px(14.0))
                        .text_color(rgba(0xa1a1aacc))
                        .flex_shrink_0()
                        .child("↑/↓ Navigate · Enter Select/Play · Ctrl+←/→ Switch Tab · Esc Close")
                        .child(format!(
                            "Library: {} tracks",
                            stage.search.index.total_tracks()
                        )),
                ),
        )
}

fn render_discography_list(
    stage: &ImmersiveStageView,
    view: Entity<ImmersiveStageView>,
) -> impl IntoElement {
    let list_state = stage.search.discography_list.clone();

    list(list_state, move |row_ix: usize, _window: &mut Window, cx: &mut App| {
        let (row_opt, selected_idx, current_track_id, is_playing, cover_img) = {
            let mut cover_to_fetch: Option<String> = None;
            let st = view.read(cx);
            let row_opt = st.search.discography.rows.get(row_ix).cloned();
            if let Some(DiscographyRow::AlbumHeader { ref cover_id, .. }) = row_opt {
                cover_to_fetch.clone_from(cover_id);
            }
            let sel = st.search.selected_index;
            let cur_id = st.playback.current_track.as_ref().map(|t| t.id);
            let playing = st.playback.status == PlaybackStatus::Playing;
            let _ = st;

            let img = cover_to_fetch.and_then(|cid| {
                view.update(cx, |this, _| this.search.thumbs.get_or_request(&cid))
            });
            (row_opt, sel, cur_id, playing, img)
        };

        let Some(row) = row_opt else {
            return div().into_any_element();
        };

        match row {
            DiscographyRow::ArtistHeader {
                artist_name,
                is_first,
            } => div()
                .w_full()
                .pt(px(if is_first { 4.0 } else { 28.0 }))
                .pb(px(10.0))
                .border_b_1()
                .border_color(rgba(0xffffff22))
                .text_size(px(34.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .child(artist_name)
                .into_any_element(),

            DiscographyRow::AlbumHeader {
                album_title,
                year,
                cover_id: _,
                track_count,
                album_tracks,
            } => {
                let year_text = year
                    .map(|y| y.to_string())
                    .unwrap_or_else(|| "Unknown year".to_string());
                let tracks_label = if track_count == 1 {
                    "1 track".to_string()
                } else {
                    format!("{track_count} tracks")
                };
                let play_view = view.clone();
                let play_tracks = Arc::clone(&album_tracks);

                div()
                    .w_full()
                    .pt(px(18.0))
                    .pb(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(18.0))
                    .child(
                        div()
                            .id(("discog-cover", row_ix))
                            .w(px(104.0))
                            .h(px(104.0))
                            .flex_shrink_0()
                            .rounded(px(10.0))
                            .overflow_hidden()
                            .bg(rgba(0x18181bf2))
                            .border_1()
                            .border_color(rgba(0xffffff1f))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                if let Some(first) = play_tracks.first().cloned() {
                                    let q = Arc::clone(&play_tracks);
                                    play_view.update(cx, |this, cx| {
                                        this.play_search_selection(first, Some(q), cx);
                                    });
                                }
                            })
                            .child(render_cover_canvas(cover_img, 10.0, "💿", 36.0)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .text_size(px(28.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xf4f4f5))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .child(album_title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(21.0))
                                            .text_color(rgba(0xa1a1aaff))
                                            .flex_shrink_0()
                                            .child(year_text),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .text_color(rgba(0x9ca3afff))
                                    .child(tracks_label),
                            ),
                    )
                    .into_any_element()
            }

            DiscographyRow::TrackRow {
                track,
                nav_idx,
                is_last_in_album,
            } => {
                let is_current = current_track_id == Some(track.id);
                let is_highlighted = nav_idx == selected_idx;
                let num_or_icon = if is_highlighted || (is_current && is_playing) {
                    "▶".to_string()
                } else {
                    track
                        .track_number
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "•".to_string())
                };
                let dur = format_duration(track.duration_secs);
                let click_view = view.clone();
                let hover_view = view.clone();
                let track_for_click = Arc::clone(&track);

                let mut row_btn = div()
                    .id(("discog-track", nav_idx))
                    .w_full()
                    .h(px(50.0))
                    .px(px(16.0))
                    .rounded(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .cursor_pointer()
                    .on_hover(move |hovered, _, cx| {
                        if *hovered {
                            hover_view.update(cx, |this, cx| {
                                if this.search.selected_index != nav_idx {
                                    this.search.selected_index = nav_idx;
                                    cx.notify();
                                }
                            });
                        }
                    })
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        let tr = Arc::clone(&track_for_click);
                        click_view.update(cx, |this, cx| {
                            this.play_search_selection(tr, None, cx);
                        });
                    });

                if is_highlighted {
                    row_btn = row_btn
                        .bg(rgba(0xffffff33))
                        .border_1()
                        .border_color(rgba(0xffffff66))
                        .text_color(rgb(0xffffff));
                } else if is_current {
                    row_btn = row_btn
                        .bg(rgba(0xffffff1a))
                        .border_1()
                        .border_color(rgba(0xffffff22))
                        .text_color(rgb(0xffffff));
                } else {
                    row_btn = row_btn
                        .border_1()
                        .border_color(rgba(0x00000000))
                        .text_color(rgb(0xe4e4e7))
                        .hover(|s| s.bg(rgba(0xffffff18)).text_color(rgb(0xffffff)));
                }

                div()
                    .w_full()
                    .pl(px(122.0))
                    .pb(px(if is_last_in_album { 14.0 } else { 3.0 }))
                    .child(
                        row_btn
                            .child(
                                div()
                                    .w(px(34.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .justify_end()
                                    .text_size(px(20.0))
                                    .text_color(if is_highlighted || is_current {
                                        rgb(0xffffff)
                                    } else {
                                        rgba(0xa1a1aaff)
                                    })
                                    .child(num_or_icon),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(25.0))
                                    .child(track.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(20.0))
                                    .text_color(rgba(0xa1a1aaff))
                                    .child(dur),
                            ),
                    )
                    .into_any_element()
            }
        }
    })
    .size_full()
}

fn render_artists_grid(
    stage: &ImmersiveStageView,
    view: Entity<ImmersiveStageView>,
) -> impl IntoElement {
    let artist_count = stage.search.groups.len();
    let row_count = artist_count.div_ceil(GRID_COLUMNS);
    let scroll_handle = stage.search.artists_scroll.clone();

    uniform_list(
        "search-artists-grid",
        row_count,
        move |range, _window: &mut Window, cx: &mut App| {
            let (groups, selected_idx) = {
                let st = view.read(cx);
                (Arc::clone(&st.search.groups), st.search.selected_index)
            };

            let mut out = Vec::with_capacity(range.len());
            for row_ix in range {
                let mut row_el = div()
                    .id(("artists-row", row_ix))
                    .w_full()
                    .h(px(236.0))
                    .pb(px(16.0))
                    .flex()
                    .gap(px(16.0));

                for col in 0..GRID_COLUMNS {
                    let idx = row_ix * GRID_COLUMNS + col;
                    if let Some(artist) = groups.get(idx) {
                        let cover_img = artist.representative_cover_id.as_deref().and_then(|cid| {
                            view.update(cx, |this, _| this.search.thumbs.get_or_request(cid))
                        });
                        let is_highlighted = idx == selected_idx;
                        let artist_name = artist.name.clone();
                        let subtitle = format!(
                            "{} {} · {} {}",
                            artist.albums.len(),
                            if artist.albums.len() == 1 { "album" } else { "albums" },
                            artist.total_tracks,
                            if artist.total_tracks == 1 { "track" } else { "tracks" },
                        );
                        let hover_view = view.clone();
                        let click_view = view.clone();
                        let filter_name = artist_name.clone();

                        let mut card = div()
                            .id(("artist-card", idx))
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .p(px(16.0))
                            .rounded(px(16.0))
                            .border_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_hover(move |hovered, _, cx| {
                                if *hovered {
                                    hover_view.update(cx, |this, cx| {
                                        if this.search.selected_index != idx {
                                            this.search.selected_index = idx;
                                            cx.notify();
                                        }
                                    });
                                }
                            })
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                let q = filter_name.clone();
                                click_view.update(cx, |this, cx| {
                                    this.search.set_query(q);
                                    this.search.set_tab(BrowseTab::Discography);
                                    cx.notify();
                                });
                            });

                        if is_highlighted {
                            card = card
                                .bg(rgba(0xffffff2e))
                                .border_color(rgba(0xffffff80));
                        } else {
                            card = card
                                .bg(rgba(0xffffff0d))
                                .border_color(rgba(0xffffff1a))
                                .hover(|s| s.bg(rgba(0xffffff1a)).border_color(rgba(0xffffff33)));
                        }

                        card = card
                            .child(
                                div()
                                    .w(px(108.0))
                                    .h(px(108.0))
                                    .rounded(px(999.0))
                                    .overflow_hidden()
                                    .bg(rgba(0x18181bf2))
                                    .border_1()
                                    .border_color(rgba(0xffffff1f))
                                    .mb(px(12.0))
                                    .flex_shrink_0()
                                    .child(render_cover_canvas(cover_img, 999.0, "♪", 40.0)),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .flex()
                                    .justify_center()
                                    .text_size(px(24.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xffffff))
                                    .child(artist_name),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .flex()
                                    .justify_center()
                                    .mt(px(3.0))
                                    .text_size(px(18.0))
                                    .text_color(rgb(0xd4d4d8))
                                    .child(subtitle),
                            );

                        row_el = row_el.child(card);
                    } else {
                        row_el = row_el.child(div().flex_1().min_w(px(0.0)));
                    }
                }
                out.push(row_el);
            }
            out
        },
    )
    .track_scroll(&scroll_handle)
    .size_full()
}

fn render_albums_grid(
    stage: &ImmersiveStageView,
    view: Entity<ImmersiveStageView>,
) -> impl IntoElement {
    let album_count = stage.search.flat_albums.len();
    let row_count = album_count.div_ceil(GRID_COLUMNS);
    let scroll_handle = stage.search.albums_scroll.clone();

    uniform_list(
        "search-albums-grid",
        row_count,
        move |range, _window: &mut Window, cx: &mut App| {
            let (albums, selected_idx) = {
                let st = view.read(cx);
                (Arc::clone(&st.search.flat_albums), st.search.selected_index)
            };

            let mut out = Vec::with_capacity(range.len());
            for row_ix in range {
                let mut row_el = div()
                    .id(("albums-row", row_ix))
                    .w_full()
                    .h(px(344.0))
                    .pb(px(18.0))
                    .flex()
                    .gap(px(18.0));

                for col in 0..GRID_COLUMNS {
                    let idx = row_ix * GRID_COLUMNS + col;
                    if let Some(entry) = albums.get(idx) {
                        let cover_img = entry.album.cover_id.as_deref().and_then(|cid| {
                            view.update(cx, |this, _| this.search.thumbs.get_or_request(cid))
                        });
                        let is_highlighted = idx == selected_idx;
                        let album_title = entry.album.title.clone();
                        let subtitle = match entry.album.year {
                            Some(y) => format!("{} · {y}", entry.artist_name),
                            None => entry.artist_name.clone(),
                        };
                        let tracks_for_play = Arc::clone(&entry.album.tracks);
                        let title_for_filter = album_title.clone();
                        let hover_view = view.clone();
                        let play_view = view.clone();
                        let filter_view = view.clone();

                        let mut card = div()
                            .id(("album-card", idx))
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .p(px(14.0))
                            .rounded(px(16.0))
                            .border_1()
                            .flex()
                            .flex_col()
                            .on_hover(move |hovered, _, cx| {
                                if *hovered {
                                    hover_view.update(cx, |this, cx| {
                                        if this.search.selected_index != idx {
                                            this.search.selected_index = idx;
                                            cx.notify();
                                        }
                                    });
                                }
                            });

                        if is_highlighted {
                            card = card
                                .bg(rgba(0xffffff2e))
                                .border_color(rgba(0xffffff80));
                        } else {
                            card = card
                                .bg(rgba(0xffffff0d))
                                .border_color(rgba(0xffffff1a))
                                .hover(|s| s.bg(rgba(0xffffff1a)).border_color(rgba(0xffffff33)));
                        }

                        card = card
                            .child(
                                div()
                                    .id(("album-cover-play", idx))
                                    .relative()
                                    .w_full()
                                    .h(px(222.0))
                                    .rounded(px(12.0))
                                    .overflow_hidden()
                                    .bg(rgba(0x18181bf2))
                                    .border_1()
                                    .border_color(rgba(0xffffff1f))
                                    .mb(px(12.0))
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(first) = tracks_for_play.first().cloned() {
                                            let q = Arc::clone(&tracks_for_play);
                                            play_view.update(cx, |this, cx| {
                                                this.play_search_selection(first, Some(q), cx);
                                            });
                                        }
                                    })
                                    .child(render_cover_canvas(cover_img, 12.0, "💿", 48.0))
                                    .when(is_highlighted, |cover_box| {
                                        cover_box.child(
                                            div()
                                                .absolute()
                                                .bottom(px(10.0))
                                                .right(px(10.0))
                                                .w(px(42.0))
                                                .h(px(42.0))
                                                .rounded(px(999.0))
                                                .bg(rgb(0xffffff))
                                                .text_color(rgb(0x09090b))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(20.0))
                                                .shadow(vec![
                                                    BoxShadow::new(px(0.0), px(6.0), rgba(0x00000099))
                                                        .blur_radius(px(16.0)),
                                                ])
                                                .child("▶"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id(("album-title-filter", idx))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        cx.stop_propagation();
                                        let q = title_for_filter.clone();
                                        filter_view.update(cx, |this, cx| {
                                            this.search.set_query(q);
                                            this.search.set_tab(BrowseTab::Discography);
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(px(24.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xffffff))
                                            .child(album_title),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .mt(px(3.0))
                                            .text_size(px(18.0))
                                            .text_color(rgb(0xd4d4d8))
                                            .child(subtitle),
                                    ),
                            );

                        row_el = row_el.child(card);
                    } else {
                        row_el = row_el.child(div().flex_1().min_w(px(0.0)));
                    }
                }
                out.push(row_el);
            }
            out
        },
    )
    .track_scroll(&scroll_handle)
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_last_word_deletes_trailing_spaces_and_final_token() {
        let mut s = "pink floyd   ".to_string();
        pop_last_word(&mut s);
        assert_eq!(s, "pink ");
        pop_last_word(&mut s);
        assert_eq!(s, "");
    }
}
