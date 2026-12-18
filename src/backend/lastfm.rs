use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::artist_photos::PhotoRepository;
use crate::backend::db::Database;
use crate::backend::models::Track;

const LASTFM_API_URL: &str = "https://ws.audioscrobbler.com/2.0/";
const USER_AGENT: &str = "ntvplay/0.1 (desktop-gpui)";
const MAX_TOP_ARTIST_PAGES: usize = 5;

static SHARED_HTTP_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastFmConfig {
    pub api_key: String,
    pub api_secret: String,
    pub session_key: String,
    pub username: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastFmStatus {
    pub has_api_key: bool,
    pub has_api_secret: bool,
    pub authenticated: bool,
    pub username: Option<String>,
    pub ranked_artists_count: usize,
    pub last_rank_sync: Option<i64>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastFmAuthStart {
    pub token: String,
    pub auth_url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastFmTrackInfo {
    pub track_playcount: Option<u64>,
    pub track_all_time_rank: Option<u32>,
    pub album_playcount: Option<u64>,
    pub album_all_time_rank: Option<u32>,
    pub artist_playcount: Option<u64>,
    pub artist_all_time_rank: Option<u32>,
    pub user_loved: bool,
    pub can_love: bool,
    pub artist_photos: Vec<String>,
    pub username: Option<String>,
}

fn build_client() -> Result<Client, String> {
    SHARED_HTTP_CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .timeout(Duration::from_secs(12))
                .redirect(Policy::none())
                .build()
                .map_err(|e| format!("Failed to initialize HTTP client: {e}"))
        })
        .clone()
}

pub(crate) fn is_valid_lastfm_token_or_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn compute_api_sig(params: &BTreeMap<&str, &str>, secret: &str) -> String {
    let est_len: usize = params
        .iter()
        .map(|(k, v)| k.len() + v.len())
        .sum::<usize>()
        + secret.len();
    let mut payload = String::with_capacity(est_len);
    for (k, v) in params {
        if *k == "format" || *k == "callback" {
            continue;
        }
        payload.push_str(k);
        payload.push_str(v);
    }
    payload.push_str(secret);
    format!("{:x}", md5::compute(payload.as_bytes()))
}

fn check_lastfm_error(val: &Value) -> Result<(), String> {
    if let Some(code) = val.get("error").and_then(|e| e.as_i64()) {
        let msg = val
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Unknown Last.fm API error");
        return Err(format!("Last.fm error {code}: {msg}"));
    }
    Ok(())
}

fn parse_u64_field(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    v.as_str()?.trim().parse::<u64>().ok()
}

#[allow(dead_code)]
pub fn start_auth(api_key: &str, api_secret: &str) -> Result<LastFmAuthStart, String> {
    let key = api_key.trim();
    let secret = api_secret.trim();
    if key.is_empty() || secret.is_empty() {
        return Err("API Key and Shared Secret are required".to_string());
    }
    if !is_valid_lastfm_token_or_key(key) {
        return Err("Invalid Last.fm API Key format (expected alphanumeric characters)".to_string());
    }

    let mut sig_params = BTreeMap::new();
    sig_params.insert("api_key", key);
    sig_params.insert("method", "auth.getToken");
    let sig = compute_api_sig(&sig_params, secret);

    let client = build_client()?;
    let json: Value = client
        .get(LASTFM_API_URL)
        .query(&[
            ("method", "auth.getToken"),
            ("api_key", key),
            ("api_sig", sig.as_str()),
            ("format", "json"),
        ])
        .send()
        .map_err(|e| format!("Network error requesting Last.fm token: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm response: {e}"))?;

    check_lastfm_error(&json)?;

    let token = json
        .get("token")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| is_valid_lastfm_token_or_key(t))
        .ok_or_else(|| "Missing or invalid token in Last.fm response".to_string())?
        .to_string();

    let auth_url = format!("https://www.last.fm/api/auth/?api_key={key}&token={token}");

    open_url_in_browser(&auth_url);

    Ok(LastFmAuthStart { token, auth_url })
}

fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://www.last.fm/api/auth/?")
        || url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return;
    }

    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();

    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();

    #[cfg(target_os = "windows")]
    open_url_windows(url);
}

