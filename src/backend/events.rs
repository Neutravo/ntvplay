use std::sync::Arc;

use crate::backend::models::{PlaybackState, ScanProgress, ScanResult};

/// Pure Rust event stream emitted by background audio, scanner, watcher, and Last.fm threads
/// toward the GPUI foreground entity loop (replacing `tauri::AppHandle::emit`).
#[derive(Debug, Clone)]
pub enum BackendEvent {
    PlaybackStateChanged(Arc<PlaybackState>),
    ScanProgress(ScanProgress),
    LibraryUpdated(ScanResult),
    LastFmScrobbled(i64),
}

pub type EventSender = async_channel::Sender<BackendEvent>;
pub type EventReceiver = async_channel::Receiver<BackendEvent>;

pub fn event_channel() -> (EventSender, EventReceiver) {
    async_channel::bounded(256)
}
