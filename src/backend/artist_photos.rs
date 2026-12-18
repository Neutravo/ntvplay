use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image::ImageFormat;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use reqwest::Url;
use serde_json::Value;

const USER_AGENT: &str = "ntvplay/0.1 (https://github.com/Neutravo/ntvplay)";
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const MAX_INITIAL_ONLINE_PHOTOS: usize = 5;
const MAX_REMOTE_IMAGE_BYTES: usize = 15 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

static SHARED_PHOTO_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();

/// Configurable artist/album photo repository:
/// - `primary_root` defaults to `<program_root>/pics` or any user-chosen custom folder
///   (e.g., `/home/neutravo/Música/0pics`).
/// - When `live_writes_enabled` is `true` (default in production for custom/default photo root),
///   photos are read from and written to `primary_root` directly (falling back to `staging_root`
///   for any previously staged photos).
/// - When `live_writes_enabled` is `false` (isolated staging mode), writes go exclusively to
///   `staging_root` while `primary_root` is read strictly read-only.
#[derive(Debug, Clone)]
pub struct PhotoRepository {
    primary_root: Arc<RwLock<PathBuf>>,
    pub staging_root: PathBuf,
    live_writes_enabled: Arc<AtomicBool>,
}

impl PhotoRepository {
    pub fn new(primary_root: PathBuf, staging_root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&staging_root);
        Self {
            primary_root: Arc::new(RwLock::new(primary_root)),
            staging_root,
            live_writes_enabled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn current_root(&self) -> PathBuf {
        self.primary_root
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.staging_root.clone())
    }

    pub fn set_primary_root(&self, next_root: PathBuf) {
        let _ = fs::create_dir_all(&next_root);
        if let Ok(mut guard) = self.primary_root.write() {
            *guard = next_root;
        }
    }

