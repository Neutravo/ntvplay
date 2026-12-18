use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::MimeType;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use walkdir::WalkDir;

use crate::backend::db::{Database, OwnedTrack};
use crate::backend::events::{BackendEvent, EventSender};
use crate::backend::models::{ScanProgress, ScanResult, Track};

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "m4a", "alac", "aac", "ogg", "opus",
];
const COVER_FILENAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "folder.webp",
    "front.jpg",
    "front.jpeg",
    "front.png",
    "album.jpg",
    "album.jpeg",
    "album.png",
];
const BATCH_SIZE: usize = 200;

pub fn is_supported_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|s| s.eq_ignore_ascii_case(ext))
        })
}

pub fn scan_all_folders(
    events: Option<&EventSender>,
    db: &Database,
    covers_dir: &Path,
) -> Result<ScanResult, String> {
    scan_all_folders_with_options(events, db, covers_dir, false)
}

pub fn scan_all_folders_with_options(
    events: Option<&EventSender>,
    db: &Database,
    covers_dir: &Path,
    force_reparse: bool,
) -> Result<ScanResult, String> {
    fs::create_dir_all(covers_dir).map_err(|e| format!("Failed to create covers dir: {e}"))?;

    let folders = db.get_folders().map_err(|e| e.to_string())?;
    let existing_mtimes = if force_reparse {
        HashMap::new()
    } else {
        db.get_existing_track_mtimes().map_err(|e| e.to_string())?
    };

    let mut audio_files: Vec<(PathBuf, String)> = Vec::new();
    let mut present_paths = HashSet::new();

    for folder in folders {
        let root = Path::new(&folder.path);
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if !path.is_file() || !is_supported_audio(path) {
                continue;
            }
            if let Some(path_str) = path.to_str() {
                let s = path_str.to_string();
                present_paths.insert(s.clone());
                audio_files.push((path.to_path_buf(), s));
            }
        }
    }

    let total = audio_files.len();
    if let Some(tx) = events {
        let _ = tx.try_send(BackendEvent::ScanProgress(ScanProgress {
            scanned: 0,
            total,
            added_or_updated: 0,
            done: false,
        }));
    }

    let mut folder_cover_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut batch: Vec<OwnedTrack> = Vec::with_capacity(BATCH_SIZE);
    let mut added_or_updated = 0usize;
    let mut last_emit = Instant::now();

    for (idx, (path, path_str)) in audio_files.into_iter().enumerate() {
        let modified_at = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if existing_mtimes.get(&path_str) != Some(&modified_at) {
            let parsed = parse_single_track(
                &path,
                path_str,
                modified_at,
                covers_dir,
                &mut folder_cover_cache,
            );
            batch.push(parsed);
            added_or_updated += 1;

            if batch.len() >= BATCH_SIZE {
                db.upsert_tracks_batch(&batch).map_err(|e| e.to_string())?;
                batch.clear();
            }
        }

        let scanned = idx + 1;
        if last_emit.elapsed().as_millis() >= 150 || scanned == total {
            last_emit = Instant::now();
            if let Some(tx) = events {
                let _ = tx.try_send(BackendEvent::ScanProgress(ScanProgress {
                    scanned,
                    total,
                    added_or_updated,
                    done: false,
                }));
            }
        }
    }

    if !batch.is_empty() {
        db.upsert_tracks_batch(&batch).map_err(|e| e.to_string())?;
    }

    let removed = db
        .remove_missing_tracks(&present_paths)
        .map_err(|e| e.to_string())?;
    let total_tracks = db.count_tracks().map_err(|e| e.to_string())?;

    if let Some(tx) = events {
        let _ = tx.try_send(BackendEvent::ScanProgress(ScanProgress {
            scanned: total,
            total,
            added_or_updated,
            done: true,
        }));
    }

    Ok(ScanResult {
        added_or_updated,
        removed,
        total_tracks,
    })
}

