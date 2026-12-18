use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use notify_rust::Notification;
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
};

use crate::backend::audio::{AudioCommand, AudioEngine};
use crate::backend::library::is_safe_cover_id;
use crate::backend::models::{PlaybackState, PlaybackStatus};

struct NotificationPayload {
    title: String,
    body: String,
    icon_path: Option<PathBuf>,
}

/// Cross-platform OS media controls bridge (MPRIS2 on Linux, Now Playing on macOS,
/// SMTC on Windows when an HWND is attached) and native track-change notifications (`notify-rust`).
pub struct DesktopMediaBridge {
    controls: Mutex<Option<MediaControls>>,
    #[allow(dead_code)]
    audio: Arc<AudioEngine>,
    last_metadata_key: Mutex<Option<(i64, i64, Option<String>)>>,
    last_notified_track_id: Mutex<Option<i64>>,
    notif_tx: SyncSender<NotificationPayload>,
    covers_dir: PathBuf,
}

impl DesktopMediaBridge {
    pub fn new(covers_dir: PathBuf, audio: Arc<AudioEngine>) -> Self {
        // On Windows, souvlaki panics if `PlatformConfig.hwnd` is `None`.
        // Cleanly disable SMTC at startup when no HWND is available yet; callers can
        // attach an HWND later via `attach_windows_hwnd`.
        #[cfg(target_os = "windows")]
        let controls = None;

        #[cfg(not(target_os = "windows"))]
        let controls = Self::init_controls(None, Arc::clone(&audio));

        let (notif_tx, notif_rx) = mpsc::sync_channel::<NotificationPayload>(8);
        let _ = thread::Builder::new()
            .name("desktop-notifications".into())
            .spawn(move || {
                while let Ok(payload) = notif_rx.recv() {
                    let mut notif = Notification::new();
                    notif.appname("ntvplay");
                    notif.summary(&payload.title);
                    notif.body(&payload.body);
                    if let Some(ref p) = payload.icon_path {
                        if let Some(s) = p.to_str() {
                            notif.icon(s);
                        }
                    } else {
                        #[cfg(target_os = "linux")]
                        notif.icon("multimedia-audio-player");
                    }
                    let _ = notif.show();
                }
            });

        Self {
            controls: Mutex::new(controls),
            audio,
            last_metadata_key: Mutex::new(None),
            last_notified_track_id: Mutex::new(None),
            notif_tx,
            covers_dir,
        }
    }

    /// Attaches Windows SMTC media controls once a native `HWND` is available.
    ///
    /// # Safety
    /// `hwnd` must be a valid Win32 window handle belonging to the current process that
    /// remains valid for the lifetime of the `MediaControls` instance.
    #[cfg(target_os = "windows")]
    #[allow(dead_code)]
    pub unsafe fn attach_windows_hwnd(&self, hwnd: *mut c_void) {
        if hwnd.is_null() {
            return;
        }
        if let Ok(mut guard) = self.controls.lock() {
            if guard.is_none() {
                *guard = Self::init_controls(Some(hwnd), Arc::clone(&self.audio));
            }
        }
    }

    fn init_controls(hwnd: Option<*mut c_void>, audio: Arc<AudioEngine>) -> Option<MediaControls> {
        let config = PlatformConfig {
            dbus_name: "ntvplay",
            display_name: "ntvplay",
            hwnd,
        };

        match MediaControls::new(config) {
            Ok(mut mc) => {
                let attach_res = mc.attach(move |event: MediaControlEvent| match event {
                    MediaControlEvent::Play => {
                        let _ = audio.send(AudioCommand::Play);
                    }
                    MediaControlEvent::Pause => {
                        let _ = audio.send(AudioCommand::Pause);
                    }
                    MediaControlEvent::Toggle => {
                        let _ = audio.send(AudioCommand::TogglePause);
                    }
                    MediaControlEvent::Next => {
                        let _ = audio.send(AudioCommand::Next);
                    }
                    MediaControlEvent::Previous => {
                        let _ = audio.send(AudioCommand::Previous);
                    }
                    MediaControlEvent::Stop => {
                        let _ = audio.send(AudioCommand::Stop);
                    }
                    MediaControlEvent::SetPosition(pos) => {
                        let _ = audio.send(AudioCommand::Seek(pos.0.as_secs_f64()));
                    }
                    _ => {}
                });
                if attach_res.is_ok() { Some(mc) } else { None }
            }
            Err(err) => {
                eprintln!("OS media controls unavailable: {err:?}");
                None
            }
        }
    }

