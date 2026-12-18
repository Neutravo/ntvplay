use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
#[cfg(target_os = "linux")]
use std::sync::{Mutex, OnceLock};
#[cfg(target_os = "linux")]
use std::thread;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, Bounds, PlatformDisplay, Point, Size, TitlebarOptions, Window,
    WindowBounds, WindowOptions, px,
};
#[cfg(target_os = "linux")]
use x11rb::connection::Connection;
#[cfg(target_os = "linux")]
use x11rb::protocol::randr::ConnectionExt as RandrExt;
#[cfg(target_os = "linux")]
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageData, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as XprotoExt, EventMask,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalMonitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorSelectionSummary {
    pub selected_number: usize, // 1-based for display
    pub total_monitors: usize,
    pub monitor_name: String,
    pub target_monitor: Option<PhysicalMonitor>,
}

/// Pure spatial monitor selection index matching ntvplay's deterministic rule:
/// - 3+ monitors -> monitor #3 (index 2)
/// - 2 monitors  -> monitor #2 (index 1)
/// - 1 monitor   -> monitor #1 (index 0)
pub fn pick_monitor_index_from_origins(origins: &[(i32, i32)]) -> Option<usize> {
    if origins.is_empty() {
        return None;
    }
    let mut indexed: Vec<(usize, (i32, i32))> = origins.iter().copied().enumerate().collect();
    indexed.sort_by_key(|&(_, (x, y))| (x, y));
    let slot = match indexed.len() {
        1 => 0,
        2 => 1,
        _ => 2,
    };
    Some(indexed[slot].0)
}