#[cfg(target_os = "windows")]
fn open_url_windows(url: &str) {
    use std::ffi::c_void;
    use std::iter;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(iter::once(0))
        .collect();
    let target: Vec<u16> = std::ffi::OsStr::new(url)
        .encode_wide()
        .chain(iter::once(0))
        .collect();

    // SAFETY: `op` and `target` are valid NUL-terminated UTF-16 buffers that outlive
    // the synchronous `ShellExecuteW` call; null pointers are documented as valid
    // for unused parameters, and `SW_SHOWNORMAL = 1`.
    unsafe {
        let _ = ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            1,
        );
    }
}

#[allow(dead_code)]
pub fn complete_auth(
    api_key: &str,
    api_secret: &str,
    token: &str,
) -> Result<(String, String), String> {
    let key = api_key.trim();
    let secret = api_secret.trim();
    let tok = token.trim();
    if key.is_empty() || secret.is_empty() || tok.is_empty() {
        return Err("Missing API Key, Secret, or authorization token".to_string());
    }
    if !is_valid_lastfm_token_or_key(key) || !is_valid_lastfm_token_or_key(tok) {
        return Err("Invalid Last.fm API Key or token format".to_string());
    }

    let mut sig_params = BTreeMap::new();
    sig_params.insert("api_key", key);
    sig_params.insert("method", "auth.getSession");
    sig_params.insert("token", tok);
    let sig = compute_api_sig(&sig_params, secret);

    let client = build_client()?;
    let json: Value = client
        .get(LASTFM_API_URL)
        .query(&[
            ("method", "auth.getSession"),
            ("api_key", key),
            ("token", tok),
            ("api_sig", sig.as_str()),
            ("format", "json"),
        ])
        .send()
        .map_err(|e| format!("Network error completing Last.fm auth: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm session response: {e}"))?;

    check_lastfm_error(&json)?;

    let session = json
        .get("session")
        .ok_or_else(|| "Missing session object in Last.fm response".to_string())?;
    let session_key = session
        .get("key")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing session key".to_string())?
        .to_string();
    let username = session
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing username".to_string())?
        .to_string();

    Ok((session_key, username))
}

#[allow(dead_code)]
pub fn set_track_love(
    config: &LastFmConfig,
    artist: &str,
    track: &str,
    loved: bool,
) -> Result<(), String> {
    let key = config.api_key.trim();
    let secret = config.api_secret.trim();
    let sk = config.session_key.trim();
    if key.is_empty() || secret.is_empty() || sk.is_empty() {
        return Err("Last.fm account is not authenticated for likes".to_string());
    }

    let method = if loved { "track.love" } else { "track.unlove" };
    let mut sig_params = BTreeMap::new();
    sig_params.insert("api_key", key);
    sig_params.insert("artist", artist);
    sig_params.insert("method", method);
    sig_params.insert("sk", sk);
    sig_params.insert("track", track);
    let sig = compute_api_sig(&sig_params, secret);

    let client = build_client()?;
    let json: Value = client
        .post(LASTFM_API_URL)
        .form(&[
            ("method", method),
            ("artist", artist),
            ("track", track),
            ("api_key", key),
            ("sk", sk),
            ("api_sig", sig.as_str()),
            ("format", "json"),
        ])
        .send()
        .map_err(|e| format!("Network error calling {method}: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm response for {method}: {e}"))?;

    check_lastfm_error(&json)?;
    Ok(())
}

pub fn scrobble_threshold_secs(duration_secs: f64) -> Option<f64> {
    if duration_secs <= 30.0 {
        return None;
    }
    Some((duration_secs * 0.5).min(240.0))
}