    pub fn set_live_writes_enabled(&self, enabled: bool) {
        self.live_writes_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn live_writes_enabled(&self) -> bool {
        self.live_writes_enabled.load(Ordering::Relaxed)
    }

    fn active_write_root(&self) -> PathBuf {
        if self.live_writes_enabled() {
            let root = self.current_root();
            let _ = fs::create_dir_all(&root);
            root
        } else {
            self.staging_root.clone()
        }
    }

    /// Resolves a relative photo identifier (`"Artist/pic.jpg"` or `"Artist/Album/pic.jpg"`)
    /// to an actual readable file on disk, checking `staging_root` first and `primary_root` second.
    /// Rejects path traversal, drive prefixes, and symlinks escaping the photo roots.
    pub fn resolve_photo_file(&self, rel_path: &str) -> Option<PathBuf> {
        let rel = validate_relative_photo_path(rel_path)?;
        if let Some(staged) = resolve_safe_file_under(&self.staging_root, &rel) {
            return Some(staged);
        }
        let primary = self.current_root();
        resolve_safe_file_under(&primary, &rel)
    }

    /// Permanently deletes a photo directly from disk without moving it to the Recycle Bin / Trash.
    /// Respects `live_writes_enabled`: when false, only staged photos may be deleted and
    /// `primary_root` remains strictly read-only.
    pub fn delete_photo_permanently(&self, rel_path: &str) -> Result<PathBuf, String> {
        let rel = validate_relative_photo_path(rel_path)
            .ok_or_else(|| "Invalid photo path".to_string())?;

        let target = if let Some(staged) = resolve_safe_file_under(&self.staging_root, &rel) {
            staged
        } else if self.live_writes_enabled() {
            let primary = self.current_root();
            resolve_safe_file_under(&primary, &rel)
                .ok_or_else(|| "Photo file not found on disk".to_string())?
        } else {
            return Err(
                "Primary photo folder is read-only; cannot delete non-staged photo".to_string(),
            );
        };

        let meta = fs::symlink_metadata(&target)
            .map_err(|e| format!("Failed to inspect photo before delete: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Refusing to delete non-regular file or symlink".to_string());
        }
        fs::remove_file(&target).map_err(|e| format!("Failed to delete photo: {e}"))?;
        Ok(target)
    }

    pub fn find_album_photos(&self, artist: &str, album: &str) -> Vec<String> {
        let primary = self.current_root();
        merge_rel_lists(
            find_local_album_photos(&self.staging_root, artist, album),
            find_local_album_photos(&primary, artist, album),
        )
    }

    pub fn find_artist_photos(&self, artist: &str) -> Vec<String> {
        let primary = self.current_root();
        let mut combined = merge_rel_lists(
            find_local_artist_photos(&self.staging_root, artist),
            find_local_artist_photos(&primary, artist),
        );
        combined.sort_by(|a, b| {
            let a_auto = is_auto_filename(a);
            let b_auto = is_auto_filename(b);
            a_auto.cmp(&b_auto).then_with(|| a.cmp(b))
        });
        combined
    }

    pub fn get_or_fetch_artist_photos(&self, artist: &str, album: Option<&str>) -> Vec<String> {
        let trimmed = artist.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("Unknown Artist") {
            return Vec::new();
        }

        if let Some(al) = album {
            let album_photos = self.find_album_photos(trimmed, al);
            if !album_photos.is_empty() {
                return album_photos;
            }
        }

        let existing = self.find_artist_photos(trimmed);
        if !existing.is_empty() {
            return existing;
        }

        let safe_name = sanitize_artist_name(trimmed);
        if safe_name.is_empty() {
            return Vec::new();
        }

        let write_root = self.active_write_root();
        let Ok(artist_dir) = resolve_or_create_artist_dir(&write_root, &safe_name) else {
            return self.find_artist_photos(trimmed);
        };
        let Ok(client) = build_client() else {
            return self.find_artist_photos(trimmed);
        };

        if count_images_in_dir(&artist_dir) < MAX_INITIAL_ONLINE_PHOTOS {
            let _ = fetch_from_deezer(&client, trimmed, &artist_dir);
        }
        if count_images_in_dir(&artist_dir) < MAX_INITIAL_ONLINE_PHOTOS {
            let rem = MAX_INITIAL_ONLINE_PHOTOS - count_images_in_dir(&artist_dir);
            let _ = fetch_from_audiodb(&client, trimmed, &artist_dir, rem);
        }
        if count_images_in_dir(&artist_dir) < MAX_INITIAL_ONLINE_PHOTOS {
            let _ = fetch_from_wikimedia(&client, trimmed, &artist_dir);
        }
        if count_images_in_dir(&artist_dir) < MAX_INITIAL_ONLINE_PHOTOS {
            let rem = MAX_INITIAL_ONLINE_PHOTOS - count_images_in_dir(&artist_dir);
            let _ = fetch_from_wikimedia_search(&client, trimmed, &artist_dir, rem);
        }

        self.find_artist_photos(trimmed)
    }

    #[allow(dead_code)]
    pub fn add_custom_photo(
        &self,
        artist: &str,
        album: Option<&str>,
        source_image_path: &str,
    ) -> Result<Vec<String>, String> {
        let safe_name = sanitize_artist_name(artist);
        if safe_name.is_empty() {
            return Err("Invalid artist name".to_string());
        }
        let src = Path::new(source_image_path);
        if !is_image_file(src) {
            return Err("Selected file is not a supported image (jpg, png, webp)".to_string());
        }

        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "jpg".to_string());
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);

        let write_root = self.active_write_root();
        let artist_dir = resolve_or_create_artist_dir(&write_root, &safe_name)?;
        if let Some(raw_album) = album {
            let safe_album = sanitize_artist_name(raw_album);
            if !safe_album.is_empty() && !safe_album.eq_ignore_ascii_case("Unknown Album") {
                let album_dir = resolve_or_create_artist_dir(&artist_dir, &safe_album)?;
                let dest = album_dir.join(format!("custom_{ts}.{ext}"));
                fs::copy(src, &dest).map_err(|e| format!("Failed to copy album photo: {e}"))?;
                return Ok(self.find_album_photos(artist, raw_album));
            }
        }

        let dest = artist_dir.join(format!("custom_{ts}.{ext}"));
        fs::copy(src, &dest).map_err(|e| format!("Failed to copy artist photo: {e}"))?;
        Ok(self.find_artist_photos(artist))
    }
}

