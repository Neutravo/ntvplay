use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::backend::db::Database;
use crate::backend::events::{BackendEvent, EventSender};
use crate::backend::library;

enum WatcherCommand {
    RefreshFolders,
}

pub struct LibraryWatcher {
    cmd_tx: Sender<WatcherCommand>,
}

impl LibraryWatcher {
    pub fn start(events: EventSender, db: Arc<Database>, covers_dir: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let _ = cmd_tx.send(WatcherCommand::RefreshFolders);

        thread::Builder::new()
            .name("library-watcher".into())
            .spawn(move || {
                run_watcher_thread(events, db, covers_dir, cmd_rx);
            })
            .expect("Failed to spawn library watcher thread");

        Self { cmd_tx }
    }

    #[allow(dead_code)]
    pub fn refresh_folders(&self) {
        let _ = self.cmd_tx.send(WatcherCommand::RefreshFolders);
    }
}

fn is_relevant_event(event: &Event) -> bool {
    let relevant_kind = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    );
    if !relevant_kind {
        return false;
    }
    event
        .paths
        .iter()
        .any(|p| library::is_supported_audio(p) || p.is_dir() || !p.exists())
}

fn run_watcher_thread(
    events: EventSender,
    db: Arc<Database>,
    covers_dir: PathBuf,
    cmd_rx: Receiver<WatcherCommand>,
) {
    let (fs_tx, fs_rx) = mpsc::channel::<notify::Result<Event>>();

    let mut watcher: RecommendedWatcher = match notify::recommended_watcher(move |res| {
        let _ = fs_tx.send(res);
    }) {
        Ok(w) => w,
        Err(err) => {
            eprintln!("Library watcher disabled (failed to init): {err}");
            return;
        }
    };

    let mut watched_paths: HashSet<PathBuf> = HashSet::new();
    let mut pending_rescan_since: Option<Instant> = None;

    loop {
        loop {
            match cmd_rx.try_recv() {
                Ok(WatcherCommand::RefreshFolders) => {
                    let desired: HashSet<PathBuf> = db
                        .get_folders()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|f| PathBuf::from(f.path))
                        .filter(|p| p.exists())
                        .collect();

                    let to_remove: Vec<PathBuf> =
                        watched_paths.difference(&desired).cloned().collect();
                    for path in to_remove {
                        let _ = watcher.unwatch(&path);
                        watched_paths.remove(&path);
                    }

                    let to_add: Vec<PathBuf> =
                        desired.difference(&watched_paths).cloned().collect();
                    for path in to_add {
                        match watcher.watch(Path::new(&path), RecursiveMode::Recursive) {
                            Ok(()) => {
                                watched_paths.insert(path);
                            }
                            Err(err) => {
                                eprintln!(
                                    "Library watcher failed to watch `{}`: {err}",
                                    path.display()
                                );
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }

        while let Ok(Ok(event)) = fs_rx.try_recv() {
            if is_relevant_event(&event) {
                pending_rescan_since = Some(Instant::now());
            }
        }

        if let Some(since) = pending_rescan_since {
            if since.elapsed() >= Duration::from_secs(2) {
                pending_rescan_since = None;
                if let Ok(result) = library::scan_all_folders(Some(&events), &db, &covers_dir) {
                    if result.added_or_updated > 0 || result.removed > 0 {
                        let _ = events.send_blocking(BackendEvent::LibraryUpdated(result));
                    }
                }
            }
        }

        thread::sleep(Duration::from_millis(300));
    }
}
