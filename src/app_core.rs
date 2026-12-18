use std::path::Path;
use std::sync::Arc;

use crate::backend::artist_photos::PhotoRepository;
use crate::backend::audio::{AudioCommand, AudioEngine};
use crate::backend::db::{Database, LegacyImportReport};
use crate::backend::events::{EventReceiver, EventSender, event_channel};
use crate::backend::library;
use crate::backend::mpris::DesktopMediaBridge;
use crate::backend::watcher::LibraryWatcher;
use crate::paths::AppPaths;

pub struct AppCore {
    pub paths: AppPaths,
    pub db: Arc<Database>,
    pub audio: Arc<AudioEngine>,
    pub photo_repo: PhotoRepository,
    pub media_bridge: DesktopMediaBridge,
    pub watcher: LibraryWatcher,
    pub event_tx: EventSender,
    #[allow(dead_code)]
    pub import_report: Option<LegacyImportReport>,
}

impl AppCore {
    pub fn bootstrap(paths: AppPaths) -> Result<(Self, EventReceiver), String> {
        paths
            .ensure_writable_dirs()
            .map_err(|e| format!("Failed to create isolated app dirs: {e}"))?;

        let db = Arc::new(
            Database::open(&paths.db_path)
                .map_err(|e| format!("Failed to open isolated SQLite DB: {e}"))?,
        );

        // One-time strictly READ-ONLY snapshot clone from legacy Tauri library.sqlite if DB is empty (Linux only)
        let import_report = if let Some(ref legacy_db) = paths.legacy_tauri_db_path {
            match db.import_legacy_snapshot_if_empty(
                legacy_db,
                paths.legacy_tauri_covers_dir.as_deref(),
                &paths.covers_dir,
            ) {
                Ok(rep) => rep,
                Err(err) => {
                    eprintln!("Legacy DB read-only import skipped: {err}");
                    None
                }
            }
        } else {
            None
        };

        let session = db.load_session().unwrap_or_default();
        let initial_dsp = db.load_dsp_settings().unwrap_or_default();

        let (event_tx, event_rx) = event_channel();

        let audio = Arc::new(AudioEngine::new(
            event_tx.clone(),
            Arc::clone(&db),
            session.volume,
            session.muted,
            initial_dsp,
        ));

        let watcher = LibraryWatcher::start(
            event_tx.clone(),
            Arc::clone(&db),
            paths.covers_dir.clone(),
        );

        let photo_root = db
            .get_ui_setting("photo-custom-dir")
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| paths.default_photos_dir.clone());
        let photo_repo = PhotoRepository::new(
            photo_root,
            paths.artist_photos_staging_dir.clone(),
        );
        // Enable direct writes to the active photo directory (default `<program_root>/pics` or user custom folder)
        let live_writes = db
            .get_ui_setting("photo-live-0pics")
            .ok()
            .flatten()
            .map(|v| v != "false")
            .unwrap_or(true);
        photo_repo.set_live_writes_enabled(live_writes);

        let media_bridge = DesktopMediaBridge::new(paths.covers_dir.clone(), Arc::clone(&audio));

        // Restore saved playback queue in paused state (or prepare initial library queue)
        let mut restored = false;
        if let Some(last_id) = session.last_track_id {
            let ids = if session.last_queue_ids.is_empty() {
                vec![last_id]
            } else {
                session.last_queue_ids.clone()
            };
            if let Ok(mut tracks) = db.get_tracks_by_ids(&ids) {
                if let Some(start_idx) = tracks.iter().position(|t| t.id == last_id) {
                    if tracks[start_idx].location.is_none() {
                        tracks[start_idx].location =
                            library::read_location_from_file(Path::new(&tracks[start_idx].path));
                    }
                    let _ = audio.send(AudioCommand::PlayQueue {
                        tracks,
                        start_index: start_idx,
                        start_position_secs: session.last_position_secs,
                        auto_play: false,
                    });
                    restored = true;
                }
            }
        }

        if !restored {
            if let Ok(all_tracks) = db.get_all_tracks() {
                if !all_tracks.is_empty() {
                    let _ = audio.send(AudioCommand::PlayQueue {
                        tracks: all_tracks,
                        start_index: 0,
                        start_position_secs: 0.0,
                        auto_play: false,
                    });
                }
            }
        }

        Ok((
            Self {
                paths,
                db,
                audio,
                photo_repo,
                media_bridge,
                watcher,
                event_tx,
                import_report,
            },
            event_rx,
        ))
    }
}
