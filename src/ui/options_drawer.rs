use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    BoxShadow, Context, MouseButton, MouseDownEvent, MouseMoveEvent, Window, canvas, div,
    prelude::*, px, rgb, rgba,
};

use crate::backend::dsp::EQ_FREQUENCIES;
use crate::fonts::{UI_FONT_FAMILY, resolve_font_variant};
use crate::generated_fonts::GENERATED_FONTS;
use crate::ui::stage::ImmersiveStageView;

pub const OPTIONS_DRAWER_WIDTH: f32 = 380.0;
pub const EQ_SLIDER_HEIGHT: f32 = 132.0;

#[derive(Debug, Default)]
struct OptionsBoundsInner {
    eq_bands_y: [Option<(f32, f32)>; 10],
    rotate_track_x: Option<(f32, f32)>,
}

/// Live painted screen-space bounds for sliders inside the Options drawer so hit-testing
/// stays exact at any window height, DPI scale, or scroll offset.
#[derive(Clone, Debug, Default)]
pub struct OptionsSliderBounds(Rc<RefCell<OptionsBoundsInner>>);

impl OptionsSliderBounds {
    pub fn record_eq_band(&self, band: usize, top_y: f32, height: f32) {
        if band < 10 && top_y.is_finite() && height.is_finite() && height > 1.0 {
            self.0.borrow_mut().eq_bands_y[band] = Some((top_y, height));
        }
    }

    pub fn eq_band_y(&self, band: usize) -> Option<(f32, f32)> {
        if band < 10 {
            self.0.borrow().eq_bands_y[band]
        } else {
            None
        }
    }

    pub fn record_rotate_track(&self, left_x: f32, width: f32) {
        if left_x.is_finite() && width.is_finite() && width > 1.0 {
            self.0.borrow_mut().rotate_track_x = Some((left_x, width));
        }
    }

    pub fn rotate_track_x(&self) -> Option<(f32, f32)> {
        self.0.borrow().rotate_track_x
    }
}

pub fn eq_band_label(freq: f64) -> &'static str {
    match freq as u32 {
        32 => "32",
        64 => "64",
        125 => "125",
        250 => "250",
        500 => "500",
        1000 => "1k",
        2000 => "2k",
        4000 => "4k",
        8000 => "8k",
        16000 => "16k",
        _ => "EQ",
    }
}

/// Converts a vertical pointer offset within an EQ track (`0.0..=height`) into `-12.0..=+12.0` dB.
pub fn y_ratio_to_eq_db(ratio_from_top: f32) -> f32 {
    let clamped = ratio_from_top.clamp(0.0, 1.0);
    let raw = (1.0 - clamped) * 24.0 - 12.0;
    // Snap to 0.5 dB steps for crisp tactile control
    (raw * 2.0).round() / 2.0
}

/// Converts a horizontal pointer ratio (`0.0..=1.0`) into `10..=60` seconds for auto-rotate.
pub fn x_ratio_to_rotate_secs(ratio: f32) -> u64 {
    let clamped = ratio.clamp(0.0, 1.0);
    (10.0 + clamped * 50.0).round() as u64
}

/// Invisible 14px hover strip along the right edge of the window that opens `Options`.
pub fn render_options_edge_trigger(cx: &mut Context<ImmersiveStageView>) -> impl IntoElement {
    div()
        .id("options-right-edge-trigger")
        .absolute()
        .top(px(256.0))
        .bottom_0()
        .right_0()
        .w(px(14.0))
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered && !this.close_btn_near {
                this.open_options_drawer(cx);
            }
        }))
}

