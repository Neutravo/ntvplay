#[cfg(target_os = "macos")]
use std::cell::RefCell;
#[cfg(not(target_os = "macos"))]
use std::thread;

use async_channel::{Receiver, Sender};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
#[cfg(target_os = "macos")]
use tray_icon::TrayIcon;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ToggleWindow,
    PlayPause,
    Previous,
    Next,
    Quit,
}

#[cfg(target_os = "macos")]
thread_local! {
    /// AppKit requires `TrayIcon` to live on the main thread for the lifetime of the app.
    static MACOS_TRAY_ICON: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

fn build_tray_menu_and_handlers(tx: Sender<TrayAction>) -> Menu {
    let show_item = MenuItem::new("Show / Hide", true, None);
    let play_item = MenuItem::new("Play / Pause", true, None);
    let prev_item = MenuItem::new("Previous", true, None);
    let next_item = MenuItem::new("Next", true, None);
    let quit_item = MenuItem::new("Quit", true, None);

    let show_id = show_item.id().clone();
    let play_id = play_item.id().clone();
    let prev_id = prev_item.id().clone();
    let next_id = next_item.id().clone();
    let quit_id = quit_item.id().clone();

    let menu = Menu::new();
    let _ = menu.append_items(&[
        &show_item,
        &play_item,
        &prev_item,
        &next_item,
        &quit_item,
    ]);

    let menu_tx = tx.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let action = if event.id == show_id {
            Some(TrayAction::ToggleWindow)
        } else if event.id == play_id {
            Some(TrayAction::PlayPause)
        } else if event.id == prev_id {
            Some(TrayAction::Previous)
        } else if event.id == next_id {
            Some(TrayAction::Next)
        } else if event.id == quit_id {
            Some(TrayAction::Quit)
        } else {
            None
        };
        if let Some(act) = action {
            let _ = menu_tx.try_send(act);
        }
    }));

    let icon_tx = tx;
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = icon_tx.try_send(TrayAction::ToggleWindow);
        }
    }));

    menu
}

fn build_tray_from_menu(menu: Menu) -> Result<tray_icon::TrayIcon, tray_icon::Error> {
    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("ntvplay");
    if let Some(ic) = build_tray_icon() {
        builder = builder.with_icon(ic);
    }
    builder.build()
}

/// Spawns/initializes the native system tray icon for the current OS and forwards
/// tray clicks and menu actions over `async_channel`.
///
/// - Linux: dedicated GTK3/AppIndicator thread (`gtk::init` + `gtk::main`).
/// - Windows: dedicated Win32 message-loop thread (`GetMessageW` / `DispatchMessageW`).
/// - macOS: initialized on the main AppKit thread (which GPUI already drives).
pub fn spawn_system_tray() -> Receiver<TrayAction> {
    let (tx, rx) = async_channel::bounded::<TrayAction>(32);

    #[cfg(target_os = "linux")]
    {
        let _ = thread::Builder::new()
            .name("system-tray-gtk".to_string())
            .spawn(move || {
                if gtk::init().is_err() {
                    eprintln!("GTK initialization failed; system tray disabled");
                    return;
                }

                let menu = build_tray_menu_and_handlers(tx);
                let _tray = match build_tray_from_menu(menu) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("Failed to build system tray icon: {err}");
                        return;
                    }
                };

                gtk::main();
            });
    }

    #[cfg(target_os = "windows")]
    {
        let _ = thread::Builder::new()
            .name("system-tray-win32".to_string())
            .spawn(move || {
                let menu = build_tray_menu_and_handlers(tx);
                let _tray = match build_tray_from_menu(menu) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("Failed to build Windows system tray icon: {err}");
                        return;
                    }
                };

                win32_loop::run_message_loop();
            });
    }

    #[cfg(target_os = "macos")]
    {
        let menu = build_tray_menu_and_handlers(tx);
        match build_tray_from_menu(menu) {
            Ok(tray) => {
                MACOS_TRAY_ICON.with(|slot| {
                    *slot.borrow_mut() = Some(tray);
                });
            }
            Err(err) => {
                eprintln!("Failed to build macOS system tray icon: {err}");
            }
        }
    }

    rx
}

#[cfg(target_os = "windows")]
mod win32_loop {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        unsafe fn GetMessageW(
            lp_msg: *mut Msg,
            h_wnd: isize,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        unsafe fn TranslateMessage(lp_msg: *const Msg) -> i32;
        unsafe fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    }

    pub fn run_message_loop() {
        let mut msg = Msg {
            hwnd: 0,
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };
        loop {
            // SAFETY: `msg` is a valid, stack-allocated `MSG` struct matching the Win32 ABI,
            // and `h_wnd = 0` retrieves messages belonging to the current thread's message queue.
            let res = unsafe { GetMessageW(&mut msg, 0, 0, 0) };
            if res <= 0 {
                if res < 0 {
                    eprintln!("Win32 tray GetMessageW failed with error code {res}");
                }
                break;
            }
            // SAFETY: `msg` was initialized by a successful `GetMessageW` call on this thread.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Generates a crisp 64x64 procedural vinyl/stage tray icon in memory (100% standalone,
/// zero reliance on external files).
fn build_tray_icon() -> Option<Icon> {
    let size = 64u32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let center = (size as f32 - 1.0) * 0.5;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            if dist > 29.5 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else if dist > 27.2 {
                // Outer bright rim
                rgba.extend_from_slice(&[244, 244, 245, 245]);
            } else if dist > 10.5 {
                // Dark vinyl grooves with subtle diagonal sheen
                let sheen = ((dx + dy) / 40.0).clamp(-0.5, 0.5) * 26.0;
                let ring = ((dist * 1.3).sin() * 7.0 + 30.0 + sheen).clamp(14.0, 72.0) as u8;
                rgba.extend_from_slice(&[ring, ring, ring.saturating_add(6), 255]);
            } else if dist > 4.2 {
                // Warm stage violet/crimson center label
                rgba.extend_from_slice(&[192, 68, 228, 255]);
            } else {
                // Center spindle hole
                rgba.extend_from_slice(&[12, 12, 16, 255]);
            }
        }
    }

    Icon::from_rgba(rgba, size, size).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_tray_icon_builds_valid_64x64_rgba_icon() {
        assert!(build_tray_icon().is_some());
    }
}
