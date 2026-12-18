use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use gpui::{App, FontStyle, FontWeight};

use crate::generated_fonts::{FONT_ASSET_FILES, FontFamilySpec, FontVariantSpec, GENERATED_FONTS};

pub const DEFAULT_FONT_ID: &str = "dia-clone";
pub const DEFAULT_VARIANT_ID: &str = "regular";

/// Dedicated UI/Lyrics font family (uses Alegreya Sans when present, with clean system sans fallback).
pub const UI_FONT_FAMILY: &str = "Alegreya Sans";

pub fn register_bundled_fonts(cx: &App) -> usize {
    let base_dir = resolve_assets_root();
    let mut buffers: Vec<Cow<'static, [u8]>> = Vec::with_capacity(FONT_ASSET_FILES.len());

    for rel in FONT_ASSET_FILES {
        let full = base_dir.join(rel);
        if let Ok(bytes) = fs::read(&full) {
            buffers.push(Cow::Owned(bytes));
        } else {
            eprintln!("Font asset missing: {}", full.display());
        }
    }

    let count = buffers.len();
    if !buffers.is_empty() {
        if let Err(err) = cx.text_system().add_fonts(buffers) {
            eprintln!("Failed to register bundled fonts into GPUI text system: {err}");
        }
    }
    count
}

fn resolve_assets_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if manifest_dir.join("assets/fonts").exists() {
        return manifest_dir;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            // Standard portable layout (tar.gz / zip): <exe_dir>/assets/fonts
            if parent.join("assets/fonts").exists() {
                return parent.to_path_buf();
            }
            // macOS .app bundle layout: ntvplay.app/Contents/MacOS/ntvplay -> ../Resources/assets/fonts
            if let Some(contents) = parent.parent() {
                let resources = contents.join("Resources");
                if resources.join("assets/fonts").exists() {
                    return resources;
                }
                // Linux AppImage / FHS layout: <prefix>/bin/ntvplay -> ../share/ntvplay/assets/fonts
                let share = contents.join("share/ntvplay");
                if share.join("assets/fonts").exists() {
                    return share;
                }
            }
        }
    }
    Path::new(".").to_path_buf()
}

pub fn all_fonts() -> &'static [FontFamilySpec] {
    GENERATED_FONTS
}

pub fn resolve_font_variant(
    font_id: &str,
    variant_id: Option<&str>,
) -> (&'static FontFamilySpec, &'static FontVariantSpec) {
    let fonts = all_fonts();
    let font = fonts
        .iter()
        .find(|f| f.id == font_id)
        .or_else(|| fonts.iter().find(|f| f.id == DEFAULT_FONT_ID))
        .unwrap_or(&fonts[0]);

    let variant = variant_id
        .and_then(|vid| font.variants.iter().find(|v| v.id == vid))
        .or_else(|| font.variants.iter().find(|v| v.id == font.default_variant_id))
        .unwrap_or(&font.variants[0]);

    (font, variant)
}

pub fn is_protected_ui_font(font_id: &str) -> bool {
    let norm: String = font_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    norm.contains("alegreyasans")
}

/// Permanently deletes a bundled stage font's files from `assets/fonts/` on disk
/// without sending them to the Recycle Bin / Trash. Refuses to delete `Alegreya Sans`.
pub fn delete_font_permanently(font_id: &str) -> Result<usize, String> {
    if is_protected_ui_font(font_id) {
        return Err("Cannot delete the fixed UI font (Alegreya Sans)".to_string());
    }
    let base_dir = resolve_assets_root();
    let fonts_root = base_dir.join("assets/fonts");
    let target_norm: String = font_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();

    let mut removed = 0usize;

    // 1. Delete direct matching directory `assets/fonts/<font_id>` or normalized match
    if let Ok(entries) = fs::read_dir(&fonts_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let entry_norm: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if name.eq_ignore_ascii_case(font_id) || entry_norm == target_norm {
                if path.is_dir() {
                    if let Ok(sub) = fs::read_dir(&path) {
                        removed += sub.flatten().count();
                    }
                    fs::remove_dir_all(&path)
                        .map_err(|e| format!("Failed to delete font directory: {e}"))?;
                } else if path.is_file() {
                    fs::remove_file(&path)
                        .map_err(|e| format!("Failed to delete font file: {e}"))?;
                    removed += 1;
                }
            }
        }
    }

    // 2. Also remove any matching entries listed in FONT_ASSET_FILES
    for rel in FONT_ASSET_FILES {
        let seg = rel
            .strip_prefix("assets/fonts/")
            .and_then(|rest| rest.split('/').next())
            .unwrap_or("");
        let seg_norm: String = seg
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if seg.eq_ignore_ascii_case(font_id) || seg_norm == target_norm {
            let full = base_dir.join(rel);
            if full.is_file() && fs::remove_file(&full).is_ok() {
                removed += 1;
            }
        }
    }

    Ok(removed)
}

pub fn to_gpui_weight(weight: u16) -> FontWeight {
    FontWeight(weight as f32)
}

#[allow(dead_code)]
pub fn to_gpui_style(italic: bool) -> FontStyle {
    if italic {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_default_dia_clone_and_variants() {
        let (font, variant) = resolve_font_variant(DEFAULT_FONT_ID, Some(DEFAULT_VARIANT_ID));
        assert_eq!(font.id, "dia-clone");
        assert!(!variant.gpui_family.is_empty());
        assert!(all_fonts().len() >= 15);
    }
}