#[allow(dead_code)]
pub fn index_loose_files(
    db: &Database,
    covers_dir: &Path,
    file_paths: &[String],
) -> Result<Vec<Track>, String> {
    fs::create_dir_all(covers_dir).map_err(|e| format!("Failed to create covers dir: {e}"))?;
    let mut folder_cover_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut batch: Vec<OwnedTrack> = Vec::new();
    let mut valid_paths: Vec<String> = Vec::new();

    for raw in file_paths {
        let path = Path::new(raw);
        if !path.is_file() || !is_supported_audio(path) {
            continue;
        }
        let modified_at = fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let parsed = parse_single_track(
            path,
            raw.clone(),
            modified_at,
            covers_dir,
            &mut folder_cover_cache,
        );
        valid_paths.push(raw.clone());
        batch.push(parsed);
    }

    if !batch.is_empty() {
        db.upsert_tracks_batch(&batch).map_err(|e| e.to_string())?;
    }

    db.get_tracks_by_paths(&valid_paths)
        .map_err(|e| e.to_string())
}

fn parse_single_track(
    path: &Path,
    path_str: String,
    modified_at: i64,
    covers_dir: &Path,
    folder_cover_cache: &mut HashMap<PathBuf, Option<String>>,
) -> OwnedTrack {
    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .to_string();

    let mut title = fallback_title;
    let mut artist = String::from("Unknown Artist");
    let mut album = String::from("Unknown Album");
    let mut album_artist: Option<String> = None;
    let mut year: Option<i32> = None;
    let mut track_number: Option<u32> = None;
    let mut disc_number: Option<u32> = None;
    let mut genre: Option<String> = None;
    let mut location: Option<String> = None;
    let mut duration_secs = 0.0f64;
    let mut cover_id: Option<String> = None;
    let mut replaygain_track_db: Option<f64> = None;
    let mut replaygain_album_db: Option<f64> = None;

    let parse_opts = ParseOptions::new().parsing_mode(ParsingMode::Relaxed);
    if let Ok(tagged_file) = Probe::open(path).and_then(|p| p.options(parse_opts).read()) {
        duration_secs = tagged_file.properties().duration().as_secs_f64();

        if let Some(tag) = tagged_file
            .primary_tag()
            .or_else(|| tagged_file.first_tag())
        {
            if let Some(t) = tag.title() {
                let s = t.trim();
                if !s.is_empty() {
                    title = s.to_string();
                }
            }
            if let Some(a) = tag.artist() {
                let s = a.trim();
                if !s.is_empty() {
                    artist = s.to_string();
                }
            }
            if let Some(al) = tag.album() {
                let s = al.trim();
                if !s.is_empty() {
                    album = s.to_string();
                }
            }
            if let Some(aa) = tag.get_string(&ItemKey::AlbumArtist) {
                let s = aa.trim();
                if !s.is_empty() {
                    album_artist = Some(s.to_string());
                }
            }
            if let Some(y) = tag.year() {
                if y > 0 {
                    year = Some(y as i32);
                }
            } else if let Some(date_str) = tag.get_string(&ItemKey::RecordingDate) {
                if let Some(parsed) = parse_year_from_str(date_str) {
                    year = Some(parsed);
                }
            }
            track_number = tag.track();
            disc_number = tag.disk();
            if let Some(g) = tag.genre() {
                let s = g.trim();
                if !s.is_empty() {
                    genre = Some(s.to_string());
                }
            }
            location = extract_location_from_tag(tag);

            if let Some(rg_t) = tag.get_string(&ItemKey::ReplayGainTrackGain) {
                replaygain_track_db = parse_replaygain_db(rg_t);
            }
            if let Some(rg_a) = tag.get_string(&ItemKey::ReplayGainAlbumGain) {
                replaygain_album_db = parse_replaygain_db(rg_a);
            }

            if let Some(pic) = tag.pictures().first() {
                let ext = mime_to_ext(pic.mime_type());
                if let Ok(id) = cache_cover_bytes(covers_dir, pic.data(), ext) {
                    cover_id = Some(id);
                }
            }
        }
        if location.is_none() {
            for extra_tag in tagged_file.tags() {
                if let Some(loc) = extract_location_from_tag(extra_tag) {
                    location = Some(loc);
                    break;
                }
            }
        }
    }

    if cover_id.is_none() {
        if let Some(parent) = path.parent() {
            let cached = folder_cover_cache
                .entry(parent.to_path_buf())
                .or_insert_with(|| find_and_cache_external_cover(parent, covers_dir));
            cover_id.clone_from(cached);
        }
    }

    OwnedTrack {
        path: path_str,
        title,
        artist,
        album,
        album_artist,
        year,
        track_number,
        disc_number,
        genre,
        location,
        duration_secs,
        cover_id,
        modified_at,
        replaygain_track_db,
        replaygain_album_db,
    }
}

