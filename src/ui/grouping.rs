use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use crate::backend::models::Track;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowseTab {
    #[default]
    Discography,
    Artists,
    Albums,
}

impl BrowseTab {
    pub const ALL: [BrowseTab; 3] = [BrowseTab::Discography, BrowseTab::Artists, BrowseTab::Albums];

    pub fn label(self) -> &'static str {
        match self {
            BrowseTab::Discography => "DISCOGRAPHY",
            BrowseTab::Artists => "ARTISTS",
            BrowseTab::Albums => "ALBUMS",
        }
    }

    pub fn next(self) -> Self {
        match self {
            BrowseTab::Discography => BrowseTab::Artists,
            BrowseTab::Artists => BrowseTab::Albums,
            BrowseTab::Albums => BrowseTab::Discography,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            BrowseTab::Discography => BrowseTab::Albums,
            BrowseTab::Artists => BrowseTab::Discography,
            BrowseTab::Albums => BrowseTab::Artists,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AlbumGroup {
    pub title: String,
    pub year: Option<i32>,
    pub cover_id: Option<String>,
    pub tracks: Arc<[Arc<Track>]>,
}

#[derive(Clone, Debug)]
pub struct ArtistGroup {
    pub key: String,
    pub name: String,
    pub albums: Vec<AlbumGroup>,
    pub total_tracks: usize,
    pub representative_cover_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FlatAlbumEntry {
    pub artist_name: String,
    pub album: AlbumGroup,
}

#[derive(Clone, Debug)]
pub enum DiscographyRow {
    ArtistHeader {
        artist_name: String,
        is_first: bool,
    },
    AlbumHeader {
        album_title: String,
        year: Option<i32>,
        cover_id: Option<String>,
        track_count: usize,
        album_tracks: Arc<[Arc<Track>]>,
    },
    TrackRow {
        track: Arc<Track>,
        nav_idx: usize,
        is_last_in_album: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct DiscographyLayout {
    pub rows: Vec<DiscographyRow>,
    /// O(1) mapping from navigable track index -> row index in `rows` for `scroll_to_reveal_item`.
    pub nav_to_row_ix: Vec<usize>,
    /// Sequential flattened playback queue for Discography results (zero deep Track clones).
    pub nav_tracks: Vec<Arc<Track>>,
}

fn push_lowercase(dst: &mut String, src: &str) {
    for ch in src.chars() {
        for lc in ch.to_lowercase() {
            dst.push(lc);
        }
    }
}

fn cmp_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.chars().flat_map(char::to_lowercase);
    let mut bi = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ai.next(), bi.next()) {
            (Some(ca), Some(cb)) if ca != cb => return ca.cmp(&cb),
            (Some(_), Some(_)) => continue,
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
        }
    }
}

fn eq_trimmed_lowercase(raw: &str, needle_lower: &str) -> bool {
    let mut ai = raw.trim().chars().flat_map(char::to_lowercase);
    let mut bi = needle_lower.chars();
    loop {
        match (ai.next(), bi.next()) {
            (Some(ca), Some(cb)) if ca == cb => continue,
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Precomputed lowercase search index for 0 ms instant filtering even on 10,000+ tracks.
#[derive(Clone, Debug, Default)]
pub struct LibrarySearchIndex {
    tracks: Vec<Arc<Track>>,
    blobs: Vec<String>,
}

impl LibrarySearchIndex {
    pub fn from_tracks(tracks: Vec<Track>) -> Self {
        let mut arc_tracks = Vec::with_capacity(tracks.len());
        let mut blobs = Vec::with_capacity(tracks.len());
        for t in tracks {
            let mut blob = String::with_capacity(
                t.title.len() + t.artist.len() + t.album.len() + 32,
            );
            push_lowercase(&mut blob, &t.title);
            blob.push('\u{1f}');
            push_lowercase(&mut blob, &t.artist);
            blob.push('\u{1f}');
            if let Some(ref aa) = t.album_artist {
                push_lowercase(&mut blob, aa);
            }
            blob.push('\u{1f}');
            push_lowercase(&mut blob, &t.album);
            blob.push('\u{1f}');
            if let Some(ref g) = t.genre {
                push_lowercase(&mut blob, g);
            }
            blob.push('\u{1f}');
            if let Some(ref loc) = t.location {
                push_lowercase(&mut blob, loc);
            }
            blob.push('\u{1f}');
            if let Some(y) = t.year {
                let _ = write!(blob, "{y}");
            }
            blobs.push(blob);
            arc_tracks.push(Arc::new(t));
        }
        Self {
            tracks: arc_tracks,
            blobs,
        }
    }

    pub fn total_tracks(&self) -> usize {
        self.tracks.len()
    }

    /// Mirrors SQLite `db.search_tracks` fields (title, artist, album_artist, album, genre, location, year).
    pub fn filter(&self, query: &str) -> Vec<Arc<Track>> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return self.tracks.clone();
        }
        let mut out = Vec::new();
        for (idx, blob) in self.blobs.iter().enumerate() {
            if blob.contains(&needle) {
                out.push(Arc::clone(&self.tracks[idx]));
            }
        }
        out
    }
}

/// Groups tracks strictly by Artist -> Album, sorting albums chronologically
/// by release year (oldest to newest), tracks by disc/track number, and ranking
/// 100% exact matches first when `query` is non-empty.
pub fn group_tracks_by_artist_and_album(tracks: &[Arc<Track>], query: &str) -> Vec<ArtistGroup> {
    struct AlbumAcc {
        title: String,
        year: Option<i32>,
        cover_id: Option<String>,
        tracks: Vec<Arc<Track>>,
    }

    struct ArtistAcc {
        name: String,
        albums: HashMap<String, AlbumAcc>,
    }

    let mut artist_map: HashMap<String, ArtistAcc> = HashMap::with_capacity(tracks.len() / 8 + 4);

    for track in tracks {
        let artist_name = track
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let a = track.artist.trim();
                if a.is_empty() { None } else { Some(a) }
            })
            .unwrap_or("Unknown Artist");
        let artist_key = artist_name.to_lowercase();

        let artist_entry = artist_map
            .entry(artist_key)
            .or_insert_with(|| ArtistAcc {
                name: artist_name.to_string(),
                albums: HashMap::new(),
            });

        let album_title = {
            let a = track.album.trim();
            if a.is_empty() { "Unknown Album" } else { a }
        };
        let mut album_key = String::with_capacity(album_title.len() + 10);
        push_lowercase(&mut album_key, album_title);
        album_key.push_str("::");
        match track.year {
            Some(y) => {
                let _ = write!(album_key, "{y}");
            }
            None => album_key.push_str("unknown"),
        }

        let album_entry = artist_entry
            .albums
            .entry(album_key)
            .or_insert_with(|| AlbumAcc {
                title: album_title.to_string(),
                year: track.year,
                cover_id: track.cover_id.clone(),
                tracks: Vec::new(),
            });
        if album_entry.cover_id.is_none() && track.cover_id.is_some() {
            album_entry.cover_id.clone_from(&track.cover_id);
        }
        album_entry.tracks.push(Arc::clone(track));
    }

    let normalized_query = query.trim().to_lowercase();

    let mut artists: Vec<ArtistGroup> = artist_map
        .into_iter()
        .map(|(key, entry)| {
            let mut albums: Vec<AlbumGroup> = entry
                .albums
                .into_values()
                .map(|mut album| {
                    album.tracks.sort_by(|a, b| {
                        let disc_a = a.disc_number.unwrap_or(1);
                        let disc_b = b.disc_number.unwrap_or(1);
                        disc_a
                            .cmp(&disc_b)
                            .then_with(|| {
                                let num_a = a.track_number.unwrap_or(9999);
                                let num_b = b.track_number.unwrap_or(9999);
                                num_a.cmp(&num_b)
                            })
                            .then_with(|| cmp_case_insensitive(&a.title, &b.title))
                    });
                    AlbumGroup {
                        title: album.title,
                        year: album.year,
                        cover_id: album.cover_id,
                        tracks: Arc::from(album.tracks),
                    }
                })
                .collect();

            // Chronological: oldest to newest; unknown year goes last
            albums.sort_by(|a, b| match (a.year, b.year) {
                (Some(ya), Some(yb)) if ya != yb => ya.cmp(&yb),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                _ => cmp_case_insensitive(&a.title, &b.title),
            });

            let total_tracks = albums.iter().map(|al| al.tracks.len()).sum();
            let representative_cover_id = albums.iter().find_map(|al| al.cover_id.clone());

            ArtistGroup {
                key,
                name: entry.name,
                albums,
                total_tracks,
                representative_cover_id,
            }
        })
        .collect();

    if normalized_query.is_empty() {
        artists.sort_by(|a, b| a.key.cmp(&b.key));
    } else {
        let mut ranked: Vec<(u8, ArtistGroup)> = artists
            .into_iter()
            .map(|group| {
                let rank = if eq_trimmed_lowercase(&group.name, &normalized_query) {
                    // 0 = 100% exact artist match
                    0u8
                } else if group.albums.iter().any(|al| {
                    eq_trimmed_lowercase(&al.title, &normalized_query)
                        || al.tracks.iter().any(|tr| {
                            eq_trimmed_lowercase(&tr.title, &normalized_query)
                                || eq_trimmed_lowercase(&tr.artist, &normalized_query)
                        })
                }) {
                    // 1 = 100% exact album or track title/artist match within this artist
                    1
                } else if group.key.starts_with(&normalized_query) {
                    // 2 = artist name starts with the query
                    2
                } else {
                    3
                };
                (rank, group)
            })
            .collect();
        ranked.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| a.key.cmp(&b.key)));
        artists = ranked.into_iter().map(|(_, g)| g).collect();
    }

    artists
}

