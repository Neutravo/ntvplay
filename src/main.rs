#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_core;
mod backend;
mod fonts;
mod generated_fonts;
mod gpu;
mod paths;
mod ui;
mod windowing;

use std::sync::Arc;

use gpui::{App, KeyBinding, QuitMode, prelude::*};

use crate::app_core::AppCore;
use crate::paths::AppPaths;
use crate::ui::stage::{
    CopySelectedLyrics, EscapePressed, HeroScaleDown, HeroScaleUp, ImmersiveStageView,
    NextArtistPhoto, NextTrack, OpenSearch, OpenTagEditor, PrevArtistPhoto, PreviousTrack,
    QuitApp, SeekBackward, SeekForward, ToggleFullscreen, ToggleLoveTrack, ToggleLyrics,
    ToggleMute, ToggleOptions, TogglePlayPause, VolumeDown, VolumeUp,
};

fn main() {
    let paths = AppPaths::resolve();
    let (core, event_rx) = match AppCore::bootstrap(paths) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("Failed to bootstrap ntvplay backend: {err}");
            std::process::exit(1);
        }
    };
    let core = Arc::new(core);

    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            // 1. Register all local bundled fonts (OpenType static & variable families)
            let _bundled_font_files = fonts::register_bundled_fonts(cx);

            // 2. Bind global + context-scoped hotkeys — NEVER bind F11 or F12 (reserved for OS volume)
            // Uses `secondary-*` so GPUI maps Cmd on macOS and Ctrl on Windows/Linux automatically.
            cx.bind_keys([
                // Always active regardless of open overlay
                KeyBinding::new("secondary-f", ToggleFullscreen, None),
                KeyBinding::new("secondary-q", QuitApp, None),
                KeyBinding::new("secondary-k", OpenSearch, None),
                KeyBinding::new("alt-enter", ToggleOptions, None),
                KeyBinding::new("escape", EscapePressed, None),
                // Stage-only hotkeys (suspended when SearchOverlay or Modal is active so text input works cleanly)
                KeyBinding::new("space", TogglePlayPause, Some("Stage")),
                KeyBinding::new("secondary-right", NextTrack, Some("Stage")),
                KeyBinding::new("shift-right", NextTrack, Some("Stage")),
                KeyBinding::new("secondary-left", PreviousTrack, Some("Stage")),
                KeyBinding::new("shift-left", PreviousTrack, Some("Stage")),
                KeyBinding::new("right", SeekForward, Some("Stage")),
                KeyBinding::new("left", SeekBackward, Some("Stage")),
                KeyBinding::new("up", VolumeUp, Some("Stage")),
                KeyBinding::new("down", VolumeDown, Some("Stage")),
                KeyBinding::new("secondary-up", HeroScaleUp, Some("Stage")),
                KeyBinding::new("secondary-down", HeroScaleDown, Some("Stage")),
                KeyBinding::new("secondary-m", ToggleMute, Some("Stage")),
                KeyBinding::new("secondary-shift-right", NextArtistPhoto, Some("Stage")),
                KeyBinding::new("secondary-shift-left", PrevArtistPhoto, Some("Stage")),
                KeyBinding::new("secondary-l", ToggleLyrics, Some("Stage")),
                KeyBinding::new("secondary-h", ToggleLoveTrack, Some("Stage")),
                KeyBinding::new("secondary-t", OpenTagEditor, Some("Stage")),
                KeyBinding::new("secondary-c", CopySelectedLyrics, Some("Stage")),
            ]);

            // 3. Deterministically pick target monitor (1 / 2 / 3+) & launch fullscreen
            let (options, monitor_summary) = windowing::build_main_window_options(cx);
            #[cfg(target_os = "linux")]
            let target_monitor = monitor_summary.target_monitor.clone();
            if let Err(err) = cx.open_window(options, move |window, cx| {
                cx.new(|cx| ImmersiveStageView::new(window, cx, core, event_rx, monitor_summary))
            }) {
                eprintln!("Failed to open GPUI-CE fullscreen immersive stage: {err}");
                cx.quit();
                return;
            }

            #[cfg(target_os = "linux")]
            windowing::spawn_x11_monitor_fullscreen_enforcer(target_monitor);

            cx.activate(true);
        });
}
