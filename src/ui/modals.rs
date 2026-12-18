use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    BoxShadow, Context, KeyDownEvent, MouseButton, MouseDownEvent, Window, canvas, div, prelude::*,
    px, rgb, rgba,
};

use crate::backend::lastfm::LastFmConfig;
use crate::backend::models::{Folder, Track, TrackTagUpdate};
use crate::fonts::UI_FONT_FAMILY;
use crate::ui::search_overlay::pop_last_word;
use crate::ui::stage::ImmersiveStageView;

#[derive(Clone, Debug, Default)]
pub struct ModalInputBounds(pub Rc<RefCell<HashMap<&'static str, (f32, f32)>>>);

impl ModalInputBounds {
    fn record(&self, id: &'static str, text_left_x: f32, inner_width: f32) {
        self.0.borrow_mut().insert(id, (text_left_x, inner_width));
    }

    fn get(&self, id: &'static str) -> Option<(f32, f32)> {
        self.0.borrow().get(id).copied()
    }
}

#[derive(Clone, Debug)]
pub enum ActiveModal {
    Folders(FoldersModalState),
    LastFm(LastFmModalState),
    TagEditor(TagEditorModalState),
    Hotkeys,
}

impl ActiveModal {
    /// Returns `true` when closing the modal should be blocked to protect an in-flight disk write.
    pub fn blocks_close(&self) -> bool {
        matches!(self, ActiveModal::TagEditor(st) if st.saving)
    }
}

#[derive(Clone, Debug, Default)]
pub struct FoldersModalState {
    pub folders: Vec<Folder>,
    pub busy: bool,
    pub status_message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastFmField {
    ApiKey,
    ApiSecret,
    Username,
}

impl LastFmField {
    fn next(self) -> Self {
        match self {
            LastFmField::ApiKey => LastFmField::ApiSecret,
            LastFmField::ApiSecret => LastFmField::Username,
            LastFmField::Username => LastFmField::ApiKey,
        }
    }

    fn prev(self) -> Self {
        match self {
            LastFmField::ApiKey => LastFmField::Username,
            LastFmField::ApiSecret => LastFmField::ApiKey,
            LastFmField::Username => LastFmField::ApiSecret,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LastFmModalState {
    pub api_key: String,
    pub api_secret: String,
    pub username: String,
    pub active_field: LastFmField,
    pub cursor_pos: usize,
    pub input_bounds: ModalInputBounds,
    pub pending_token: Option<String>,
    pub busy: bool,
    pub feedback: Option<(bool, String)>, // (is_error, message)
}

impl LastFmModalState {
    pub fn from_config(cfg: LastFmConfig) -> Self {
        let initial_cursor = cfg.api_key.chars().count();
        Self {
            api_key: cfg.api_key,
            api_secret: cfg.api_secret,
            username: cfg.username,
            active_field: LastFmField::ApiKey,
            cursor_pos: initial_cursor,
            input_bounds: ModalInputBounds::default(),
            pending_token: None,
            busy: false,
            feedback: None,
        }
    }

    fn value(&self, field: LastFmField) -> &str {
        match field {
            LastFmField::ApiKey => &self.api_key,
            LastFmField::ApiSecret => &self.api_secret,
            LastFmField::Username => &self.username,
        }
    }

    fn active_value_mut_and_cursor(&mut self) -> (&mut String, &mut usize) {
        let val = match self.active_field {
            LastFmField::ApiKey => &mut self.api_key,
            LastFmField::ApiSecret => &mut self.api_secret,
            LastFmField::Username => &mut self.username,
        };
        (val, &mut self.cursor_pos)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagField {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Year,
    TrackNumber,
    DiscNumber,
    Genre,
    Location,
}

impl TagField {
    const ALL: [TagField; 9] = [
        TagField::Title,
        TagField::Artist,
        TagField::Album,
        TagField::AlbumArtist,
        TagField::Year,
        TagField::TrackNumber,
        TagField::DiscNumber,
        TagField::Genre,
        TagField::Location,
    ];

    fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    fn label(self) -> &'static str {
        match self {
            TagField::Title => "Title",
            TagField::Artist => "Artist",
            TagField::Album => "Album",
            TagField::AlbumArtist => "Album Artist",
            TagField::Year => "Year",
            TagField::TrackNumber => "Track #",
            TagField::DiscNumber => "Disc #",
            TagField::Genre => "Genre",
            TagField::Location => "Location",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TagEditorModalState {
    pub track_id: i64,
    pub track_path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub year: String,
    pub track_number: String,
    pub disc_number: String,
    pub genre: String,
    pub location: String,
    pub cover_file_path: Option<String>,
    pub active_field: TagField,
    pub cursor_pos: usize,
    pub input_bounds: ModalInputBounds,
    pub show_save_info: bool,
    pub saving: bool,
    pub error: Option<String>,
    pub success_notice: Option<String>,
}

impl TagEditorModalState {
    pub fn from_track(track: &Track) -> Self {
        let initial_cursor = track.title.chars().count();
        Self {
            track_id: track.id,
            track_path: track.path.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            album_artist: track.album_artist.clone().unwrap_or_default(),
            year: track.year.map(|y| y.to_string()).unwrap_or_default(),
            track_number: track.track_number.map(|n| n.to_string()).unwrap_or_default(),
            disc_number: track.disc_number.map(|n| n.to_string()).unwrap_or_default(),
            genre: track.genre.clone().unwrap_or_default(),
            location: track.location.clone().unwrap_or_default(),
            cover_file_path: None,
            active_field: TagField::Title,
            cursor_pos: initial_cursor,
            input_bounds: ModalInputBounds::default(),
            show_save_info: false,
            saving: false,
            error: None,
            success_notice: None,
        }
    }

    fn value(&self, field: TagField) -> &str {
        match field {
            TagField::Title => &self.title,
            TagField::Artist => &self.artist,
            TagField::Album => &self.album,
            TagField::AlbumArtist => &self.album_artist,
            TagField::Year => &self.year,
            TagField::TrackNumber => &self.track_number,
            TagField::DiscNumber => &self.disc_number,
            TagField::Genre => &self.genre,
            TagField::Location => &self.location,
        }
    }

    fn active_value_mut_and_cursor(&mut self) -> (&mut String, &mut usize) {
        let val = match self.active_field {
            TagField::Title => &mut self.title,
            TagField::Artist => &mut self.artist,
            TagField::Album => &mut self.album,
            TagField::AlbumArtist => &mut self.album_artist,
            TagField::Year => &mut self.year,
            TagField::TrackNumber => &mut self.track_number,
            TagField::DiscNumber => &mut self.disc_number,
            TagField::Genre => &mut self.genre,
            TagField::Location => &mut self.location,
        };
        (val, &mut self.cursor_pos)
    }

    pub fn to_update(&self, apply_to_album: bool) -> Result<TrackTagUpdate, String> {
        let title = self.title.trim().to_string();
        if title.is_empty() {
            return Err("Title cannot be empty".to_string());
        }
        let year = parse_opt_i32(&self.year, "Year")?;
        let track_number = parse_opt_u32(&self.track_number, "Track #")?;
        let disc_number = parse_opt_u32(&self.disc_number, "Disc #")?;

        Ok(TrackTagUpdate {
            track_id: self.track_id,
            title,
            artist: self.artist.trim().to_string(),
            album: self.album.trim().to_string(),
            album_artist: non_empty_opt(&self.album_artist),
            year,
            track_number,
            disc_number,
            genre: non_empty_opt(&self.genre),
            location: non_empty_opt(&self.location),
            cover_file_path: self.cover_file_path.clone(),
            apply_to_album,
        })
    }
}

fn non_empty_opt(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() { None } else { Some(t.to_string()) }
}

fn parse_opt_i32(raw: &str, name: &str) -> Result<Option<i32>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<i32>()
        .map(Some)
        .map_err(|_| format!("{name} must be a valid number"))
}

fn parse_opt_u32(raw: &str, name: &str) -> Result<Option<u32>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u32>()
        .map(Some)
        .map_err(|_| format!("{name} must be a valid positive number"))
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn prev_word_char_idx(s: &str, cursor: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = cursor.min(chars.len());
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

fn next_word_char_idx(s: &str, cursor: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    let mut i = cursor.min(len);
    while i < len && !chars[i].is_whitespace() {
        i += 1;
    }
    while i < len && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

fn char_width_15px(ch: char) -> f32 {
    match ch {
        'i' | 'l' | 'I' | 'j' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 4.2,
        ' ' | '-' | '/' | '(' | ')' | '[' | ']' | 't' | 'f' | 'r' => 5.4,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '&' => 11.4,
        c if c.is_ascii_uppercase() || c.is_ascii_digit() => 8.4,
        '•' => 7.0,
        _ => 7.2,
    }
}

fn estimate_text_width_px(s: &str) -> f32 {
    s.chars().map(char_width_15px).sum()
}

fn compute_scroll_x(value: &str, cursor_pos: usize, inner_w: f32) -> f32 {
    let byte = char_to_byte_idx(value, cursor_pos);
    let before_px = estimate_text_width_px(&value[..byte]);
    let visible_limit = (inner_w - 12.0).max(20.0);
    (before_px - visible_limit).max(0.0)
}

fn click_x_to_char_idx(s: &str, click_x: f32) -> usize {
    if click_x <= 0.0 {
        return 0;
    }
    let mut acc = 0.0f32;
    let mut count = 0usize;
    for (idx, ch) in s.chars().enumerate() {
        let w = char_width_15px(ch);
        if click_x <= acc + w * 0.5 {
            return idx;
        }
        acc += w;
        count = idx + 1;
    }
    count
}

fn insert_at_cursor(target: &mut String, cursor: &mut usize, text: &str) {
    let len = target.chars().count();
    let clamped = (*cursor).min(len);
    let byte_idx = char_to_byte_idx(target, clamped);
    target.insert_str(byte_idx, text);
    *cursor = clamped + text.chars().count();
}

/// Applies non-clipboard caret movement and single-line text editing commands.
fn apply_text_command(
    target: &mut String,
    cursor: &mut usize,
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    platform: bool,
) -> bool {
    let ctrl_or_meta = (control && !alt) || platform;
    let char_len = target.chars().count();
    *cursor = (*cursor).min(char_len);

    match key {
        "left" => {
            *cursor = if ctrl_or_meta {
                prev_word_char_idx(target, *cursor)
            } else {
                cursor.saturating_sub(1)
            };
            return true;
        }
        "right" => {
            *cursor = if ctrl_or_meta {
                next_word_char_idx(target, *cursor)
            } else {
                (*cursor + 1).min(char_len)
            };
            return true;
        }
        "home" => {
            *cursor = 0;
            return true;
        }
        "end" => {
            *cursor = char_len;
            return true;
        }
        _ => {}
    }

    if ctrl_or_meta && key.eq_ignore_ascii_case("u") {
        target.clear();
        *cursor = 0;
        return true;
    }

    if key == "backspace" {
        if *cursor > 0 {
            let cur_byte = char_to_byte_idx(target, *cursor);
            if ctrl_or_meta {
                let mut prefix = target[..cur_byte].to_string();
                let suffix = target[cur_byte..].to_string();
                pop_last_word(&mut prefix);
                *cursor = prefix.chars().count();
                *target = format!("{prefix}{suffix}");
            } else {
                let prev_byte = char_to_byte_idx(target, *cursor - 1);
                target.replace_range(prev_byte..cur_byte, "");
                *cursor -= 1;
            }
        }
        return true;
    }

    if key == "delete" {
        if *cursor < char_len {
            let start_byte = char_to_byte_idx(target, *cursor);
            let end_byte = char_to_byte_idx(target, *cursor + 1);
            target.replace_range(start_byte..end_byte, "");
        }
        return true;
    }

    // Accept printable text including macOS Option+<key> and Windows AltGr (<Ctrl+Alt>) symbols
    let allow_printable = !platform && (!control || alt);
    if allow_printable {
        let typed = if let Some(kc) = key_char {
            if !kc.is_empty() && !kc.chars().all(|c| c.is_control()) {
                Some(kc)
            } else {
                None
            }
        } else if key == "space" && !control && !alt {
            Some(" ")
        } else {
            None
        };
        if let Some(ch) = typed {
            insert_at_cursor(target, cursor, ch);
            return true;
        }
    }

    false
}

/// Applies text editing keystrokes (`Home`, `End`, `Left`, `Right`, `Backspace`, `Delete`, `Ctrl+U`, `Ctrl+V`, printable chars)
/// to a single-line modal input field at the active caret position.
fn apply_text_key(
    target: &mut String,
    cursor: &mut usize,
    event: &KeyDownEvent,
    cx: &mut Context<ImmersiveStageView>,
) -> bool {
    let ks = &event.keystroke;
    let ctrl_or_meta = ks.modifiers.control || ks.modifiers.platform;
    let key = ks.key.as_str();

    if ctrl_or_meta && !ks.modifiers.alt && key.eq_ignore_ascii_case("v") {
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                let sanitized: String = text
                    .chars()
                    .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
                    .collect();
                insert_at_cursor(target, cursor, &sanitized);
                return true;
            }
        }
        return false;
    }

    apply_text_command(
        target,
        cursor,
        key,
        ks.key_char.as_deref(),
        ks.modifiers.control,
        ks.modifiers.alt,
        ks.modifiers.platform,
    )
}

/// Handles keyboard input when any Phase 5 modal is open.
pub fn handle_modal_key_down(
    stage: &mut ImmersiveStageView,
    event: &KeyDownEvent,
    cx: &mut Context<ImmersiveStageView>,
) {
    let ks = &event.keystroke;
    let key = ks.key.as_str();

    if key == "escape" {
        if stage
            .active_modal
            .as_ref()
            .is_some_and(ActiveModal::blocks_close)
        {
            return;
        }
        stage.active_modal = None;
        cx.notify();
        return;
    }

    match stage.active_modal.as_mut() {
        Some(ActiveModal::LastFm(state)) => {
            if state.busy {
                return;
            }
            if key == "tab" {
                state.active_field = if ks.modifiers.shift {
                    state.active_field.prev()
                } else {
                    state.active_field.next()
                };
                state.cursor_pos = state.value(state.active_field).chars().count();
                cx.notify();
                return;
            }
            if key == "enter" && !ks.modifiers.alt && !ks.modifiers.control {
                stage.save_lastfm_credentials(cx);
                return;
            }
            let (val, cursor) = state.active_value_mut_and_cursor();
            if apply_text_key(val, cursor, event, cx) {
                cx.notify();
            }
        }
        Some(ActiveModal::TagEditor(state)) => {
            if state.saving {
                return;
            }
            if key == "tab" {
                state.active_field = if ks.modifiers.shift {
                    state.active_field.prev()
                } else {
                    state.active_field.next()
                };
                state.cursor_pos = state.value(state.active_field).chars().count();
                cx.notify();
                return;
            }
            if key == "enter" && !ks.modifiers.alt && !ks.modifiers.control {
                stage.submit_tag_editor(false, cx);
                return;
            }
            let (val, cursor) = state.active_value_mut_and_cursor();
            if apply_text_key(val, cursor, event, cx) {
                cx.notify();
            }
        }
        Some(ActiveModal::Folders(_)) | Some(ActiveModal::Hotkeys) | None => {}
    }
}

/// Renders whichever Phase 5 modal is currently active over a dimmed scrim.
pub fn render_active_modal(
    stage: &ImmersiveStageView,
    modal: &ActiveModal,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let content = match modal {
        ActiveModal::Folders(st) => render_folders_modal(stage, st, cx).into_any_element(),
        ActiveModal::LastFm(st) => render_lastfm_modal(stage, st, cx).into_any_element(),
        ActiveModal::TagEditor(st) => render_tag_editor_modal(st, cx).into_any_element(),
        ActiveModal::Hotkeys => render_hotkeys_modal(cx).into_any_element(),
    };

    div()
        .id("modal-backdrop")
        .font_family(UI_FONT_FAMILY)
        .absolute()
        .inset_0()
        .bg(rgba(0x000000b8))
        .flex()
        .items_center()
        .justify_center()
        .p(px(28.0))
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                if this
                    .active_modal
                    .as_ref()
                    .is_some_and(ActiveModal::blocks_close)
                {
                    return;
                }
                this.active_modal = None;
                cx.notify();
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(content)
}

fn modal_shell(id: &'static str, max_w: f32, title: &'static str, cx: &mut Context<ImmersiveStageView>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w_full()
        .max_w(px(max_w))
        .rounded(px(16.0))
        .bg(rgba(0x0b0b0ef5))
        .border_1()
        .border_color(rgba(0xffffff22))
        .shadow(vec![
            BoxShadow::new(px(0.0), px(24.0), rgba(0x000000cc))
                .blur_radius(px(56.0))
                .spread_radius(px(-6.0)),
        ])
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(24.0))
                .py(px(16.0))
                .border_b_1()
                .border_color(rgba(0xffffff1a))
                .child(
                    div()
                        .text_size(px(22.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(title),
                )
                .child(
                    div()
                        .id(format!("{id}-close"))
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(999.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(16.0))
                        .text_color(rgb(0xa1a1aa))
                        .hover(|s| s.bg(rgba(0xffffff1a)).text_color(rgb(0xffffff)))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                if this
                                    .active_modal
                                    .as_ref()
                                    .is_some_and(ActiveModal::blocks_close)
                                {
                                    return;
                                }
                                this.active_modal = None;
                                cx.notify();
                            }),
                        )
                        .child("✕"),
                ),
        )
}

fn render_folders_modal(
    stage: &ImmersiveStageView,
    st: &FoldersModalState,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let total_tracks = stage.total_library_tracks;
    let folder_list = st.folders.clone();
    let status_msg = st.status_message.clone();
    let busy = st.busy;

    modal_shell("folders-modal", 680.0, "Music Folders", cx)
        .child(
            div()
                .p(px(24.0))
                .flex()
                .flex_col()
                .gap(px(16.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(15.0))
                                .text_color(rgb(0xd4d4d8))
                                .child(format!(
                                    "{} watched folder(s) · {} indexed tracks",
                                    folder_list.len(),
                                    total_tracks
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(8.0))
                                .child(modal_primary_btn(
                                    "folders-add-btn",
                                    "+ Add Folder",
                                    !busy,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.prompt_add_library_folder(cx);
                                    }),
                                ))
                                .child(modal_secondary_btn(
                                    "folders-rescan-btn",
                                    if busy { "Scanning..." } else { "Rescan All" },
                                    !busy,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.trigger_library_rescan(cx);
                                    }),
                                ))
                                .when(stage.core.paths.legacy_tauri_db_path.is_some(), |row| {
                                    row.child(modal_secondary_btn(
                                        "folders-import-legacy-btn",
                                        "Import Tauri DB (RO)",
                                        !busy,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.trigger_legacy_db_import(cx);
                                        }),
                                    ))
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .max_h(px(320.0))
                        .overflow_hidden()
                        .child(if folder_list.is_empty() {
                            div()
                                .py(px(28.0))
                                .rounded(px(10.0))
                                .bg(rgba(0xffffff08))
                                .border_1()
                                .border_color(rgba(0xffffff14))
                                .flex()
                                .justify_center()
                                .text_size(px(15.0))
                                .text_color(rgba(0xa1a1aaff))
                                .child("No music folders added yet. Click '+ Add Folder' or drag & drop a folder.")
                                .into_any_element()
                        } else {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .children(folder_list.into_iter().map(|folder| {
                                    let fid = folder.id;
                                    div()
                                        .px(px(14.0))
                                        .py(px(10.0))
                                        .rounded(px(10.0))
                                        .bg(rgba(0xffffff0a))
                                        .border_1()
                                        .border_color(rgba(0xffffff16))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_size(px(15.0))
                                                .text_color(rgb(0xf4f4f5))
                                                .child(folder.path),
                                        )
                                        .child(
                                            div()
                                                .id(("remove-folder", fid as usize))
                                                .px(px(10.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .bg(rgba(0xef444424))
                                                .border_1()
                                                .border_color(rgba(0xef444455))
                                                .text_size(px(13.0))
                                                .text_color(rgb(0xfca5a5))
                                                .hover(|s| s.bg(rgba(0xef444444)))
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.remove_library_folder(fid, cx);
                                                    }),
                                                )
                                                .child("Remove"),
                                        )
                                }))
                                .into_any_element()
                        }),
                )
                .when_some(status_msg, |body, msg| {
                    body.child(
                        div()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xffffff0d))
                            .text_size(px(13.5))
                            .text_color(rgb(0xd4d4d8))
                            .child(msg),
                    )
                })
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(rgba(0x71717aff))
                        .child("Tip: Drag & drop folders or audio files directly onto the player window to index or play immediately."),
                ),
        )
}