fn merge_rel_lists(primary: Vec<String>, secondary: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(primary.len() + secondary.len());
    for item in primary.into_iter().chain(secondary) {
        let key = item.to_lowercase();
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

fn is_allowed_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    matches!(
        h.as_str(),
        "api.deezer.com"
            | "deezer.com"
            | "dzcdn.net"
            | "www.theaudiodb.com"
            | "theaudiodb.com"
            | "r2.theaudiodb.com"
            | "musicbrainz.org"
            | "www.wikidata.org"
            | "commons.wikimedia.org"
            | "upload.wikimedia.org"
            | "wikimedia.org"
    ) || h.ends_with(".dzcdn.net")
        || h.ends_with(".deezer.com")
        || h.ends_with(".theaudiodb.com")
        || h.ends_with(".wikimedia.org")
}

pub(crate) fn is_allowed_remote_url(url: &Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return false;
    }
    url.host_str().is_some_and(is_allowed_host)
}

fn is_valid_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_valid_qid(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('Q') else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 16 && rest.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn validate_relative_photo_path(rel_path: &str) -> Option<PathBuf> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return None;
    }
    let mut normalized = PathBuf::new();
    let mut count = 0usize;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty() || s == "." || s == ".." || s.contains(':') {
                    return None;
                }
                normalized.push(seg);
                count += 1;
                if count > 3 {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if count == 0 { None } else { Some(normalized) }
}

fn resolve_safe_file_under(root: &Path, rel: &Path) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    let canon_root = fs::canonicalize(root).ok()?;
    let mut current = root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return None;
        };
        current.push(seg);
        let meta = fs::symlink_metadata(&current).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    if !is_image_file(&current) {
        return None;
    }
    let canon_target = fs::canonicalize(&current).ok()?;
    if !canon_target.starts_with(&canon_root) {
        return None;
    }
    Some(current)
}

fn build_client() -> Result<Client, String> {
    SHARED_PHOTO_CLIENT
        .get_or_init(|| {
            let redirect_policy = Policy::custom(|attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    attempt.error("Too many HTTP redirects")
                } else if !is_allowed_remote_url(attempt.url()) {
                    attempt.error("Blocked redirect to non-HTTPS or untrusted host")
                } else {
                    attempt.follow()
                }
            });
            Client::builder()
                .user_agent(USER_AGENT)
                .timeout(Duration::from_secs(12))
                .redirect(redirect_policy)
                .build()
                .map_err(|e| format!("Failed to initialize HTTP client: {e}"))
        })
        .clone()
}

pub fn sanitize_artist_name(artist: &str) -> String {
    let cleaned: String = artist
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect();
    cleaned.trim_matches(|c| c == '.' || c == ' ').to_string()
}

fn is_image_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| IMAGE_EXTENSIONS.iter().any(|s| s.eq_ignore_ascii_case(ext)))
}

fn is_auto_filename(rel_path: &str) -> bool {
    let fname = rel_path.rsplit('/').next().unwrap_or(rel_path);
    fname.starts_with("deezer") || fname.starts_with("audiodb_") || fname.starts_with("wikimedia")
}

fn is_regular_image_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    !meta.file_type().is_symlink()
        && meta.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| IMAGE_EXTENSIONS.iter().any(|s| s.eq_ignore_ascii_case(ext)))
}

fn is_non_symlink_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

pub fn find_local_artist_photos(photos_root: &Path, artist: &str) -> Vec<String> {
    let safe_name = sanitize_artist_name(artist);
    if safe_name.is_empty() || !photos_root.is_dir() {
        return Vec::new();
    }
    let target_lower = safe_name.to_lowercase();
    let mut results: Vec<String> = Vec::new();

    if let Ok(entries) = fs::read_dir(photos_root) {
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
                continue;
            };

            if is_non_symlink_dir(&path) && file_name.to_lowercase() == target_lower {
                if let Ok(sub_entries) = fs::read_dir(&path) {
                    let mut sub_files: Vec<String> = sub_entries
                        .filter_map(|e| e.ok())
                        .map(|e| e.path())
                        .filter(|p| is_regular_image_file(p))
                        .filter_map(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .map(|n| format!("{file_name}/{n}"))
                        })
                        .collect();
                    sub_files.sort_by(|a, b| {
                        let a_auto = is_auto_filename(a);
                        let b_auto = is_auto_filename(b);
                        a_auto.cmp(&b_auto).then_with(|| a.cmp(b))
                    });
                    results.extend(sub_files);
                }
            } else if is_regular_image_file(&path) {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if stem.to_lowercase() == target_lower {
                        results.push(file_name);
                    }
                }
            }
        }
    }

    results
}