/// Right-hand `Options` drawer (fixed `Alegreya Sans`, no language selector, 10-band EQ always on + Reset).
pub fn render_options_drawer(
    stage: &ImmersiveStageView,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let has_track = stage.playback.current_track.is_some();
    let folder_count = stage.folders_count;
    let lastfm_badge = if stage.lastfm_status.authenticated {
        stage
            .lastfm_status
            .username
            .as_deref()
            .map(|u| format!("@{u}"))
            .unwrap_or_else(|| "Connected".to_string())
    } else {
        "Configure".to_string()
    };

    let (active_font, active_variant) = resolve_font_variant(
        &stage.committed_font_id,
        Some(&stage.committed_variant_id),
    );
    let font_idx = GENERATED_FONTS
        .iter()
        .position(|f| f.id == active_font.id)
        .unwrap_or(0);
    let variant_idx = active_font
        .variants
        .iter()
        .position(|v| v.id == active_variant.id)
        .unwrap_or(0);

    let eq_gains = stage.dsp_settings.eq.bands;
    let is_eq_flat = eq_gains.iter().all(|g| g.abs() < 0.05);
    let rotate_ratio = ((stage.photo_rotate_secs.clamp(10, 60) - 10) as f32) / 50.0;
    let rotate_bounds = stage.options_bounds.clone();
    let eq_bounds = stage.options_bounds.clone();

    div()
        .id("options-drawer-panel")
        .font_family(UI_FONT_FAMILY)
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(OPTIONS_DRAWER_WIDTH))
        .bg(rgba(0x09090be8))
        .border_l_1()
        .border_color(rgba(0xffffff20))
        .shadow(vec![
            BoxShadow::new(px(-14.0), px(0.0), rgba(0x000000b8))
                .blur_radius(px(48.0))
                .spread_radius(px(-4.0)),
        ])
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered {
                this.cancel_options_close();
            } else if this.dragging_eq_band.is_none() && !this.dragging_rotate_slider {
                this.schedule_options_close(cx);
            }
        }))
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        // 1. Header
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(22.0))
                .py(px(18.0))
                .border_b_1()
                .border_color(rgba(0xffffff1a))
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(px(24.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child("Options"),
                )
                .child(
                    div()
                        .id("options-close-btn")
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(999.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(16.0))
                        .text_color(rgb(0xa1a1aa))
                        .hover(|s| s.bg(rgba(0xffffff1a)).text_color(rgb(0xffffff)))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_options_drawer(cx);
                            }),
                        )
                        .child("✕"),
                ),
        )
        // 2. Main Sections Stack (scrollable on smaller windows so 10-band EQ is never clipped)
        .child(
            div()
                .id("options-drawer-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .px(px(22.0))
                .py(px(16.0))
                .flex()
                .flex_col()
                .gap(px(18.0))
                // Section A: Library & Services
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(section_heading("LIBRARY & SERVICES"))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.0))
                                .child(drawer_action_tile(
                                    "opt-folders-btn",
                                    "Folders",
                                    format!("{folder_count} watched"),
                                    true,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_folders_modal(cx);
                                    }),
                                ))
                                .child(drawer_action_tile(
                                    "opt-lastfm-btn",
                                    "Last.fm",
                                    lastfm_badge,
                                    true,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_lastfm_modal(cx);
                                    }),
                                )),
                        ),
                )
                // Section B: Artist & Album Photos
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .pt(px(12.0))
                        .border_t_1()
                        .border_color(rgba(0xffffff14))
                        .child(section_heading("ARTIST & ALBUM PHOTOS"))
                        // Auto-rotate toggle + 10-60s slider
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(15.0))
                                                .text_color(rgb(0xd4d4d8))
                                                .child(format!(
                                                    "Auto-Rotate ({}s)",
                                                    stage.photo_rotate_secs
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("opt-rotate-toggle")
                                                .px(px(12.0))
                                                .py(px(3.0))
                                                .rounded(px(999.0))
                                                .text_size(px(13.0))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .cursor_pointer()
                                                .bg(if stage.photo_rotate_enabled {
                                                    rgb(0xffffff)
                                                } else {
                                                    rgba(0xffffff14)
                                                })
                                                .text_color(if stage.photo_rotate_enabled {
                                                    rgb(0x09090b)
                                                } else {
                                                    rgb(0xd4d4d8)
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.toggle_photo_auto_rotate(cx);
                                                    }),
                                                )
                                                .child(if stage.photo_rotate_enabled {
                                                    "ON"
                                                } else {
                                                    "OFF"
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("opt-rotate-slider")
                                        .relative()
                                        .w_full()
                                        .h(px(22.0))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                |this, event: &MouseDownEvent, window: &mut Window, cx| {
                                                    cx.stop_propagation();
                                                    this.dragging_rotate_slider = true;
                                                    this.update_rotate_secs_from_x(
                                                        f32::from(event.position.x),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ),
                                        )
                                        .on_mouse_move(cx.listener(
                                            |this, event: &MouseMoveEvent, window: &mut Window, cx| {
                                                if this.dragging_rotate_slider {
                                                    this.update_rotate_secs_from_x(
                                                        f32::from(event.position.x),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            },
                                        ))
                                        .child(
                                            canvas(
                                                |_, _, _| {},
                                                move |bounds, _, _, _| {
                                                    rotate_bounds.record_rotate_track(
                                                        f32::from(bounds.origin.x),
                                                        f32::from(bounds.size.width),
                                                    );
                                                },
                                            )
                                            .absolute()
                                            .inset_0(),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(5.0))
                                                .rounded(px(999.0))
                                                .bg(rgba(0xffffff22))
                                                .relative()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(gpui::relative(rotate_ratio))
                                                        .rounded(px(999.0))
                                                        .bg(rgb(0xffffff)),
                                                ),
                                        ),
                                ),
                        )
                        // Quick add Artist Photo / Album Photo (opens /home/neutravo/Escritorio/)
                        .child(
                            div()
                                .flex()
                                .gap(px(8.0))
                                .child(small_action_button(
                                    "opt-add-artist-photo",
                                    "+ Artist Photo",
                                    has_track,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.prompt_add_custom_photo(false, cx);
                                    }),
                                ))
                                .child(small_action_button(
                                    "opt-add-album-photo",
                                    "+ Album Photo",
                                    has_track,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.prompt_add_custom_photo(true, cx);
                                    }),
                                )),
                        )
                        // Custom Photo Storage Folder (defaults to `<program_root>/pics`)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .pt(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(rgb(0xa1a1aa))
                                        .child("Photo Folder"),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(8.0))
                                        .bg(rgba(0xffffff08))
                                        .border_1()
                                        .border_color(rgba(0xffffff16))
                                        .text_size(px(12.5))
                                        .text_color(rgb(0xe4e4e7))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(stage.active_photo_dir.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(8.0))
                                        .child(small_action_button(
                                            "opt-choose-photo-dir",
                                            "Choose Folder...",
                                            true,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.prompt_choose_photo_folder(cx);
                                            }),
                                        ))
                                        .child(small_action_button(
                                            "opt-reset-photo-dir",
                                            "Default (pics)",
                                            true,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.reset_photo_folder_to_default(cx);
                                            }),
                                        )),
                                ),
                        ),
                )
                // Section C: Stage Typography (Family + Variant)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .pt(px(12.0))
                        .border_t_1()
                        .border_color(rgba(0xffffff14))
                        .child(section_heading("STAGE TYPOGRAPHY"))
                        .child(cycle_selector_row(
                            "opt-font-family",
                            "Family",
                            active_font.label,
                            format!("{}/{}", font_idx + 1, GENERATED_FONTS.len()),
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cycle_stage_font_family(-1, cx);
                            }),
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cycle_stage_font_family(1, cx);
                            }),
                        ))
                        .child(cycle_selector_row(
                            "opt-font-variant",
                            "Variant",
                            active_variant.label,
                            format!("{}/{}", variant_idx + 1, active_font.variants.len()),
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cycle_stage_font_variant(-1, cx);
                            }),
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cycle_stage_font_variant(1, cx);
                            }),
                        )),
                )
                // Section D: 10-Band Graphic Equalizer (Always Active + Single Reset Button)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .pt(px(12.0))
                        .border_t_1()
                        .border_color(rgba(0xffffff14))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(section_heading("10-BAND EQUALIZER"))
                                .child(
                                    div()
                                        .id("opt-eq-reset")
                                        .px(px(10.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(rgba(0xffffff22))
                                        .text_size(px(13.0))
                                        .text_color(if is_eq_flat {
                                            rgba(0x71717aff)
                                        } else {
                                            rgb(0xffffff)
                                        })
                                        .hover(|s| s.bg(rgba(0xffffff1a)))
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.reset_equalizer(cx);
                                            }),
                                        )
                                        .child("Reset"),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .p(px(10.0))
                                .rounded(px(12.0))
                                .bg(rgba(0xffffff08))
                                .border_1()
                                .border_color(rgba(0xffffff14))
                                .flex()
                                .items_end()
                                .justify_between()
                                .gap(px(4.0))
                                .children((0..10).map(|band| {
                                    let gain = eq_gains[band].clamp(-12.0, 12.0);
                                    let norm = (gain + 12.0) / 24.0; // 0.0 bottom (-12dB) -> 1.0 top (+12dB)
                                    let thumb_top = (1.0 - norm) * (EQ_SLIDER_HEIGHT - 12.0);
                                    let label = eq_band_label(EQ_FREQUENCIES[band]);
                                    let db_str = if gain.abs() < 0.05 {
                                        "0".to_string()
                                    } else if gain > 0.0 {
                                        format!("+{:.0}", gain)
                                    } else {
                                        format!("{:.0}", gain)
                                    };

                                    let band_bounds = eq_bounds.clone();

                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(if gain.abs() > 0.1 {
                                                    rgb(0xffffff)
                                                } else {
                                                    rgba(0x71717aff)
                                                })
                                                .child(db_str),
                                        )
                                        .child(
                                            div()
                                                .id(("eq-band-track", band))
                                                .w(px(22.0))
                                                .h(px(EQ_SLIDER_HEIGHT))
                                                .relative()
                                                .flex()
                                                .justify_center()
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        move |this,
                                                              event: &MouseDownEvent,
                                                              window: &mut Window,
                                                              cx| {
                                                            cx.stop_propagation();
                                                            this.dragging_eq_band = Some(band);
                                                            this.update_eq_band_from_y(
                                                                band,
                                                                f32::from(event.position.y),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ),
                                                )
                                                .on_mouse_move(cx.listener(
                                                    move |this,
                                                          event: &MouseMoveEvent,
                                                          window: &mut Window,
                                                          cx| {
                                                        if this.dragging_eq_band == Some(band) {
                                                            this.update_eq_band_from_y(
                                                                band,
                                                                f32::from(event.position.y),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ))
                                                // Record actual painted bounds for exact hit-testing
                                                .child(
                                                    canvas(
                                                        |_, _, _| {},
                                                        move |bounds, _, _, _| {
                                                            band_bounds.record_eq_band(
                                                                band,
                                                                f32::from(bounds.origin.y),
                                                                f32::from(bounds.size.height),
                                                            );
                                                        },
                                                    )
                                                    .absolute()
                                                    .inset_0(),
                                                )
                                                // Vertical rail
                                                .child(
                                                    div()
                                                        .w(px(4.0))
                                                        .h_full()
                                                        .rounded(px(999.0))
                                                        .bg(rgba(0xffffff22)),
                                                )
                                                // 0 dB center notch
                                                .child(
                                                    div()
                                                        .absolute()
                                                        .top(px(EQ_SLIDER_HEIGHT * 0.5))
                                                        .w(px(12.0))
                                                        .h(px(1.0))
                                                        .bg(rgba(0xffffff44)),
                                                )
                                                // Slider thumb
                                                .child(
                                                    div()
                                                        .absolute()
                                                        .top(px(thumb_top))
                                                        .w(px(14.0))
                                                        .h(px(12.0))
                                                        .rounded(px(4.0))
                                                        .bg(rgb(0xffffff))
                                                        .shadow(vec![
                                                            BoxShadow::new(
                                                                px(0.0),
                                                                px(2.0),
                                                                rgba(0x000000aa),
                                                            )
                                                            .blur_radius(px(6.0)),
                                                        ]),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgba(0xa1a1aaff))
                                                .child(label),
                                        )
                                })),
                        ),
                ),
        )
        // 3. Bottom Hotkeys Button
        .child(
            div()
                .px(px(22.0))
                .py(px(14.0))
                .border_t_1()
                .border_color(rgba(0xffffff14))
                .flex()
                .child(drawer_action_tile(
                    "opt-hotkeys-btn",
                    "Hotkeys",
                    "Keyboard & mouse reference".to_string(),
                    true,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_hotkeys_modal(cx);
                    }),
                )),
        )
}

