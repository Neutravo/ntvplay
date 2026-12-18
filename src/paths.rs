use std::fs;
use std::path::{Path, PathBuf};

use directories::{ProjectDirs, UserDirs};

/// Isolated application identifier for `ntvplay`.
/// Strictly distinct from the legacy Tauri app (`com.neutravo.music-player`)
/// and the original Linux-only prototype (`com.neutravo.music-player-gpui`).
pub const APP_ID: &str = "com.neutravo.ntvplay";
pub const APP_QUALIFIER: &str = "com";
pub const APP_ORG: &str = "neutravo";
pub const APP_NAME: &str = "ntvplay";

/// Legacy Tauri application identifier (referenced ONLY on Linux for optional read-only snapshot import).
#[cfg(any(target_os = "linux", test))]
pub const LEGACY_TAURI_APP_ID: &str = "com.neutravo.music-player";

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub db_path: PathBuf,
    pub covers_dir: PathBuf,
    /// Default photo directory (`<OS Pictures dir>/pics`, with safe fallback to `<data_dir>/pics`).
    pub default_photos_dir: PathBuf,
    pub artist_photos_staging_dir: PathBuf,
    /// Optional read-only legacy Tauri database path (Linux only).
    pub legacy_tauri_db_path: Option<PathBuf>,
    /// Optional read-only legacy Tauri covers directory (Linux only).
    pub legacy_tauri_covers_dir: Option<PathBuf>,
}

impl AppPaths {
    pub fn resolve() -> Self {
        let (data_dir, cache_dir) =
            if let Some(proj) = ProjectDirs::from(APP_QUALIFIER, APP_ORG, APP_NAME) {
                (
                    proj.data_local_dir().to_path_buf(),
                    proj.cache_dir().to_path_buf(),
                )
            } else {
                let fallback_root = PathBuf::from(".").join(APP_ID);
                (fallback_root.join("data"), fallback_root.join("cache"))
            };

        let picture_dir = UserDirs::new().and_then(|u| u.picture_dir().map(Path::to_path_buf));
        let (legacy_tauri_db_path, legacy_tauri_covers_dir) = Self::resolve_legacy_tauri_paths();

        Self::from_parts(
            data_dir,
            cache_dir,
            picture_dir.as_deref(),
            legacy_tauri_db_path,
            legacy_tauri_covers_dir,
        )
    }

    #[cfg(target_os = "linux")]
    fn resolve_legacy_tauri_paths() -> (Option<PathBuf>, Option<PathBuf>) {
        if let Some(base) = directories::BaseDirs::new() {
            let legacy_db = base
                .data_local_dir()
                .join(LEGACY_TAURI_APP_ID)
                .join("library.sqlite");
            let legacy_covers = base
                .cache_dir()
                .join(LEGACY_TAURI_APP_ID)
                .join("covers");
            (Some(legacy_db), Some(legacy_covers))
        } else {
            (None, None)
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn resolve_legacy_tauri_paths() -> (Option<PathBuf>, Option<PathBuf>) {
        (None, None)
    }

    pub fn from_parts(
        data_dir: PathBuf,
        cache_dir: PathBuf,
        picture_dir: Option<&Path>,
        legacy_tauri_db_path: Option<PathBuf>,
        legacy_tauri_covers_dir: Option<PathBuf>,
    ) -> Self {
        let db_path = data_dir.join("library.sqlite");
        let covers_dir = cache_dir.join("covers");
        let default_photos_dir = picture_dir
            .map(|p| p.join("pics"))
            .unwrap_or_else(|| data_dir.join("pics"));
        let artist_photos_staging_dir = cache_dir.join("0pics-staging");

        Self {
            data_dir,
            cache_dir,
            db_path,
            covers_dir,
            default_photos_dir,
            artist_photos_staging_dir,
            legacy_tauri_db_path,
            legacy_tauri_covers_dir,
        }
    }

    /// Creates all writable directories owned exclusively by `ntvplay`.
    /// Never creates or modifies anything inside `com.neutravo.music-player` or `0pics`.
    pub fn ensure_writable_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.cache_dir)?;
        fs::create_dir_all(&self.covers_dir)?;
        fs::create_dir_all(&self.artist_photos_staging_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.data_dir, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&self.cache_dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_paths_are_strictly_isolated_from_legacy_tauri_app() {
        let data_dir = PathBuf::from("/tmp/app-data").join(APP_NAME);
        let cache_dir = PathBuf::from("/tmp/app-cache").join(APP_NAME);
        let legacy_db = PathBuf::from("/tmp/app-data")
            .join(LEGACY_TAURI_APP_ID)
            .join("library.sqlite");
        let legacy_covers = PathBuf::from("/tmp/app-cache")
            .join(LEGACY_TAURI_APP_ID)
            .join("covers");

        let paths = AppPaths::from_parts(
            data_dir,
            cache_dir,
            Some(Path::new("/tmp/Pictures")),
            Some(legacy_db.clone()),
            Some(legacy_covers),
        );

        let writable = [
            &paths.data_dir,
            &paths.cache_dir,
            &paths.db_path,
            &paths.covers_dir,
            &paths.artist_photos_staging_dir,
        ];

        for p in writable {
            let s = p.to_string_lossy();
            assert!(
                s.contains(APP_NAME),
                "Expected path `{s}` to live inside `{APP_NAME}`"
            );
            assert!(
                !s.contains(&format!("/{LEGACY_TAURI_APP_ID}/"))
                    && !s.ends_with(&format!("/{LEGACY_TAURI_APP_ID}")),
                "Writable path `{s}` must NEVER point to legacy Tauri app `{LEGACY_TAURI_APP_ID}`"
            );
        }

        assert_eq!(paths.default_photos_dir, PathBuf::from("/tmp/Pictures/pics"));
        assert_ne!(Some(&paths.db_path), paths.legacy_tauri_db_path.as_ref());
        assert_eq!(paths.legacy_tauri_db_path, Some(legacy_db));
    }

    #[test]
    fn default_photos_dir_falls_back_to_data_dir_pics_when_picture_dir_missing() {
        let data_dir = PathBuf::from("/tmp/app-data/ntvplay");
        let cache_dir = PathBuf::from("/tmp/app-cache/ntvplay");
        let paths = AppPaths::from_parts(data_dir.clone(), cache_dir, None, None, None);

        assert_eq!(paths.default_photos_dir, data_dir.join("pics"));
        assert!(paths.legacy_tauri_db_path.is_none());
        assert!(paths.legacy_tauri_covers_dir.is_none());
    }
}
