use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Result as SqlResult, params};

use crate::backend::dsp::AudioDspSettings;
use crate::backend::lastfm::{LastFmConfig, LastFmStatus};
use crate::backend::library::is_safe_cover_id;
use crate::backend::models::{Folder, SessionState, Track};

pub struct BatchTrackMetadataUpdate<'a> {
    pub id: i64,
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub album_artist: Option<&'a str>,
    pub year: Option<i32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub genre: Option<&'a str>,
    pub location: Option<&'a str>,
    pub cover_id: Option<&'a str>,
    pub modified_at: i64,
}

#[cfg(test)]
pub struct NewTrack<'a> {
    pub path: &'a str,
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub album_artist: Option<&'a str>,
    pub year: Option<i32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub genre: Option<&'a str>,
    pub location: Option<&'a str>,
    pub duration_secs: f64,
    pub cover_id: Option<&'a str>,
    pub modified_at: i64,
    pub replaygain_track_db: Option<f64>,
    pub replaygain_album_db: Option<f64>,
}

pub struct OwnedTrack {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: Option<String>,
    pub year: Option<i32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub genre: Option<String>,
    pub location: Option<String>,
    pub duration_secs: f64,
    pub cover_id: Option<String>,
    pub modified_at: i64,
    pub replaygain_track_db: Option<f64>,
    pub replaygain_album_db: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyImportReport {
    pub imported_folders: usize,
    pub imported_tracks: usize,
    pub imported_settings: usize,
    pub imported_rankings: usize,
    pub copied_covers: usize,
}

pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> SqlResult<Self> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let conn = Connection::open(path)?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.init_schema()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            let base = path.as_os_str().to_os_string();
            for suffix in ["-wal", "-shm"] {
                let mut sidecar = base.clone();
                sidecar.push(suffix);
                let sidecar_path = Path::new(&sidecar);
                if sidecar_path.exists() {
                    let _ = fs::set_permissions(sidecar_path, fs::Permissions::from_mode(0o600));
                }
            }
        }
        Ok(db)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> SqlResult<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn init_schema(&self) -> SqlResult<()> {
        let conn = self.lock_conn();
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS folders (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                added_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tracks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                album TEXT NOT NULL,
                album_artist TEXT,
                year INTEGER,
                track_number INTEGER,
                disc_number INTEGER,
                genre TEXT,
                location TEXT,
                duration_secs REAL NOT NULL DEFAULT 0.0,
                cover_id TEXT,
                modified_at INTEGER NOT NULL DEFAULT 0,
                replaygain_track_db REAL,
                replaygain_album_db REAL
            );

            CREATE INDEX IF NOT EXISTS idx_tracks_artist ON tracks(artist);
            CREATE INDEX IF NOT EXISTS idx_tracks_album ON tracks(album);
            CREATE INDEX IF NOT EXISTS idx_tracks_year ON tracks(year);

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS ui_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS lastfm_top_artists (
                artist_lower TEXT PRIMARY KEY,
                rank INTEGER NOT NULL,
                playcount INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS lastfm_top_tracks (
                artist_lower TEXT NOT NULL,
                track_lower TEXT NOT NULL,
                rank INTEGER NOT NULL,
                playcount INTEGER NOT NULL,
                PRIMARY KEY (artist_lower, track_lower)
            );

            CREATE TABLE IF NOT EXISTS lastfm_top_albums (
                artist_lower TEXT NOT NULL,
                album_lower TEXT NOT NULL,
                rank INTEGER NOT NULL,
                playcount INTEGER NOT NULL,
                PRIMARY KEY (artist_lower, album_lower)
            );

            CREATE TABLE IF NOT EXISTS lastfm_artist_photos (
                artist_lower TEXT PRIMARY KEY,
                photos_json TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );
            ",
        )?;

        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN location TEXT", []);
        Ok(())
    }

    /// Strictly READ-ONLY one-way snapshot import from the legacy Tauri `library.sqlite`.
    /// Opens the source database with `SQLITE_OPEN_READ_ONLY` so it can NEVER modify, lock,
    /// or create journal files in `com.neutravo.music-player`.
    /// Only runs if this isolated GPUI database currently has 0 folders and 0 tracks.
    pub fn import_legacy_snapshot_if_empty(
        &self,
        legacy_db_path: &Path,
        legacy_covers_dir: Option<&Path>,
        isolated_covers_dir: &Path,
    ) -> Result<Option<LegacyImportReport>, String> {
        if !legacy_db_path.is_file() {
            return Ok(None);
        }
        let cur_folders = self.get_folders().map_err(|e| e.to_string())?.len();
        let cur_tracks = self.count_tracks().map_err(|e| e.to_string())?;
        if cur_folders > 0 || cur_tracks > 0 {
            return Ok(None);
        }

        let report =
            self.import_legacy_snapshot_readonly(legacy_db_path, legacy_covers_dir, isolated_covers_dir)?;
        Ok(Some(report))
    }

    pub fn import_legacy_snapshot_readonly(
        &self,
        legacy_db_path: &Path,
        legacy_covers_dir: Option<&Path>,
        isolated_covers_dir: &Path,
    ) -> Result<LegacyImportReport, String> {
        let src = Connection::open_with_flags(
            legacy_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("Failed to open legacy DB in read-only mode: {e}"))?;

        let mut report = LegacyImportReport::default();

        // 1. Read folders
        let folders: Vec<(i64, String, i64)> = {
            let mut stmt = src
                .prepare("SELECT id, path, added_at FROM folders ORDER BY id ASC")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?;
            rows.filter_map(|r| r.ok()).collect()
        };

        // 2. Read tracks (preserving exact IDs so `last_track_id` & `last_queue_ids` stay valid!)
        let tracks: Vec<Track> = {
            let mut stmt = src
                .prepare(
                    "SELECT id, path, title, artist, album, album_artist, year,
                            track_number, disc_number, genre, location, duration_secs,
                            cover_id, modified_at, replaygain_track_db, replaygain_album_db
                     FROM tracks ORDER BY id ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], map_track_row).map_err(|e| e.to_string())?;
            rows.filter_map(|r| r.ok()).collect()
        };

        // 3. Read settings
        let settings: Vec<(String, String)> = {
            let mut stmt = src
                .prepare("SELECT key, value FROM settings")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?;
            rows.filter_map(|r| r.ok()).collect()
        };

        // 4. Read Last.fm rankings
        let rankings: Vec<(String, i64, i64)> = if let Ok(mut stmt) =
            src.prepare("SELECT artist_lower, rank, playcount FROM lastfm_top_artists")
        {
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        drop(src);

        // Write everything atomically into our isolated GPUI database
        {
            let mut dst = self.lock_conn();
            let tx = dst.transaction().map_err(|e| e.to_string())?;

            for (id, path, added_at) in &folders {
                tx.execute(
                    "INSERT OR IGNORE INTO folders (id, path, added_at) VALUES (?1, ?2, ?3)",
                    params![id, path, added_at],
                )
                .map_err(|e| e.to_string())?;
                report.imported_folders += 1;
            }

            for t in &tracks {
                let safe_cover = t.cover_id.as_deref().filter(|cid| is_safe_cover_id(cid));
                tx.execute(
                    "INSERT OR REPLACE INTO tracks (
                        id, path, title, artist, album, album_artist, year,
                        track_number, disc_number, genre, location, duration_secs,
                        cover_id, modified_at, replaygain_track_db, replaygain_album_db
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        t.id,
                        t.path,
                        t.title,
                        t.artist,
                        t.album,
                        t.album_artist,
                        t.year,
                        t.track_number,
                        t.disc_number,
                        t.genre,
                        t.location,
                        t.duration_secs,
                        safe_cover,
                        t.modified_at,
                        t.replaygain_track_db,
                        t.replaygain_album_db,
                    ],
                )
                .map_err(|e| e.to_string())?;
                report.imported_tracks += 1;
            }

            for (k, v) in &settings {
                tx.execute(
                    "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                    params![k, v],
                )
                .map_err(|e| e.to_string())?;
                report.imported_settings += 1;
            }

            for (artist_lower, rank, playcount) in &rankings {
                tx.execute(
                    "INSERT OR REPLACE INTO lastfm_top_artists (artist_lower, rank, playcount)
                     VALUES (?1, ?2, ?3)",
                    params![artist_lower, rank, playcount],
                )
                .map_err(|e| e.to_string())?;
                report.imported_rankings += 1;
            }

            tx.commit().map_err(|e| e.to_string())?;
        }

        // 5. Copy referenced cover thumbnails in read-only mode into our isolated covers cache
        if let Some(src_covers) = legacy_covers_dir {
            if src_covers.is_dir() {
                let _ = fs::create_dir_all(isolated_covers_dir);
                let canon_src = fs::canonicalize(src_covers).ok();
                let unique_covers: HashSet<&str> = tracks
                    .iter()
                    .filter_map(|t| t.cover_id.as_deref())
                    .filter(|cid| is_safe_cover_id(cid))
                    .collect();
                for cid in unique_covers {
                    let src_file = src_covers.join(cid);
                    let dst_file = isolated_covers_dir.join(cid);
                    let Ok(meta) = fs::symlink_metadata(&src_file) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() || !meta.is_file() || dst_file.exists() {
                        continue;
                    }
                    if let Some(ref root) = canon_src {
                        if let Ok(canon_file) = fs::canonicalize(&src_file) {
                            if !canon_file.starts_with(root) {
                                continue;
                            }
                        } else {
                            continue;
                        }
                    }
                    if fs::copy(&src_file, &dst_file).is_ok() {
                        report.copied_covers += 1;
                    }
                }
            }
        }

        Ok(report)
    }

    pub fn set_ui_setting(&self, key: &str, value: &str) -> SqlResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO ui_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_ui_setting(&self, key: &str) -> SqlResult<Option<String>> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT value FROM ui_settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
    }

    pub fn add_folder(&self, path: &str) -> SqlResult<Folder> {
        let conn = self.lock_conn();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        conn.execute(
            "INSERT OR IGNORE INTO folders (path, added_at) VALUES (?1, ?2)",
            params![path, now],
        )?;

        conn.query_row(
            "SELECT id, path, added_at FROM folders WHERE path = ?1",
            params![path],
            |row| {
                Ok(Folder {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    added_at: row.get(2)?,
                })
            },
        )
    }

    pub fn remove_folder(&self, folder_id: i64) -> SqlResult<Option<String>> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        let path: Option<String> = tx
            .query_row(
                "SELECT path FROM folders WHERE id = ?1",
                params![folder_id],
                |row| row.get(0),
            )
            .optional()?;

        if let Some(ref folder_path) = path {
            tx.execute("DELETE FROM folders WHERE id = ?1", params![folder_id])?;
            let prefix = if folder_path.ends_with(std::path::MAIN_SEPARATOR) {
                folder_path.clone()
            } else {
                format!("{}{}", folder_path, std::path::MAIN_SEPARATOR)
            };
            tx.execute(
                "DELETE FROM tracks WHERE path = ?1 OR SUBSTR(path, 1, LENGTH(?2)) = ?2",
                params![folder_path, prefix],
            )?;
        }
        tx.commit()?;
        Ok(path)
    }

    pub fn get_folders(&self) -> SqlResult<Vec<Folder>> {
        let conn = self.lock_conn();
        let mut stmt =
            conn.prepare("SELECT id, path, added_at FROM folders ORDER BY added_at ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(Folder {
                id: row.get(0)?,
                path: row.get(1)?,
                added_at: row.get(2)?,
            })
        })?;
        rows.collect()
    }

    pub fn get_existing_track_mtimes(&self) -> SqlResult<HashMap<String, i64>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare("SELECT path, modified_at FROM tracks")?;
        let mut map = HashMap::new();
        let rows =
            stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        for row in rows {
            let (p, m) = row?;
            map.insert(p, m);
        }
        Ok(map)
    }

    #[cfg(test)]
    pub fn upsert_track(&self, track: &NewTrack<'_>) -> SqlResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "
            INSERT INTO tracks (
                path, title, artist, album, album_artist, year,
                track_number, disc_number, genre, location, duration_secs,
                cover_id, modified_at, replaygain_track_db, replaygain_album_db
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            ON CONFLICT(path) DO UPDATE SET
                title = excluded.title,
                artist = excluded.artist,
                album = excluded.album,
                album_artist = excluded.album_artist,
                year = excluded.year,
                track_number = excluded.track_number,
                disc_number = excluded.disc_number,
                genre = excluded.genre,
                location = excluded.location,
                duration_secs = excluded.duration_secs,
                cover_id = excluded.cover_id,
                modified_at = excluded.modified_at,
                replaygain_track_db = excluded.replaygain_track_db,
                replaygain_album_db = excluded.replaygain_album_db
            ",
            params![
                track.path,
                track.title,
                track.artist,
                track.album,
                track.album_artist,
                track.year,
                track.track_number,
                track.disc_number,
                track.genre,
                track.location,
                track.duration_secs,
                track.cover_id,
                track.modified_at,
                track.replaygain_track_db,
                track.replaygain_album_db,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_tracks_batch(&self, tracks: &[OwnedTrack]) -> SqlResult<()> {
        if tracks.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "
                INSERT INTO tracks (
                    path, title, artist, album, album_artist, year,
                    track_number, disc_number, genre, location, duration_secs,
                    cover_id, modified_at, replaygain_track_db, replaygain_album_db
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                ON CONFLICT(path) DO UPDATE SET
                    title = excluded.title,
                    artist = excluded.artist,
                    album = excluded.album,
                    album_artist = excluded.album_artist,
                    year = excluded.year,
                    track_number = excluded.track_number,
                    disc_number = excluded.disc_number,
                    genre = excluded.genre,
                    location = excluded.location,
                    duration_secs = excluded.duration_secs,
                    cover_id = excluded.cover_id,
                    modified_at = excluded.modified_at,
                    replaygain_track_db = excluded.replaygain_track_db,
                    replaygain_album_db = excluded.replaygain_album_db
                ",
            )?;
            for track in tracks {
                stmt.execute(params![
                    track.path,
                    track.title,
                    track.artist,
                    track.album,
                    track.album_artist,
                    track.year,
                    track.track_number,
                    track.disc_number,
                    track.genre,
                    track.location,
                    track.duration_secs,
                    track.cover_id,
                    track.modified_at,
                    track.replaygain_track_db,
                    track.replaygain_album_db,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove_missing_tracks(&self, present_paths: &HashSet<String>) -> SqlResult<usize> {
        let mut conn = self.lock_conn();
        let existing: Vec<(i64, String)> = {
            let mut stmt = conn.prepare("SELECT id, path FROM tracks")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<SqlResult<Vec<_>>>()?
        };

        let tx = conn.transaction()?;
        let mut removed = 0;
        {
            let mut del_stmt = tx.prepare_cached("DELETE FROM tracks WHERE id = ?1")?;
            for (id, path) in existing {
                if !present_paths.contains(&path) {
                    del_stmt.execute(params![id])?;
                    removed += 1;
                }
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn get_all_tracks(&self) -> SqlResult<Vec<Track>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "
            SELECT id, path, title, artist, album, album_artist, year,
                   track_number, disc_number, genre, location, duration_secs,
                   cover_id, modified_at, replaygain_track_db, replaygain_album_db
            FROM tracks
            ORDER BY
                LOWER(COALESCE(NULLIF(album_artist, ''), artist)) ASC,
                CASE WHEN year IS NULL THEN 1 ELSE 0 END ASC,
                year ASC,
                LOWER(album) ASC,
                COALESCE(disc_number, 1) ASC,
                COALESCE(track_number, 9999) ASC,
                LOWER(title) ASC
            ",
        )?;
        let rows = stmt.query_map([], map_track_row)?;
        rows.collect()
    }

    pub fn search_tracks(&self, query: &str) -> SqlResult<Vec<Track>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.get_all_tracks();
        }
        let like = format!("%{}%", trimmed.to_lowercase());
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "
            SELECT id, path, title, artist, album, album_artist, year,
                   track_number, disc_number, genre, location, duration_secs,
                   cover_id, modified_at, replaygain_track_db, replaygain_album_db
            FROM tracks
            WHERE LOWER(title) LIKE ?1
               OR LOWER(artist) LIKE ?1
               OR LOWER(COALESCE(album_artist, '')) LIKE ?1
               OR LOWER(album) LIKE ?1
               OR LOWER(COALESCE(genre, '')) LIKE ?1
               OR LOWER(COALESCE(location, '')) LIKE ?1
               OR CAST(COALESCE(year, '') AS TEXT) LIKE ?1
            ORDER BY
                LOWER(COALESCE(NULLIF(album_artist, ''), artist)) ASC,
                CASE WHEN year IS NULL THEN 1 ELSE 0 END ASC,
                year ASC,
                LOWER(album) ASC,
                COALESCE(disc_number, 1) ASC,
                COALESCE(track_number, 9999) ASC,
                LOWER(title) ASC
            ",
        )?;
        let rows = stmt.query_map(params![like], map_track_row)?;
        rows.collect()
    }

    pub fn get_tracks_by_ids(&self, ids: &[i64]) -> SqlResult<Vec<Track>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn();
        let mut by_id: HashMap<i64, Track> = HashMap::with_capacity(ids.len());
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, path, title, artist, album, album_artist, year, \
                 track_number, disc_number, genre, location, duration_secs, \
                 cover_id, modified_at, replaygain_track_db, replaygain_album_db \
                 FROM tracks WHERE id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let params = rusqlite::params_from_iter(chunk.iter());
            let rows = stmt.query_map(params, map_track_row)?;
            for row in rows {
                let track = row?;
                by_id.insert(track.id, track);
            }
        }
        let mut ordered = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = by_id.get(id) {
                ordered.push(t.clone());
            }
        }
        Ok(ordered)
    }

    pub fn get_tracks_by_paths(&self, paths: &[String]) -> SqlResult<Vec<Track>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn();
        let mut by_path: HashMap<String, Track> = HashMap::with_capacity(paths.len());
        const CHUNK: usize = 500;
        for chunk in paths.chunks(CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, path, title, artist, album, album_artist, year, \
                 track_number, disc_number, genre, location, duration_secs, \
                 cover_id, modified_at, replaygain_track_db, replaygain_album_db \
                 FROM tracks WHERE path IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let params = rusqlite::params_from_iter(chunk.iter());
            let rows = stmt.query_map(params, map_track_row)?;
            for row in rows {
                let track = row?;
                by_path.insert(track.path.clone(), track);
            }
        }
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            if let Some(t) = by_path.get(p) {
                out.push(t.clone());
            }
        }
        Ok(out)
    }

    pub fn count_tracks(&self) -> SqlResult<usize> {
        let conn = self.lock_conn();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM tracks", [], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    pub fn set_setting(&self, key: &str, value: &str) -> SqlResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> SqlResult<Option<String>> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
    }

    pub fn load_session(&self) -> SqlResult<SessionState> {
        let mut session = SessionState::default();
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT key, value FROM settings WHERE key IN \
             ('language', 'volume', 'muted', 'last_track_id', 'last_position_secs', 'last_queue_ids')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (k, v) = row?;
            match k.as_str() {
                "language" if v == "es" || v == "en" => session.language = v,
                "volume" => {
                    if let Ok(val) = v.parse::<f32>() {
                        if val.is_finite() {
                            session.volume = val.clamp(0.0, 1.0);
                        }
                    }
                }
                "muted" => session.muted = v == "true",
                "last_track_id" => session.last_track_id = v.parse::<i64>().ok(),
                "last_position_secs" => {
                    if let Ok(p) = v.parse::<f64>() {
                        if p.is_finite() {
                            session.last_position_secs = p.max(0.0);
                        }
                    }
                }
                "last_queue_ids" => {
                    if let Ok(ids) = serde_json::from_str::<Vec<i64>>(&v) {
                        session.last_queue_ids = ids;
                    }
                }
                _ => {}
            }
        }
        Ok(session)
    }

    pub fn save_playback_session(
        &self,
        volume: f32,
        muted: bool,
        last_track_id: Option<i64>,
        last_position_secs: f64,
        queue_ids: &[i64],
    ) -> SqlResult<()> {
        let safe_vol = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.8
        };
        let safe_pos = if last_position_secs.is_finite() {
            last_position_secs.max(0.0)
        } else {
            0.0
        };
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            stmt.execute(params!["volume", format!("{safe_vol:.4}")])?;
            stmt.execute(params!["muted", if muted { "true" } else { "false" }])?;
            if let Some(id) = last_track_id {
                stmt.execute(params!["last_track_id", id.to_string()])?;
            }
            stmt.execute(params!["last_position_secs", format!("{safe_pos:.2}")])?;
            if let Ok(json) = serde_json::to_string(queue_ids) {
                stmt.execute(params!["last_queue_ids", json])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_dsp_settings(&self) -> SqlResult<AudioDspSettings> {
        if let Some(json) = self.get_setting("dsp_settings")? {
            if let Ok(parsed) = serde_json::from_str::<AudioDspSettings>(&json) {
                return Ok(parsed.sanitized());
            }
        }
        Ok(AudioDspSettings::default())
    }

    pub fn save_dsp_settings(&self, settings: &AudioDspSettings) -> SqlResult<()> {
        if let Ok(json) = serde_json::to_string(settings) {
            self.set_setting("dsp_settings", &json)?;
        }
        Ok(())
    }

    pub fn get_track_by_id(&self, id: i64) -> SqlResult<Option<Track>> {
        let conn = self.lock_conn();
        conn.query_row(
            "
            SELECT id, path, title, artist, album, album_artist, year,
                   track_number, disc_number, genre, location, duration_secs,
                   cover_id, modified_at, replaygain_track_db, replaygain_album_db
            FROM tracks
            WHERE id = ?1
            ",
            params![id],
            map_track_row,
        )
        .optional()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_track_metadata(
        &self,
        id: i64,
        title: &str,
        artist: &str,
        album: &str,
        album_artist: Option<&str>,
        year: Option<i32>,
        track_number: Option<u32>,
        disc_number: Option<u32>,
        genre: Option<&str>,
        location: Option<&str>,
        cover_id: Option<&str>,
        modified_at: i64,
    ) -> SqlResult<Option<Track>> {
        {
            let conn = self.lock_conn();
            conn.execute(
                "
                UPDATE tracks
                SET title = ?2,
                    artist = ?3,
                    album = ?4,
                    album_artist = ?5,
                    year = ?6,
                    track_number = ?7,
                    disc_number = ?8,
                    genre = ?9,
                    location = ?10,
                    cover_id = ?11,
                    modified_at = ?12
                WHERE id = ?1
                ",
                params![
                    id,
                    title,
                    artist,
                    album,
                    album_artist,
                    year,
                    track_number,
                    disc_number,
                    genre,
                    location,
                    cover_id,
                    modified_at,
                ],
            )?;
        }
        self.get_track_by_id(id)
    }

    pub fn batch_update_track_metadata(
        &self,
        updates: &[BatchTrackMetadataUpdate<'_>],
    ) -> SqlResult<Vec<Track>> {
        if updates.is_empty() {
            return Ok(Vec::new());
        }
        {
            let mut conn = self.lock_conn();
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "
                    UPDATE tracks
                    SET title = ?2,
                        artist = ?3,
                        album = ?4,
                        album_artist = ?5,
                        year = ?6,
                        track_number = ?7,
                        disc_number = ?8,
                        genre = ?9,
                        location = ?10,
                        cover_id = ?11,
                        modified_at = ?12
                    WHERE id = ?1
                    ",
                )?;
                for u in updates {
                    stmt.execute(params![
                        u.id,
                        u.title,
                        u.artist,
                        u.album,
                        u.album_artist,
                        u.year,
                        u.track_number,
                        u.disc_number,
                        u.genre,
                        u.location,
                        u.cover_id,
                        u.modified_at,
                    ])?;
                }
            }
            tx.commit()?;
        }
        let ids: Vec<i64> = updates.iter().map(|u| u.id).collect();
        self.get_tracks_by_ids(&ids)
    }

    pub fn batch_update_track_covers(
        &self,
        updates: &[(i64, &str, i64)],
    ) -> SqlResult<Vec<Track>> {
        if updates.is_empty() {
            return Ok(Vec::new());
        }
        {
            let mut conn = self.lock_conn();
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "UPDATE tracks SET cover_id = ?2, modified_at = ?3 WHERE id = ?1",
                )?;
                for &(id, cover_id, modified_at) in updates {
                    stmt.execute(params![id, cover_id, modified_at])?;
                }
            }
            tx.commit()?;
        }
        let ids: Vec<i64> = updates.iter().map(|&(id, _, _)| id).collect();
        self.get_tracks_by_ids(&ids)
    }

    pub fn get_tracks_in_same_album(&self, track: &Track) -> SqlResult<Vec<Track>> {
        let album_clean = track.album.trim();
        if album_clean.is_empty() || album_clean.eq_ignore_ascii_case("Unknown Album") {
            return Ok(vec![track.clone()]);
        }
        let artist_key = track
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| track.artist.trim())
            .to_lowercase();
        let album_key = album_clean.to_lowercase();

        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "
            SELECT id, path, title, artist, album, album_artist, year,
                   track_number, disc_number, genre, location, duration_secs,
                   cover_id, modified_at, replaygain_track_db, replaygain_album_db
            FROM tracks
            WHERE LOWER(TRIM(album)) = ?1
              AND LOWER(TRIM(COALESCE(NULLIF(TRIM(album_artist), ''), artist))) = ?2
            ",
        )?;
        let rows = stmt.query_map(params![album_key, artist_key], map_track_row)?;
        let mut tracks: Vec<Track> = rows.collect::<SqlResult<Vec<_>>>()?;
        if !tracks.iter().any(|t| t.id == track.id) {
            tracks.push(track.clone());
        }
        Ok(tracks)
    }

    pub fn update_track_cover(
        &self,
        id: i64,
        cover_id: &str,
        modified_at: i64,
    ) -> SqlResult<Option<Track>> {
        {
            let conn = self.lock_conn();
            conn.execute(
                "UPDATE tracks SET cover_id = ?2, modified_at = ?3 WHERE id = ?1",
                params![id, cover_id, modified_at],
            )?;
        }
        self.get_track_by_id(id)
    }

    pub fn load_lastfm_config(&self) -> SqlResult<LastFmConfig> {
        let mut cfg = LastFmConfig::default();
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT key, value FROM settings WHERE key IN \
             ('lastfm_api_key', 'lastfm_api_secret', 'lastfm_session_key', 'lastfm_username')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (k, v) = row?;
            match k.as_str() {
                "lastfm_api_key" => cfg.api_key = v,
                "lastfm_api_secret" => cfg.api_secret = v,
                "lastfm_session_key" => cfg.session_key = v,
                "lastfm_username" => cfg.username = v,
                _ => {}
            }
        }
        Ok(cfg)
    }

    pub fn save_lastfm_config(&self, config: &LastFmConfig) -> SqlResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            stmt.execute(params!["lastfm_api_key", config.api_key.trim()])?;
            stmt.execute(params!["lastfm_api_secret", config.api_secret.trim()])?;
            stmt.execute(params!["lastfm_session_key", config.session_key.trim()])?;
            stmt.execute(params!["lastfm_username", config.username.trim()])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn clear_lastfm_session(&self) -> SqlResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            stmt.execute(params!["lastfm_session_key", ""])?;
            stmt.execute(params!["lastfm_username", ""])?;
            stmt.execute(params!["lastfm_rank_sync", ""])?;
        }
        tx.execute("DELETE FROM lastfm_top_artists", [])?;
        tx.execute("DELETE FROM lastfm_top_tracks", [])?;
        tx.execute("DELETE FROM lastfm_top_albums", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_lastfm_status(&self) -> SqlResult<LastFmStatus> {
        let cfg = self.load_lastfm_config()?;
        let ranked_artists_count: usize = {
            let conn = self.lock_conn();
            let c: i64 =
                conn.query_row("SELECT COUNT(*) FROM lastfm_top_artists", [], |r| r.get(0))?;
            c as usize
        };
        let last_rank_sync = self
            .get_setting("lastfm_rank_sync")?
            .and_then(|s| s.parse::<i64>().ok());

        Ok(LastFmStatus {
            has_api_key: !cfg.api_key.trim().is_empty(),
            has_api_secret: !cfg.api_secret.trim().is_empty(),
            authenticated: !cfg.api_key.trim().is_empty()
                && !cfg.api_secret.trim().is_empty()
                && !cfg.session_key.trim().is_empty(),
            username: if cfg.username.trim().is_empty() {
                None
            } else {
                Some(cfg.username)
            },
            ranked_artists_count,
            last_rank_sync,
        })
    }

    pub fn replace_lastfm_top_artists(&self, entries: &[(String, u32, u64)]) -> SqlResult<()> {
        {
            let mut conn = self.lock_conn();
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM lastfm_top_artists", [])?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR REPLACE INTO lastfm_top_artists (artist_lower, rank, playcount)
                     VALUES (?1, ?2, ?3)",
                )?;
                for (artist_lower, rank, playcount) in entries {
                    stmt.execute(params![artist_lower, *rank as i64, *playcount as i64])?;
                }
            }
            tx.commit()?;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.set_setting("lastfm_rank_sync", &now.to_string())?;
        Ok(())
    }

    pub fn get_lastfm_artist_rank(&self, artist: &str) -> SqlResult<Option<(u32, u64)>> {
        let key = artist.trim().to_lowercase();
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT rank, playcount FROM lastfm_top_artists WHERE artist_lower = ?1",
            params![key],
            |row| Ok((row.get::<_, i64>(0)? as u32, row.get::<_, i64>(1)? as u64)),
        )
        .optional()
    }

    pub fn replace_lastfm_top_tracks(&self, entries: &[(String, String, u32, u64)]) -> SqlResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM lastfm_top_tracks", [])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO lastfm_top_tracks (artist_lower, track_lower, rank, playcount)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (artist_lower, track_lower, rank, playcount) in entries {
                stmt.execute(params![
                    artist_lower,
                    track_lower,
                    *rank as i64,
                    *playcount as i64
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_lastfm_track_rank(&self, artist: &str, track: &str) -> SqlResult<Option<(u32, u64)>> {
        let a_key = artist.trim().to_lowercase();
        let t_key = track.trim().to_lowercase();
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT rank, playcount FROM lastfm_top_tracks WHERE artist_lower = ?1 AND track_lower = ?2",
            params![a_key, t_key],
            |row| Ok((row.get::<_, i64>(0)? as u32, row.get::<_, i64>(1)? as u64)),
        )
        .optional()
    }

    pub fn has_lastfm_top_tracks(&self) -> SqlResult<bool> {
        let conn = self.lock_conn();
        let c: i64 =
            conn.query_row("SELECT COUNT(*) FROM lastfm_top_tracks", [], |r| r.get(0))?;
        Ok(c > 0)
    }

    pub fn replace_lastfm_top_albums(&self, entries: &[(String, String, u32, u64)]) -> SqlResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM lastfm_top_albums", [])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO lastfm_top_albums (artist_lower, album_lower, rank, playcount)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (artist_lower, album_lower, rank, playcount) in entries {
                stmt.execute(params![
                    artist_lower,
                    album_lower,
                    *rank as i64,
                    *playcount as i64
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_lastfm_album_rank(&self, artist: &str, album: &str) -> SqlResult<Option<(u32, u64)>> {
        let a_key = artist.trim().to_lowercase();
        let al_key = album.trim().to_lowercase();
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT rank, playcount FROM lastfm_top_albums WHERE artist_lower = ?1 AND album_lower = ?2",
            params![a_key, al_key],
            |row| Ok((row.get::<_, i64>(0)? as u32, row.get::<_, i64>(1)? as u64)),
        )
        .optional()
    }

    pub fn has_lastfm_top_albums(&self) -> SqlResult<bool> {
        let conn = self.lock_conn();
        let c: i64 =
            conn.query_row("SELECT COUNT(*) FROM lastfm_top_albums", [], |r| r.get(0))?;
        Ok(c > 0)
    }

    pub fn get_default_artist_photo(&self, artist: &str) -> SqlResult<Option<String>> {
        let key = format!("default_artist_photo::{}", artist.trim().to_lowercase());
        Ok(self.get_setting(&key)?.filter(|v| !v.trim().is_empty()))
    }

    pub fn set_default_artist_photo(&self, artist: &str, photo_rel_path: &str) -> SqlResult<()> {
        let key = format!("default_artist_photo::{}", artist.trim().to_lowercase());
        self.set_setting(&key, photo_rel_path.trim())
    }

    pub fn get_default_artist_font(&self, artist: &str) -> SqlResult<Option<(String, String)>> {
        let key = format!("artist_font::{}", artist.trim().to_lowercase());
        let Some(raw) = self.get_ui_setting(&key)? else {
            return Ok(None);
        };
        let Some((fid, vid)) = raw.split_once("::") else {
            return Ok(None);
        };
        let fid = fid.trim();
        let vid = vid.trim();
        if fid.is_empty() {
            return Ok(None);
        }
        Ok(Some((fid.to_string(), vid.to_string())))
    }

    pub fn set_default_artist_font(
        &self,
        artist: &str,
        font_id: &str,
        variant_id: &str,
    ) -> SqlResult<()> {
        let key = format!("artist_font::{}", artist.trim().to_lowercase());
        let val = format!("{}::{}", font_id.trim(), variant_id.trim());
        self.set_ui_setting(&key, &val)
    }

    pub fn get_deleted_fonts(&self) -> SqlResult<Vec<String>> {
        let Some(raw) = self.get_ui_setting("deleted-fonts")? else {
            return Ok(Vec::new());
        };
        Ok(serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default())
    }

    pub fn add_deleted_font(&self, font_id: &str) -> SqlResult<Vec<String>> {
        let mut list = self.get_deleted_fonts()?;
        if !list.iter().any(|f| f == font_id) {
            list.push(font_id.to_string());
        }
        let encoded = serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string());
        self.set_ui_setting("deleted-fonts", &encoded)?;
        Ok(list)
    }
}