/// Flattens all albums across artist groups for the `ALBUMS` tab, prioritizing
/// 100% exact album title matches first and 100% exact artist matches second.
pub fn flatten_albums_for_tab(groups: &[ArtistGroup], query: &str) -> Vec<FlatAlbumEntry> {
    let total_albums: usize = groups.iter().map(|a| a.albums.len()).sum();
    let mut list = Vec::with_capacity(total_albums);
    for artist in groups {
        for album in &artist.albums {
            list.push(FlatAlbumEntry {
                artist_name: artist.name.clone(),
                album: album.clone(),
            });
        }
    }

    let q = query.trim().to_lowercase();
    if !q.is_empty() {
        list.sort_by_cached_key(|entry| {
            if eq_trimmed_lowercase(&entry.album.title, &q) {
                0u8
            } else if eq_trimmed_lowercase(&entry.artist_name, &q) {
                1
            } else {
                2
            }
        });
    }

    list
}

/// Builds the flat virtualizable row list for the `DISCOGRAPHY` tab, ensuring
/// every track has its own list row index for O(1) keyboard `scroll_to_reveal_item`.
pub fn build_discography_layout(groups: &[ArtistGroup]) -> DiscographyLayout {
    let total_albums: usize = groups.iter().map(|a| a.albums.len()).sum();
    let total_tracks: usize = groups.iter().map(|a| a.total_tracks).sum();
    let mut rows = Vec::with_capacity(groups.len() + total_albums + total_tracks);
    let mut nav_to_row_ix = Vec::with_capacity(total_tracks);
    let mut nav_tracks = Vec::with_capacity(total_tracks);

    for (artist_idx, artist) in groups.iter().enumerate() {
        rows.push(DiscographyRow::ArtistHeader {
            artist_name: artist.name.clone(),
            is_first: artist_idx == 0,
        });

        for album in &artist.albums {
            rows.push(DiscographyRow::AlbumHeader {
                album_title: album.title.clone(),
                year: album.year,
                cover_id: album.cover_id.clone(),
                track_count: album.tracks.len(),
                album_tracks: Arc::clone(&album.tracks),
            });

            let last_i = album.tracks.len().saturating_sub(1);
            for (t_idx, track) in album.tracks.iter().enumerate() {
                let nav_idx = nav_tracks.len();
                let row_ix = rows.len();
                nav_to_row_ix.push(row_ix);
                nav_tracks.push(Arc::clone(track));
                rows.push(DiscographyRow::TrackRow {
                    track: Arc::clone(track),
                    nav_idx,
                    is_last_in_album: t_idx == last_i,
                });
            }
        }
    }

    DiscographyLayout {
        rows,
        nav_to_row_ix,
        nav_tracks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(
        id: i64,
        artist: &str,
        album: &str,
        year: Option<i32>,
        track_num: Option<u32>,
        title: &str,
    ) -> Track {
        Track {
            id,
            path: format!("/music/{artist}/{album}/{id}.flac"),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            album_artist: None,
            year,
            track_number: track_num,
            disc_number: Some(1),
            genre: Some("Rock".to_string()),
            location: Some("London, UK".to_string()),
            duration_secs: 215.0,
            cover_id: Some(format!("cover_{album}")),
            modified_at: 0,
            replaygain_track_db: None,
            replaygain_album_db: None,
        }
    }

    fn mk_arc_tracks(tracks: Vec<Track>) -> Vec<Arc<Track>> {
        tracks.into_iter().map(Arc::new).collect()
    }

    #[test]
    fn exact_artist_match_ranks_first_before_prefix_and_partial() {
        let tracks = mk_arc_tracks(vec![
            mk_track(1, "A Muse Tribute", "Covers", Some(2020), Some(1), "Hysteria"),
            mk_track(2, "Musecore", "Origins", Some(2015), Some(1), "Intro"),
            mk_track(3, "Muse", "Absolution", Some(2003), Some(2), "Time Is Running Out"),
            mk_track(4, "Muse", "Showbiz", Some(1999), Some(1), "Sunburn"),
        ]);

        let groups = group_tracks_by_artist_and_album(&tracks, "muse");
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].name, "Muse");
        assert_eq!(groups[1].name, "Musecore");
        assert_eq!(groups[2].name, "A Muse Tribute");

        // Chronological album order (1999 before 2003)
        assert_eq!(groups[0].albums[0].title, "Showbiz");
        assert_eq!(groups[0].albums[1].title, "Absolution");
    }

    #[test]
    fn exact_album_and_track_match_rank_above_prefix_and_unknown_year_last() {
        let tracks = mk_arc_tracks(vec![
            mk_track(1, "Animals As Leaders", "Joy of Motion", Some(2014), Some(1), "Kascade"),
            mk_track(2, "Pink Floyd", "Animals", Some(1977), Some(1), "Pigs on the Wing"),
            mk_track(3, "Pink Floyd", "Unreleased", None, Some(1), "Demo"),
            mk_track(4, "Pink Floyd", "Meddle", Some(1971), Some(1), "One of These Days"),
        ]);

        let groups = group_tracks_by_artist_and_album(&tracks, "animals");
        // Rank 1 (exact album "Animals") beats Rank 2 (prefix "Animals As Leaders")
        assert_eq!(groups[0].name, "Pink Floyd");
        assert_eq!(groups[1].name, "Animals As Leaders");

        // Chronological order: 1971 -> 1977 -> None
        assert_eq!(groups[0].albums[0].year, Some(1971));
        assert_eq!(groups[0].albums[1].year, Some(1977));
        assert_eq!(groups[0].albums[2].year, None);
    }

    #[test]
    fn flatten_albums_prioritizes_exact_album_title_then_exact_artist() {
        let tracks = mk_arc_tracks(vec![
            mk_track(1, "Rush", "Moving Pictures", Some(1981), Some(1), "Tom Sawyer"),
            mk_track(2, "Rush", "Rush", Some(1974), Some(1), "Finding My Way"),
            mk_track(3, "Various", "Gold Rush", Some(2010), Some(1), "Track 1"),
        ]);

        let groups = group_tracks_by_artist_and_album(&tracks, "rush");
        let albums = flatten_albums_for_tab(&groups, "rush");
        assert_eq!(albums[0].album.title, "Rush");
        assert_eq!(albums[1].album.title, "Moving Pictures");
        assert_eq!(albums[2].album.title, "Gold Rush");
    }

    #[test]
    fn discography_layout_maps_every_navigable_track_to_its_exact_list_row() {
        let tracks = mk_arc_tracks(vec![
            mk_track(10, "Opeth", "Blackwater Park", Some(2001), Some(2), "Bleak"),
            mk_track(11, "Opeth", "Blackwater Park", Some(2001), Some(1), "The Leper Affinity"),
            mk_track(12, "Tool", "Lateralus", Some(2001), Some(1), "The Grudge"),
        ]);

        let groups = group_tracks_by_artist_and_album(&tracks, "");
        let layout = build_discography_layout(&groups);

        assert_eq!(layout.nav_tracks.len(), 3);
        // Track #1 ("The Leper Affinity") sorted before Track #2 ("Bleak")
        assert_eq!(layout.nav_tracks[0].title, "The Leper Affinity");
        assert_eq!(layout.nav_tracks[1].title, "Bleak");
        assert_eq!(layout.nav_tracks[2].title, "The Grudge");

        for (nav_ix, &row_ix) in layout.nav_to_row_ix.iter().enumerate() {
            match &layout.rows[row_ix] {
                DiscographyRow::TrackRow { track, nav_idx, .. } => {
                    assert_eq!(*nav_idx, nav_ix);
                    assert_eq!(track.id, layout.nav_tracks[nav_ix].id);
                }
                other => panic!("Expected TrackRow at row {row_ix}, got {other:?}"),
            }
        }
    }

    #[test]
    fn in_memory_search_index_matches_all_metadata_fields_case_insensitively() {
        let tracks = vec![
            mk_track(1, "Pink Floyd", "Wish You Were Here", Some(1975), Some(1), "Shine On"),
            mk_track(2, "Gojira", "From Mars to Sirius", Some(2005), Some(1), "Ocean Planet"),
        ];
        let index = LibrarySearchIndex::from_tracks(tracks);
        assert_eq!(index.total_tracks(), 2);
        assert_eq!(index.filter("1975").len(), 1);
        assert_eq!(index.filter("sirius")[0].artist, "Gojira");
        assert_eq!(index.filter("LONDON").len(), 2);
        assert_eq!(index.filter("").len(), 2);
    }
}