fn render_lastfm_modal(
    stage: &ImmersiveStageView,
    st: &LastFmModalState,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let status = &stage.lastfm_status;
    let status_text = if status.authenticated {
        format!(
            "Authenticated as @{} · {} ranked artists cached",
            status.username.as_deref().unwrap_or("user"),
            status.ranked_artists_count
        )
    } else if status.has_api_key {
        "Credentials saved — click 'Authorize in Browser' to enable Scrobbling & Love".to_string()
    } else {
        "Not configured — enter your Last.fm API Key and Shared Secret".to_string()
    };

    let has_token = st.pending_token.is_some();
    let busy = st.busy;
    let secret_masked: String = if st.api_secret.is_empty() {
        String::new()
    } else {
        "•".repeat(st.api_secret.chars().count())
    };

    modal_shell("lastfm-modal", 620.0, "Last.fm Integration", cx).child(
        div()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(if status.authenticated {
                        rgba(0x22c55e1c)
                    } else {
                        rgba(0xffffff0a)
                    })
                    .border_1()
                    .border_color(if status.authenticated {
                        rgba(0x22c55e55)
                    } else {
                        rgba(0xffffff18)
                    })
                    .text_size(px(14.5))
                    .text_color(if status.authenticated {
                        rgb(0x86efac)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .child(status_text),
            )
            .child(editable_field_row(
                "lfm-field-key",
                "API Key",
                &st.api_key,
                "Your Last.fm API Key",
                st.active_field == LastFmField::ApiKey,
                st.cursor_pos,
                st.input_bounds.clone(),
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(ActiveModal::LastFm(ref mut m)) = this.active_modal {
                        let already_focused = m.active_field == LastFmField::ApiKey;
                        m.active_field = LastFmField::ApiKey;
                        m.cursor_pos = resolve_clicked_char_idx(
                            "lfm-field-key",
                            &m.api_key,
                            already_focused,
                            m.cursor_pos,
                            &m.input_bounds,
                            event.position.x,
                        );
                        cx.notify();
                    }
                }),
            ))
            .child(editable_field_row(
                "lfm-field-secret",
                "Shared Secret",
                &secret_masked,
                "Your Last.fm Shared Secret",
                st.active_field == LastFmField::ApiSecret,
                st.cursor_pos,
                st.input_bounds.clone(),
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(ActiveModal::LastFm(ref mut m)) = this.active_modal {
                        let already_focused = m.active_field == LastFmField::ApiSecret;
                        m.active_field = LastFmField::ApiSecret;
                        let masked = "•".repeat(m.api_secret.chars().count());
                        m.cursor_pos = resolve_clicked_char_idx(
                            "lfm-field-secret",
                            &masked,
                            already_focused,
                            m.cursor_pos,
                            &m.input_bounds,
                            event.position.x,
                        );
                        cx.notify();
                    }
                }),
            ))
            .child(editable_field_row(
                "lfm-field-user",
                "Username (optional for read-only stats)",
                &st.username,
                "Last.fm username",
                st.active_field == LastFmField::Username,
                st.cursor_pos,
                st.input_bounds.clone(),
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(ActiveModal::LastFm(ref mut m)) = this.active_modal {
                        let already_focused = m.active_field == LastFmField::Username;
                        m.active_field = LastFmField::Username;
                        m.cursor_pos = resolve_clicked_char_idx(
                            "lfm-field-user",
                            &m.username,
                            already_focused,
                            m.cursor_pos,
                            &m.input_bounds,
                            event.position.x,
                        );
                        cx.notify();
                    }
                }),
            ))
            .when_some(st.feedback.clone(), |body, (is_err, msg)| {
                body.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(if is_err {
                            rgba(0xef444424)
                        } else {
                            rgba(0x22c55e20)
                        })
                        .border_1()
                        .border_color(if is_err {
                            rgba(0xef444466)
                        } else {
                            rgba(0x22c55e55)
                        })
                        .text_size(px(14.0))
                        .text_color(if is_err { rgb(0xfca5a5) } else { rgb(0x86efac) })
                        .child(msg),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.0))
                    .pt(px(6.0))
                    .child(modal_primary_btn(
                        "lfm-save-btn",
                        "Save",
                        !busy,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.save_lastfm_credentials(cx);
                        }),
                    ))
                    .child(modal_secondary_btn(
                        "lfm-start-auth-btn",
                        "Authorize in Browser",
                        !busy,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.start_lastfm_auth(cx);
                        }),
                    ))
                    .when(has_token, |row| {
                        row.child(modal_primary_btn(
                            "lfm-complete-auth-btn",
                            "Complete Auth",
                            !busy,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.complete_lastfm_auth(cx);
                            }),
                        ))
                    })
                    .child(modal_secondary_btn(
                        "lfm-sync-ranks-btn",
                        "Sync Rankings",
                        !busy && (status.authenticated || !st.username.trim().is_empty()),
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.sync_lastfm_rankings(cx);
                        }),
                    ))
                    .when(status.authenticated, |row| {
                        row.child(modal_danger_btn(
                            "lfm-disconnect-btn",
                            "Disconnect",
                            !busy,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.disconnect_lastfm(cx);
                            }),
                        ))
                    }),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(rgba(0x71717aff))
                    .child("Tab switches fields · Ctrl+V pastes · Enter saves credentials · Esc closes"),
            ),
    )
}