fn find_and_cache_external_cover(dir: &Path, covers_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(usize, PathBuf)> = None;

    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if let Some(rank) = COVER_FILENAMES
                .iter()
                .position(|c| c.eq_ignore_ascii_case(name))
            {
                if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                    best = Some((rank, p));
                }
            }
        }
    }

    let (_, best_path) = best?;
    let bytes = fs::read(&best_path).ok()?;
    let ext = match best_path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("png") => "png",
        Some(e) if e.eq_ignore_ascii_case("webp") => "webp",
        _ => "jpg",
    };

    cache_cover_bytes(covers_dir, &bytes, ext).ok()
}

pub fn is_safe_cover_id(cover_id: &str) -> bool {
    if cover_id.is_empty()
        || cover_id.len() > 128
        || cover_id.contains('/')
        || cover_id.contains('\\')
        || cover_id.contains('\0')
        || cover_id.contains(':')
        || cover_id.contains("..")
    {
        return false;
    }
    let path = Path::new(cover_id);
    let mut comps = path.components();
    let Some(std::path::Component::Normal(_)) = comps.next() else {
        return false;
    };
    if comps.next().is_some() {
        return false;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("jpeg")
                || ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("webp")
        })
}

pub fn cache_cover_bytes(covers_dir: &Path, bytes: &[u8], ext: &str) -> Result<String, String> {
    let hash = fnv1a_64(bytes);
    let cover_id = format!("{hash:016x}.{ext}");
    let dest = covers_dir.join(&cover_id);
    if !dest.exists() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = covers_dir.join(format!(
            ".tmp_{hash:016x}_{}_{nanos}.{ext}",
            std::process::id()
        ));
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        if let Err(err) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            if !dest.exists() {
                return Err(err.to_string());
            }
        }
    }
    Ok(cover_id)
}

fn fnv1a_64(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn mime_to_ext(mime: Option<&MimeType>) -> &'static str {
    match mime {
        Some(MimeType::Png) => "png",
        Some(MimeType::Unknown(s)) if s.eq_ignore_ascii_case("image/webp") => "webp",
        _ => "jpg",
    }
}

fn parse_year_from_str(s: &str) -> Option<i32> {
    let bytes = s.as_bytes().get(..4)?;
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes)
        .ok()?
        .parse::<i32>()
        .ok()
        .filter(|&y| (1000..=3000).contains(&y))
}

fn parse_replaygain_db(s: &str) -> Option<f64> {
    let cleaned = s
        .trim()
        .trim_end_matches("dB")
        .trim_end_matches("db")
        .trim();
    cleaned.parse::<f64>().ok()
}

pub fn read_location_from_file(path: &Path) -> Option<String> {
    let parse_opts = ParseOptions::new().parsing_mode(ParsingMode::Relaxed);
    let tagged_file = Probe::open(path).ok()?.options(parse_opts).read().ok()?;
    if let Some(tag) = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag())
    {
        if let Some(loc) = extract_location_from_tag(tag) {
            return Some(loc);
        }
    }
    for tag in tagged_file.tags() {
        if let Some(loc) = extract_location_from_tag(tag) {
            return Some(loc);
        }
    }
    None
}

fn extract_location_from_tag(tag: &lofty::tag::Tag) -> Option<String> {
    for item in tag.items() {
        let matches_key = match item.key() {
            ItemKey::Unknown(k) => {
                k.eq_ignore_ascii_case("location") || k.eq_ignore_ascii_case("txxx:location")
            }
            _ => false,
        };
        if matches_key {
            if let Some(val) = item.value().text() {
                let s = val.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_safe_cover_id_rejects_traversal_and_non_images() {
        assert!(is_safe_cover_id("0123456789abcdef.jpg"));
        assert!(is_safe_cover_id("cover_123.webp"));
        assert!(!is_safe_cover_id(""));
        assert!(!is_safe_cover_id("../secret.jpg"));
        assert!(!is_safe_cover_id("sub/cover.jpg"));
        assert!(!is_safe_cover_id("/etc/passwd.jpg"));
        assert!(!is_safe_cover_id("C:cover.jpg"));
        assert!(!is_safe_cover_id("cover.sh"));
        assert!(!is_safe_cover_id("bad\0.png"));
    }
}