pub fn find_local_album_photos(photos_root: &Path, artist: &str, album: &str) -> Vec<String> {
    let safe_artist = sanitize_artist_name(artist);
    let safe_album = sanitize_artist_name(album);
    if safe_artist.is_empty()
        || safe_album.is_empty()
        || safe_album.eq_ignore_ascii_case("Unknown Album")
        || !photos_root.is_dir()
    {
        return Vec::new();
    }
    let artist_lower = safe_artist.to_lowercase();
    let album_lower = safe_album.to_lowercase();
    let mut results: Vec<String> = Vec::new();

    if let Ok(entries) = fs::read_dir(photos_root) {
        for entry in entries.filter_map(|e| e.ok()) {
            let artist_path = entry.path();
            let Some(artist_dir_name) = artist_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(String::from)
            else {
                continue;
            };
            if !is_non_symlink_dir(&artist_path) || artist_dir_name.to_lowercase() != artist_lower {
                continue;
            }
            if let Ok(album_entries) = fs::read_dir(&artist_path) {
                for a_entry in album_entries.filter_map(|e| e.ok()) {
                    let album_path = a_entry.path();
                    let Some(album_dir_name) = album_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(String::from)
                    else {
                        continue;
                    };
                    if !is_non_symlink_dir(&album_path)
                        || album_dir_name.to_lowercase() != album_lower
                    {
                        continue;
                    }
                    if let Ok(photo_entries) = fs::read_dir(&album_path) {
                        let mut files: Vec<String> = photo_entries
                            .filter_map(|e| e.ok())
                            .map(|e| e.path())
                            .filter(|p| is_regular_image_file(p))
                            .filter_map(|p| {
                                p.file_name()
                                    .and_then(|n| n.to_str())
                                    .map(|n| format!("{artist_dir_name}/{album_dir_name}/{n}"))
                            })
                            .collect();
                        files.sort();
                        results.extend(files);
                    }
                }
            }
        }
    }

    results
}

fn count_images_in_dir(dir: &Path) -> usize {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| is_regular_image_file(&e.path()))
                .count()
        })
        .unwrap_or(0)
}

fn resolve_or_create_artist_dir(photos_root: &Path, safe_name: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(photos_root).map_err(|e| format!("Failed to prepare photo root: {e}"))?;
    let canon_root = fs::canonicalize(photos_root)
        .map_err(|e| format!("Failed to canonicalize photo root: {e}"))?;
    let target_lower = safe_name.to_lowercase();
    if let Ok(entries) = fs::read_dir(photos_root) {
        for entry in entries.filter_map(|e| e.ok()) {
            let p = entry.path();
            if is_non_symlink_dir(&p) {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name.to_lowercase() == target_lower {
                        let canon_p = fs::canonicalize(&p)
                            .map_err(|e| format!("Invalid photo directory: {e}"))?;
                        if canon_p.starts_with(&canon_root) {
                            return Ok(p);
                        }
                        return Err("Refusing to write outside photo root".to_string());
                    }
                }
            }
        }
    }
    let dir = photos_root.join(safe_name);
    if let Ok(meta) = fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err("Refusing to write into symlinked photo directory".to_string());
        }
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create photo directory: {e}"))?;
    let canon_dir =
        fs::canonicalize(&dir).map_err(|e| format!("Failed to canonicalize photo dir: {e}"))?;
    if !canon_dir.starts_with(&canon_root) {
        return Err("Photo directory escaped photo root".to_string());
    }
    Ok(dir)
}