fn render_tag_editor_modal(
    st: &TagEditorModalState,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let cover_label = st
        .cover_file_path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_name().and_then(|n| n.to_str()))
        .map(|n| format!("New cover: {n}"))
        .unwrap_or_else(|| "Keep current embedded cover".to_string());

    modal_shell("tag-editor-modal", 680.0, "Edit Track Tags", cx).child(
        div()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(rgba(0x71717aff))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(st.track_path.clone()),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(0.0)).child(tag_field_row(st, TagField::Title, cx)))
                    .child(div().flex_1().min_w(px(0.0)).child(tag_field_row(st, TagField::Artist, cx))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(0.0)).child(tag_field_row(st, TagField::Album, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(tag_field_row(st, TagField::AlbumArtist, cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(0.0)).child(tag_field_row(st, TagField::Year, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(tag_field_row(st, TagField::TrackNumber, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(tag_field_row(st, TagField::DiscNumber, cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(0.0)).child(tag_field_row(st, TagField::Genre, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(tag_field_row(st, TagField::Location, cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(rgba(0xffffff08))
                    .border_1()
                    .border_color(rgba(0xffffff16))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(rgb(0xd4d4d8))
                            .child(cover_label),
                    )
                    .child(modal_secondary_btn(
                        "tag-pick-cover-btn",
                        "Choose Cover...",
                        !st.saving,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.prompt_tag_editor_cover(cx);
                        }),
                    )),
            )
            .when_some(st.success_notice.clone(), |body, msg| {
                body.child(
                    div()
                        .px(px(12.0))
                        .py(px(9.0))
                        .rounded(px(8.0))
                        .bg(rgba(0x22c55e24))
                        .border_1()
                        .border_color(rgba(0x22c55e66))
                        .text_size(px(14.0))
                        .text_color(rgb(0x86efac))
                        .child(msg),
                )
            })
            .when_some(st.error.clone(), |body, err| {
                body.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgba(0xef444424))
                        .border_1()
                        .border_color(rgba(0xef444466))
                        .text_size(px(14.0))
                        .text_color(rgb(0xfca5a5))
                        .child(err),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgba(0x71717aff))
                            .child("Tab next field · Enter save · Esc cancel"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(modal_secondary_btn(
                                "tag-cancel-btn",
                                "Cancel",
                                !st.saving,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.active_modal = None;
                                    cx.notify();
                                }),
                            ))
                            .child(modal_secondary_btn(
                                "tag-save-track-btn",
                                if st.saving { "Saving..." } else { "Save Track" },
                                !st.saving,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_tag_editor(false, cx);
                                }),
                            ))
                            .child(modal_primary_btn(
                                "tag-save-album-btn",
                                if st.saving { "Saving..." } else { "Save Album" },
                                !st.saving,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_tag_editor(true, cx);
                                }),
                            ))
                            .child(
                                div()
                                    .relative()
                                    .child(
                                        div()
                                            .id("tag-save-info-icon")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(999.0))
                                            .bg(rgba(0xffffff0f))
                                            .border_1()
                                            .border_color(rgba(0xffffff2e))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(13.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0xd4d4d8))
                                            .hover(|s| {
                                                s.bg(rgba(0xffffff22))
                                                    .border_color(rgba(0xffffff55))
                                                    .text_color(rgb(0xffffff))
                                            })
                                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                                if let Some(ActiveModal::TagEditor(ref mut m)) =
                                                    this.active_modal
                                                {
                                                    m.show_save_info = *hovered;
                                                    cx.notify();
                                                }
                                            }))
                                            .child("i"),
                                    )
                                    .when(st.show_save_info, |wrap| {
                                        wrap.child(
                                            div()
                                                .font_family(UI_FONT_FAMILY)
                                                .absolute()
                                                .bottom(px(34.0))
                                                .right_0()
                                                .w(px(340.0))
                                                .p(px(12.0))
                                                .rounded(px(10.0))
                                                .bg(rgba(0x14141af8))
                                                .border_1()
                                                .border_color(rgba(0xffffff30))
                                                .shadow(vec![
                                                    BoxShadow::new(px(0.0), px(10.0), rgba(0x000000cc))
                                                        .blur_radius(px(28.0)),
                                                ])
                                                .flex()
                                                .flex_col()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .line_height(px(17.0))
                                                        .text_color(rgb(0xe4e4e7))
                                                        .child("Save Track: Updates all edited fields (including Title, Track #, Disc # & Cover) for this song only."),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .line_height(px(17.0))
                                                        .text_color(rgb(0xe4e4e7))
                                                        .child("Save Album: Updates ONLY album-shared fields (Artist, Album Artist, Album, Year, Genre, Location & Cover) across all tracks in this album. Each other track keeps its own Title, Track # and Disc #."),
                                                ),
                                        )
                                    }),
                            ),
                    ),
            ),
    )
}