pub fn update_now_playing(config: &LastFmConfig, track: &Track) -> Result<(), String> {
    let key = config.api_key.trim();
    let secret = config.api_secret.trim();
    let sk = config.session_key.trim();
    if key.is_empty() || secret.is_empty() || sk.is_empty() {
        return Ok(());
    }
    let artist = track.artist.trim();
    let title = track.title.trim();
    if artist.is_empty() || title.is_empty() || artist.eq_ignore_ascii_case("Unknown Artist") {
        return Ok(());
    }

    let dur_str = if track.duration_secs > 0.0 {
        Some((track.duration_secs.round() as u64).to_string())
    } else {
        None
    };
    let album = if track.album.trim().is_empty() || track.album.eq_ignore_ascii_case("Unknown Album")
    {
        None
    } else {
        Some(track.album.trim())
    };

    let mut sig_params = BTreeMap::new();
    sig_params.insert("api_key", key);
    sig_params.insert("artist", artist);
    sig_params.insert("method", "track.updateNowPlaying");
    sig_params.insert("sk", sk);
    sig_params.insert("track", title);
    if let Some(al) = album {
        sig_params.insert("album", al);
    }
    if let Some(ref d) = dur_str {
        sig_params.insert("duration", d.as_str());
    }
    let sig = compute_api_sig(&sig_params, secret);

    let mut form: Vec<(&str, &str)> = vec![
        ("method", "track.updateNowPlaying"),
        ("artist", artist),
        ("track", title),
        ("api_key", key),
        ("sk", sk),
        ("api_sig", sig.as_str()),
        ("format", "json"),
    ];
    if let Some(al) = album {
        form.push(("album", al));
    }
    if let Some(ref d) = dur_str {
        form.push(("duration", d.as_str()));
    }

    let client = build_client()?;
    let json: Value = client
        .post(LASTFM_API_URL)
        .form(&form)
        .send()
        .map_err(|e| format!("Network error calling track.updateNowPlaying: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm response for track.updateNowPlaying: {e}"))?;

    check_lastfm_error(&json)?;
    Ok(())
}

pub fn scrobble_track(
    config: &LastFmConfig,
    track: &Track,
    started_timestamp: i64,
) -> Result<(), String> {
    let key = config.api_key.trim();
    let secret = config.api_secret.trim();
    let sk = config.session_key.trim();
    if key.is_empty() || secret.is_empty() || sk.is_empty() {
        return Ok(());
    }
    let artist = track.artist.trim();
    let title = track.title.trim();
    if artist.is_empty() || title.is_empty() || artist.eq_ignore_ascii_case("Unknown Artist") {
        return Ok(());
    }

    let ts_str = started_timestamp.to_string();
    let dur_str = if track.duration_secs > 0.0 {
        Some((track.duration_secs.round() as u64).to_string())
    } else {
        None
    };
    let track_num_str = track.track_number.map(|n| n.to_string());
    let album = if track.album.trim().is_empty() || track.album.eq_ignore_ascii_case("Unknown Album")
    {
        None
    } else {
        Some(track.album.trim())
    };
    let album_artist = track
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut sig_params = BTreeMap::new();
    sig_params.insert("api_key", key);
    sig_params.insert("artist", artist);
    sig_params.insert("method", "track.scrobble");
    sig_params.insert("sk", sk);
    sig_params.insert("timestamp", ts_str.as_str());
    sig_params.insert("track", title);
    if let Some(al) = album {
        sig_params.insert("album", al);
    }
    if let Some(aa) = album_artist {
        sig_params.insert("albumArtist", aa);
    }
    if let Some(ref d) = dur_str {
        sig_params.insert("duration", d.as_str());
    }
    if let Some(ref tn) = track_num_str {
        sig_params.insert("trackNumber", tn.as_str());
    }
    let sig = compute_api_sig(&sig_params, secret);

    let mut form: Vec<(&str, &str)> = vec![
        ("method", "track.scrobble"),
        ("artist", artist),
        ("track", title),
        ("timestamp", ts_str.as_str()),
        ("api_key", key),
        ("sk", sk),
        ("api_sig", sig.as_str()),
        ("format", "json"),
    ];
    if let Some(al) = album {
        form.push(("album", al));
    }
    if let Some(aa) = album_artist {
        form.push(("albumArtist", aa));
    }
    if let Some(ref d) = dur_str {
        form.push(("duration", d.as_str()));
    }
    if let Some(ref tn) = track_num_str {
        form.push(("trackNumber", tn.as_str()));
    }

    let client = build_client()?;
    let json: Value = client
        .post(LASTFM_API_URL)
        .form(&form)
        .send()
        .map_err(|e| format!("Network error calling track.scrobble: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm response for track.scrobble: {e}"))?;

    check_lastfm_error(&json)?;
    Ok(())
}