fn fetch_from_deezer(client: &Client, artist: &str, artist_dir: &Path) -> Result<(), String> {
    let dest = artist_dir.join("deezer.jpg");
    let json: Value = client
        .get("https://api.deezer.com/search/artist")
        .query(&[("q", artist), ("limit", "5")])
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let items = json
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| "No Deezer data".to_string())?;
    let target_lower = artist.trim().to_lowercase();
    let best = items
        .iter()
        .find(|item| {
            item.get("name")
                .and_then(|n| n.as_str())
                .map(|n| n.trim().to_lowercase() == target_lower)
                .unwrap_or(false)
        })
        .or_else(|| items.first())
        .ok_or_else(|| "No match".to_string())?;

    let url = best
        .get("picture_xl")
        .or_else(|| best.get("picture_big"))
        .or_else(|| best.get("picture_medium"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing Deezer picture URL".to_string())?;

    if url.contains("/images/artist//") || url.contains("d41d8cd98f00b204e9800998ecf8427e") {
        return Err("Deezer placeholder image".to_string());
    }

    download_image_to(client, url, &dest)
}

fn fetch_from_audiodb(
    client: &Client,
    artist: &str,
    artist_dir: &Path,
    max_photos: usize,
) -> Result<(), String> {
    if max_photos == 0 {
        return Ok(());
    }
    let json: Value = client
        .get("https://www.theaudiodb.com/api/v1/json/2/search.php")
        .query(&[("s", artist)])
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let first = json
        .get("artists")
        .and_then(|a| a.as_array())
        .and_then(|arr| arr.first())
        .ok_or_else(|| "No TheAudioDB match".to_string())?;

    let fields = [
        ("strArtistFanart", "audiodb_fanart1.jpg"),
        ("strArtistFanart2", "audiodb_fanart2.jpg"),
        ("strArtistFanart3", "audiodb_fanart3.jpg"),
        ("strArtistFanart4", "audiodb_fanart4.jpg"),
        ("strArtistThumb", "audiodb_thumb.jpg"),
    ];

    let mut saved = 0usize;
    for (field, filename) in fields {
        if saved >= max_photos {
            break;
        }
        if let Some(url) = first.get(field).and_then(|v| v.as_str()) {
            let trimmed = url.trim();
            let upgraded = if let Some(rest) = trimmed.strip_prefix("http://") {
                format!("https://{rest}")
            } else {
                trimmed.to_string()
            };
            if upgraded.starts_with("https://") {
                let dest = artist_dir.join(filename);
                if dest.is_file() || download_image_to(client, &upgraded, &dest).is_ok() {
                    saved += 1;
                }
            }
        }
    }
    Ok(())
}

fn fetch_from_wikimedia_search(
    client: &Client,
    artist: &str,
    artist_dir: &Path,
    max_photos: usize,
) -> Result<(), String> {
    if max_photos == 0 {
        return Ok(());
    }
    let search_query = format!("\"{}\" filetype:bitmap", artist.replace('"', ""));
    let json: Value = client
        .get("https://commons.wikimedia.org/w/api.php")
        .query(&[
            ("action", "query"),
            ("generator", "search"),
            ("gsrnamespace", "6"),
            ("gsrsearch", search_query.as_str()),
            ("gsrlimit", "10"),
            ("prop", "imageinfo"),
            ("iiprop", "url|size|mime"),
            ("iiurlwidth", "1400"),
            ("format", "json"),
        ])
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let pages = json
        .get("query")
        .and_then(|q| q.get("pages"))
        .and_then(|p| p.as_object())
        .ok_or_else(|| "No Wikimedia search pages".to_string())?;

    let mut saved = 0usize;
    for page in pages.values() {
        if saved >= max_photos {
            break;
        }
        let title = page
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_lowercase();
        if title.contains("logo")
            || title.contains("signature")
            || title.contains("autograph")
            || title.contains("icon")
            || title.contains("flag")
            || title.contains("map")
        {
            continue;
        }
        let Some(info) = page
            .get("imageinfo")
            .and_then(|a| a.as_array())
            .and_then(|arr| arr.first())
        else {
            continue;
        };
        let mime = info.get("mime").and_then(|m| m.as_str()).unwrap_or("");
        if !matches!(mime, "image/jpeg" | "image/png" | "image/webp") {
            continue;
        }
        let width = info.get("width").and_then(|w| w.as_u64()).unwrap_or(0);
        let height = info.get("height").and_then(|h| h.as_u64()).unwrap_or(0);
        if width < 500 || height < 400 {
            continue;
        }

        if let Some(img_url) = info
            .get("thumburl")
            .or_else(|| info.get("url"))
            .and_then(|u| u.as_str())
        {
            let dest = artist_dir.join(format!("wikimedia_{}.jpg", saved + 1));
            if dest.is_file() || download_image_to(client, img_url, &dest).is_ok() {
                saved += 1;
            }
        }
    }

    Ok(())
}

fn fetch_from_wikimedia(client: &Client, artist: &str, artist_dir: &Path) -> Result<(), String> {
    let dest = artist_dir.join("wikimedia.jpg");
    let query = format!("artist:\"{}\"", artist.replace('"', ""));

    let mb_search: Value = client
        .get("https://musicbrainz.org/ws/2/artist/")
        .query(&[("query", query.as_str()), ("fmt", "json"), ("limit", "3")])
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let mb_artists = mb_search
        .get("artists")
        .and_then(|a| a.as_array())
        .ok_or_else(|| "No MusicBrainz artists".to_string())?;
    let target_lower = artist.trim().to_lowercase();
    let mb_artist = mb_artists
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(|n| n.as_str())
                .map(|n| n.trim().to_lowercase() == target_lower)
                .unwrap_or(false)
        })
        .or_else(|| mb_artists.first())
        .ok_or_else(|| "No MB match".to_string())?;

    let mbid = mb_artist
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|id| is_valid_uuid(id))
        .ok_or_else(|| "Missing or invalid MBID".to_string())?;

    let mb_rel: Value = client
        .get(format!("https://musicbrainz.org/ws/2/artist/{mbid}"))
        .query(&[("inc", "url-rels"), ("fmt", "json")])
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let relations = mb_rel
        .get("relations")
        .and_then(|r| r.as_array())
        .ok_or_else(|| "No MB relations".to_string())?;

    let wikidata_url = relations
        .iter()
        .find(|r| r.get("type").and_then(|t| t.as_str()) == Some("wikidata"))
        .and_then(|r| {
            r.get("url")
                .and_then(|u| u.get("resource"))
                .and_then(|s| s.as_str())
        })
        .ok_or_else(|| "No Wikidata link".to_string())?;

    let qid = wikidata_url
        .rsplit('/')
        .next()
        .filter(|q| is_valid_qid(q))
        .ok_or_else(|| "Invalid Wikidata QID".to_string())?;

    let wd_json: Value = client
        .get(format!(
            "https://www.wikidata.org/wiki/Special:EntityData/{qid}.json"
        ))
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let file_name = wd_json
        .get("entities")
        .and_then(|e| e.get(qid))
        .and_then(|e| e.get("claims"))
        .and_then(|c| c.get("P18"))
        .and_then(|p| p.as_array())
        .and_then(|arr| arr.first())
        .and_then(|claim| claim.get("mainsnak"))
        .and_then(|ms| ms.get("datavalue"))
        .and_then(|dv| dv.get("value"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "No Wikimedia P18 image".to_string())?;

    let encoded_name = percent_encode_component(file_name);
    let commons_url =
        format!("https://commons.wikimedia.org/wiki/Special:FilePath/{encoded_name}?width=1400");

    download_image_to(client, &commons_url, &dest)
}