fn tag_field_id(field: TagField) -> &'static str {
    match field {
        TagField::Title => "tag-f-title",
        TagField::Artist => "tag-f-artist",
        TagField::Album => "tag-f-album",
        TagField::AlbumArtist => "tag-f-album-artist",
        TagField::Year => "tag-f-year",
        TagField::TrackNumber => "tag-f-track",
        TagField::DiscNumber => "tag-f-disc",
        TagField::Genre => "tag-f-genre",
        TagField::Location => "tag-f-location",
    }
}

fn tag_field_row(
    st: &TagEditorModalState,
    field: TagField,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let id = tag_field_id(field);
    editable_field_row(
        id,
        field.label(),
        st.value(field),
        "",
        st.active_field == field,
        st.cursor_pos,
        st.input_bounds.clone(),
        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            if let Some(ActiveModal::TagEditor(ref mut m)) = this.active_modal {
                let already_focused = m.active_field == field;
                m.active_field = field;
                let value = m.value(field);
                m.cursor_pos = resolve_clicked_char_idx(
                    id,
                    value,
                    already_focused,
                    m.cursor_pos,
                    &m.input_bounds,
                    event.position.x,
                );
                cx.notify();
            }
        }),
    )
}

fn render_hotkeys_modal(cx: &mut Context<ImmersiveStageView>) -> impl IntoElement {
    const LEFT_SECTIONS: &[(&str, &[(&str, &str)])] = &[
        (
            "PLAYBACK",
            &[
                ("Space / Stage Click", "Play / Pause"),
                ("← / →", "Seek ±5 seconds"),
                ("Ctrl + ← / →", "Previous / Next track"),
                ("↑ / ↓", "Volume ±5%"),
                ("Ctrl + M", "Toggle Mute"),
                ("Ctrl + H", "Love / Unlove on Last.fm"),
            ],
        ),
        (
            "INSTANT SEARCH",
            &[
                ("A–Z / / / Ctrl + K", "Open Instant Search"),
                ("Ctrl + ← / →", "Switch Discography / Artists / Albums"),
                ("↑ / ↓ / PgUp / PgDn", "Navigate results"),
                ("Enter", "Play track/album or filter artist"),
                ("Esc", "Close & clear search"),
            ],
        ),
    ];

    const RIGHT_SECTIONS: &[(&str, &[(&str, &str)])] = &[
        (
            "STAGE & ATMOSPHERE",
            &[
                ("Mouse Wheel", "Adjust volumetric smoke speed"),
                ("Vertical Left-Drag", "Adjust bass/treble flash intensity"),
                ("Fast Drag Left / Right", "Next / Previous artist photo"),
                ("Ctrl + Shift + → / ←", "Next / Previous artist photo"),
                ("Right-Click Stage", "Edit Tags / Photo options"),
                ("Middle Click / Ctrl + L", "Toggle left lyrics visibility"),
                ("Ctrl + C", "Copy selected lyrics lines"),
            ],
        ),
        (
            "TYPOGRAPHY, TOOLS & WINDOW",
            &[
                ("Right-Click Stage Text", "Live font family & size menu"),
                ("Drag Artist+Title", "Reposition Hero text block"),
                ("Click Hero + Ctrl + ↑/↓", "Scale Hero text size"),
                ("Alt + Enter / Right Edge", "Toggle Options drawer"),
                ("Ctrl + T / Double-Click", "Open Track Tag Editor"),
                ("Ctrl + F / Ctrl + Q", "Toggle Fullscreen / Quit app"),
            ],
        ),
    ];

    modal_shell("hotkeys-modal", 860.0, "Keyboard & Mouse Reference", cx).child(
        div()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .gap(px(24.0))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(18.0))
                            .children(LEFT_SECTIONS.iter().map(|&(title, items)| {
                                hotkey_group_card(title, items)
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(18.0))
                            .children(RIGHT_SECTIONS.iter().map(|&(title, items)| {
                                hotkey_group_card(title, items)
                            })),
                    ),
            )
            .child(
                div()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(rgba(0xffffff14))
                    .text_size(px(13.0))
                    .text_color(rgba(0x9ca3afff))
                    .child("Note: F11 and F12 are intentionally left unbound so your desktop global volume shortcuts always work."),
            ),
    )
}

