use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    App, AsyncApp, ClipboardItem, Context, Corners, DropListener, ExternalPaths, FocusHandle,
    Focusable, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Render, RenderImage, ScrollDelta, ScrollWheelEvent, Subscription, Task, WeakEntity,
    Window, actions, canvas, div, prelude::*, px, rgb, rgba,
};
use image::Frame;

use crate::app_core::AppCore;
use crate::backend::audio::AudioCommand;
use crate::backend::dsp::AudioDspSettings;
use crate::backend::events::{BackendEvent, EventReceiver};
use crate::backend::lastfm::{self, LastFmConfig, LastFmStatus, LastFmTrackInfo};
use crate::backend::library;
use crate::backend::lyrics::{self, TrackLyrics};
use crate::backend::models::{PlaybackState, ScanProgress, Track};
use crate::backend::palette::{self, DynamicPalette};
use crate::backend::tag_editor;
use crate::backend::tray::{self, TrayAction};
use crate::fonts::{
    DEFAULT_FONT_ID, DEFAULT_VARIANT_ID, UI_FONT_FAMILY, delete_font_permanently,
    is_protected_ui_font, resolve_font_variant,
};
use crate::generated_fonts::GENERATED_FONTS;
use crate::gpu::smoke_renderer::SmokeRendererHandle;
use crate::ui::bottom_strip::render_bottom_strip;
use crate::ui::dialogs;
use crate::ui::grouping::{BrowseTab, LibrarySearchIndex};
use crate::ui::hero_block::{HeroOffset, HeroTextAlign, clamp_hero_scale, render_hero_block};
use crate::ui::lyrics_panel::render_lyrics_panel;
use crate::ui::modals::{
    ActiveModal, FoldersModalState, LastFmModalState, TagEditorModalState, handle_modal_key_down,
    render_active_modal,
};
use crate::ui::options_drawer::{
    EQ_SLIDER_HEIGHT, OPTIONS_DRAWER_WIDTH, OptionsSliderBounds, render_options_drawer,
    render_options_edge_trigger, x_ratio_to_rotate_secs, y_ratio_to_eq_db,
};
use crate::ui::photo_backdrop::{PhotoTransitionState, render_photo_backdrop};
use crate::ui::photo_context_menu::{PhotoContextMenuState, render_photo_context_menu};
use crate::ui::search_overlay::{
    SearchOverlayState, handle_search_key_down, render_search_overlay,
};
use crate::ui::text_context_menu::{
    ContextMenuRootSection, TextContextMenuState, render_text_context_menu,
};
use crate::windowing::{
    MonitorSelectionSummary, PhysicalMonitor, hide_window_for_tray, read_dropped_paths_fallback,
    set_window_visible_by_handle,
};

// Strict rule: NEVER bind F11 or F12 (reserved by OS for global volume).
actions!(
    immersive_stage,
    [
        ToggleFullscreen,
        QuitApp,
        OpenSearch,
        ToggleOptions,
        OpenTagEditor,
        TogglePlayPause,
        NextTrack,
        PreviousTrack,
        SeekForward,
        SeekBackward,
        VolumeUp,
        VolumeDown,
        HeroScaleUp,
        HeroScaleDown,
        ToggleMute,
        NextArtistPhoto,
        PrevArtistPhoto,
        ToggleLyrics,
        ToggleLoveTrack,
        CopySelectedLyrics,
        EscapePressed,
    ]
);

#[derive(Clone, Copy)]
struct HeroDragGesture {
    start_x: f32,
    start_y: f32,
    start_offset: HeroOffset,
    dragged: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StageDragAxis {
    VerticalFlash,
    HorizontalSwipe,
}

#[derive(Clone, Copy)]
struct StageDragGesture {
    start_x: f32,
    start_y: f32,
    last_x: f32,
    started_at: Instant,
    start_intensity: f32,
    axis: Option<StageDragAxis>,
    dragged: bool,
}

pub struct ImmersiveStageView {
    focus_handle: FocusHandle,
    _activation_sub: Subscription,
    _events_task: Task<()>,
    _auto_rotate_task: Task<()>,
    _thumb_task: Task<()>,
    _tray_task: Task<()>,
    pending_single_click_task: Option<Task<()>>,
    pending_smoke_speed_save: Option<Task<()>>,
    pending_rotate_secs_save: Option<Task<()>>,
    pending_hero_scale_save: Option<Task<()>>,
    pending_options_close: Option<Task<()>>,
    pub(crate) core: Arc<AppCore>,
    quitting: Arc<AtomicBool>,
    window_hidden: Arc<AtomicBool>,
    target_monitor: Option<PhysicalMonitor>,

    // Playback, library, cover, lyrics & Last.fm state
    pub total_library_tracks: usize,
    pub folders_count: usize,
    pub lastfm_status: LastFmStatus,
    pub scan_progress: Option<ScanProgress>,
    pub playback: PlaybackState,
    pub search: SearchOverlayState,
    pub dsp_settings: AudioDspSettings,
    pub options_open: bool,
    pub options_bounds: OptionsSliderBounds,
    pub active_photo_dir: String,
    pub dragging_eq_band: Option<usize>,
    pub dragging_rotate_slider: bool,
    pub active_modal: Option<ActiveModal>,
    active_track_id: Option<i64>,
    last_artist_album_key: Option<String>,
    palette: DynamicPalette,
    cover_image: Option<Arc<RenderImage>>,
    pending_cover_drops: Vec<Arc<RenderImage>>,
    lyrics: Option<TrackLyrics>,
    lastfm_info: Option<LastFmTrackInfo>,
    is_love_updating: bool,
    scrobble_tick: u64,

    // Safe-focus click guard (260ms after regaining window activation)
    window_active: bool,
    last_activated_at: Instant,
    pub close_btn_near: bool,

    // Persistent full-viewport WGSL ConcertSmoke over artist photo
    smoke: SmokeRendererHandle,
    current_smoke_frame: Option<Arc<RenderImage>>,

    // Static right-anchored artist/album photo backdrop + 720ms Stage Strobe Cut
    photo_transition: PhotoTransitionState,
    artist_photo_index: usize,
    saved_default_photo: Option<String>,
    pub photo_rotate_enabled: bool,
    pub photo_rotate_secs: u64,
    last_photo_rotate_at: Instant,
    track_load_generation: u64,
    photo_load_generation: u64,

    // Interactive Hero block + Cascading TextContextMenu + Stage Photo Context Menu
    hero_offset: HeroOffset,
    hero_scale: f32,
    hero_align: HeroTextAlign,
    preview_align: Option<HeroTextAlign>,
    is_hero_selected: bool,
    hero_drag: Option<HeroDragGesture>,
    pub committed_font_id: String,
    pub committed_variant_id: String,
    active_artist_font: Option<(String, String)>,
    deleted_fonts: HashSet<String>,
    preview_font: Option<(String, String)>,
    text_menu: Option<TextContextMenuState>,
    photo_menu: Option<PhotoContextMenuState>,

    // Left Lyrics panel (middle-click / Ctrl+L toggles 0% <-> 100%, drag-select + Ctrl+C)
    lyrics_visible: bool,
    lyrics_selection: Option<(usize, usize)>,
    is_selecting_lyrics: bool,

    // Bottom progress scrubber + Stage vertical flash / horizontal photo swipe drag
    pub is_scrubbing: bool,
    pub scrub_secs: Option<f64>,
    pub hover_progress: Option<(f64, f32)>,
    pub is_progress_hovered: bool,
    stage_gesture: Option<StageDragGesture>,

    // Transient non-intrusive feedback badge (e.g., tag/cover hooks reserved for Phase 5)
    transient_notice: Option<(String, Instant)>,
}

impl Focusable for ImmersiveStageView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ImmersiveStageView {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        core: Arc<AppCore>,
        event_rx: EventReceiver,
        monitor_summary: MonitorSelectionSummary,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let vp = window.viewport_size();
        let smoke = SmokeRendererHandle::spawn(
            f32::from(vp.width).max(1280.0),
            f32::from(vp.height).max(720.0),
        );
        smoke
            .controls
            .attach_live_audio(core.audio.energy_atomics());