#[allow(dead_code)]
pub fn sync_top_artists(db: &Database, config: &LastFmConfig) -> Result<usize, String> {
    let key = config.api_key.trim();
    let user = config.username.trim();
    if key.is_empty() || user.is_empty() {
        return Err("API Key and username are required to sync top artists".to_string());
    }

    let client = build_client()?;
    let mut rankings: Vec<(String, u32, u64)> = Vec::new();
    let mut page = 1usize;

    while page <= MAX_TOP_ARTIST_PAGES {
        let page_str = page.to_string();
        let json: Value = client
            .get(LASTFM_API_URL)
            .query(&[
                ("method", "user.getTopArtists"),
                ("user", user),
                ("api_key", key),
                ("period", "overall"),
                ("limit", "1000"),
                ("page", page_str.as_str()),
                ("format", "json"),
            ])
            .send()
            .map_err(|e| format!("Network error syncing top artists: {e}"))?
            .json()
            .map_err(|e| format!("Invalid top artists response: {e}"))?;

        check_lastfm_error(&json)?;

        let Some(top) = json.get("topartists") else {
            break;
        };

        let total_pages = top
            .get("@attr")
            .and_then(|a| a.get("totalPages"))
            .and_then(|p| p.as_str())
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(1);

        let list: Vec<&Value> = match top.get("artist") {
            Some(Value::Array(arr)) => arr.iter().collect(),
            Some(obj @ Value::Object(_)) => vec![obj],
            _ => Vec::new(),
        };

        if list.is_empty() {
            break;
        }

        for item in list {
            let Some(name) = item
                .get("name")
                .and_then(|n| n.as_str())
                .filter(|n| !n.trim().is_empty())
                .map(|n| n.trim().to_lowercase())
            else {
                continue;
            };
            let rank = item
                .get("@attr")
                .and_then(|a| a.get("rank"))
                .and_then(|r| r.as_str())
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or((rankings.len() + 1) as u32);
            let playcount = parse_u64_field(item.get("playcount")).unwrap_or(0);
            rankings.push((name, rank, playcount));
        }

        if page >= total_pages {
            break;
        }
        page += 1;
    }

    let count = rankings.len();
    db.replace_lastfm_top_artists(&rankings)
        .map_err(|e| e.to_string())?;
    let _ = sync_top_tracks(db, config);
    let _ = sync_top_albums(db, config);
    Ok(count)
}