fn download_image_to(client: &Client, url: &str, dest: &Path) -> Result<(), String> {
    let parsed = Url::parse(url).map_err(|e| format!("Invalid image URL: {e}"))?;
    if !is_allowed_remote_url(&parsed) {
        return Err("Refusing to download image from untrusted or non-HTTPS URL".to_string());
    }
    let parent = dest
        .parent()
        .ok_or_else(|| "Invalid image destination path".to_string())?;
    if !is_non_symlink_dir(parent) {
        return Err("Refusing to write image into symlinked or missing directory".to_string());
    }

    let resp = client.get(parsed).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    if !is_allowed_remote_url(resp.url()) {
        return Err("Blocked redirected image from untrusted host".to_string());
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_REMOTE_IMAGE_BYTES as u64 {
            return Err("Remote image exceeds maximum allowed size (15 MiB)".to_string());
        }
    }

    let mut bytes = Vec::new();
    resp.take((MAX_REMOTE_IMAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() < 2048 {
        return Err("Image too small".to_string());
    }
    if bytes.len() > MAX_REMOTE_IMAGE_BYTES {
        return Err("Remote image exceeds maximum allowed size (15 MiB)".to_string());
    }

    let format = image::guess_format(&bytes)
        .map_err(|_| "Downloaded file is not a recognized image".to_string())?;
    if !matches!(format, ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP) {
        return Err(format!("Unsupported remote image format: {format:?}"));
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(
        ".tmp_{}_{}_{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("photo"),
        std::process::id(),
        ts
    );
    let tmp_path = parent.join(tmp_name);
    fs::write(&tmp_path, &bytes).map_err(|e| e.to_string())?;
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.to_string());
    }
    Ok(())
}

fn percent_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            other => {
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_overlay_reads_readonly_0pics_and_writes_only_to_staging() {
        let tmp = std::env::temp_dir().join("music_player_gpui_test_photo_repo");
        let _ = fs::remove_dir_all(&tmp);
        let ro_dir = tmp.join("readonly_0pics");
        let stage_dir = tmp.join("staging_0pics");
        let src_img = tmp.join("picked.jpg");

        fs::create_dir_all(ro_dir.join("Radiohead")).unwrap();
        fs::write(ro_dir.join("Radiohead/live_2003.jpg"), b"ro_photo").unwrap();
        fs::write(&src_img, b"custom_photo").unwrap();

        let repo = PhotoRepository::new(ro_dir.clone(), stage_dir.clone());
        let found = repo.find_artist_photos("radiohead");
        assert_eq!(found, vec!["Radiohead/live_2003.jpg"]);
        assert_eq!(
            repo.resolve_photo_file("Radiohead/live_2003.jpg"),
            Some(ro_dir.join("Radiohead/live_2003.jpg"))
        );

        // Adding a custom photo writes ONLY into `stage_dir`, leaving `ro_dir` untouched!
        let updated = repo
            .add_custom_photo("Radiohead", None, src_img.to_str().unwrap())
            .unwrap();
        assert_eq!(updated.len(), 2);

        let ro_files: Vec<_> = fs::read_dir(ro_dir.join("Radiohead"))
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(ro_files.len(), 1, "Read-only 0pics must never receive new files");

        let stage_files: Vec<_> = fs::read_dir(stage_dir.join("Radiohead"))
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(stage_files.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_traversal_windows_drives_symlinks_and_readonly_deletes() {
        let tmp = std::env::temp_dir().join("ntvplay_test_photo_security");
        let _ = fs::remove_dir_all(&tmp);
        let ro_dir = tmp.join("readonly_pics");
        let stage_dir = tmp.join("staging_pics");
        let outside_dir = tmp.join("outside_secret");
        fs::create_dir_all(ro_dir.join("Band")).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(ro_dir.join("Band/cover.jpg"), b"primary_img").unwrap();
        fs::write(outside_dir.join("secret.jpg"), b"do_not_touch").unwrap();

        let repo = PhotoRepository::new(ro_dir.clone(), stage_dir.clone());

        // Path traversal, leading slash, Windows drive, NUL, and backslashes must be rejected
        for bad in [
            "../outside_secret/secret.jpg",
            "Band/../../outside_secret/secret.jpg",
            "/etc/passwd.jpg",
            "C:/Windows/System32/test.jpg",
            "Band\\cover.jpg",
            "Band/cov\0er.jpg",
        ] {
            assert!(
                validate_relative_photo_path(bad).is_none(),
                "Expected `{bad}` to be rejected"
            );
            assert!(repo.resolve_photo_file(bad).is_none());
        }

        // Read-only mode (live_writes_enabled = false) must refuse deleting primary_root photos
        assert!(repo.delete_photo_permanently("Band/cover.jpg").is_err());
        assert!(ro_dir.join("Band/cover.jpg").is_file());

        // Symlink escaping primary_root must be rejected for read and delete
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dir, ro_dir.join("LinkedBand")).unwrap();
            assert!(repo.resolve_photo_file("LinkedBand/secret.jpg").is_none());
            repo.set_live_writes_enabled(true);
            assert!(repo.delete_photo_permanently("LinkedBand/secret.jpg").is_err());
            assert!(outside_dir.join("secret.jpg").is_file());
        }

        // Remote URL allowlist checks
        assert!(is_allowed_remote_url(
            &Url::parse("https://e-cdns-images.dzcdn.net/images/artist/abc/1000x1000.jpg").unwrap()
        ));
        assert!(is_allowed_remote_url(
            &Url::parse("https://upload.wikimedia.org/wikipedia/commons/a/ab/Photo.jpg").unwrap()
        ));
        assert!(!is_allowed_remote_url(
            &Url::parse("http://www.theaudiodb.com/images/media/artist/thumb/x.jpg").unwrap()
        ));
        assert!(!is_allowed_remote_url(
            &Url::parse("https://evil.example.com/photo.jpg").unwrap()
        ));
        assert!(!is_allowed_remote_url(
            &Url::parse("https://127.0.0.1/photo.jpg").unwrap()
        ));

        let _ = fs::remove_dir_all(&tmp);
    }
}
