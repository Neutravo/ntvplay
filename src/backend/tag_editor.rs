#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::TaggedFileExt;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, ItemValue, Tag, TagExt, TagItem};

use crate::backend::db::{BatchTrackMetadataUpdate, Database};
use crate::backend::library;
use crate::backend::models::{Track, TrackTagUpdate};

#[derive(Debug, Clone)]
pub struct AlbumTagUpdateResult {
    pub updated_track: Track,
    pub updated_tracks: Vec<Track>,
    pub album_tracks_updated: usize,
    pub cover_updated: bool,
}

fn load_or_create_tag(audio_path: &Path) -> Result<Tag, String> {
    let parse_opts = ParseOptions::new().parsing_mode(ParsingMode::Relaxed);
    let mut tagged_file = Probe::open(audio_path)
        .and_then(|p| p.options(parse_opts).read())
        .map_err(|e| {
            format!(
                "Failed to read existing tags from {}: {e}",
                audio_path.display()
            )
        })?;
    let primary_type = tagged_file.primary_tag_type();
    Ok(tagged_file
        .remove(primary_type)
        .unwrap_or_else(|| Tag::new(primary_type)))
}

/// Saves a lofty `Tag` to `audio_path` atomically by writing to a temporary copy
/// in the same directory and renaming over the original file only on success.
fn save_tag_atomically(tag: &Tag, audio_path: &Path) -> Result<(), String> {
    let parent = audio_path
        .parent()
        .ok_or_else(|| "Invalid audio file path (missing parent directory)".to_string())?;
    let ext = audio_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("tmp");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(
        ".ntvplay_tag_tmp_{}_{nanos}.{ext}",
        std::process::id()
    ));

    fs::copy(audio_path, &tmp_path)
        .map_err(|e| format!("Failed to stage audio copy before tag write: {e}"))?;
    if let Ok(meta) = fs::metadata(audio_path) {
        let _ = fs::set_permissions(&tmp_path, meta.permissions());
    }
    if let Err(err) = tag.save_to_path(&tmp_path, WriteOptions::default()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write tags to staged file: {err}"));
    }
    if let Err(err) = fs::rename(&tmp_path, audio_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to replace audio file atomically: {err}"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_shared_album_fields(
    tag: &mut Tag,
    final_artist: &str,
    final_album: &str,
    album_artist: Option<&str>,
    valid_year: Option<i32>,
    genre: Option<&str>,
    location: Option<&str>,
    new_cover: Option<&(MimeType, Vec<u8>, String)>,
) {
    tag.set_artist(final_artist.to_string());
    tag.set_album(final_album.to_string());

    match album_artist {
        Some(aa) => {
            tag.insert_text(ItemKey::AlbumArtist, aa.to_string());
        }
        None => {
            tag.remove_key(&ItemKey::AlbumArtist);
        }
    }

    match valid_year {
        Some(y) => tag.set_year(y as u32),
        None => tag.remove_year(),
    }

    match genre {
        Some(g) => tag.set_genre(g.to_string()),
        None => tag.remove_genre(),
    }

    tag.remove_key(&ItemKey::Unknown("LOCATION".to_string()));
    tag.remove_key(&ItemKey::Unknown("location".to_string()));
    tag.remove_key(&ItemKey::Unknown("Location".to_string()));
    if let Some(loc) = location {
        tag.insert(TagItem::new(
            ItemKey::Unknown("LOCATION".to_string()),
            ItemValue::Text(loc.to_string()),
        ));
    }

    if let Some((mime, bytes, _)) = new_cover {
        let picture = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(mime.clone()),
            None,
            bytes.clone(),
        );
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(picture);
    }
}

