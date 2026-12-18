use std::path::PathBuf;

use directories::UserDirs;
use rfd::FileDialog;

fn default_image_picker_dir() -> Option<PathBuf> {
    let dirs = UserDirs::new()?;
    dirs.desktop_dir()
        .filter(|p| p.is_dir())
        .or_else(|| dirs.picture_dir().filter(|p| p.is_dir()))
        .or_else(|| Some(dirs.home_dir()))
        .map(PathBuf::from)
}

fn default_music_picker_dir() -> Option<PathBuf> {
    let dirs = UserDirs::new()?;
    dirs.audio_dir()
        .filter(|p| p.is_dir())
        .or_else(|| Some(dirs.home_dir()))
        .map(PathBuf::from)
}

/// Opens a native OS image picker starting in the user's Desktop/Pictures directory.
/// Safe to call from a background thread (on macOS `rfd` dispatches to the main thread).
pub fn pick_image_file_blocking(title: &str) -> Option<PathBuf> {
    let mut dialog = FileDialog::new()
        .set_title(title)
        .add_filter(
            "Images (JPG, PNG, WebP)",
            &["jpg", "jpeg", "png", "webp", "JPG", "JPEG", "PNG", "WEBP"],
        );
    if let Some(dir) = default_image_picker_dir() {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_file()
}

/// Opens a native OS directory picker starting in the user's Music directory.
/// Safe to call from a background thread (on macOS `rfd` dispatches to the main thread).
pub fn pick_folder_blocking(title: &str) -> Option<PathBuf> {
    let mut dialog = FileDialog::new().set_title(title);
    if let Some(dir) = default_music_picker_dir() {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_folder()
}