        // Restore persisted stage UI preferences from isolated SQLite `ui_settings`
        let saved_font = core
            .db
            .get_ui_setting("font-family")
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_FONT_ID.to_string());
        let saved_variant = core
            .db
            .get_ui_setting("font-variant")
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_VARIANT_ID.to_string());
        let (def_font, def_variant) = resolve_font_variant(&saved_font, Some(&saved_variant));

        let hero_offset = core
            .db
            .get_ui_setting("hero-offset")
            .ok()
            .flatten()
            .and_then(|s| HeroOffset::deserialize(&s))
            .unwrap_or_default();

        let hero_scale = core
            .db
            .get_ui_setting("hero-scale")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(clamp_hero_scale)
            .unwrap_or(1.0);

        let hero_align = HeroTextAlign::from_setting(
            core.db.get_ui_setting("hero-align").ok().flatten().as_deref(),
        );

        let smoke_speed = core
            .db
            .get_ui_setting("smoke-speed")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.15, 4.5))
            .unwrap_or(1.0);
        smoke.controls.set_speed(smoke_speed);

        let flash_intensity = core
            .db
            .get_ui_setting("flash-intensity")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 2.6))
            .unwrap_or(1.0);
        smoke.controls.set_flash_intensity(flash_intensity);

        let lyrics_visible = core
            .db
            .get_ui_setting("lyrics-visible")
            .ok()
            .flatten()
            .map(|s| s != "false")
            .unwrap_or(true);

        let photo_rotate_enabled = core
            .db
            .get_ui_setting("photo-rotate-enabled")
            .ok()
            .flatten()
            .map(|s| s == "true")
            .unwrap_or(false);

        let photo_rotate_secs = core
            .db
            .get_ui_setting("photo-rotate-secs")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|s| s.clamp(10, 60))
            .unwrap_or(20);

        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            if active && !this.window_active {
                this.last_activated_at = Instant::now();
            }
            if active {
                this.window_hidden.store(false, Ordering::Relaxed);
                this.smoke.controls.set_suspended(false);
            }
            this.window_active = active;
            cx.notify();
        });

        let events_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok(ev) = event_rx.recv().await {
                let alive = this
                    .update(cx, |view, cx| {
                        view.handle_backend_event(ev, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        // Periodic 1s check for automatic artist photo rotation when enabled
        let auto_rotate_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this
                    .update(cx, |view, cx| {
                        view.tick_auto_photo_rotation(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        let initial_playback = core.audio.get_state();
        core.media_bridge.sync_state(&initial_playback);
        let initial_tracks = core.db.get_all_tracks().unwrap_or_default();
        let total_library_tracks = initial_tracks.len();
        let folders_count = core.db.get_folders().map(|f| f.len()).unwrap_or(0);
        let dsp_settings = core.db.load_dsp_settings().unwrap_or_default();
        let active_photo_dir = core.photo_repo.current_root().to_string_lossy().into_owned();
        let deleted_fonts: HashSet<String> = core
            .db
            .get_deleted_fonts()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let lastfm_status = core.db.get_lastfm_status().unwrap_or(LastFmStatus {
            has_api_key: false,
            has_api_secret: false,
            authenticated: false,
            username: None,
            ranked_artists_count: 0,
            last_rank_sync: None,
        });
        let (search, thumb_rx) =
            SearchOverlayState::new(initial_tracks, core.paths.covers_dir.clone());

        let thumb_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok((cover_id, image)) = thumb_rx.recv().await {
                let alive = this
                    .update(cx, |view, cx| {
                        view.search.thumbs.insert_decoded(cover_id, image);
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        // Window close hides to system tray unless explicitly quitting (Ctrl/Cmd+Q / Tray Quit)
        let quitting = Arc::new(AtomicBool::new(false));
        let window_hidden = Arc::new(AtomicBool::new(false));
        let target_monitor = monitor_summary.target_monitor.clone();
        let window_handle = window.window_handle();
        {
            let quitting_close = Arc::clone(&quitting);
            let hidden_close = Arc::clone(&window_hidden);
            let smoke_close = Arc::clone(&smoke.controls);
            let target_close = target_monitor.clone();
            window.on_window_should_close(cx, move |window, _cx| {
                if quitting_close.load(Ordering::Relaxed) {
                    true
                } else {
                    hidden_close.store(true, Ordering::Relaxed);
                    smoke_close.set_suspended(true);
                    hide_window_for_tray(window, target_close.clone());
                    false
                }
            });
        }

        let tray_rx = tray::spawn_system_tray();
        let tray_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok(action) = tray_rx.recv().await {
                let toggle_args = this.update(cx, |view, cx| match action {
                    TrayAction::ToggleWindow => {
                        let currently_hidden = view.window_hidden.load(Ordering::Relaxed);
                        let next_visible = currently_hidden;
                        view.window_hidden.store(!next_visible, Ordering::Relaxed);
                        view.smoke.controls.set_suspended(!next_visible);
                        if next_visible {
                            cx.notify();
                        }
                        Some((next_visible, view.target_monitor.clone()))
                    }
                    TrayAction::PlayPause => {
                        let _ = view.core.audio.send(AudioCommand::TogglePause);
                        None
                    }
                    TrayAction::Previous => {
                        let _ = view.core.audio.send(AudioCommand::Previous);
                        None
                    }
                    TrayAction::Next => {
                        let _ = view.core.audio.send(AudioCommand::Next);
                        None
                    }
                    TrayAction::Quit => {
                        view.quitting.store(true, Ordering::Relaxed);
                        cx.quit();
                        None
                    }
                });
                match toggle_args {
                    Ok(Some((next_visible, target_monitor))) => {
                        cx.update(|cx| {
                            set_window_visible_by_handle(
                                window_handle,
                                cx,
                                next_visible,
                                target_monitor,
                            );
                        });
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });

        let mut view = Self {
            focus_handle,
            _activation_sub: activation_sub,
            _events_task: events_task,
            _auto_rotate_task: auto_rotate_task,
            _thumb_task: thumb_task,
            _tray_task: tray_task,
            pending_single_click_task: None,
            pending_smoke_speed_save: None,
            pending_rotate_secs_save: None,
            pending_hero_scale_save: None,
            pending_options_close: None,
            core,
            quitting,
            window_hidden,
            target_monitor,
            total_library_tracks,
            folders_count,
            lastfm_status,
            scan_progress: None,
            playback: initial_playback.clone(),
            search,
            dsp_settings,
            options_open: false,
            options_bounds: OptionsSliderBounds::default(),
            active_photo_dir,
            dragging_eq_band: None,
            dragging_rotate_slider: false,
            active_modal: None,
            active_track_id: None,
            last_artist_album_key: None,
            palette: DynamicPalette::default(),
            cover_image: None,
            pending_cover_drops: Vec::new(),
            lyrics: None,
            lastfm_info: None,
            is_love_updating: false,
            scrobble_tick: 0,
            window_active: window.is_window_active(),
            last_activated_at: Instant::now()
                .checked_sub(Duration::from_secs(2))
                .unwrap_or_else(Instant::now),
            close_btn_near: false,
            smoke,
            current_smoke_frame: None,
            photo_transition: PhotoTransitionState::new(),
            artist_photo_index: 0,
            saved_default_photo: None,
            photo_rotate_enabled,
            photo_rotate_secs,
            last_photo_rotate_at: Instant::now(),
            track_load_generation: 0,
            photo_load_generation: 0,
            hero_offset,
            hero_scale,
            hero_align,
            preview_align: None,
            is_hero_selected: false,
            hero_drag: None,
            committed_font_id: def_font.id.to_string(),
            committed_variant_id: def_variant.id.to_string(),
            active_artist_font: None,
            deleted_fonts,
            preview_font: None,
            text_menu: None,
            photo_menu: None,
            lyrics_visible,
            lyrics_selection: None,
            is_selecting_lyrics: false,
            is_scrubbing: false,
            scrub_secs: None,
            hover_progress: None,
            is_progress_hovered: false,
            stage_gesture: None,
            transient_notice: None,
        };

        if let Some(ref track) = initial_playback.current_track {
            view.on_track_changed(track.clone(), cx);
        }

        view
    }

    fn show_notice(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.transient_notice = Some((msg.into(), Instant::now()));
        cx.notify();
    }

    fn handle_backend_event(&mut self, ev: BackendEvent, cx: &mut Context<Self>) {
        match ev {
            BackendEvent::PlaybackStateChanged(state) => {
                let next_id = state.current_track.as_ref().map(|t| t.id);
                let track_changed = next_id != self.active_track_id;
                let maybe_track = if track_changed {
                    state.current_track.clone()
                } else {
                    None
                };
                self.core.media_bridge.sync_state(&state);
                self.playback = (*state).clone();
                if track_changed {
                    if let Some(track) = maybe_track {
                        self.on_track_changed(track, cx);
                    } else {
                        self.active_track_id = None;
                        self.active_artist_font = None;
                        self.saved_default_photo = None;
                        self.lyrics = None;
                        self.lastfm_info = None;
                        if let Some(old_cover) = self.cover_image.take() {
                            self.pending_cover_drops.push(old_cover);
                        }
                        self.photo_transition.set_photo(None, None);
                    }
                }
                cx.notify();
            }
            BackendEvent::LibraryUpdated(res) => {
                self.total_library_tracks = res.total_tracks;
                self.spawn_library_reload(cx);
                cx.notify();
            }
            BackendEvent::LastFmScrobbled(_) => {
                self.scrobble_tick = self.scrobble_tick.wrapping_add(1);
                if let Some(track) = self.playback.current_track.clone() {
                    self.refresh_lastfm_only(track, cx);
                }
            }
            BackendEvent::ScanProgress(progress) => {
                if progress.done {
                    self.scan_progress = None;
                    if let Some(ActiveModal::Folders(ref mut m)) = self.active_modal {
                        m.busy = false;
                    }
                } else {
                    self.scan_progress = Some(progress);
                }
                cx.notify();
            }
        }
    }

    fn spawn_library_reload(&mut self, cx: &mut Context<Self>) {
        let db = Arc::clone(&self.core.db);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let tracks_idx = db
                        .get_all_tracks()
                        .ok()
                        .map(|tracks| (tracks.len(), LibrarySearchIndex::from_tracks(tracks)));
                    let folders = db.get_folders().ok();
                    (tracks_idx, folders)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                let (tracks_idx, folders) = loaded;
                if let Some((count, index)) = tracks_idx {
                    view.total_library_tracks = count;
                    view.search.apply_library_index(index);
                }
                if let Some(folders) = folders {
                    view.folders_count = folders.len();
                    if let Some(ActiveModal::Folders(ref mut m)) = view.active_modal {
                        m.folders = folders;
                        m.busy = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_track_changed(&mut self, track: Track, cx: &mut Context<Self>) {
        self.active_track_id = Some(track.id);
        self.lyrics_selection = None;
        self.is_selecting_lyrics = false;
        self.photo_menu = None;
        self.text_menu = None;
        self.preview_font = None;
        self.preview_align = None;
        self.saved_default_photo = None;

        // Apply per-artist default font if saved for this artist (and not permanently deleted)
        self.active_artist_font = self
            .core
            .db
            .get_default_artist_font(&track.artist)
            .ok()
            .flatten()
            .filter(|(fid, _)| !self.deleted_fonts.contains(fid.as_str()));

        let aa_key = format!(
            "{}::{}",
            track.artist.trim().to_lowercase(),
            track.album.trim().to_lowercase()
        );
        if self.last_artist_album_key.as_deref() != Some(aa_key.as_str()) {
            self.last_artist_album_key = Some(aa_key);
            self.artist_photo_index = 0;
            self.last_photo_rotate_at = Instant::now();
        }

        let photo_idx = self.artist_photo_index;
        self.track_load_generation = self.track_load_generation.wrapping_add(1);
        let track_gen = self.track_load_generation;
        self.photo_load_generation = self.photo_load_generation.wrapping_add(1);
        let photo_gen = self.photo_load_generation;

        let core = Arc::clone(&self.core);
        let smoke_controls = Arc::clone(&self.smoke.controls);

        struct LocalTrackAssets {
            palette: DynamicPalette,
            cover: Option<Arc<RenderImage>>,
            lyrics: Option<TrackLyrics>,
            saved_default_photo: Option<String>,
        }

        struct RemoteTrackAssets {
            lastfm: LastFmTrackInfo,
            photo_key: Option<String>,
            photo_img: Option<Arc<RenderImage>>,
        }

        let (local_tx, local_rx) = async_channel::bounded::<LocalTrackAssets>(1);
        let (remote_tx, remote_rx) = async_channel::bounded::<RemoteTrackAssets>(1);
        thread::spawn(move || {
            // 1. Cover image + DynamicPalette + local lyrics + default artist photo (zero network latency)
            let cover_path = track
                .cover_id
                .as_deref()
                .filter(|cid| library::is_safe_cover_id(cid))
                .map(|cid| core.paths.covers_dir.join(cid))
                .filter(|p| p.is_file());
            let palette = cover_path
                .as_deref()
                .map(palette::extract_palette_from_file)
                .unwrap_or_default();
            smoke_controls.set_palette(palette.smoke);
            let cover = cover_path.as_deref().and_then(decode_bgra_render_image);
            let lyrics = lyrics::load_track_lyrics(&track.path);
            let saved_default_photo = core
                .db
                .get_default_artist_photo(&track.artist)
                .ok()
                .flatten();

            let _ = local_tx.send_blocking(LocalTrackAssets {
                palette,
                cover,
                lyrics,
                saved_default_photo,
            });

            // 2. Last.fm metrics + local/staged artist/album photos
            let cfg = core.db.load_lastfm_config().unwrap_or_default();
            let lastfm = lastfm::fetch_track_info(
                &core.db,
                &core.photo_repo,
                &cfg,
                &track.artist,
                &track.title,
                Some(&track.album),
            );

            let (photo_key, photo_img) = if !lastfm.artist_photos.is_empty() {
                let rel = &lastfm.artist_photos[photo_idx % lastfm.artist_photos.len()];
                let img = core
                    .photo_repo
                    .resolve_photo_file(rel)
                    .and_then(|p| decode_bgra_render_image(&p));
                (img.as_ref().map(|_| rel.clone()), img)
            } else {
                (None, None)
            };

            let _ = remote_tx.send_blocking(RemoteTrackAssets {
                lastfm,
                photo_key,
                photo_img,
            });
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(local) = local_rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if view.track_load_generation != track_gen {
                        return;
                    }
                    view.palette = local.palette;
                    if let Some(old_cover) = std::mem::replace(&mut view.cover_image, local.cover) {
                        view.pending_cover_drops.push(old_cover);
                    }
                    view.lyrics = local.lyrics;
                    view.saved_default_photo = local.saved_default_photo;
                    cx.notify();
                });
            }
            if let Ok(remote) = remote_rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if view.track_load_generation != track_gen {
                        return;
                    }
                    view.lastfm_info = Some(remote.lastfm);
                    if view.photo_load_generation == photo_gen {
                        view.photo_transition
                            .set_photo(remote.photo_key, remote.photo_img);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn refresh_lastfm_only(&mut self, track: Track, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        let track_id = track.id;
        let (tx, rx) = async_channel::bounded::<LastFmTrackInfo>(1);
        thread::spawn(move || {
            let cfg = core.db.load_lastfm_config().unwrap_or_default();
            let info = lastfm::fetch_track_info(
                &core.db,
                &core.photo_repo,
                &cfg,
                &track.artist,
                &track.title,
                Some(&track.album),
            );
            let _ = tx.send_blocking(info);
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(info) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if view.active_track_id == Some(track_id) {
                        view.lastfm_info = Some(info);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn tick_auto_photo_rotation(&mut self, cx: &mut Context<Self>) {
        if !self.photo_rotate_enabled || self.photo_menu.is_some() {
            return;
        }
        let photos_len = self
            .lastfm_info
            .as_ref()
            .map(|i| i.artist_photos.len())
            .unwrap_or(0);
        if photos_len <= 1 {
            return;
        }
        if self.last_photo_rotate_at.elapsed() >= Duration::from_secs(self.photo_rotate_secs) {
            self.cycle_artist_photo(cx);
        }
    }

    pub fn cycle_artist_photo(&mut self, cx: &mut Context<Self>) {
        self.step_artist_photo(1, cx);
    }

    pub fn step_artist_photo(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(ref info) = self.lastfm_info else {
            return;
        };
        let len = info.artist_photos.len();
        if len <= 1 {
            return;
        }
        if let Some(ref mut m) = self.photo_menu {
            m.confirm_delete_rel = None;
        }
        let next_idx = ((self.artist_photo_index as isize + delta).rem_euclid(len as isize)) as usize;
        self.artist_photo_index = next_idx;
        self.last_photo_rotate_at = Instant::now();
        let rel = info.artist_photos[self.artist_photo_index].clone();
        self.load_artist_photo_async(rel, cx);
    }

    fn load_artist_photo_async(&mut self, rel: String, cx: &mut Context<Self>) {
        self.photo_load_generation = self.photo_load_generation.wrapping_add(1);
        let generation = self.photo_load_generation;
        let core = Arc::clone(&self.core);

        let (tx, rx) = async_channel::bounded::<(String, Option<Arc<RenderImage>>)>(1);
        thread::spawn(move || {
            let img = core
                .photo_repo
                .resolve_photo_file(&rel)
                .and_then(|p| decode_bgra_render_image(&p));
            let _ = tx.send_blocking((rel, img));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok((rel, img)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if view.photo_load_generation == generation && img.is_some() {
                        view.photo_transition.set_photo(Some(rel), img);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn toggle_love_current_track(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback.current_track.clone() else {
            return;
        };
        if self.is_love_updating {
            return;
        }
        let can_love = self
            .lastfm_info
            .as_ref()
            .map(|i| i.can_love)
            .unwrap_or(false);
        if !can_love {
            self.show_notice("Connect your Last.fm account in Options to Love tracks", cx);
            return;
        }
        let prev_loved = self
            .lastfm_info
            .as_ref()
            .map(|i| i.user_loved)
            .unwrap_or(false);
        let next_loved = !prev_loved;

        self.is_love_updating = true;
        if let Some(ref mut info) = self.lastfm_info {
            info.user_loved = next_loved;
        }
        cx.notify();

        let track_id = track.id;
        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
        thread::spawn(move || {
            let res = core
                .db
                .load_lastfm_config()
                .map_err(|e| e.to_string())
                .and_then(|cfg| {
                    lastfm::set_track_love(&cfg, &track.artist, &track.title, next_loved)
                });
            let _ = tx.send_blocking(res);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.is_love_updating = false;
                    if let Err(err) = res {
                        if view.active_track_id == Some(track_id) {
                            if let Some(ref mut info) = view.lastfm_info {
                                info.user_loved = prev_loved;
                            }
                        }
                        view.show_notice(format!("Last.fm love failed: {err}"), cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn on_cover_art_clicked(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback.current_track.clone() else {
            return;
        };
        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<Option<Result<Vec<Track>, String>>>(1);
        thread::spawn(move || {
            let Some(picked) = dialogs::pick_image_file_blocking("Select Album Cover Image") else {
                let _ = tx.send_blocking(None);
                return;
            };
            let Some(path_str) = picked.to_str() else {
                let _ = tx.send_blocking(Some(Err("Invalid file path encoding".to_string())));
                return;
            };
            let res = tag_editor::write_album_cover(
                &core.db,
                &core.paths.covers_dir,
                track.id,
                path_str,
            );
            let _ = tx.send_blocking(Some(res));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Some(result)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| match result {
                    Ok(updated_tracks) => {
                        let count = updated_tracks.len();
                        view.reload_library_and_active_track(Some(&updated_tracks), cx);
                        view.show_notice(
                            format!("Album cover updated across {count} track(s)"),
                            cx,
                        );
                    }
                    Err(err) => {
                        view.show_notice(format!("Cover update failed: {err}"), cx);
                    }
                });
            }
        })
        .detach();
    }

    // --- Phase 5: Options Drawer, 10-Band EQ, Modals & Drag & Drop ---

    fn reload_library_and_active_track(
        &mut self,
        updated_tracks: Option<&[Track]>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(tracks) = self.core.db.get_all_tracks() {
            self.total_library_tracks = tracks.len();
            self.search.update_library(tracks);
        }
        if let Ok(folders) = self.core.db.get_folders() {
            self.folders_count = folders.len();
            if let Some(ActiveModal::Folders(ref mut m)) = self.active_modal {
                m.folders = folders;
            }
        }
        if let Some(list) = updated_tracks {
            if !list.is_empty() {
                let _ = self
                    .core
                    .audio
                    .send(AudioCommand::RefreshTracksMetadata(list.to_vec()));
            }
        }
        if let Some(cur_id) = self.playback.current_track.as_ref().map(|t| t.id) {
            let fresh_opt = updated_tracks
                .and_then(|list| list.iter().find(|t| t.id == cur_id).cloned())
                .or_else(|| self.core.db.get_track_by_id(cur_id).ok().flatten());
            if let Some(fresh) = fresh_opt {
                self.playback.current_track = Some(fresh.clone());
                self.core.media_bridge.sync_state(&self.playback);
                if updated_tracks.is_none() {
                    let _ = self
                        .core
                        .audio
                        .send(AudioCommand::RefreshTrackMetadata(Box::new(fresh.clone())));
                }
                self.on_track_changed(fresh, cx);
            }
        }
        cx.notify();
    }

    pub fn open_options_drawer(&mut self, cx: &mut Context<Self>) {
        self.cancel_options_close();
        if self.active_modal.is_some() || self.search.is_open {
            return;
        }
        if !self.options_open {
            self.options_open = true;
            if let Ok(st) = self.core.db.get_lastfm_status() {
                self.lastfm_status = st;
            }
            cx.notify();
        }
    }

    pub fn close_options_drawer(&mut self, cx: &mut Context<Self>) {
        self.cancel_options_close();
        if self.options_open {
            self.options_open = false;
            self.dragging_eq_band = None;
            self.dragging_rotate_slider = false;
            cx.notify();
        }
    }

    pub fn toggle_options_drawer(&mut self, cx: &mut Context<Self>) {
        self.cancel_options_close();
        if self.options_open {
            self.options_open = false;
        } else {
            self.search.close_and_clear();
            self.active_modal = None;
            self.text_menu = None;
            self.options_open = true;
            if let Ok(st) = self.core.db.get_lastfm_status() {
                self.lastfm_status = st;
            }
        }
        cx.notify();
    }

    pub fn cancel_options_close(&mut self) {
        self.pending_options_close = None;
    }

    pub fn schedule_options_close(&mut self, cx: &mut Context<Self>) {
        self.pending_options_close = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.pending_options_close = None;
                    if view.dragging_eq_band.is_none() && !view.dragging_rotate_slider {
                        view.options_open = false;
                        cx.notify();
                    }
                });
            },
        ));
    }

    pub fn toggle_photo_auto_rotate(&mut self, cx: &mut Context<Self>) {
        self.photo_rotate_enabled = !self.photo_rotate_enabled;
        self.last_photo_rotate_at = Instant::now();
        let _ = self.core.db.set_ui_setting(
            "photo-rotate-enabled",
            if self.photo_rotate_enabled {
                "true"
            } else {
                "false"
            },
        );
        cx.notify();
    }

    pub fn update_rotate_secs_from_x(
        &mut self,
        mouse_x: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (track_left, track_width) = self.options_bounds.rotate_track_x().unwrap_or_else(|| {
            let vw = f32::from(window.viewport_size().width).max(OPTIONS_DRAWER_WIDTH);
            (
                vw - OPTIONS_DRAWER_WIDTH + 22.0,
                (OPTIONS_DRAWER_WIDTH - 44.0).max(40.0),
            )
        });
        let ratio = (mouse_x - track_left) / track_width.max(1.0);
        let secs = x_ratio_to_rotate_secs(ratio);
        if secs != self.photo_rotate_secs {
            self.photo_rotate_secs = secs;
            let db = Arc::clone(&self.core.db);
            let value = secs.to_string();
            self.pending_rotate_secs_save = Some(cx.spawn(
                async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    cx.background_executor()
                        .spawn(async move {
                            let _ = db.set_ui_setting("photo-rotate-secs", &value);
                        })
                        .await;
                },
            ));
            cx.notify();
        }
    }

    pub fn prompt_add_custom_photo(&mut self, is_album: bool, cx: &mut Context<Self>) {
        let Some(track) = self.playback.current_track.clone() else {
            return;
        };
        let track_id = track.id;
        let core = Arc::clone(&self.core);
        let title = if is_album {
            "Select Album Photo"
        } else {
            "Select Artist Photo"
        };
        let (tx, rx) = async_channel::bounded::<Option<Result<Vec<String>, String>>>(1);
        thread::spawn(move || {
            let Some(picked) = dialogs::pick_image_file_blocking(title) else {
                let _ = tx.send_blocking(None);
                return;
            };
            let Some(path_str) = picked.to_str() else {
                let _ = tx.send_blocking(Some(Err("Invalid file path".to_string())));
                return;
            };
            let album_opt = if is_album {
                Some(track.album.as_str())
            } else {
                None
            };
            let res = core
                .photo_repo
                .add_custom_photo(&track.artist, album_opt, path_str);
            let _ = tx.send_blocking(Some(res));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Some(result)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| match result {
                    Ok(photos) => {
                        if view.active_track_id == Some(track_id) {
                            if let Some(ref mut info) = view.lastfm_info {
                                info.artist_photos = photos.clone();
                            }
                            if !photos.is_empty() {
                                view.artist_photo_index = photos.len() - 1;
                                view.load_artist_photo_async(
                                    photos[view.artist_photo_index].clone(),
                                    cx,
                                );
                            }
                        }
                        view.show_notice(
                            if is_album {
                                "Album photo added"
                            } else {
                                "Artist photo added"
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        view.show_notice(format!("Photo add failed: {err}"), cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn cycle_stage_font_family(&mut self, delta: isize, cx: &mut Context<Self>) {
        let available: Vec<_> = GENERATED_FONTS
            .iter()
            .filter(|f| !self.deleted_fonts.contains(f.id))
            .collect();
        if available.is_empty() {
            return;
        }
        let active_fid = self.active_font_pair().0.to_string();
        let cur = available
            .iter()
            .position(|f| f.id == active_fid)
            .unwrap_or(0);
        let len = available.len() as isize;
        let next = ((cur as isize + delta).rem_euclid(len)) as usize;
        let font = available[next];
        self.commit_font_and_close(font.id, font.default_variant_id, cx);
    }

    pub fn cycle_stage_font_variant(&mut self, delta: isize, cx: &mut Context<Self>) {
        let (font, variant) = resolve_font_variant(
            &self.committed_font_id,
            Some(&self.committed_variant_id),
        );
        if font.variants.is_empty() {
            return;
        }
        let cur = font
            .variants
            .iter()
            .position(|v| v.id == variant.id)
            .unwrap_or(0);
        let len = font.variants.len() as isize;
        let next = ((cur as isize + delta).rem_euclid(len)) as usize;
        let next_var = &font.variants[next];
        self.commit_font_and_close(font.id, next_var.id, cx);
    }

    pub fn update_eq_band_from_y(
        &mut self,
        band: usize,
        mouse_y: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if band >= 10 {
            return;
        }
        let (track_top, track_height) = self.options_bounds.eq_band_y(band).unwrap_or_else(|| {
            let vh = f32::from(window.viewport_size().height).max(600.0);
            let track_bottom = vh - 68.0;
            ((track_bottom - EQ_SLIDER_HEIGHT).max(200.0), EQ_SLIDER_HEIGHT)
        });
        let ratio = (mouse_y - track_top) / track_height.max(1.0);
        let db = y_ratio_to_eq_db(ratio);

        if (self.dsp_settings.eq.bands[band] - db).abs() >= 0.05 {
            self.dsp_settings.eq.enabled = true;
            self.dsp_settings.eq.bands[band] = db;
            self.apply_dsp_settings(cx);
        }
    }

    pub fn reset_equalizer(&mut self, cx: &mut Context<Self>) {
        self.dsp_settings.eq.enabled = true;
        self.dsp_settings.eq.bands = [0.0; 10];
        self.apply_dsp_settings(cx);
        self.show_notice("Equalizer reset to flat (0 dB)", cx);
    }

    fn apply_dsp_settings(&mut self, cx: &mut Context<Self>) {
        let next = self.dsp_settings.clone();
        // AudioEngine persists DSP settings off-thread via its coalescing PersistWorker.
        let _ = self
            .core
            .audio
            .send(AudioCommand::UpdateDspSettings(next));
        cx.notify();
    }

    pub fn open_folders_modal(&mut self, cx: &mut Context<Self>) {
        self.close_options_drawer(cx);
        self.search.close_and_clear();
        let folders = self.core.db.get_folders().unwrap_or_default();
        self.folders_count = folders.len();
        self.active_modal = Some(ActiveModal::Folders(FoldersModalState {
            folders,
            busy: self.scan_progress.is_some(),
            status_message: None,
        }));
        cx.notify();
    }

    pub fn prompt_add_library_folder(&mut self, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<Option<Result<String, String>>>(1);
        thread::spawn(move || {
            let Some(picked) = dialogs::pick_folder_blocking("Select Music Folder") else {
                let _ = tx.send_blocking(None);
                return;
            };
            let Some(path_str) = picked.to_str() else {
                let _ = tx.send_blocking(Some(Err("Invalid folder path".to_string())));
                return;
            };
            let res = core
                .db
                .add_folder(path_str)
                .map(|_| path_str.to_string())
                .map_err(|e| e.to_string());
            let _ = tx.send_blocking(Some(res));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Some(result)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| match result {
                    Ok(added_path) => {
                        view.core.watcher.refresh_folders();
                        if let Ok(folders) = view.core.db.get_folders() {
                            view.folders_count = folders.len();
                            if let Some(ActiveModal::Folders(ref mut m)) = view.active_modal {
                                m.folders = folders;
                                m.status_message = Some(format!("Added folder: {added_path}"));
                            }
                        }
                        view.trigger_library_rescan(cx);
                    }
                    Err(err) => {
                        if let Some(ActiveModal::Folders(ref mut m)) = view.active_modal {
                            m.status_message = Some(format!("Failed to add folder: {err}"));
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn remove_library_folder(&mut self, folder_id: i64, cx: &mut Context<Self>) {
        if let Err(err) = self.core.db.remove_folder(folder_id) {
            if let Some(ActiveModal::Folders(ref mut m)) = self.active_modal {
                m.status_message = Some(format!("Remove failed: {err}"));
            }
            cx.notify();
            return;
        }
        self.core.watcher.refresh_folders();
        self.reload_library_and_active_track(None, cx);
        if let Some(ActiveModal::Folders(ref mut m)) = self.active_modal {
            m.status_message = Some("Folder removed from library".to_string());
        }
        cx.notify();
    }

    pub fn trigger_library_rescan(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveModal::Folders(ref mut m)) = self.active_modal {
            m.busy = true;
            m.status_message = Some("Scanning music folders...".to_string());
        }
        let core = Arc::clone(&self.core);
        let (err_tx, err_rx) = async_channel::bounded::<String>(1);
        thread::Builder::new()
            .name("manual-library-scan".to_string())
            .spawn(move || {
                match library::scan_all_folders(
                    Some(&core.event_tx),
                    &core.db,
                    &core.paths.covers_dir,
                ) {
                    Ok(res) => {
                        let _ = core
                            .event_tx
                            .send_blocking(BackendEvent::LibraryUpdated(res));
                    }
                    Err(err) => {
                        let _ = err_tx.send_blocking(err);
                    }
                }
            })
            .ok();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(err) = err_rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.scan_progress = None;
                    if let Some(ActiveModal::Folders(ref mut m)) = view.active_modal {
                        m.busy = false;
                        m.status_message = Some(format!("Scan failed: {err}"));
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn open_lastfm_modal(&mut self, cx: &mut Context<Self>) {
        self.close_options_drawer(cx);
        self.search.close_and_clear();
        let cfg = self.core.db.load_lastfm_config().unwrap_or_default();
        if let Ok(st) = self.core.db.get_lastfm_status() {
            self.lastfm_status = st;
        }
        self.active_modal = Some(ActiveModal::LastFm(LastFmModalState::from_config(cfg)));
        cx.notify();
    }

    pub fn save_lastfm_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(ActiveModal::LastFm(ref mut st)) = self.active_modal else {
            return;
        };
        if st.busy {
            return;
        }
        let existing = self.core.db.load_lastfm_config().unwrap_or_default();
        let next = LastFmConfig {
            api_key: st.api_key.trim().to_string(),
            api_secret: st.api_secret.trim().to_string(),
            session_key: existing.session_key,
            username: st.username.trim().to_string(),
        };
        match self.core.db.save_lastfm_config(&next) {
            Ok(()) => {
                if let Ok(status) = self.core.db.get_lastfm_status() {
                    self.lastfm_status = status;
                }
                st.feedback = Some((false, "Last.fm credentials saved.".to_string()));
            }
            Err(err) => {
                st.feedback = Some((true, format!("Save failed: {err}")));
            }
        }
        cx.notify();
    }

    pub fn start_lastfm_auth(&mut self, cx: &mut Context<Self>) {
        let Some(ActiveModal::LastFm(ref mut st)) = self.active_modal else {
            return;
        };
        if st.busy {
            return;
        }
        let key = st.api_key.trim().to_string();
        let secret = st.api_secret.trim().to_string();
        st.busy = true;
        st.feedback = Some((false, "Requesting Last.fm authorization token...".to_string()));
        cx.notify();

        let (tx, rx) = async_channel::bounded::<Result<lastfm::LastFmAuthStart, String>>(1);
        thread::spawn(move || {
            let _ = tx.send_blocking(lastfm::start_auth(&key, &secret));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if let Some(ActiveModal::LastFm(ref mut st)) = view.active_modal {
                        st.busy = false;
                        match res {
                            Ok(auth) => {
                                st.pending_token = Some(auth.token);
                                st.feedback = Some((
                                    false,
                                    "Browser opened. Approve access on Last.fm, then click 'Complete Auth'.".to_string(),
                                ));
                            }
                            Err(err) => {
                                st.feedback = Some((true, err));
                            }
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn complete_lastfm_auth(&mut self, cx: &mut Context<Self>) {
        let Some(ActiveModal::LastFm(ref mut st)) = self.active_modal else {
            return;
        };
        if st.busy {
            return;
        }
        let Some(token) = st.pending_token.clone() else {
            return;
        };
        let key = st.api_key.trim().to_string();
        let secret = st.api_secret.trim().to_string();
        st.busy = true;
        st.feedback = Some((false, "Completing Last.fm session...".to_string()));
        cx.notify();

        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<Result<String, String>>(1);
        thread::spawn(move || {
            let res = lastfm::complete_auth(&key, &secret, &token).and_then(|(sk, user)| {
                let cfg = LastFmConfig {
                    api_key: key,
                    api_secret: secret,
                    session_key: sk,
                    username: user.clone(),
                };
                core.db
                    .save_lastfm_config(&cfg)
                    .map_err(|e| e.to_string())?;
                Ok(user)
            });
            let _ = tx.send_blocking(res);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if let Ok(status) = view.core.db.get_lastfm_status() {
                        view.lastfm_status = status;
                    }
                    if let Some(ActiveModal::LastFm(ref mut st)) = view.active_modal {
                        st.busy = false;
                        match res {
                            Ok(user) => {
                                st.username = user.clone();
                                st.pending_token = None;
                                st.feedback = Some((
                                    false,
                                    format!("Connected as @{user}! Scrobbling & Love enabled."),
                                ));
                            }
                            Err(err) => {
                                st.feedback = Some((true, err));
                            }
                        }
                    }
                    if let Some(track) = view.playback.current_track.clone() {
                        view.refresh_lastfm_only(track, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn sync_lastfm_rankings(&mut self, cx: &mut Context<Self>) {
        let Some(ActiveModal::LastFm(ref mut st)) = self.active_modal else {
            return;
        };
        if st.busy {
            return;
        }
        st.busy = true;
        st.feedback = Some((false, "Syncing all-time artist rankings...".to_string()));
        cx.notify();

        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<Result<usize, String>>(1);
        thread::spawn(move || {
            let res = core
                .db
                .load_lastfm_config()
                .map_err(|e| e.to_string())
                .and_then(|cfg| lastfm::sync_top_artists(&core.db, &cfg));
            let _ = tx.send_blocking(res);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if let Ok(status) = view.core.db.get_lastfm_status() {
                        view.lastfm_status = status;
                    }
                    if let Some(ActiveModal::LastFm(ref mut st)) = view.active_modal {
                        st.busy = false;
                        match res {
                            Ok(count) => {
                                st.feedback = Some((
                                    false,
                                    format!("Synced {count} all-time ranked artists!"),
                                ));
                            }
                            Err(err) => {
                                st.feedback = Some((true, err));
                            }
                        }
                    }
                    if let Some(track) = view.playback.current_track.clone() {
                        view.refresh_lastfm_only(track, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn disconnect_lastfm(&mut self, cx: &mut Context<Self>) {
        let _ = self.core.db.clear_lastfm_session();
        if let Ok(status) = self.core.db.get_lastfm_status() {
            self.lastfm_status = status;
        }
        if let Some(ActiveModal::LastFm(ref mut st)) = self.active_modal {
            st.pending_token = None;
            st.username.clear();
            st.feedback = Some((false, "Last.fm session disconnected.".to_string()));
        }
        cx.notify();
    }

    pub fn open_tag_editor_modal(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback.current_track.clone() else {
            self.show_notice("No active track to edit", cx);
            return;
        };
        self.close_options_drawer(cx);
        self.search.close_and_clear();
        self.text_menu = None;
        self.photo_menu = None;
        self.active_modal = Some(ActiveModal::TagEditor(TagEditorModalState::from_track(
            &track,
        )));
        cx.notify();
    }

    pub fn prompt_tag_editor_cover(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded::<Option<String>>(1);
        thread::spawn(move || {
            let picked = dialogs::pick_image_file_blocking("Select Track Cover Image")
                .and_then(|p| p.to_str().map(str::to_string));
            let _ = tx.send_blocking(picked);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Some(path)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if let Some(ActiveModal::TagEditor(ref mut st)) = view.active_modal {
                        st.cover_file_path = Some(path);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn submit_tag_editor(&mut self, apply_to_album: bool, cx: &mut Context<Self>) {
        let Some(ActiveModal::TagEditor(ref mut st)) = self.active_modal else {
            return;
        };
        if st.saving {
            return;
        }
        let update = match st.to_update(apply_to_album) {
            Ok(u) => u,
            Err(err) => {
                st.error = Some(err);
                cx.notify();
                return;
            }
        };
        st.saving = true;
        st.error = None;
        st.success_notice = None;
        cx.notify();

        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<Result<tag_editor::AlbumTagUpdateResult, String>>(1);
        thread::spawn(move || {
            let res = tag_editor::write_track_tags(&core.db, &core.paths.covers_dir, &update);
            let _ = tx.send_blocking(res);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update(cx, |view, cx| match res {
                    Ok(summary) => {
                        view.reload_library_and_active_track(Some(&summary.updated_tracks), cx);
                        let msg = if apply_to_album {
                            if summary.cover_updated {
                                format!(
                                    "Updated tags, album metadata (Artist, Album Artist, Album, Year, Genre, Location) and Cover across all {} track(s) in this album.",
                                    summary.album_tracks_updated
                                )
                            } else {
                                format!(
                                    "Updated tags and album metadata (Artist, Album Artist, Album, Year, Genre, Location) across all {} track(s) in this album.",
                                    summary.album_tracks_updated
                                )
                            }
                        } else if summary.cover_updated {
                            "Updated tags and Cover for this track only.".to_string()
                        } else {
                            "Updated tags for this track only.".to_string()
                        };
                        if let Some(ActiveModal::TagEditor(ref mut st)) = view.active_modal {
                            st.saving = false;
                            st.cover_file_path = None;
                            st.error = None;
                            st.success_notice = Some(msg.clone());
                        }
                        view.show_notice(msg, cx);
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(ActiveModal::TagEditor(ref mut st)) = view.active_modal {
                            st.saving = false;
                            st.error = Some(err);
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn open_hotkeys_modal(&mut self, cx: &mut Context<Self>) {
        self.close_options_drawer(cx);
        self.search.close_and_clear();
        self.text_menu = None;
        self.active_modal = Some(ActiveModal::Hotkeys);
        cx.notify();
    }

    pub fn prompt_choose_photo_folder(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded::<Option<std::path::PathBuf>>(1);
        thread::spawn(move || {
            let picked = dialogs::pick_folder_blocking("Select Artist & Album Photos Folder");
            let _ = tx.send_blocking(picked);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Some(folder)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    let path_str = folder.to_string_lossy().into_owned();
                    view.core.photo_repo.set_primary_root(folder);
                    view.core.photo_repo.set_live_writes_enabled(true);
                    view.active_photo_dir = path_str.clone();
                    let _ = view.core.db.set_ui_setting("photo-custom-dir", &path_str);
                    let _ = view.core.db.set_ui_setting("photo-live-0pics", "true");
                    if let Some(track) = view.playback.current_track.clone() {
                        view.last_artist_album_key = None;
                        view.on_track_changed(track, cx);
                    }
                    view.show_notice(format!("Photo folder set to: {path_str}"), cx);
                });
            }
        })
        .detach();
    }

    pub fn reset_photo_folder_to_default(&mut self, cx: &mut Context<Self>) {
        let default_dir = self.core.paths.default_photos_dir.clone();
        let path_str = default_dir.to_string_lossy().into_owned();
        self.core.photo_repo.set_primary_root(default_dir);
        self.core.photo_repo.set_live_writes_enabled(true);
        self.active_photo_dir = path_str.clone();
        let _ = self.core.db.set_ui_setting("photo-custom-dir", "");
        let _ = self.core.db.set_ui_setting("photo-live-0pics", "true");
        if let Some(track) = self.playback.current_track.clone() {
            self.last_artist_album_key = None;
            self.on_track_changed(track, cx);
        }
        self.show_notice(format!("Photo folder reset to default: {path_str}"), cx);
    }

    pub fn set_current_photo_as_artist_default(&mut self, cx: &mut Context<Self>) {
        let Some(artist) = self.playback.current_track.as_ref().map(|t| t.artist.clone()) else {
            self.photo_menu = None;
            cx.notify();
            return;
        };
        let Some(current_rel) = self.current_photo_rel() else {
            self.photo_menu = None;
            cx.notify();
            return;
        };
        let _ = self.core.db.set_default_artist_photo(&artist, &current_rel);
        self.saved_default_photo = Some(current_rel.clone());
        if let Some(ref mut info) = self.lastfm_info {
            if let Some(pos) = info.artist_photos.iter().position(|p| p == &current_rel) {
                if pos > 0 {
                    let chosen = info.artist_photos.remove(pos);
                    info.artist_photos.insert(0, chosen);
                }
            }
            self.artist_photo_index = 0;
        }
        self.photo_menu = None;
        self.show_notice(format!("Default photo saved for {artist}"), cx);
    }

    pub fn handle_delete_current_photo_click(&mut self, cx: &mut Context<Self>) {
        let Some(current_rel) = self.current_photo_rel() else {
            self.photo_menu = None;
            cx.notify();
            return;
        };
        let confirmed = self
            .photo_menu
            .as_ref()
            .is_some_and(|m| m.confirm_delete_rel.as_deref() == Some(current_rel.as_str()));
        if !confirmed {
            if let Some(ref mut m) = self.photo_menu {
                m.confirm_delete_rel = Some(current_rel);
            }
            cx.notify();
            return;
        }

        self.photo_menu = None;

        match self.core.photo_repo.delete_photo_permanently(&current_rel) {
            Ok(_) => {
                if self.saved_default_photo.as_deref() == Some(current_rel.as_str()) {
                    self.saved_default_photo = None;
                }
                if let Some(ref mut info) = self.lastfm_info {
                    info.artist_photos.retain(|p| p != &current_rel);
                    if info.artist_photos.is_empty() {
                        self.artist_photo_index = 0;
                        self.photo_transition.set_photo(None, None);
                    } else {
                        self.artist_photo_index %= info.artist_photos.len();
                        let next_rel = info.artist_photos[self.artist_photo_index].clone();
                        self.load_artist_photo_async(next_rel, cx);
                    }
                }
                self.show_notice("Photo permanently deleted from disk", cx);
            }
            Err(err) => {
                self.show_notice(format!("Delete failed: {err}"), cx);
            }
        }
    }

    pub fn set_current_font_as_artist_default(&mut self, cx: &mut Context<Self>) {
        let Some(artist) = self.playback.current_track.as_ref().map(|t| t.artist.clone()) else {
            self.close_text_context_menu(cx);
            return;
        };
        let (fid, vid) = {
            let (f, v) = self.active_font_pair();
            (f.to_string(), v.to_string())
        };
        let _ = self.core.db.set_default_artist_font(&artist, &fid, &vid);
        self.active_artist_font = Some((fid.clone(), vid.clone()));
        self.close_text_context_menu(cx);
        let (spec, _) = resolve_font_variant(&fid, Some(&vid));
        self.show_notice(
            format!("Default font for {artist}: {}", spec.label),
            cx,
        );
    }

    pub fn handle_delete_current_font_click(&mut self, cx: &mut Context<Self>) {
        let target_fid = self.active_font_pair().0.to_string();
        if is_protected_ui_font(&target_fid) {
            self.close_text_context_menu(cx);
            self.show_notice("Cannot delete the fixed UI font (Alegreya Sans)", cx);
            return;
        }

        let confirmed = self
            .text_menu
            .as_ref()
            .is_some_and(|m| m.confirm_delete_font_id.as_deref() == Some(target_fid.as_str()));
        if !confirmed {
            if let Some(ref mut m) = self.text_menu {
                m.confirm_delete_font_id = Some(target_fid);
            }
            cx.notify();
            return;
        }

        let remaining_after = GENERATED_FONTS
            .iter()
            .filter(|f| f.id != target_fid && !self.deleted_fonts.contains(f.id))
            .count();
        if remaining_after == 0 {
            self.close_text_context_menu(cx);
            self.show_notice("Cannot delete the last remaining font", cx);
            return;
        }

        match delete_font_permanently(&target_fid) {
            Ok(_) => {
                if let Ok(updated_deleted) = self.core.db.add_deleted_font(&target_fid) {
                    self.deleted_fonts = updated_deleted.into_iter().collect();
                } else {
                    self.deleted_fonts.insert(target_fid.clone());
                }

                // Switch away to the first available non-deleted font
                if let Some(fallback) = GENERATED_FONTS
                    .iter()
                    .find(|f| !self.deleted_fonts.contains(f.id))
                {
                    if self.committed_font_id == target_fid {
                        self.committed_font_id = fallback.id.to_string();
                        self.committed_variant_id = fallback.default_variant_id.to_string();
                        let _ = self
                            .core
                            .db
                            .set_ui_setting("font-family", &self.committed_font_id);
                        let _ = self
                            .core
                            .db
                            .set_ui_setting("font-variant", &self.committed_variant_id);
                    }
                    if self
                        .active_artist_font
                        .as_ref()
                        .is_some_and(|(f, _)| f == &target_fid)
                    {
                        self.active_artist_font = None;
                    }
                }
                self.close_text_context_menu(cx);
                self.show_notice(
                    format!("Font '{target_fid}' permanently deleted from storage"),
                    cx,
                );
            }
            Err(err) => {
                self.close_text_context_menu(cx);
                self.show_notice(format!("Font delete failed: {err}"), cx);
            }
        }
    }

    fn current_photo_rel(&self) -> Option<String> {
        let info = self.lastfm_info.as_ref()?;
        if info.artist_photos.is_empty() {
            return None;
        }
        let idx = self.artist_photo_index % info.artist_photos.len();
        info.artist_photos.get(idx).cloned()
    }

    pub fn trigger_legacy_db_import(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveModal::Folders(ref mut m)) = self.active_modal {
            m.busy = true;
            m.status_message =
                Some("Importing read-only snapshot from legacy Tauri library.sqlite...".to_string());
        }
        cx.notify();

        let core = Arc::clone(&self.core);
        let (tx, rx) =
            async_channel::bounded::<Result<crate::backend::db::LegacyImportReport, String>>(1);
        thread::spawn(move || {
            let res = match core.paths.legacy_tauri_db_path.as_ref() {
                Some(legacy_db) => core.db.import_legacy_snapshot_readonly(
                    legacy_db,
                    core.paths.legacy_tauri_covers_dir.as_deref(),
                    &core.paths.covers_dir,
                ),
                None => Err("Legacy Tauri snapshot import is only available on Linux.".to_string()),
            };
            let _ = tx.send_blocking(res);
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update(cx, |view, cx| match res {
                    Ok(rep) => {
                        view.core.watcher.refresh_folders();
                        view.reload_library_and_active_track(None, cx);
                        if let Ok(st) = view.core.db.get_lastfm_status() {
                            view.lastfm_status = st;
                        }
                        let msg = format!(
                            "Read-only import complete: {} folders, {} tracks, {} covers, {} rankings",
                            rep.imported_folders,
                            rep.imported_tracks,
                            rep.copied_covers,
                            rep.imported_rankings
                        );
                        if let Some(ActiveModal::Folders(ref mut m)) = view.active_modal {
                            m.busy = false;
                            m.status_message = Some(msg.clone());
                        }
                        view.show_notice(msg, cx);
                    }
                    Err(err) => {
                        if let Some(ActiveModal::Folders(ref mut m)) = view.active_modal {
                            m.busy = false;
                            m.status_message = Some(format!("Import failed: {err}"));
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn handle_dropped_external_paths(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let mut raw_paths: Vec<std::path::PathBuf> = paths.paths().to_vec();
        if raw_paths.is_empty() {
            // Fallback for GTK/Nemo sending UTF8_STRING / text/plain raw paths on X11 XDnD
            raw_paths = read_dropped_paths_fallback();
        }
        if raw_paths.is_empty() {
            return;
        }
        let core = Arc::clone(&self.core);
        let (tx, rx) = async_channel::bounded::<(usize, Vec<Track>)>(1);
        thread::spawn(move || {
            let mut added_folders = 0usize;
            let mut loose_files = Vec::new();
            for p in raw_paths {
                if p.is_dir() {
                    if let Some(s) = p.to_str() {
                        if core.db.add_folder(s).is_ok() {
                            added_folders += 1;
                        }
                    }
                } else if p.is_file() && library::is_supported_audio(&p) {
                    if let Some(s) = p.to_str() {
                        loose_files.push(s.to_string());
                    }
                }
            }
            if added_folders > 0 {
                core.watcher.refresh_folders();
                if let Ok(res) = library::scan_all_folders(
                    Some(&core.event_tx),
                    &core.db,
                    &core.paths.covers_dir,
                ) {
                    let _ = core
                        .event_tx
                        .send_blocking(BackendEvent::LibraryUpdated(res));
                }
            }
            let dropped_tracks = if !loose_files.is_empty() {
                library::index_loose_files(&core.db, &core.paths.covers_dir, &loose_files)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let _ = tx.send_blocking((added_folders, dropped_tracks));
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok((added_folders, dropped_tracks)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    if added_folders > 0 || !dropped_tracks.is_empty() {
                        view.reload_library_and_active_track(None, cx);
                    }
                    if !dropped_tracks.is_empty() {
                        let count = dropped_tracks.len();
                        view.search.close_and_clear();
                        let _ = view.core.audio.send(AudioCommand::PlayQueue {
                            tracks: dropped_tracks,
                            start_index: 0,
                            start_position_secs: 0.0,
                            auto_play: true,
                        });
                        view.show_notice(format!("Playing {count} dropped track(s)"), cx);
                    } else if added_folders > 0 {
                        view.show_notice(
                            format!("Added {added_folders} dropped folder(s) to library"),
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    // --- Hero Block & Typography Context Menu Methods ---

    pub fn begin_hero_drag(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_menu.is_some() {
            self.close_text_context_menu(cx);
        }
        self.hero_drag = Some(HeroDragGesture {
            start_x: f32::from(event.position.x),
            start_y: f32::from(event.position.y),
            start_offset: self.hero_offset,
            dragged: false,
        });
    }

    pub fn adjust_hero_scale(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.hero_scale = clamp_hero_scale(self.hero_scale + delta);
        let db = Arc::clone(&self.core.db);
        let formatted = format!("{:.2}", self.hero_scale);
        self.pending_hero_scale_save = Some(cx.spawn(
            async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                cx.background_executor()
                    .spawn(async move {
                        let _ = db.set_ui_setting("hero-scale", &formatted);
                    })
                    .await;
            },
        ));
        cx.notify();
    }

    pub fn preview_hero_align(&mut self, align: Option<HeroTextAlign>, cx: &mut Context<Self>) {
        self.preview_align = align;
        cx.notify();
    }

    pub fn set_hero_align(&mut self, align: HeroTextAlign, cx: &mut Context<Self>) {
        self.hero_align = align;
        self.preview_align = None;
        let _ = self.core.db.set_ui_setting("hero-align", align.as_str());
        self.close_text_context_menu(cx);
    }

    pub fn open_text_context_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.photo_menu = None;
        self.preview_font = None;
        self.preview_align = None;
        self.text_menu = Some(TextContextMenuState::open_at(
            f32::from(pos.x),
            f32::from(pos.y),
        ));
        cx.notify();
    }

    pub fn close_text_context_menu(&mut self, cx: &mut Context<Self>) {
        self.text_menu = None;
        // Revert any uncommitted hover font or alignment preview!
        self.preview_font = None;
        self.preview_align = None;
        cx.notify();
    }

    pub fn set_context_menu_root(
        &mut self,
        section: Option<ContextMenuRootSection>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut menu) = self.text_menu {
            menu.active_root = section;
            if section != Some(ContextMenuRootSection::Font) {
                menu.hovered_font_id = None;
                self.preview_font = None;
            }
            if section != Some(ContextMenuRootSection::Align) {
                self.preview_align = None;
            }
            cx.notify();
        }
    }

    pub fn hover_context_menu_font(
        &mut self,
        font_id: &str,
        variant_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut menu) = self.text_menu {
            menu.hovered_font_id = Some(font_id.to_string());
        }
        self.preview_font = Some((font_id.to_string(), variant_id.to_string()));
        cx.notify();
    }

    pub fn preview_variant_only(
        &mut self,
        font_id: &str,
        variant_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.preview_font = Some((font_id.to_string(), variant_id.to_string()));
        cx.notify();
    }

    pub fn commit_font_and_close(
        &mut self,
        font_id: &str,
        variant_id: &str,
        cx: &mut Context<Self>,
    ) {
        let (f, v) = resolve_font_variant(font_id, Some(variant_id));
        self.committed_font_id = f.id.to_string();
        self.committed_variant_id = v.id.to_string();
        self.active_artist_font = None;
        self.preview_font = None;
        self.text_menu = None;
        let _ = self
            .core
            .db
            .set_ui_setting("font-family", &self.committed_font_id);
        let _ = self
            .core
            .db
            .set_ui_setting("font-variant", &self.committed_variant_id);
        cx.notify();
    }

    // --- Lyrics Panel Methods ---

    pub fn toggle_lyrics_visible(&mut self, cx: &mut Context<Self>) {
        self.lyrics_visible = !self.lyrics_visible;
        let _ = self.core.db.set_ui_setting(
            "lyrics-visible",
            if self.lyrics_visible { "true" } else { "false" },
        );
        cx.notify();
    }

    pub fn begin_lyrics_selection(
        &mut self,
        line_idx: usize,
        extend_shift: bool,
        cx: &mut Context<Self>,
    ) {
        if extend_shift {
            if let Some((anchor, _)) = self.lyrics_selection {
                self.lyrics_selection = Some((anchor, line_idx));
            } else {
                self.lyrics_selection = Some((line_idx, line_idx));
            }
        } else {
            self.lyrics_selection = Some((line_idx, line_idx));
        }
        self.is_selecting_lyrics = true;
        cx.notify();
    }

    pub fn extend_lyrics_selection_on_drag(&mut self, line_idx: usize, cx: &mut Context<Self>) {
        if !self.is_selecting_lyrics {
            return;
        }
        if let Some((anchor, cur)) = self.lyrics_selection {
            if cur != line_idx {
                self.lyrics_selection = Some((anchor, line_idx));
                cx.notify();
            }
        }
    }

    fn copy_selected_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(ref lyrics) = self.lyrics else {
            return;
        };
        let Some((a, b)) = self.lyrics_selection else {
            return;
        };
        if lyrics.lines.is_empty() {
            return;
        }
        let lo = a.min(b).min(lyrics.lines.len() - 1);
        let hi = a.max(b).min(lyrics.lines.len() - 1);
        let joined = lyrics.lines[lo..=hi]
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(joined));
            self.show_notice("Copied selected lyrics to clipboard", cx);
        }
    }

    // --- Bottom Progress Scrubber Methods ---

    fn position_to_progress(&self, pos: Point<Pixels>, window: &Window) -> (f64, f32) {
        let vw = f32::from(window.viewport_size().width).max(1.0);
        let ratio = (f32::from(pos.x) / vw).clamp(0.0, 1.0);
        let dur = self.playback.duration_secs.max(0.0);
        ((ratio as f64) * dur, ratio)
    }

    pub fn update_progress_hover(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playback.duration_secs > 0.0 {
            self.hover_progress = Some(self.position_to_progress(pos, window));
            cx.notify();
        }
    }

    pub fn begin_progress_scrub(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playback.duration_secs <= 0.0 {
            return;
        }
        let (secs, ratio) = self.position_to_progress(pos, window);
        self.is_scrubbing = true;
        self.scrub_secs = Some(secs);
        self.hover_progress = Some((secs, ratio));
        cx.notify();
    }

    // --- Stage Pointer & Wheel Handlers ---

    fn handle_stage_left_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Safe focus guard: clicking an inactive window ONLY focuses it without pausing
        if !window.is_window_active()
            || !self.window_active
            || self.last_activated_at.elapsed() < Duration::from_millis(260)
        {
            return;
        }

        if self.text_menu.is_some() {
            self.close_text_context_menu(cx);
            return;
        }

        if self.photo_menu.is_some() {
            self.photo_menu = None;
            cx.notify();
            return;
        }

        if self.is_hero_selected {
            self.is_hero_selected = false;
            cx.notify();
            return;
        }

        if self.lyrics_selection.is_some() {
            self.lyrics_selection = None;
            cx.notify();
        }

        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        self.stage_gesture = Some(StageDragGesture {
            start_x: x,
            start_y: y,
            last_x: x,
            started_at: Instant::now(),
            start_intensity: self.smoke.controls.flash_intensity(),
            axis: None,
            dragged: false,
        });
    }

    fn handle_stage_right_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.is_open || self.active_modal.is_some() || self.options_open {
            return;
        }
        if self.playback.current_track.is_none() {
            return;
        }
        if self.text_menu.is_some() {
            self.close_text_context_menu(cx);
        }
        self.photo_menu = Some(PhotoContextMenuState::open_at(
            f32::from(event.position.x),
            f32::from(event.position.y),
        ));
        cx.notify();
    }

    fn handle_global_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        {
            const CLOSE_BTN_SIZE: f32 = 96.0;
            const CLOSE_BTN_MARGIN: f32 = 16.0;
            const CLOSE_BTN_PROXIMITY_RADIUS: f32 = CLOSE_BTN_SIZE * 2.0;

            let vp = window.viewport_size();
            let vw = f32::from(vp.width).max(1.0);
            let center_x = vw - CLOSE_BTN_MARGIN - CLOSE_BTN_SIZE * 0.5;
            let center_y = CLOSE_BTN_MARGIN + CLOSE_BTN_SIZE * 0.5;
            let mx = f32::from(event.position.x);
            let my = f32::from(event.position.y);
            let next_near = (mx - center_x).hypot(my - center_y) <= CLOSE_BTN_PROXIMITY_RADIUS;
            if next_near != self.close_btn_near {
                self.close_btn_near = next_near;
                cx.notify();
            }
        }

        if self.is_scrubbing {
            let (secs, ratio) = self.position_to_progress(event.position, window);
            self.scrub_secs = Some(secs);
            self.hover_progress = Some((secs, ratio));
            cx.notify();
            return;
        }

        if let Some(mut hd) = self.hero_drag {
            let cur_x = f32::from(event.position.x);
            let cur_y = f32::from(event.position.y);
            let dx = cur_x - hd.start_x;
            let dy = cur_y - hd.start_y;
            if dx.abs() >= 4.0 || dy.abs() >= 4.0 {
                hd.dragged = true;
            }
            if hd.dragged {
                let vp = window.viewport_size();
                let vw = f32::from(vp.width).max(1.0);
                let vh = f32::from(vp.height).max(1.0);
                self.hero_offset = HeroOffset {
                    x_vw: hd.start_offset.x_vw + (dx / vw) * 100.0,
                    y_vh: hd.start_offset.y_vh + (dy / vh) * 100.0,
                }
                .clamped();
                cx.notify();
            }
            self.hero_drag = Some(hd);
            return;
        }

        if let Some(mut sg) = self.stage_gesture {
            let cur_x = f32::from(event.position.x);
            let cur_y = f32::from(event.position.y);
            sg.last_x = cur_x;
            let dx = cur_x - sg.start_x;
            let dy = cur_y - sg.start_y;

            if sg.axis.is_none() && (dx.abs() >= 8.0 || dy.abs() >= 8.0) {
                sg.dragged = true;
                if dx.abs() > dy.abs() * 1.25 {
                    sg.axis = Some(StageDragAxis::HorizontalSwipe);
                } else {
                    sg.axis = Some(StageDragAxis::VerticalFlash);
                }
            }

            if sg.axis == Some(StageDragAxis::VerticalFlash) {
                let next_intensity = (sg.start_intensity - dy * 0.0065).clamp(0.0, 2.6);
                self.smoke.controls.set_flash_intensity(next_intensity);
                self.transient_notice = Some((
                    format!("Flash Intensity: {}%", (next_intensity * 100.0).round() as i32),
                    Instant::now(),
                ));
                cx.notify();
            }
            self.stage_gesture = Some(sg);
        }
    }

    fn handle_global_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dragging_eq_band.take().is_some() || self.dragging_rotate_slider {
            self.dragging_rotate_slider = false;
            cx.notify();
            return;
        }

        if self.is_selecting_lyrics {
            self.is_selecting_lyrics = false;
        }

        if self.is_scrubbing {
            self.is_scrubbing = false;
            let (secs, _) = self.position_to_progress(event.position, window);
            self.scrub_secs = None;
            if !self.is_progress_hovered {
                self.hover_progress = None;
            }
            let _ = self.core.audio.send(AudioCommand::Seek(secs));
            cx.notify();
            return;
        }

        if let Some(hd) = self.hero_drag.take() {
            if hd.dragged {
                let _ = self
                    .core
                    .db
                    .set_ui_setting("hero-offset", &self.hero_offset.serialize());
            } else {
                self.is_hero_selected = !self.is_hero_selected;
            }
            cx.notify();
            return;
        }

        if let Some(sg) = self.stage_gesture.take() {
            if sg.dragged {
                match sg.axis {
                    Some(StageDragAxis::HorizontalSwipe) => {
                        let dx = f32::from(event.position.x) - sg.start_x;
                        let elapsed = sg.started_at.elapsed().as_secs_f32().max(0.01);
                        let velocity = dx.abs() / elapsed;
                        // Fast horizontal swipe: >= 48px and either quick (<= 600ms) or fast (>= 180px/s)
                        if dx.abs() >= 48.0 && (elapsed <= 0.60 || velocity >= 180.0) {
                            if dx < 0.0 {
                                // Drag left -> Next photo
                                self.step_artist_photo(1, cx);
                            } else {
                                // Drag right -> Previous photo
                                self.step_artist_photo(-1, cx);
                            }
                        }
                    }
                    Some(StageDragAxis::VerticalFlash) | None => {
                        let _ = self.core.db.set_ui_setting(
                            "flash-intensity",
                            &format!("{:.3}", self.smoke.controls.flash_intensity()),
                        );
                        cx.notify();
                    }
                }
            } else if self.playback.current_track.is_some() {
                // Disambiguate single-click (Play/Pause) vs double-click (220ms -> Open Track Tag Editor)
                if self.pending_single_click_task.take().is_some() {
                    self.open_tag_editor_modal(cx);
                } else {
                    let audio = Arc::clone(&self.core.audio);
                    self.pending_single_click_task = Some(cx.spawn(
                        async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                            cx.background_executor()
                                .timer(Duration::from_millis(220))
                                .await;
                            let _ = this.update(cx, |view, _| {
                                view.pending_single_click_task = None;
                                let _ = audio.send(AudioCommand::TogglePause);
                            });
                        },
                    ));
                }
            }
        }
    }

    // --- Phase 4 Instant Search Selection & Keyboard Dispatch ---

    pub fn play_search_selection(
        &mut self,
        selected_track: Arc<Track>,
        custom_queue: Option<Arc<[Arc<Track>]>>,
        cx: &mut Context<Self>,
    ) {
        let queue_slice: &[Arc<Track>] = match custom_queue.as_deref() {
            Some(q) => q,
            None => &self.search.discography.nav_tracks,
        };
        let start_index = queue_slice
            .iter()
            .position(|t| t.id == selected_track.id)
            .unwrap_or(0);
        let safe_queue: Vec<Track> = if queue_slice.is_empty() {
            vec![(*selected_track).clone()]
        } else {
            queue_slice.iter().map(|t| (**t).clone()).collect()
        };
        let safe_index = start_index.min(safe_queue.len().saturating_sub(1));

        self.search.close_and_clear();
        let _ = self.core.audio.send(AudioCommand::PlayQueue {
            tracks: safe_queue,
            start_index: safe_index,
            start_position_secs: 0.0,
            auto_play: true,
        });
        cx.notify();
    }

    pub fn activate_selected_search_item(&mut self, cx: &mut Context<Self>) {
        if self.search.navigable_count() == 0 {
            return;
        }
        let idx = self.search.selected_index;
        match self.search.active_tab {
            BrowseTab::Discography => {
                if let Some(track) = self.search.discography.nav_tracks.get(idx).cloned() {
                    self.play_search_selection(track, None, cx);
                }
            }
            BrowseTab::Artists => {
                if let Some(artist) = self.search.groups.get(idx) {
                    let name = artist.name.clone();
                    self.search.set_query(name);
                    self.search.set_tab(BrowseTab::Discography);
                    cx.notify();
                }
            }
            BrowseTab::Albums => {
                if let Some(entry) = self.search.flat_albums.get(idx) {
                    if let Some(first) = entry.album.tracks.first().cloned() {
                        let q = Arc::clone(&entry.album.tracks);
                        self.play_search_selection(first, Some(q), cx);
                    }
                }
            }
        }
    }

    fn handle_stage_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_modal.is_some() {
            handle_modal_key_down(self, event, cx);
            return;
        }

        if self.search.is_open {
            handle_search_key_down(self, event, cx);
            return;
        }

        // Do not intercept typing while any context menu or Options drawer is open
        if self.text_menu.is_some() || self.photo_menu.is_some() || self.options_open {
            return;
        }

        let ks = &event.keystroke;
        if ks.modifiers.platform || (ks.modifiers.control && !ks.modifiers.alt) {
            return;
        }

        let text = ks.key_char.as_deref().unwrap_or(ks.key.as_str());
        if text == "/" {
            self.search.open_with_initial(Some(""));
            cx.notify();
            return;
        }

        // Pressing any Unicode letter (A-Z, accented letters, etc.) immediately opens Search
        if text.chars().count() == 1 && text.chars().next().is_some_and(|c| c.is_alphabetic()) {
            self.search.open_with_initial(Some(text));
            cx.notify();
        }
    }

    fn handle_stage_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.is_open
            || self.text_menu.is_some()
            || self.photo_menu.is_some()
            || self.active_modal.is_some()
            || self.options_open
        {
            return;
        }
        let dy = match event.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 40.0,
        };
        if dy.abs() < 0.001 {
            return;
        }
        // When Artist+Title Hero block is selected, mouse wheel scales its text size by 1% per detent
        if self.is_hero_selected {
            let step = if dy > 0.0 { 0.01 } else { -0.01 };
            self.adjust_hero_scale(step, cx);
            self.transient_notice = Some((
                format!("Text Size: {}%", (self.hero_scale * 100.0).round() as i32),
                Instant::now(),
            ));
            cx.notify();
            return;
        }
        let delta = if dy > 0.0 { 0.14 } else { -0.14 };
        let next = (self.smoke.controls.speed() + delta).clamp(0.15, 4.5);
        // Lock-free atomic update — zero UI thread blocking; smoke thread eases velocity smoothly
        self.smoke.controls.set_speed(next);
        self.transient_notice = Some((format!("Smoke Speed: {next:.2}x"), Instant::now()));

        // Debounce SQLite persistence off the UI thread (350 ms after last wheel tick)
        let db = Arc::clone(&self.core.db);
        let formatted = format!("{next:.3}");
        self.pending_smoke_speed_save = Some(cx.spawn(
            async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                cx.background_executor()
                    .spawn(async move {
                        let _ = db.set_ui_setting("smoke-speed", &formatted);
                    })
                    .await;
            },
        ));
        cx.notify();
    }

    fn active_font_pair(&self) -> (&str, &str) {
        if let Some((ref f, ref v)) = self.preview_font {
            (f.as_str(), v.as_str())
        } else if let Some((ref f, ref v)) = self.active_artist_font {
            (f.as_str(), v.as_str())
        } else {
            (
                self.committed_font_id.as_str(),
                self.committed_variant_id.as_str(),
            )
        }
    }
}

impl Render for ImmersiveStageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp = window.viewport_size();
        let vw = f32::from(vp.width).max(320.0);
        let vh = f32::from(vp.height).max(240.0);
        self.smoke.controls.set_viewport_size(vw, vh);

        // Clean up displaced GPU atlas textures (O(1) VRAM!)
        for old_cover in self.pending_cover_drops.drain(..) {
            let _ = window.drop_image(old_cover);
        }
        self.photo_transition.gc_atlas(window);
        self.search.thumbs.gc_atlas(window);

        if let Some(next_smoke) = self.smoke.controls.take_latest_frame() {
            if let Some(old_smoke) = self.current_smoke_frame.replace(next_smoke) {
                let _ = window.drop_image(old_smoke);
            }
        }

        // Expire transient toast notices after 1.6s
        if let Some((_, ts)) = self.transient_notice {
            if ts.elapsed() >= Duration::from_millis(1600) {
                self.transient_notice = None;
            }
        }

        // Continuous 60fps concert smoke + strobe/Ken Burns animation loop (paused while hidden in tray)
        if !self.window_hidden.load(Ordering::Relaxed) {
            window.request_animation_frame();
        }

        let (active_fid, active_vid) = self.active_font_pair();
        let (_, variant_spec) = resolve_font_variant(active_fid, Some(active_vid));
        let smoke_frame = self.current_smoke_frame.clone();
        let has_track = self.playback.current_track.is_some();
        let notice_opt = self.transient_notice.as_ref().map(|(m, _)| m.clone());

        let key_ctx = if self.active_modal.is_some() {
            "Modal"
        } else if self.search.is_open {
            "SearchOverlay"
        } else {
            "Stage"
        };
        let scan_pill_text = self.scan_progress.as_ref().map(|sp| {
            format!("Scanning library: {} / {} files", sp.scanned, sp.total)
        });
        let drop_view = cx.entity().clone();

        div()
            .id("immersive-stage-root")
            .key_context(key_ctx)
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x09090b))
            .text_color(rgb(0xf4f4f5))
            // Native external file & folder Drag & Drop (`can_drop_anywhere` bypasses gpui_ce_linux's 2x HiDPI XdndPosition coordinate mismatch)
            .on_drop_alt(
                DropListener::<ExternalPaths>::default()
                    .can_drop_anywhere(|_, _, _, _| true)
                    .on_drop(move |paths: &ExternalPaths, _, _, cx| {
                        drop_view.update(cx, |this, cx| {
                            this.handle_dropped_external_paths(paths, cx);
                        });
                    }),
            )
            // Instant A-Z / `/` opening, SearchOverlay & Modal keyboard navigation
            .on_key_down(cx.listener(Self::handle_stage_key_down))
            // Keyboard actions (strictly NO F11 or F12)
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| {
                window.toggle_fullscreen();
            }))
            .on_action(cx.listener(|this, _: &QuitApp, _, cx| {
                this.quitting.store(true, Ordering::Relaxed);
                cx.quit();
            }))
            .on_action(cx.listener(|this, _: &OpenSearch, _, cx| {
                if this.text_menu.is_some() {
                    this.close_text_context_menu(cx);
                }
                this.active_modal = None;
                this.close_options_drawer(cx);
                this.search.open_with_initial(None);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleOptions, _, cx| {
                this.toggle_options_drawer(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTagEditor, _, cx| {
                this.open_tag_editor_modal(cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePlayPause, _, _| {
                let _ = this.core.audio.send(AudioCommand::TogglePause);
            }))
            .on_action(cx.listener(|this, _: &NextTrack, _, _| {
                let _ = this.core.audio.send(AudioCommand::Next);
            }))
            .on_action(cx.listener(|this, _: &PreviousTrack, _, _| {
                let _ = this.core.audio.send(AudioCommand::Previous);
            }))
            .on_action(cx.listener(|this, _: &SeekForward, _, _| {
                if this.playback.current_track.is_some() {
                    let next = (this.playback.position_secs + 5.0).min(this.playback.duration_secs);
                    let _ = this.core.audio.send(AudioCommand::Seek(next));
                }
            }))
            .on_action(cx.listener(|this, _: &SeekBackward, _, _| {
                if this.playback.current_track.is_some() {
                    let prev = (this.playback.position_secs - 5.0).max(0.0);
                    let _ = this.core.audio.send(AudioCommand::Seek(prev));
                }
            }))
            .on_action(cx.listener(|this, _: &VolumeUp, _, cx| {
                let next = (this.playback.volume + 0.05).clamp(0.0, 1.0);
                let _ = this.core.audio.send(AudioCommand::SetVolume(next));
                this.show_notice(format!("Volume: {}%", (next * 100.0).round() as i32), cx);
            }))
            .on_action(cx.listener(|this, _: &VolumeDown, _, cx| {
                let next = (this.playback.volume - 0.05).clamp(0.0, 1.0);
                let _ = this.core.audio.send(AudioCommand::SetVolume(next));
                this.show_notice(format!("Volume: {}%", (next * 100.0).round() as i32), cx);
            }))
            .on_action(cx.listener(|this, _: &HeroScaleUp, _, cx| {
                if this.is_hero_selected {
                    this.adjust_hero_scale(0.08, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &HeroScaleDown, _, cx| {
                if this.is_hero_selected {
                    this.adjust_hero_scale(-0.08, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleMute, _, cx| {
                let next = !this.playback.muted;
                let _ = this.core.audio.send(AudioCommand::SetMuted(next));
                this.show_notice(if next { "Muted" } else { "Unmuted" }, cx);
            }))
            .on_action(cx.listener(|this, _: &NextArtistPhoto, _, cx| {
                this.step_artist_photo(1, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevArtistPhoto, _, cx| {
                this.step_artist_photo(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleLyrics, _, cx| {
                this.toggle_lyrics_visible(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleLoveTrack, _, cx| {
                this.toggle_love_current_track(cx);
            }))
            .on_action(cx.listener(|this, _: &CopySelectedLyrics, _, cx| {
                this.copy_selected_lyrics(cx);
            }))
            .on_action(cx.listener(|this, _: &EscapePressed, _, cx| {
                if this.text_menu.is_some() {
                    this.close_text_context_menu(cx);
                } else if this.photo_menu.is_some() {
                    this.photo_menu = None;
                    cx.notify();
                } else if this.active_modal.is_some() {
                    if !this
                        .active_modal
                        .as_ref()
                        .is_some_and(ActiveModal::blocks_close)
                    {
                        this.active_modal = None;
                        cx.notify();
                    }
                } else if this.options_open {
                    this.close_options_drawer(cx);
                } else if this.search.is_open {
                    this.search.close_and_clear();
                    cx.notify();
                } else if this.is_hero_selected {
                    this.is_hero_selected = false;
                    cx.notify();
                } else if this.lyrics_selection.is_some() {
                    this.lyrics_selection = None;
                    cx.notify();
                }
            }))
            // Stage Mouse & Wheel gestures
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_stage_left_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_stage_right_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, _, _, cx| {
                    if !this.search.is_open {
                        this.toggle_lyrics_visible(cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(Self::handle_global_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_global_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::handle_global_mouse_up))
            .on_scroll_wheel(cx.listener(Self::handle_stage_wheel))
            // Layer 1: Static right-anchored Artist / Album Photo Backdrop + 720ms Stage Strobe Cut
            .when(has_track, |root| {
                root.child(render_photo_backdrop(&self.photo_transition))
            })
            // Layer 2: Persistent Full-Viewport Volumetric WGSL Concert Smoke OVER the artist photo
            .child(
                div().absolute().inset_0().child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            if let Some(frame) = smoke_frame.clone() {
                                let _ = window.paint_image(
                                    bounds,
                                    bounds,
                                    Corners::default(),
                                    0.0,
                                    frame,
                                    0,
                                    false,
                                );
                            }
                        },
                    )
                    .size_full(),
                ),
            )
            // Layer 3: Active Track Stage Elements OR Empty/Ready State
            .child(if let Some(ref track) = self.playback.current_track {
                div()
                    .size_full()
                    .relative()
                    // 3a. Left-side Lyrics in fixed Alegreya Sans
                    .when_some(self.lyrics.as_ref(), |stage, lyr| {
                        stage.child(render_lyrics_panel(
                            lyr,
                            self.lyrics_visible,
                            self.playback.position_secs,
                            self.lyrics_selection,
                            vw,
                            cx,
                        ))
                    })
                    // 3b. Draggable & Scalable Hero Block (Artist + Title)
                    .child(render_hero_block(
                        &track.artist,
                        &track.title,
                        variant_spec,
                        self.hero_offset,
                        self.hero_scale,
                        self.preview_align.unwrap_or(self.hero_align),
                        self.is_hero_selected,
                        vw,
                        vh,
                        cx,
                    ))
                    // 3c. Bottom Strip + Interactive Edge-to-Edge Progress Bar
                    .child(render_bottom_strip(
                        track,
                        &self.playback,
                        &self.palette,
                        self.cover_image.clone(),
                        self.lastfm_info.as_ref(),
                        self.is_love_updating,
                        self.scrub_secs,
                        self.hover_progress,
                        self.is_progress_hovered,
                        variant_spec,
                        vw,
                        cx,
                    ))
                    // 3d. Cascading Right-Click TextContextMenu with Live Hover Preview
                    .when_some(self.text_menu.as_ref(), |stage, menu| {
                        let (active_committed_fid, active_committed_vid) =
                            match self.active_artist_font {
                                Some((ref f, ref v)) => (f.as_str(), v.as_str()),
                                None => (
                                    self.committed_font_id.as_str(),
                                    self.committed_variant_id.as_str(),
                                ),
                            };
                        stage.child(render_text_context_menu(
                            menu,
                            self.hero_scale,
                            self.hero_align,
                            &track.artist,
                            active_committed_fid,
                            active_committed_vid,
                            &self.deleted_fonts,
                            vw,
                            vh,
                            cx,
                        ))
                    })
                    // 3e. Right-Click Stage Photo Context Menu (Default Photo / Delete Permanently)
                    .when_some(self.photo_menu.as_ref(), |stage, menu| {
                        let current_photo_rel = self.current_photo_rel();
                        let is_default_photo = current_photo_rel.is_some()
                            && current_photo_rel == self.saved_default_photo;
                        stage.child(render_photo_context_menu(
                            menu,
                            &track.artist,
                            current_photo_rel.as_deref(),
                            is_default_photo,
                            vw,
                            vh,
                            cx,
                        ))
                    })
                    .into_any_element()
            } else {
                render_empty_or_ready_state(self.total_library_tracks > 0).into_any_element()
            })
            // Layer 4: Subtle Top-Center Transient Gesture Feedback Pill
            .when_some(notice_opt, |root, msg| {
                root.child(
                    div()
                        .font_family(UI_FONT_FAMILY)
                        .absolute()
                        .top(px(22.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(px(16.0))
                                .py(px(6.0))
                                .rounded(px(999.0))
                                .bg(rgba(0x09090be6))
                                .border_1()
                                .border_color(rgba(0xffffff28))
                                .text_size(px(14.0))
                                .text_color(rgb(0xf4f4f5))
                                .child(msg),
                        ),
                )
            })
            // Layer 5: Virtualized Instant Search Overlay (A-Z / `/` / Ctrl+K)
            .when(self.search.is_open, |root| {
                root.child(render_search_overlay(self, vh, cx))
            })
            // Layer 6: Right-Edge Hover Trigger, Top-Right Close Button & Slide-In Options Drawer (Alt+Enter)
            .when(
                !self.options_open && self.active_modal.is_none() && !self.search.is_open,
                |root| {
                    let close_opacity = if self.close_btn_near { 1.0 } else { 0.5 };
                    root.child(render_options_edge_trigger(cx)).child(
                        div()
                            .id("stage-close-app-btn")
                            .font_family(UI_FONT_FAMILY)
                            .absolute()
                            .top(px(16.0))
                            .right(px(16.0))
                            .w(px(96.0))
                            .h(px(96.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .opacity(close_opacity)
                            .text_size(px(104.0))
                            .line_height(px(96.0))
                            .font_weight(gpui::FontWeight::THIN)
                            .text_color(rgb(0x9ca3af))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.quitting.store(true, Ordering::Relaxed);
                                    cx.quit();
                                }),
                            )
                            .child("×"),
                    )
                },
            )
            .when(self.options_open, |root| {
                root.child(render_options_drawer(self, cx))
            })
            // Layer 7: Active Management Modal (Folders / Last.fm / Tag Editor / Hotkeys)
            .when_some(self.active_modal.as_ref(), |root, modal| {
                root.child(render_active_modal(self, modal, cx))
            })
            // Floating Non-Blocking Library Scan Progress Indicator
            .when_some(scan_pill_text, |root, msg| {
                root.child(
                    div()
                        .font_family(UI_FONT_FAMILY)
                        .absolute()
                        .bottom(px(28.0))
                        .right(px(28.0))
                        .px(px(16.0))
                        .py(px(8.0))
                        .rounded(px(999.0))
                        .bg(rgba(0x09090be6))
                        .border_1()
                        .border_color(rgba(0xffffff28))
                        .text_size(px(14.0))
                        .text_color(rgb(0xf4f4f5))
                        .child(msg),
                )
            })
    }
}

fn render_empty_or_ready_state(has_library_tracks: bool) -> impl IntoElement {
    let (title, subtitle) = if has_library_tracks {
        (
            "Choose a song to immerse yourself",
            "Start typing any artist, album or song (or press Ctrl+K / /) to browse your library.",
        )
    } else {
        (
            "Your music space is ready",
            "Press Alt+Enter (or hover the right edge) to open Options -> Folders, or drag & drop music here.",
        )
    };

    div()
        .font_family(UI_FONT_FAMILY)
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(14.0))
        .child(
            div()
                .w(px(92.0))
                .h(px(92.0))
                .rounded(px(999.0))
                .bg(rgba(0xffffff0d))
                .border_1()
                .border_color(rgba(0xffffff1a))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(40.0))
                .text_color(rgb(0xa1a1aa))
                .child("◉"),
        )
        .child(
            div()
                .text_size(px(26.0))
                .text_color(rgb(0xffffff))
                .child(title),
        )
        .child(
            div()
                .text_size(px(15.0))
                .text_color(rgb(0xa1a1aa))
                .child(subtitle),
        )
}

fn decode_bgra_render_image(path: &Path) -> Option<Arc<RenderImage>> {
    let dyn_img = palette::decode_bounded_image(path, 2048)?;
    let mut rgba = dyn_img.to_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
}