fn hotkey_group_card(
    title: &'static str,
    rows: &[(&'static str, &'static str)],
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgba(0x9ca3afff))
                .mb(px(2.0))
                .child(title),
        )
        .children(rows.iter().map(|&(keys, desc)| {
            div()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgba(0xffffff08))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(keys),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(rgb(0xd4d4d8))
                        .child(desc),
                )
        }))
}

fn resolve_clicked_char_idx(
    id: &'static str,
    value: &str,
    already_focused: bool,
    current_cursor: usize,
    bounds_store: &ModalInputBounds,
    click_x_px: gpui::Pixels,
) -> usize {
    let Some((text_left_x, inner_w)) = bounds_store.get(id) else {
        return value.chars().count();
    };
    let scroll_x = if already_focused {
        compute_scroll_x(value, current_cursor, inner_w)
    } else {
        0.0
    };
    let rel_x = (f32::from(click_x_px) - text_left_x + scroll_x).max(0.0);
    click_x_to_char_idx(value, rel_x)
}

#[allow(clippy::too_many_arguments)]
fn editable_field_row(
    id: &'static str,
    label: &'static str,
    value: &str,
    placeholder: &'static str,
    focused: bool,
    cursor_pos: usize,
    bounds_store: ModalInputBounds,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let char_len = value.chars().count();
    let clamped_cursor = cursor_pos.min(char_len);
    let inner_w = bounds_store
        .get(id)
        .map(|(_, w)| w)
        .unwrap_or(280.0);
    let scroll_x = if focused {
        compute_scroll_x(value, clamped_cursor, inner_w)
    } else {
        0.0
    };

    let (before_str, after_str) = if focused {
        let split_byte = char_to_byte_idx(value, clamped_cursor);
        (value[..split_byte].to_string(), value[split_byte..].to_string())
    } else if value.is_empty() {
        (placeholder.to_string(), String::new())
    } else {
        (value.to_string(), String::new())
    };
    let is_placeholder = value.is_empty() && !focused;

    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(if focused {
                    rgb(0xffffff)
                } else {
                    rgba(0xa1a1aaff)
                })
                .child(label),
        )
        .child(
            div()
                .id(id)
                .w_full()
                .min_w(px(0.0))
                .h(px(38.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .bg(rgba(0xffffff0c))
                .border_1()
                .border_color(if focused {
                    rgba(0xffffff88)
                } else {
                    rgba(0xffffff1a)
                })
                .flex()
                .items_center()
                .overflow_hidden()
                .cursor_text()
                .on_mouse_down(MouseButton::Left, on_click)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w(px(0.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, _, _| {
                                    bounds_store.record(
                                        id,
                                        f32::from(bounds.origin.x),
                                        f32::from(bounds.size.width).max(24.0),
                                    );
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .whitespace_nowrap()
                                .when(scroll_x > 0.5, |row| row.ml(px(-scroll_x)))
                                .text_size(px(15.0))
                                .text_color(if is_placeholder {
                                    rgba(0x71717aff)
                                } else {
                                    rgb(0xffffff)
                                })
                                .child(before_str)
                                .when(focused, |row| {
                                    row.child(
                                        div()
                                            .w(px(2.0))
                                            .h(px(18.0))
                                            .flex_shrink_0()
                                            .bg(rgb(0xffffff)),
                                    )
                                })
                                .when(!after_str.is_empty(), |row| row.child(after_str)),
                        ),
                ),
        )
}

fn modal_primary_btn(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut btn = div()
        .id(id)
        .px(px(16.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(if enabled {
            rgb(0xffffff)
        } else {
            rgba(0xffffff44)
        })
        .text_size(px(14.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(0x09090b))
        .child(label);
    if enabled {
        btn = btn
            .cursor_pointer()
            .hover(|s| s.bg(rgb(0xe4e4e7)))
            .on_mouse_down(MouseButton::Left, on_click);
    }
    btn
}

fn modal_secondary_btn(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut btn = div()
        .id(id)
        .px(px(14.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(rgba(0xffffff12))
        .border_1()
        .border_color(rgba(0xffffff22))
        .text_size(px(14.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(if enabled {
            rgb(0xf4f4f5)
        } else {
            rgba(0x71717aff)
        })
        .child(label);
    if enabled {
        btn = btn
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xffffff20)))
            .on_mouse_down(MouseButton::Left, on_click);
    }
    btn
}

fn modal_danger_btn(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut btn = div()
        .id(id)
        .px(px(14.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(rgba(0xef444424))
        .border_1()
        .border_color(rgba(0xef444455))
        .text_size(px(14.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(rgb(0xfca5a5))
        .child(label);
    if enabled {
        btn = btn
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xef444444)))
            .on_mouse_down(MouseButton::Left, on_click);
    }
    btn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_editor_validates_empty_title_and_parses_numeric_fields() {
        let mut st = TagEditorModalState {
            track_id: 42,
            track_path: "/tmp/test.mp3".to_string(),
            title: "  ".to_string(),
            artist: "Opeth".to_string(),
            album: "Ghost Reveries".to_string(),
            album_artist: String::new(),
            year: "2005".to_string(),
            track_number: "1".to_string(),
            disc_number: "1".to_string(),
            genre: "Progressive Metal".to_string(),
            location: "Stockholm, Sweden".to_string(),
            cover_file_path: None,
            active_field: TagField::Title,
            cursor_pos: 2,
            input_bounds: ModalInputBounds::default(),
            show_save_info: false,
            saving: false,
            error: None,
            success_notice: None,
        };
        assert!(st.to_update(false).is_err());

        st.title = "Ghost of Perdition".to_string();
        let upd = st.to_update(false).expect("valid tag update");
        assert!(!upd.apply_to_album);
        assert_eq!(upd.title, "Ghost of Perdition");
        assert_eq!(upd.year, Some(2005));
        assert_eq!(upd.track_number, Some(1));
        assert_eq!(upd.album_artist, None);
    }

    #[test]
    fn modal_caret_navigation_supports_home_end_arrows_and_midstring_edits() {
        let mut s = "Synthpop".to_string();
        let mut cur = s.chars().count();

        assert!(apply_text_command(&mut s, &mut cur, "home", None, false, false, false));
        assert_eq!(cur, 0);

        assert!(apply_text_command(&mut s, &mut cur, "right", None, false, false, false));
        assert!(apply_text_command(&mut s, &mut cur, "right", None, false, false, false));
        assert_eq!(cur, 2);

        assert!(apply_text_command(&mut s, &mut cur, "x", Some("!"), false, false, false));
        assert_eq!(s, "Sy!nthpop");
        assert_eq!(cur, 3);

        assert!(apply_text_command(&mut s, &mut cur, "backspace", None, false, false, false));
        assert_eq!(s, "Synthpop");
        assert_eq!(cur, 2);

        assert!(apply_text_command(&mut s, &mut cur, "end", None, false, false, false));
        assert_eq!(cur, 8);

        assert!(apply_text_command(&mut s, &mut cur, "left", None, false, false, false));
        assert_eq!(cur, 7);
        assert!(apply_text_command(&mut s, &mut cur, "delete", None, false, false, false));
        assert_eq!(s, "Synthpo");
        assert_eq!(cur, 7);
    }

    #[test]
    fn accepts_macos_option_and_windows_altgr_printable_characters() {
        let mut s = String::new();
        let mut cur = 0;

        // macOS Option+2 -> '@' (control=false, alt=true, platform=false)
        assert!(apply_text_command(&mut s, &mut cur, "2", Some("@"), false, true, false));
        // Windows AltGr+E -> '€' (control=true, alt=true, platform=false)
        assert!(apply_text_command(&mut s, &mut cur, "e", Some("€"), true, true, false));
        assert_eq!(s, "@€");

        // Regular Ctrl+K and Cmd+K shortcuts must NOT insert characters
        assert!(!apply_text_command(&mut s, &mut cur, "k", Some("k"), true, false, false));
        assert!(!apply_text_command(&mut s, &mut cur, "k", Some("k"), false, false, true));
        assert_eq!(s, "@€");
    }
}