    pub fn sync_state(&self, state: &PlaybackState) {
        // 1. Sync OS media controls metadata (only when track changes) & playback state
        if let Ok(mut guard) = self.controls.lock() {
            if let Some(ref mut mc) = *guard {
                if let Some(ref track) = state.current_track {
                    let meta_key = (track.id, track.modified_at, track.cover_id.clone());
                    let should_update_meta = self
                        .last_metadata_key
                        .lock()
                        .map(|mut last| {
                            if last.as_ref() != Some(&meta_key) {
                                *last = Some(meta_key);
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(true);

                    if should_update_meta {
                        let cover_url = track.cover_id.as_deref().and_then(|id| {
                            if !is_safe_cover_id(id) {
                                return None;
                            }
                            let path = self.covers_dir.join(id);
                            if path.is_file() {
                                Some(format_cover_url(&path))
                            } else {
                                None
                            }
                        });

                        let duration = if track.duration_secs > 0.0 {
                            Duration::try_from_secs_f64(track.duration_secs).ok()
                        } else {
                            None
                        };

                        let _ = mc.set_metadata(MediaMetadata {
                            title: Some(&track.title),
                            artist: Some(&track.artist),
                            album: Some(&track.album),
                            cover_url: cover_url.as_deref(),
                            duration,
                        });
                    }
                }

                let progress = Duration::try_from_secs_f64(state.position_secs.max(0.0))
                    .ok()
                    .map(MediaPosition);
                let playback = match state.status {
                    PlaybackStatus::Playing => MediaPlayback::Playing { progress },
                    PlaybackStatus::Paused => MediaPlayback::Paused { progress },
                    PlaybackStatus::Stopped => MediaPlayback::Stopped,
                };
                let _ = mc.set_playback(playback);
            }
        }

        // 2. Dispatch non-blocking native desktop notification when a new track starts playing
        if state.status == PlaybackStatus::Playing {
            if let Some(ref track) = state.current_track {
                let should_notify = self
                    .last_notified_track_id
                    .lock()
                    .map(|mut last| {
                        if *last == Some(track.id) {
                            false
                        } else {
                            *last = Some(track.id);
                            true
                        }
                    })
                    .unwrap_or(false);

                if should_notify {
                    let title = track.title.clone();
                    let body = match track.year {
                        Some(y) => format!("{} · {} ({y})", track.artist, track.album),
                        None => format!("{} · {}", track.artist, track.album),
                    };
                    let icon_path = track
                        .cover_id
                        .as_deref()
                        .filter(|id| is_safe_cover_id(id))
                        .map(|id| self.covers_dir.join(id))
                        .filter(|p| p.is_file());

                    let _ = self.notif_tx.try_send(NotificationPayload {
                        title,
                        body,
                        icon_path,
                    });
                }
            }
        }
    }
}

/// Formats a local cover image path into a cross-platform `file://` URL
/// (`file:///home/...` on Unix, `file:///C:/...` on Windows).
pub fn format_cover_url(path: &Path) -> String {
    format_cover_url_for_os(&path.to_string_lossy(), cfg!(target_os = "windows"))
}

fn format_cover_url_for_os(raw: &str, is_windows: bool) -> String {
    if is_windows {
        let stripped = raw
            .strip_prefix(r"\\?\")
            .or_else(|| raw.strip_prefix("//?/"))
            .unwrap_or(raw);
        let normalized = stripped.replace('\\', "/");
        if normalized.starts_with('/') {
            format!("file://{normalized}")
        } else {
            format!("file:///{normalized}")
        }
    } else if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_and_windows_cover_urls_correctly() {
        assert_eq!(
            format_cover_url_for_os("/home/user/.cache/ntvplay/covers/abc.jpg", false),
            "file:///home/user/.cache/ntvplay/covers/abc.jpg"
        );
        assert_eq!(
            format_cover_url_for_os(r"C:\Users\Alice\AppData\Local\ntvplay\covers\abc.jpg", true),
            "file:///C:/Users/Alice/AppData/Local/ntvplay/covers/abc.jpg"
        );
        assert_eq!(
            format_cover_url_for_os(r"\\?\D:\Covers\cover.png", true),
            "file:///D:/Covers/cover.png"
        );
    }
}