/// Writes edited track tags to disk and SQLite, propagating album-level metadata
/// (`Artist`, `Album Artist`, `Album`, `Year`, `Genre`, `Location`) AND any updated cover
/// to ALL tracks belonging to the same album.
pub fn write_track_tags(
    db: &Database,
    covers_dir: &Path,
    update: &TrackTagUpdate,
) -> Result<AlbumTagUpdateResult, String> {
    let existing = db
        .get_track_by_id(update.track_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Track not found in library".to_string())?;

    let target_audio_path = Path::new(&existing.path);
    if !target_audio_path.is_file() {
        return Err("Audio file no longer exists on disk".to_string());
    }

    let title = update.title.trim();
    if title.is_empty() {
        return Err("Title cannot be empty".to_string());
    }

    let artist = update.artist.trim();
    let album = update.album.trim();
    let final_artist = if artist.is_empty() {
        "Unknown Artist"
    } else {
        artist
    };
    let final_album = if album.is_empty() {
        "Unknown Album"
    } else {
        album
    };
    let album_artist = update
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let valid_year = update.year.filter(|&y| (1000..=3000).contains(&y));
    let valid_track_num = update.track_number.filter(|&n| n > 0);
    let valid_disc_num = update.disc_number.filter(|&d| d > 0);
    let genre = update
        .genre
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let location = update
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // Prepare new cover bytes + cache ID once if the user selected a new cover
    let new_cover: Option<(MimeType, Vec<u8>, String)> =
        if let Some(ref cover_path_str) = update.cover_file_path {
            let cover_path = Path::new(cover_path_str);
            let bytes =
                fs::read(cover_path).map_err(|e| format!("Failed to read cover image: {e}"))?;
            let (mime, ext) = detect_image_mime(cover_path, &bytes);
            fs::create_dir_all(covers_dir).map_err(|e| e.to_string())?;
            let cached_id = library::cache_cover_bytes(covers_dir, &bytes, ext)?;
            Some((mime, bytes, cached_id))
        } else {
            None
        };

    // Snapshot target track (or all tracks in the same album BEFORE modifying album/artist fields)
    let album_tracks = if update.apply_to_album {
        let mut tracks = db
            .get_tracks_in_same_album(&existing)
            .map_err(|e| e.to_string())?;
        if !tracks.iter().any(|t| t.id == existing.id) {
            tracks.push(existing.clone());
        }
        tracks
    } else {
        vec![existing.clone()]
    };

    struct PendingTrackDbUpdate {
        id: i64,
        title: String,
        track_number: Option<u32>,
        disc_number: Option<u32>,
        cover_id: Option<String>,
        modified_at: i64,
    }

    let mut pending_db_updates: Vec<PendingTrackDbUpdate> = Vec::with_capacity(album_tracks.len());

    for tr in album_tracks {
        let is_target = tr.id == existing.id;
        let audio_path = Path::new(&tr.path);
        let mut modified_at = tr.modified_at;

        if audio_path.is_file() {
            let mut tag = match load_or_create_tag(audio_path) {
                Ok(t) => t,
                Err(err) => {
                    if is_target {
                        return Err(err);
                    }
                    eprintln!("Skipping sibling track tag update ({}): {err}", tr.path);
                    continue;
                }
            };
            if is_target {
                tag.set_title(title.to_string());
                match valid_track_num {
                    Some(n) => tag.set_track(n),
                    None => tag.remove_track(),
                }
                match valid_disc_num {
                    Some(d) => tag.set_disk(d),
                    None => tag.remove_disk(),
                }
            }
            apply_shared_album_fields(
                &mut tag,
                final_artist,
                final_album,
                album_artist.as_deref(),
                valid_year,
                genre.as_deref(),
                location.as_deref(),
                new_cover.as_ref(),
            );

            if let Err(err) = save_tag_atomically(&tag, audio_path) {
                if is_target {
                    return Err(err);
                }
                eprintln!("Skipping sibling track DB update ({}): {err}", tr.path);
                continue;
            }
            if let Ok(meta) = fs::metadata(audio_path) {
                if let Ok(mod_time) = meta.modified() {
                    if let Ok(dur) = mod_time.duration_since(UNIX_EPOCH) {
                        modified_at = dur.as_secs() as i64;
                    }
                }
            }
        } else if is_target {
            return Err("Audio file no longer exists on disk".to_string());
        } else {
            continue;
        }

        let row_title = if is_target {
            title.to_string()
        } else {
            tr.title.clone()
        };
        let row_track_num = if is_target {
            valid_track_num
        } else {
            tr.track_number
        };
        let row_disc_num = if is_target {
            valid_disc_num
        } else {
            tr.disc_number
        };
        let row_cover_id = new_cover
            .as_ref()
            .map(|(_, _, cid)| cid.clone())
            .or_else(|| tr.cover_id.clone());

        pending_db_updates.push(PendingTrackDbUpdate {
            id: tr.id,
            title: row_title,
            track_number: row_track_num,
            disc_number: row_disc_num,
            cover_id: row_cover_id,
            modified_at,
        });
    }

    let db_rows: Vec<BatchTrackMetadataUpdate<'_>> = pending_db_updates
        .iter()
        .map(|u| BatchTrackMetadataUpdate {
            id: u.id,
            title: &u.title,
            artist: final_artist,
            album: final_album,
            album_artist: album_artist.as_deref(),
            year: valid_year,
            track_number: u.track_number,
            disc_number: u.disc_number,
            genre: genre.as_deref(),
            location: location.as_deref(),
            cover_id: u.cover_id.as_deref(),
            modified_at: u.modified_at,
        })
        .collect();

    let updated_tracks = db
        .batch_update_track_metadata(&db_rows)
        .map_err(|e| e.to_string())?;
    let album_tracks_updated = updated_tracks.len();
    let updated_track = updated_tracks
        .iter()
        .find(|t| t.id == existing.id)
        .cloned()
        .ok_or_else(|| "Failed to reload updated track".to_string())?;

    Ok(AlbumTagUpdateResult {
        updated_track,
        updated_tracks,
        album_tracks_updated,
        cover_updated: new_cover.is_some(),
    })
}

pub fn write_album_cover(
    db: &Database,
    covers_dir: &Path,
    track_id: i64,
    cover_file_path: &str,
) -> Result<Vec<Track>, String> {
    let target = db
        .get_track_by_id(track_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Track not found in library".to_string())?;

    let cover_path = Path::new(cover_file_path);
    let bytes = fs::read(cover_path).map_err(|e| format!("Failed to read cover image: {e}"))?;
    let (mime, ext) = detect_image_mime(cover_path, &bytes);

    fs::create_dir_all(covers_dir).map_err(|e| e.to_string())?;
    let cached_id = library::cache_cover_bytes(covers_dir, &bytes, ext)?;

    let album_tracks = db
        .get_tracks_in_same_album(&target)
        .map_err(|e| e.to_string())?;

    let mut written_covers: Vec<(i64, i64)> = Vec::with_capacity(album_tracks.len());

    for tr in album_tracks {
        let is_target = tr.id == target.id;
        let audio_path = Path::new(&tr.path);
        if !audio_path.is_file() {
            if is_target {
                return Err("Audio file no longer exists on disk".to_string());
            }
            continue;
        }

        let mut tag = match load_or_create_tag(audio_path) {
            Ok(t) => t,
            Err(err) => {
                if is_target {
                    return Err(err);
                }
                eprintln!("Skipping sibling track cover update ({}): {err}", tr.path);
                continue;
            }
        };

        let picture = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(mime.clone()),
            None,
            bytes.clone(),
        );
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(picture);

        match save_tag_atomically(&tag, audio_path) {
            Ok(()) => {
                let modified_at = fs::metadata(audio_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(tr.modified_at);
                written_covers.push((tr.id, modified_at));
            }
            Err(err) => {
                if is_target {
                    return Err(err);
                }
                eprintln!("Skipping sibling track cover DB update ({}): {err}", tr.path);
            }
        }
    }

    let db_updates: Vec<(i64, &str, i64)> = written_covers
        .iter()
        .map(|&(id, mtime)| (id, cached_id.as_str(), mtime))
        .collect();
    db.batch_update_track_covers(&db_updates)
        .map_err(|e| e.to_string())
}

fn detect_image_mime(path: &Path, bytes: &[u8]) -> (MimeType, &'static str) {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        return (MimeType::Png, "png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return (MimeType::Unknown("image/webp".to_string()), "webp");
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => (MimeType::Png, "png"),
        "webp" => (MimeType::Unknown("image/webp".to_string()), "webp"),
        _ => (MimeType::Jpeg, "jpg"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::db::NewTrack;
    use std::path::PathBuf;

    /// Generates a minimal valid PCM WAV file (44-byte header + 16 zero samples).
    fn minimal_wav_bytes() -> Vec<u8> {
        let data_len: u32 = 32;
        let riff_len: u32 = 36 + data_len;
        let mut buf = Vec::with_capacity((44 + data_len) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_len.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
        buf.extend_from_slice(&1u16.to_le_bytes()); // mono
        buf.extend_from_slice(&44100u32.to_le_bytes()); // sample rate
        buf.extend_from_slice(&88200u32.to_le_bytes()); // byte rate
        buf.extend_from_slice(&2u16.to_le_bytes()); // block align
        buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.resize((44 + data_len) as usize, 0);
        buf
    }

    #[test]
    fn tag_editor_writes_tags_and_album_cover_strictly_inside_test_fixtures() {
        let fixtures_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test-fixtures/audio");
        fs::create_dir_all(&fixtures_dir).expect("create test-fixtures/audio");

        let wav1 = fixtures_dir.join("phase5_fixture_track1.wav");
        let wav2 = fixtures_dir.join("phase5_fixture_track2.wav");
        let cover_png = fixtures_dir.join("phase5_fixture_cover.png");
        let temp_root = std::env::temp_dir().join("music_player_gpui_tag_editor_test");
        let _ = fs::remove_dir_all(&temp_root);
        fs::create_dir_all(&temp_root).unwrap();

        fs::write(&wav1, minimal_wav_bytes()).unwrap();
        fs::write(&wav2, minimal_wav_bytes()).unwrap();

        // Create a valid 2x2 PNG cover image
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 40, 80, 255]));
        img.save(&cover_png).unwrap();

        let db = Database::open(&temp_root.join("test.sqlite")).unwrap();
        let covers_dir = temp_root.join("covers");

        for (p, title, num) in [(&wav1, "Track One", 1), (&wav2, "Track Two", 2)] {
            db.upsert_track(&NewTrack {
                path: p.to_str().unwrap(),
                title,
                artist: "Test Band",
                album: "Fixture Album",
                album_artist: None,
                year: Some(2024),
                track_number: Some(num),
                disc_number: Some(1),
                genre: Some("Rock"),
                location: Some("Madrid, Spain"),
                duration_secs: 10.0,
                cover_id: None,
                modified_at: 0,
                replaygain_track_db: None,
                replaygain_album_db: None,
            })
            .unwrap();
        }

        let tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 2);

        // 1. Verify write_track_tags propagates Artist, Album Artist, Album, Year, Genre, Location & Cover to ALL album tracks
        let result = write_track_tags(
            &db,
            &covers_dir,
            &TrackTagUpdate {
                track_id: tracks[0].id,
                title: "Renamed Fixture Song".to_string(),
                artist: "Updated Band".to_string(),
                album: "Updated Album".to_string(),
                album_artist: Some("Updated Band".to_string()),
                year: Some(2025),
                track_number: Some(1),
                disc_number: Some(1),
                genre: Some("Post-Rock".to_string()),
                location: Some("Valencia, Spain".to_string()),
                cover_file_path: Some(cover_png.to_str().unwrap().to_string()),
                apply_to_album: true,
            },
        )
        .expect("write_track_tags succeeds on fixture");
        assert_eq!(result.updated_track.title, "Renamed Fixture Song");
        assert_eq!(result.album_tracks_updated, 2);
        assert!(result.cover_updated);

        // Verify track 2 received all album-shared metadata + cover while preserving its own title & track_number!
        let track2 = db.get_track_by_id(tracks[1].id).unwrap().unwrap();
        assert_eq!(track2.title, "Track Two");
        assert_eq!(track2.track_number, Some(2));
        assert_eq!(track2.artist, "Updated Band");
        assert_eq!(track2.album, "Updated Album");
        assert_eq!(track2.album_artist.as_deref(), Some("Updated Band"));
        assert_eq!(track2.year, Some(2025));
        assert_eq!(track2.genre.as_deref(), Some("Post-Rock"));
        assert_eq!(track2.location.as_deref(), Some("Valencia, Spain"));
        assert_eq!(track2.cover_id, result.updated_track.cover_id);

        // 2. Verify standalone write_album_cover also updates both tracks in the same album
        let batch = write_album_cover(
            &db,
            &covers_dir,
            tracks[0].id,
            cover_png.to_str().unwrap(),
        )
        .expect("write_album_cover succeeds on fixture album");
        assert_eq!(batch.len(), 2);
        assert!(batch[0].cover_id.is_some());
        assert_eq!(batch[0].cover_id, batch[1].cover_id);

        // Clean up temporary fixture files
        let _ = fs::remove_file(&wav1);
        let _ = fs::remove_file(&wav2);
        let _ = fs::remove_file(&cover_png);
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn refuses_to_wipe_tags_when_audio_file_is_unreadable() {
        let tmp = std::env::temp_dir().join("ntvplay_test_tag_editor_corrupt.mp3");
        fs::write(&tmp, b"not a valid audio header at all").unwrap();
        let res = load_or_create_tag(&tmp);
        assert!(
            res.is_err(),
            "Unreadable file must return Err instead of creating an empty tag"
        );
        let _ = fs::remove_file(&tmp);
    }
}