/// Queries actual physical monitors via X11 RandR (unlike `gpui_ce_linux`'s `cx.displays()`,
/// which only enumerates X11 root screens and therefore reports 1 display on multi-monitor X11).
#[cfg(target_os = "linux")]
pub fn query_x11_randr_monitors() -> Vec<PhysicalMonitor> {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let screen = &conn.setup().roots[screen_num];
    let Ok(cookie) = conn.randr_get_monitors(screen.root, true) else {
        return Vec::new();
    };
    let Ok(reply) = cookie.reply() else {
        return Vec::new();
    };

    let mut monitors: Vec<PhysicalMonitor> = reply
        .monitors
        .into_iter()
        .map(|m| {
            let name = conn
                .get_atom_name(m.name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                .unwrap_or_else(|| "Unknown".to_string());
            PhysicalMonitor {
                name,
                x: m.x as i32,
                y: m.y as i32,
                width: m.width as u32,
                height: m.height as u32,
            }
        })
        .collect();

    // Sort spatially left-to-right, top-to-bottom for deterministic numbering
    monitors.sort_by_key(|m| (m.x, m.y));
    monitors
}

#[cfg(target_os = "linux")]
pub fn build_main_window_options(cx: &App) -> (WindowOptions, MonitorSelectionSummary) {
    let x11_monitors = query_x11_randr_monitors();
    let displays: Vec<Rc<dyn PlatformDisplay>> = cx.displays();

    let summary = if !x11_monitors.is_empty() {
        let origins: Vec<(i32, i32)> = x11_monitors.iter().map(|m| (m.x, m.y)).collect();
        let chosen_idx = pick_monitor_index_from_origins(&origins).unwrap_or(0);
        let mon = x11_monitors[chosen_idx].clone();
        let total_monitors = x11_monitors.len();
        let selected_number = match total_monitors {
            1 => 1,
            2 => 2,
            _ => 3,
        };
        MonitorSelectionSummary {
            selected_number,
            total_monitors,
            monitor_name: format!(
                "{} ({}x{}+{}+{})",
                mon.name, mon.width, mon.height, mon.x, mon.y
            ),
            target_monitor: Some(mon),
        }
    } else {
        MonitorSelectionSummary {
            selected_number: 1,
            total_monitors: displays.len().max(1),
            monitor_name: "Default Display".to_string(),
            target_monitor: None,
        }
    };

    // Open windowed first (positioned toward target monitor), then enforce exact physical X11
    // placement + `_NET_WM_STATE_FULLSCREEN` (ADD) once Cinnamon/Muffin has mapped the window.
    let initial_bounds = Bounds {
        origin: Point::new(px(80.0), px(80.0)),
        size: Size::new(px(1280.0), px(760.0)),
    };

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(initial_bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("ntvplay".into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: true,
        is_minimizable: false,
        display_id: displays.first().map(|d| d.id()),
        // Keep full 60fps concert smoke even when working on another monitor
        inactive_frame_interval: None,
        app_id: Some("ntvplay".to_string()),
        window_min_size: Some(Size::new(px(720.0), px(520.0))),
        ..Default::default()
    };

    (options, summary)
}

#[cfg(not(target_os = "linux"))]
pub fn build_main_window_options(cx: &App) -> (WindowOptions, MonitorSelectionSummary) {
    let displays: Vec<Rc<dyn PlatformDisplay>> = cx.displays();
    let origins: Vec<(i32, i32)> = displays
        .iter()
        .map(|d| {
            let b = d.bounds();
            (
                b.origin.x.as_f32().round() as i32,
                b.origin.y.as_f32().round() as i32,
            )
        })
        .collect();

    let chosen_idx = pick_monitor_index_from_origins(&origins);

    let (chosen_display_id, restore_bounds, summary) = if let Some(idx) = chosen_idx {
        let display = &displays[idx];
        let b = display.bounds();
        let vis = display.visible_bounds();
        let total_monitors = displays.len();
        let selected_number = match total_monitors {
            1 => 1,
            2 => 2,
            _ => 3,
        };
        let mon = PhysicalMonitor {
            name: format!("Display #{selected_number}"),
            x: b.origin.x.as_f32().round() as i32,
            y: b.origin.y.as_f32().round() as i32,
            width: b.size.width.as_f32().max(0.0).round() as u32,
            height: b.size.height.as_f32().max(0.0).round() as u32,
        };
        let restore_w = px(1280.0).min(vis.size.width);
        let restore_h = px(760.0).min(vis.size.height);
        let restore = Bounds {
            origin: Point::new(
                vis.origin.x + (vis.size.width - restore_w) / 2.0,
                vis.origin.y + (vis.size.height - restore_h) / 2.0,
            ),
            size: Size::new(restore_w, restore_h),
        };
        let summary = MonitorSelectionSummary {
            selected_number,
            total_monitors,
            monitor_name: format!(
                "{} ({}x{}+{}+{})",
                mon.name, mon.width, mon.height, mon.x, mon.y
            ),
            target_monitor: Some(mon),
        };
        (Some(display.id()), restore, summary)
    } else {
        let restore = Bounds {
            origin: Point::new(px(80.0), px(80.0)),
            size: Size::new(px(1280.0), px(760.0)),
        };
        let summary = MonitorSelectionSummary {
            selected_number: 1,
            total_monitors: 1,
            monitor_name: "Default Display".to_string(),
            target_monitor: None,
        };
        (None, restore, summary)
    };

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Fullscreen(restore_bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("ntvplay".into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: true,
        is_minimizable: false,
        display_id: chosen_display_id,
        // Keep full 60fps concert smoke even when working on another monitor
        inactive_frame_interval: None,
        app_id: Some("ntvplay".to_string()),
        window_min_size: Some(Size::new(px(720.0), px(520.0))),
        ..Default::default()
    };

    (options, summary)
}

/// Moves our mapped X11 window directly into `target` physical coordinates and sets
/// `_NET_WM_STATE_FULLSCREEN` using `_NET_WM_STATE_ADD` (idempotent, never toggles off).
/// Runs safely on a short background thread after startup so Muffin/Cinnamon has already
/// mapped and reparented the window.
#[cfg(target_os = "linux")]
pub fn spawn_x11_monitor_fullscreen_enforcer(target: Option<PhysicalMonitor>) {
    let Some(mon) = target else {
        return;
    };
    let pid = std::process::id();
    thread::Builder::new()
        .name("x11-window-placer".into())
        .spawn(move || {
            // Poll briefly until GPUI's X11 window is created and mapped with _NET_WM_PID
            for attempt in 0..25 {
                thread::sleep(Duration::from_millis(if attempt == 0 { 90 } else { 60 }));
                if try_place_and_fullscreen_x11_window(pid, &mon) {
                    // Send one follow-up fullscreen ADD after WM finishes moving across monitors
                    thread::sleep(Duration::from_millis(140));
                    let _ = try_enforce_fullscreen_only(pid);
                    return;
                }
            }
        })
        .ok();
}

#[cfg(target_os = "linux")]
fn try_place_and_fullscreen_x11_window(pid: u32, mon: &PhysicalMonitor) -> bool {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return false;
    };
    let root = conn.setup().roots[screen_num].root;
    let Ok(atom_pid) = intern_atom(&conn, b"_NET_WM_PID") else {
        return false;
    };
    let Ok(atom_state) = intern_atom(&conn, b"_NET_WM_STATE") else {
        return false;
    };
    let Ok(atom_fs) = intern_atom(&conn, b"_NET_WM_STATE_FULLSCREEN") else {
        return false;
    };

    let Some(win) = find_app_x11_window(&conn, root, atom_pid, pid, 3) else {
        return false;
    };

    // 1. Remove fullscreen temporarily in case WM placed it fullscreen on monitor 1
    let _ = send_net_wm_state(&conn, root, win, atom_state, 0 /* REMOVE */, atom_fs);
    let _ = conn.flush();
    thread::sleep(Duration::from_millis(25));

    // 2. Move directly inside target monitor in exact physical X11 coordinates
    let target_x = mon.x + 80;
    let target_y = mon.y + 80;
    let _ = conn.configure_window(
        win,
        &ConfigureWindowAux::new().x(target_x).y(target_y),
    );
    let _ = conn.flush();
    thread::sleep(Duration::from_millis(60));

    // 3. Request true fullscreen on that monitor (_NET_WM_STATE_ADD = 1)
    let _ = send_net_wm_state(&conn, root, win, atom_state, 1 /* ADD */, atom_fs);
    let _ = conn.flush();
    true
}

#[cfg(target_os = "linux")]
fn try_enforce_fullscreen_only(pid: u32) -> bool {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return false;
    };
    let root = conn.setup().roots[screen_num].root;
    let Ok(atom_pid) = intern_atom(&conn, b"_NET_WM_PID") else {
        return false;
    };
    let Ok(atom_state) = intern_atom(&conn, b"_NET_WM_STATE") else {
        return false;
    };
    let Ok(atom_fs) = intern_atom(&conn, b"_NET_WM_STATE_FULLSCREEN") else {
        return false;
    };
    let Some(win) = find_app_x11_window(&conn, root, atom_pid, pid, 3) else {
        return false;
    };
    let _ = send_net_wm_state(&conn, root, win, atom_state, 1 /* ADD */, atom_fs);
    let _ = conn.flush();
    true
}

#[cfg(target_os = "linux")]
fn intern_atom<C: Connection>(conn: &C, name: &[u8]) -> Result<u32, ()> {
    conn.intern_atom(false, name)
        .map_err(|_| ())?
        .reply()
        .map(|r| r.atom)
        .map_err(|_| ())
}

#[cfg(target_os = "linux")]
fn send_net_wm_state<C: Connection>(
    conn: &C,
    root: xproto::Window,
    win: xproto::Window,
    atom_state: u32,
    action: u32,
    first_prop: u32,
) -> Result<(), ()> {
    let event = ClientMessageEvent {
        response_type: xproto::CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window: win,
        type_: atom_state,
        data: ClientMessageData::from([action, first_prop, 0, 1, 0]),
    };
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(|_| ())?;
    Ok(())
}

#[cfg(target_os = "linux")]
static X11_VISIBILITY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn find_app_x11_window<C: Connection>(
    conn: &C,
    parent: xproto::Window,
    atom_pid: u32,
    target_pid: u32,
    depth: usize,
) -> Option<xproto::Window> {
    let tree = conn.query_tree(parent).ok()?.reply().ok()?;
    for child in tree.children {
        if window_has_pid(conn, child, atom_pid, target_pid)
            && window_matches_app_class(conn, child)
        {
            return Some(child);
        }
        if depth > 0 {
            if let Some(found) = find_app_x11_window(conn, child, atom_pid, target_pid, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn window_matches_app_class<C: Connection>(conn: &C, win: xproto::Window) -> bool {
    let Ok(cookie) =
        conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 128)
    else {
        return false;
    };
    let Ok(reply) = cookie.reply() else {
        return false;
    };
    reply
        .value
        .split(|&b| b == 0)
        .filter(|seg| !seg.is_empty())
        .any(|seg| seg.eq_ignore_ascii_case(b"ntvplay"))
}

#[cfg(target_os = "linux")]
fn has_app_x11_window() -> bool {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return false;
    };
    let root = conn.setup().roots[screen_num].root;
    let Ok(atom_pid) = intern_atom(&conn, b"_NET_WM_PID") else {
        return false;
    };
    find_app_x11_window(&conn, root, atom_pid, std::process::id(), 3).is_some()
}

#[cfg(target_os = "linux")]
fn window_has_pid<C: Connection>(
    conn: &C,
    win: xproto::Window,
    atom_pid: u32,
    target_pid: u32,
) -> bool {
    let Ok(cookie) = conn.get_property(false, win, atom_pid, AtomEnum::CARDINAL, 0, 1) else {
        return false;
    };
    let Ok(reply) = cookie.reply() else {
        return false;
    };
    reply
        .value32()
        .and_then(|mut it| it.next())
        .map(|v| v == target_pid)
        .unwrap_or(false)
}

/// Shows or hides our X11 window for system tray toggling / hide-on-close.
/// Serialized via `X11_VISIBILITY_LOCK` so rapid tray clicks never race.
#[cfg(target_os = "linux")]
pub fn set_x11_window_visible(visible: bool, target_monitor: Option<PhysicalMonitor>) {
    let pid = std::process::id();
    thread::Builder::new()
        .name("x11-visibility".into())
        .spawn(move || {
            let _guard = X11_VISIBILITY_LOCK
                .get_or_init(|| Mutex::new(()))
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Ok((conn, screen_num)) = x11rb::connect(None) else {
                return;
            };
            let root = conn.setup().roots[screen_num].root;
            let Ok(atom_pid) = intern_atom(&conn, b"_NET_WM_PID") else {
                return;
            };
            let Some(win) = find_app_x11_window(&conn, root, atom_pid, pid, 3) else {
                return;
            };

            if visible {
                let _ = conn.map_window(win);
                let _ = conn.flush();
                thread::sleep(Duration::from_millis(45));
                if let Some(ref mon) = target_monitor {
                    let _ = try_place_and_fullscreen_x11_window(pid, mon);
                } else {
                    let _ = try_enforce_fullscreen_only(pid);
                }
                if let Ok(atom_active) = intern_atom(&conn, b"_NET_ACTIVE_WINDOW") {
                    let ev = ClientMessageEvent {
                        response_type: xproto::CLIENT_MESSAGE_EVENT,
                        format: 32,
                        sequence: 0,
                        window: win,
                        type_: atom_active,
                        data: ClientMessageData::from([2, 0, 0, 0, 0]),
                    };
                    let _ = conn.send_event(
                        false,
                        root,
                        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                        ev,
                    );
                    let _ = conn.flush();
                }
            } else {
                let _ = conn.unmap_window(win);
                let _ = conn.flush();
            }
        })
        .ok();
}

/// Cross-platform helper to hide the main window to the system tray from `on_window_should_close`.
pub fn hide_window_for_tray(window: &Window, target_monitor: Option<PhysicalMonitor>) {
    #[cfg(target_os = "linux")]
    {
        if has_app_x11_window() {
            set_x11_window_visible(false, target_monitor);
        } else {
            window.set_visible(false);
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = target_monitor;
        window.set_visible(false);
    }
}

/// Cross-platform helper to toggle window visibility from the system tray.
pub fn set_window_visible_by_handle(
    window_handle: AnyWindowHandle,
    cx: &mut App,
    visible: bool,
    target_monitor: Option<PhysicalMonitor>,
) {
    #[cfg(target_os = "linux")]
    {
        if has_app_x11_window() {
            set_x11_window_visible(visible, target_monitor);
            return;
        }
    }

    let _ = target_monitor;
    let _ = window_handle.update(cx, |_, window, _| {
        window.set_visible(visible);
    });
    if visible {
        // Defer activation to the next tick so `set_visible(true)` finishes mapping first.
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
            cx.update(|cx| {
                cx.activate(true);
                let _ = window_handle.update(cx, |_, window, _| {
                    window.activate();
                });
            });
        })
        .detach();
    }
}

/// Reads and consumes the raw `XDND_DATA` selection property left on our X11 window by XDnD
/// when Nemo/GTK sends `UTF8_STRING` or `text/plain` raw paths (which `gpui_ce_linux` drops
/// because `Url::parse` only accepts `file://` URIs).
#[cfg(target_os = "linux")]
pub fn read_x11_xdnd_fallback_paths() -> Vec<PathBuf> {
    const CHUNK_WORDS: u32 = 4096; // 16 KiB per X11 GetProperty reply
    const MAX_XDND_BYTES: usize = 1024 * 1024; // 1 MiB safety cap

    let pid = std::process::id();
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let root = conn.setup().roots[screen_num].root;
    let Ok(atom_pid) = intern_atom(&conn, b"_NET_WM_PID") else {
        return Vec::new();
    };
    let Ok(atom_xdnd_data) = intern_atom(&conn, b"XDND_DATA") else {
        return Vec::new();
    };
    let Some(win) = find_app_x11_window(&conn, root, atom_pid, pid, 3) else {
        return Vec::new();
    };

    let mut payload = Vec::new();
    let mut offset_words: u32 = 0;
    loop {
        let Ok(cookie) = conn.get_property(
            false,
            win,
            atom_xdnd_data,
            AtomEnum::ANY,
            offset_words,
            CHUNK_WORDS,
        ) else {
            break;
        };
        let Ok(reply) = cookie.reply() else {
            break;
        };
        if reply.value.is_empty() {
            break;
        }
        let remaining_cap = MAX_XDND_BYTES.saturating_sub(payload.len());
        if remaining_cap == 0 {
            break;
        }
        let take = reply.value.len().min(remaining_cap);
        payload.extend_from_slice(&reply.value[..take]);
        if reply.bytes_after == 0 || payload.len() >= MAX_XDND_BYTES {
            break;
        }
        let words_read = (reply.value.len() / 4) as u32;
        if words_read == 0 {
            break;
        }
        offset_words = offset_words.saturating_add(words_read);
    }

    // Always delete the consumed property so subsequent unsupported drops cannot replay old paths.
    let _ = conn.delete_property(win, atom_xdnd_data);
    let _ = conn.flush();

    let Ok(raw) = std::str::from_utf8(&payload) else {
        return Vec::new();
    };
    parse_dropped_uri_or_path_lines(raw)
}

/// Cross-platform Drag & Drop fallback when GPUI's `ExternalPaths` arrives empty.
/// Uses X11 XDnD fallback on Linux and returns an empty list on Windows/macOS where
/// GPUI delivers native dropped paths directly.
pub fn read_dropped_paths_fallback() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        read_x11_xdnd_fallback_paths()
    }

    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Parses both RFC 2396 `file://` URI lists (with strict UTF-8 percent-encoding) and plain
/// absolute filesystem paths sent by GTK/Nemo (`UTF8_STRING` / `text/plain`).
/// Rejects remote hosts, relative paths, interior NUL bytes, and `..` traversal segments.
#[cfg(any(target_os = "linux", test))]
pub fn parse_dropped_uri_or_path_lines(raw: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.contains('\0') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("file://") {
            let path_part = if let Some(after_local) = rest.strip_prefix("localhost/") {
                format!("/{after_local}")
            } else if rest.starts_with('/') {
                rest.to_string()
            } else {
                // Reject non-local host URIs like `file://host/path` or relative paths
                continue;
            };
            let Some(decoded) = percent_decode_utf8(&path_part) else {
                continue;
            };
            if is_safe_dropped_abs_path(&decoded) {
                out.push(PathBuf::from(decoded));
            }
        } else if is_safe_dropped_abs_path(trimmed) {
            out.push(PathBuf::from(trimmed));
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
fn is_safe_dropped_abs_path(path_str: &str) -> bool {
    if !path_str.starts_with('/') || path_str.contains('\0') {
        return false;
    }
    !Path::new(path_str)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}

#[cfg(any(target_os = "linux", test))]
fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                let decoded_byte = (h << 4) | l;
                if decoded_byte == 0 {
                    return None;
                }
                out.push(decoded_byte);
                i += 3;
                continue;
            }
        }
        if bytes[i] == 0 {
            return None;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

#[cfg(any(target_os = "linux", test))]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_file_uris_with_percent_utf8_and_plain_nemo_paths() {
        let payload = "# comment\r\nfile:///home/neutravo/M%C3%BAsica/Pink%20Floyd/Time.flac\r\n/home/neutravo/Música/Tool/Schism.mp3\r\n";
        let parsed = parse_dropped_uri_or_path_lines(payload);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0],
            PathBuf::from("/home/neutravo/Música/Pink Floyd/Time.flac")
        );
        assert_eq!(
            parsed[1],
            PathBuf::from("/home/neutravo/Música/Tool/Schism.mp3")
        );
    }

    #[test]
    fn rejects_remote_file_uris_nul_bytes_and_parent_traversal() {
        let payload = "\
file://evil.example.com/share/song.mp3
file:///tmp/bad%00name.mp3
file:///tmp/music/../../etc/passwd
/tmp/music/../etc/passwd
file://localhost/tmp/safe/track.flac
";
        let parsed = parse_dropped_uri_or_path_lines(payload);
        assert_eq!(parsed, vec![PathBuf::from("/tmp/safe/track.flac")]);
    }

    #[test]
    fn picks_correct_monitor_for_1_2_3_and_4_displays() {
        assert_eq!(pick_monitor_index_from_origins(&[]), None);
        assert_eq!(pick_monitor_index_from_origins(&[(0, 0)]), Some(0));

        // 2 monitors supplied right-to-left: spatial #2 is index 0 (x=1920)
        assert_eq!(
            pick_monitor_index_from_origins(&[(1920, 0), (0, 0)]),
            Some(0)
        );

        // 3 monitors matching real xrandr layout (DP-3 at 3840, DP-0 at 0, HDMI-0 at 8960):
        // spatial #3 is HDMI-0 (index 2)
        assert_eq!(
            pick_monitor_index_from_origins(&[(3840, 0), (0, 316), (8960, 0)]),
            Some(2)
        );

        // 4 monitors: still picks spatial #3 (x=3840 -> index 2)
        assert_eq!(
            pick_monitor_index_from_origins(&[(0, 0), (1920, 0), (3840, 0), (5760, 0)]),
            Some(2)
        );
    }
}