fn map_track_row(row: &rusqlite::Row<'_>) -> SqlResult<Track> {
    Ok(Track {
        id: row.get(0)?,
        path: row.get(1)?,
        title: row.get(2)?,
        artist: row.get(3)?,
        album: row.get(4)?,
        album_artist: row.get(5)?,
        year: row.get(6)?,
        track_number: row.get(7)?,
        disc_number: row.get(8)?,
        genre: row.get(9)?,
        location: row.get(10)?,
        duration_secs: row.get(11)?,
        cover_id: row.get(12)?,
        modified_at: row.get(13)?,
        replaygain_track_db: row.get(14)?,
        replaygain_album_db: row.get(15)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_by_artist_then_album_year_ascending_and_persists_ui_settings() {
        let db = Database::open_in_memory().unwrap();
        db.set_ui_setting("font-family", "dia-clone").unwrap();
        assert_eq!(
            db.get_ui_setting("font-family").unwrap().as_deref(),
            Some("dia-clone")
        );

        db.upsert_track(&NewTrack {
            path: "/music/b2.flac",
            title: "Track 2",
            artist: "Pink Floyd",
            album: "The Wall",
            album_artist: None,
            year: Some(1979),
            track_number: Some(1),
            disc_number: Some(1),
            genre: Some("Rock"),
            location: Some("United Kingdom"),
            duration_secs: 200.0,
            cover_id: None,
            modified_at: 1,
            replaygain_track_db: None,
            replaygain_album_db: None,
        })
        .unwrap();

        db.upsert_track(&NewTrack {
            path: "/music/b1.flac",
            title: "Time",
            artist: "Pink Floyd",
            album: "The Dark Side of the Moon",
            album_artist: None,
            year: Some(1973),
            track_number: Some(4),
            disc_number: Some(1),
            genre: Some("Rock"),
            location: Some("United Kingdom"),
            duration_secs: 413.0,
            cover_id: None,
            modified_at: 1,
            replaygain_track_db: None,
            replaygain_album_db: None,
        })
        .unwrap();

        let tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].year, Some(1973));
        assert_eq!(tracks[1].year, Some(1979));
    }

    #[test]
    fn readonly_import_clones_legacy_db_without_modifying_source() {
        let tmp = std::env::temp_dir().join("music_player_gpui_test_legacy_import");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let legacy_path = tmp.join("legacy_library.sqlite");
        let gpui_path = tmp.join("gpui_library.sqlite");
        let legacy_covers = tmp.join("legacy_covers");
        let gpui_covers = tmp.join("gpui_covers");
        fs::create_dir_all(&legacy_covers).unwrap();
        fs::write(legacy_covers.join("cover123.jpg"), b"jpegbytes").unwrap();

        {
            let legacy_db = Database::open(&legacy_path).unwrap();
            legacy_db.add_folder("/music/prog").unwrap();
            legacy_db
                .upsert_track(&NewTrack {
                    path: "/music/prog/time.flac",
                    title: "Time",
                    artist: "Pink Floyd",
                    album: "DSOTM",
                    album_artist: None,
                    year: Some(1973),
                    track_number: Some(4),
                    disc_number: Some(1),
                    genre: Some("Progressive Rock"),
                    location: Some("UK"),
                    duration_secs: 413.0,
                    cover_id: Some("cover123.jpg"),
                    modified_at: 100,
                    replaygain_track_db: None,
                    replaygain_album_db: None,
                })
                .unwrap();
            legacy_db.set_setting("lastfm_username", "neutravo").unwrap();
            legacy_db
                .replace_lastfm_top_artists(&[("pink floyd".to_string(), 1, 999)])
                .unwrap();
        }

        let before_bytes = fs::read(&legacy_path).unwrap();

        let gpui_db = Database::open(&gpui_path).unwrap();
        let report = gpui_db
            .import_legacy_snapshot_if_empty(&legacy_path, Some(&legacy_covers), &gpui_covers)
            .unwrap()
            .expect("Expected import to run on empty GPUI DB");

        assert_eq!(report.imported_folders, 1);
        assert_eq!(report.imported_tracks, 1);
        assert_eq!(report.imported_rankings, 1);
        assert_eq!(report.copied_covers, 1);
        assert!(gpui_covers.join("cover123.jpg").is_file());
        assert_eq!(
            gpui_db.get_setting("lastfm_username").unwrap().as_deref(),
            Some("neutravo")
        );

        // Source legacy DB bytes are 100% untouched!
        let after_bytes = fs::read(&legacy_path).unwrap();
        assert_eq!(before_bytes, after_bytes);

        // Second call is a no-op since GPUI DB is no longer empty
        assert!(
            gpui_db
                .import_legacy_snapshot_if_empty(&legacy_path, Some(&legacy_covers), &gpui_covers)
                .unwrap()
                .is_none()
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_folder_does_not_treat_underscores_or_percent_as_wildcards() {
        let db = Database::open_in_memory().unwrap();
        let f1 = db.add_folder("/music/rock_1").unwrap();
        let _f2 = db.add_folder("/music/rockX1").unwrap();

        let make = |path: &'static str, title: &'static str| NewTrack {
            path,
            title,
            artist: "Band",
            album: "Album",
            album_artist: None,
            year: Some(2020),
            track_number: Some(1),
            disc_number: Some(1),
            genre: None,
            location: None,
            duration_secs: 180.0,
            cover_id: None,
            modified_at: 1,
            replaygain_track_db: None,
            replaygain_album_db: None,
        };
        db.upsert_track(&make("/music/rock_1/track_a.flac", "A"))
            .unwrap();
        db.upsert_track(&make("/music/rockX1/track_b.flac", "B"))
            .unwrap();

        db.remove_folder(f1.id).unwrap();

        let remaining = db.get_all_tracks().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].path, "/music/rockX1/track_b.flac");
    }
}