/// Fetches the user's global Top-100 all-time tracks from Last.fm (`user.getTopTracks`)
/// and caches them in SQLite for `SONG: n1 PLAYS (#n2)` ranking badges.
pub fn sync_top_tracks(db: &Database, config: &LastFmConfig) -> Result<usize, String> {
    let key = config.api_key.trim();
    let user = config.username.trim();
    if key.is_empty() || user.is_empty() {
        return Err("Last.fm API Key and Username are required to sync top tracks".to_string());
    }

    let client = build_client()?;
    let json: Value = client
        .get(LASTFM_API_URL)
        .query(&[
            ("method", "user.getTopTracks"),
            ("user", user),
            ("period", "overall"),
            ("limit", "100"),
            ("page", "1"),
            ("api_key", key),
            ("format", "json"),
        ])
        .send()
        .map_err(|e| format!("Network error syncing top tracks: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm top tracks response: {e}"))?;

    check_lastfm_error(&json)?;

    let mut rankings: Vec<(String, String, u32, u64)> = Vec::new();
    if let Some(items) = json
        .get("toptracks")
        .and_then(|tt| tt.get("track"))
        .and_then(|v| v.as_array())
    {
        for (idx, item) in items.iter().enumerate() {
            let track_name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let artist_name = item
                .get("artist")
                .and_then(|a| a.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            if track_name.is_empty() || artist_name.is_empty() {
                continue;
            }
            let rank = item
                .get("@attr")
                .and_then(|a| a.get("rank"))
                .and_then(|r| r.as_str())
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or((idx + 1) as u32);
            if rank > 100 {
                continue;
            }
            let playcount = parse_u64_field(item.get("playcount")).unwrap_or(0);
            rankings.push((artist_name, track_name, rank, playcount));
        }
    }

    let count = rankings.len();
    db.replace_lastfm_top_tracks(&rankings)
        .map_err(|e| e.to_string())?;
    Ok(count)
}

/// Fetches the user's global Top-100 all-time albums from Last.fm (`user.getTopAlbums`)
/// and caches them in SQLite for `ALBUM: n1 PLAYS (#n2)` ranking badges.
pub fn sync_top_albums(db: &Database, config: &LastFmConfig) -> Result<usize, String> {
    let key = config.api_key.trim();
    let user = config.username.trim();
    if key.is_empty() || user.is_empty() {
        return Err("Last.fm API Key and Username are required to sync top albums".to_string());
    }

    let client = build_client()?;
    let json: Value = client
        .get(LASTFM_API_URL)
        .query(&[
            ("method", "user.getTopAlbums"),
            ("user", user),
            ("period", "overall"),
            ("limit", "100"),
            ("page", "1"),
            ("api_key", key),
            ("format", "json"),
        ])
        .send()
        .map_err(|e| format!("Network error syncing top albums: {e}"))?
        .json()
        .map_err(|e| format!("Invalid Last.fm top albums response: {e}"))?;

    check_lastfm_error(&json)?;

    let mut rankings: Vec<(String, String, u32, u64)> = Vec::new();
    if let Some(items) = json
        .get("topalbums")
        .and_then(|ta| ta.get("album"))
        .and_then(|v| v.as_array())
    {
        for (idx, item) in items.iter().enumerate() {
            let album_name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let artist_name = item
                .get("artist")
                .and_then(|a| a.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            if album_name.is_empty() || artist_name.is_empty() {
                continue;
            }
            let rank = item
                .get("@attr")
                .and_then(|a| a.get("rank"))
                .and_then(|r| r.as_str())
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or((idx + 1) as u32);
            if rank > 100 {
                continue;
            }
            let playcount = parse_u64_field(item.get("playcount")).unwrap_or(0);
            rankings.push((artist_name, album_name, rank, playcount));
        }
    }

    let count = rankings.len();
    db.replace_lastfm_top_albums(&rankings)
        .map_err(|e| e.to_string())?;
    Ok(count)
}

pub fn fetch_track_info(
    db: &Database,
    photo_repo: &PhotoRepository,
    config: &LastFmConfig,
    artist: &str,
    track: &str,
    album: Option<&str>,
) -> LastFmTrackInfo {
    let mut info = LastFmTrackInfo {
        can_love: !config.api_key.trim().is_empty()
            && !config.api_secret.trim().is_empty()
            && !config.session_key.trim().is_empty(),
        username: if config.username.trim().is_empty() {
            None
        } else {
            Some(config.username.trim().to_string())
        },
        ..Default::default()
    };

    let artist_trimmed = artist.trim();
    let track_trimmed = track.trim();
    if artist_trimmed.is_empty() || artist_trimmed.eq_ignore_ascii_case("Unknown Artist") {
        return info;
    }

    let mut photos = photo_repo.get_or_fetch_artist_photos(artist_trimmed, album);
    if let Ok(Some(default_photo)) = db.get_default_artist_photo(artist_trimmed) {
        if let Some(pos) = photos.iter().position(|p| p == &default_photo) {
            if pos > 0 {
                let chosen = photos.remove(pos);
                photos.insert(0, chosen);
            }
        }
    }
    info.artist_photos = photos;

    if let Ok(Some((rank, cached_plays))) = db.get_lastfm_artist_rank(artist_trimmed) {
        if rank <= 100 {
            info.artist_all_time_rank = Some(rank);
        }
        info.artist_playcount = Some(cached_plays);
    }

    let key = config.api_key.trim();
    let user = config.username.trim();
    if !key.is_empty() && !user.is_empty() && !db.has_lastfm_top_tracks().unwrap_or(true) {
        let _ = sync_top_tracks(db, config);
    }
    if !key.is_empty() && !user.is_empty() && !db.has_lastfm_top_albums().unwrap_or(true) {
        let _ = sync_top_albums(db, config);
    }
    if !track_trimmed.is_empty() {
        if let Ok(Some((rank, cached_plays))) =
            db.get_lastfm_track_rank(artist_trimmed, track_trimmed)
        {
            if rank <= 100 {
                info.track_all_time_rank = Some(rank);
            }
            if info.track_playcount.is_none() {
                info.track_playcount = Some(cached_plays);
            }
        }
    }

    let album_trimmed = album
        .map(str::trim)
        .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("Unknown Album"));
    if let Some(album_name) = album_trimmed {
        if let Ok(Some((rank, cached_plays))) =
            db.get_lastfm_album_rank(artist_trimmed, album_name)
        {
            if rank <= 100 {
                info.album_all_time_rank = Some(rank);
            }
            if info.album_playcount.is_none() {
                info.album_playcount = Some(cached_plays);
            }
        }
    }

    if key.is_empty() || user.is_empty() {
        return info;
    }

    let Ok(client) = build_client() else {
        return info;
    };

    if !track_trimmed.is_empty() {
        if let Ok(resp) = client
            .get(LASTFM_API_URL)
            .query(&[
                ("method", "track.getInfo"),
                ("artist", artist_trimmed),
                ("track", track_trimmed),
                ("username", user),
                ("autocorrect", "1"),
                ("api_key", key),
                ("format", "json"),
            ])
            .send()
        {
            if let Ok(json) = resp.json::<Value>() {
                if let Some(tr) = json.get("track") {
                    if let Some(live_plays) = parse_u64_field(tr.get("userplaycount")) {
                        info.track_playcount = Some(live_plays);
                    }
                    info.user_loved = tr
                        .get("userloved")
                        .and_then(|v| v.as_str())
                        .map(|s| s == "1")
                        .unwrap_or(false);
                }
            }
        }
    }

    if let Some(album_name) = album_trimmed {
        if let Ok(resp) = client
            .get(LASTFM_API_URL)
            .query(&[
                ("method", "album.getInfo"),
                ("artist", artist_trimmed),
                ("album", album_name),
                ("username", user),
                ("autocorrect", "1"),
                ("api_key", key),
                ("format", "json"),
            ])
            .send()
        {
            if let Ok(json) = resp.json::<Value>() {
                if let Some(al) = json.get("album") {
                    if let Some(live_plays) = parse_u64_field(al.get("userplaycount")) {
                        info.album_playcount = Some(live_plays);
                    }
                }
            }
        }
    }

    if let Ok(resp) = client
        .get(LASTFM_API_URL)
        .query(&[
            ("method", "artist.getInfo"),
            ("artist", artist_trimmed),
            ("username", user),
            ("autocorrect", "1"),
            ("api_key", key),
            ("format", "json"),
        ])
        .send()
    {
        if let Ok(json) = resp.json::<Value>() {
            if let Some(stats) = json.get("artist").and_then(|a| a.get("stats")) {
                if let Some(live_plays) = parse_u64_field(stats.get("userplaycount")) {
                    info.artist_playcount = Some(live_plays);
                }
            }
        }
    }

    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_valid_lastfm_md5_signature() {
        let mut params = BTreeMap::new();
        params.insert("method", "track.love");
        params.insert("artist", "Pink Floyd");
        params.insert("track", "Time");
        params.insert("api_key", "testkey");
        params.insert("sk", "session123");
        params.insert("format", "json");

        let sig = compute_api_sig(&params, "mysecret");
        let expected_raw =
            "api_keytestkeyartistPink Floydmethodtrack.lovesksession123trackTimemysecret";
        let expected = format!("{:x}", md5::compute(expected_raw.as_bytes()));
        assert_eq!(sig, expected);
    }

    #[test]
    fn enforces_official_scrobble_threshold() {
        assert_eq!(scrobble_threshold_secs(29.0), None);
        assert_eq!(scrobble_threshold_secs(30.0), None);
        assert_eq!(scrobble_threshold_secs(200.0), Some(100.0));
        assert_eq!(scrobble_threshold_secs(600.0), Some(240.0));
    }

    #[test]
    fn validates_strict_alphanumeric_tokens_and_keys() {
        assert!(is_valid_lastfm_token_or_key("0123456789abcdefABCDEF"));
        assert!(!is_valid_lastfm_token_or_key(""));
        assert!(!is_valid_lastfm_token_or_key("abc&cb=https://evil.example"));
        assert!(!is_valid_lastfm_token_or_key("token with spaces"));
        assert!(!is_valid_lastfm_token_or_key("token\"quote"));
    }
}