fn section_heading(label: &'static str) -> impl IntoElement {
    div()
        .text_size(px(12.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgba(0x9ca3afff))
        .child(label)
}

fn drawer_action_tile(
    id: &'static str,
    title: &'static str,
    subtitle: String,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(id)
        .flex_1()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(rgba(0xffffff18))
        .bg(rgba(0xffffff0a))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if enabled {
                    rgb(0xffffff)
                } else {
                    rgba(0x71717aff)
                })
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(rgba(0xa1a1aaff))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(subtitle),
        );

    if enabled {
        el = el
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xffffff18)).border_color(rgba(0xffffff30)))
            .on_mouse_down(MouseButton::Left, on_click);
    }
    el
}

fn small_action_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(id)
        .flex_1()
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(rgba(0xffffff1a))
        .bg(rgba(0xffffff0d))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(if enabled {
            rgb(0xf4f4f5)
        } else {
            rgba(0x71717aff)
        })
        .child(label);

    if enabled {
        el = el
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xffffff1e)).border_color(rgba(0xffffff38)))
            .on_mouse_down(MouseButton::Left, on_click);
    }
    el
}

fn cycle_selector_row(
    id_prefix: &'static str,
    label: &'static str,
    value: &'static str,
    counter: String,
    on_prev: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    on_next: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(8.0))
        .bg(rgba(0xffffff0a))
        .border_1()
        .border_color(rgba(0xffffff14))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgba(0x9ca3afff))
                        .child(format!("{label} ({counter})")),
                )
                .child(
                    div()
                        .text_size(px(15.0))
                        .text_color(rgb(0xffffff))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(value),
                ),
        )
        .child(
            div()
                .flex()
                .gap(px(4.0))
                .flex_shrink_0()
                .child(
                    div()
                        .id(format!("{id_prefix}-prev"))
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(6.0))
                        .bg(rgba(0xffffff12))
                        .hover(|s| s.bg(rgba(0xffffff24)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(14.0))
                        .text_color(rgb(0xffffff))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, on_prev)
                        .child("‹"),
                )
                .child(
                    div()
                        .id(format!("{id_prefix}-next"))
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(6.0))
                        .bg(rgba(0xffffff12))
                        .hover(|s| s.bg(rgba(0xffffff24)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(14.0))
                        .text_color(rgb(0xffffff))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, on_next)
                        .child("›"),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eq_slider_mapping_clamps_and_snaps_half_db() {
        assert_eq!(y_ratio_to_eq_db(0.0), 12.0);
        assert_eq!(y_ratio_to_eq_db(0.5), 0.0);
        assert_eq!(y_ratio_to_eq_db(1.0), -12.0);
        assert_eq!(y_ratio_to_eq_db(-0.5), 12.0);
        assert_eq!(y_ratio_to_eq_db(1.5), -12.0);
    }

    #[test]
    fn rotate_slider_maps_linearly_between_10_and_60_secs() {
        assert_eq!(x_ratio_to_rotate_secs(0.0), 10);
        assert_eq!(x_ratio_to_rotate_secs(0.5), 35);
        assert_eq!(x_ratio_to_rotate_secs(1.0), 60);
    }
}
