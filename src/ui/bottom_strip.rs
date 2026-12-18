use std::sync::Arc;

use gpui::{
    Bounds, BoxShadow, Context, Corners, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    Point, RenderImage, Size, canvas, div, hsla, prelude::*, px, rgb, rgba,
};

use crate::backend::lastfm::LastFmTrackInfo;
use crate::backend::models::{PlaybackState, Track};
use crate::backend::palette::DynamicPalette;
use crate::fonts::{UI_FONT_FAMILY, to_gpui_weight};
use crate::generated_fonts::FontVariantSpec;
use crate::ui::stage::ImmersiveStageView;

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".to_string();
    }
    let total = secs.floor() as u64;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins}:{rem:02}")
}

/// Formats a Last.fm metric box label (`SONG: 25 PLAYS (#87)` or `ARTIST: 554 PLAYS (#9)`),
/// appending `(#rank)` strictly when the global rank is within Top-100 (`1..=100`).
pub fn format_lastfm_metric(kind: &str, plays: u64, rank: Option<u32>) -> String {
    let plays_str = if plays == 1 {
        "1 PLAY".to_string()
    } else {
        format!("{} PLAYS", format_thousands(plays))
    };
    match rank {
        Some(r) if (1..=100).contains(&r) => format!("{kind}: {plays_str} (#{r})"),
        _ => format!("{kind}: {plays_str}"),
    }
}

/// Returns the highlight RGB hex color for a global Last.fm rank:
/// - Top 1..=10  -> `#FFFB00`
/// - Top 11..=25 -> `#00FF00`
/// - Otherwise   -> `#FFFFFF`
pub fn rank_highlight_color(rank: Option<u32>) -> u32 {
    match rank {
        Some(1..=10) => 0xfffb00,
        Some(11..=25) => 0x00ff00,
        _ => 0xffffff,
    }
}

pub fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn rgba_u8_to_hsla(r: u8, g: u8, b: u8, a: u8) -> gpui::Hsla {
    let rn = r as f32 / 255.0;
    let gn = g as f32 / 255.0;
    let bn = b as f32 / 255.0;
    let an = a as f32 / 255.0;
    let max = rn.max(gn).max(bn);
    let min = rn.min(gn).min(bn);
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-6 {
        return hsla(0.0, 0.0, l, an);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - rn).abs() < 1e-6 {
        (gn - bn) / d + if gn < bn { 6.0 } else { 0.0 }
    } else if (max - gn).abs() < 1e-6 {
        (bn - rn) / d + 2.0
    } else {
        (rn - gn) / d + 4.0
    } / 6.0;
    hsla(h, s, l, an)
}

#[allow(clippy::too_many_arguments)]
pub fn render_bottom_strip(
    track: &Track,
    playback: &PlaybackState,
    palette: &DynamicPalette,
    cover_image: Option<Arc<RenderImage>>,
    lastfm_info: Option<&LastFmTrackInfo>,
    is_love_updating: bool,
    scrub_secs: Option<f64>,
    hover_progress: Option<(f64, f32)>,
    is_bar_hovered: bool,
    variant: &FontVariantSpec,
    vw: f32,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let duration = playback.duration_secs.max(0.0);
    let display_pos = scrub_secs.unwrap_or(playback.position_secs).max(0.0);
    let progress_pct = if duration > 0.0 {
        ((display_pos / duration) as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let glow_color = rgba_u8_to_hsla(
        palette.glow[0],
        palette.glow[1],
        palette.glow[2],
        palette.glow[3],
    );
    let accent_color = rgba_u8_to_hsla(palette.accent[0], palette.accent[1], palette.accent[2], 255);

    let has_lastfm_stats = lastfm_info
        .map(|info| {
            info.track_playcount.is_some()
                || info.album_playcount.is_some()
                || info.artist_playcount.is_some()
                || info.artist_all_time_rank.is_some()
        })
        .unwrap_or(false);

    let album_size = (vw * 0.032).clamp(26.0, 56.0);
    let year_size = (vw * 0.023).clamp(19.0, 42.0);
    let loc_size = (vw * 0.019).clamp(16.0, 34.0);
    let timer_size = (vw * 0.044).clamp(35.2, 84.0);

    let timer_text = format!(
        "{} / {}",
        format_duration(display_pos),
        format_duration(duration)
    );

    let bar_h = if is_bar_hovered || scrub_secs.is_some() {
        14.0
    } else {
        10.0
    };

    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(210.0))
        // 1. Main Bottom Strip (10px above bottom progress bar, 5vw right margin)
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(10.0))
                .pr(px(vw * 0.05))
                .flex()
                .items_end()
                .justify_between()
                .gap(px(24.0))
                // Left side: Cover Art + 3 Last.fm Boxes + Album/Year/Location
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(16.0))
                        .flex_1()
                        .min_w(px(0.0))
                        // 176x176 Clickable Album Cover Art
                        .child(
                            div()
                                .id("bottom-cover-art")
                                .w(px(176.0))
                                .h(px(176.0))
                                .flex_shrink_0()
                                .overflow_hidden()
                                .bg(rgba(0x171717f2))
                                .border_t_1()
                                .border_r_1()
                                .border_color(rgba(0xffffff26))
                                .cursor_pointer()
                                .shadow(vec![
                                    BoxShadow::new(px(0.0), px(-6.0), glow_color)
                                        .blur_radius(px(40.0))
                                        .spread_radius(px(-6.0)),
                                    BoxShadow::new(px(8.0), px(0.0), rgba(0x0000008c))
                                        .blur_radius(px(28.0)),
                                ])
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.on_cover_art_clicked(cx);
                                    }),
                                )
                                .child(if let Some(cover) = cover_image {
                                    canvas(
                                        |_, _, _| {},
                                        move |bounds, _, window, _| {
                                            let sz = cover.size(0);
                                            let iw = (sz.width.0 as f32).max(1.0);
                                            let ih = (sz.height.0 as f32).max(1.0);
                                            let bw = f32::from(bounds.size.width).max(1.0);
                                            let bh = f32::from(bounds.size.height).max(1.0);
                                            let scale = (bw / iw).max(bh / ih);
                                            let dw = iw * scale;
                                            let dh = ih * scale;
                                            let dx = f32::from(bounds.origin.x) + (bw - dw) * 0.5;
                                            let dy = f32::from(bounds.origin.y) + (bh - dh) * 0.5;
                                            let img_bounds = Bounds {
                                                origin: Point::new(px(dx), px(dy)),
                                                size: Size::new(px(dw), px(dh)),
                                            };
                                            let _ = window.paint_image(
                                                bounds,
                                                img_bounds,
                                                Corners::default(),
                                                0.0,
                                                cover.clone(),
                                                0,
                                                false,
                                            );
                                        },
                                    )
                                    .size_full()
                                    .into_any_element()
                                } else {
                                    div()
                                        .size_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .font_family(UI_FONT_FAMILY)
                                        .text_size(px(42.0))
                                        .text_color(rgb(0x52525b))
                                        .child("◉")
                                        .into_any_element()
                                }),
                        )
                        // 3 Stacked Square Last.fm Metric Boxes (h = 176px):
                        // 1) SONG: n1 PLAYS (#n2) + Heart on the right
                        // 2) ALBUM: n1 PLAYS (#n2)
                        // 3) ARTIST: n1 PLAYS (#n2)
                        // Highlighted in #00FF00 (Top 25..11) and #FFFB00 (Top 10..1)
                        .when(has_lastfm_stats, |row| {
                            let info = lastfm_info.unwrap();
                            let loved = info.user_loved;
                            row.child(
                                div()
                                    .h(px(176.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_col()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .when_some(info.track_playcount, |col, plays| {
                                        let song_rank = info.track_all_time_rank;
                                        let label = format_lastfm_metric("SONG", plays, song_rank);
                                        let text_hex = rank_highlight_color(song_rank);
                                        col.child(
                                            div()
                                                .flex_1()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(16.0))
                                                .px(px(18.0))
                                                .bg(rgba(0x000000bf))
                                                .border_1()
                                                .border_color(rgba(0xffffff40))
                                                .font_family(variant.gpui_family)
                                                .font_weight(to_gpui_weight(variant.weight))
                                                .when(variant.italic, |d| d.italic())
                                                .text_size(px(26.0))
                                                .line_height(px(30.0))
                                                .text_color(rgb(text_hex))
                                                .whitespace_nowrap()
                                                .child(label)
                                                .child(
                                                    div()
                                                        .id("lastfm-love-btn")
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .cursor_pointer()
                                                        .font_family(UI_FONT_FAMILY)
                                                        .text_size(px(24.0))
                                                        .text_color(if loved {
                                                            rgb(0xffffff)
                                                        } else {
                                                            rgb(0x737373)
                                                        })
                                                        .when(is_love_updating, |b| b.opacity(0.5))
                                                        .hover(|s| s.bg(rgba(0xffffff1f)))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(|this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.toggle_love_current_track(cx);
                                                            }),
                                                        )
                                                        .child(if loved { "♥" } else { "♡" }),
                                                ),
                                        )
                                    })
                                    .when_some(info.album_playcount, |col, plays| {
                                        let album_rank = info.album_all_time_rank;
                                        let label =
                                            format_lastfm_metric("ALBUM", plays, album_rank);
                                        let text_hex = rank_highlight_color(album_rank);
                                        col.child(
                                            div()
                                                .flex_1()
                                                .flex()
                                                .items_center()
                                                .px(px(18.0))
                                                .bg(rgba(0x000000bf))
                                                .border_1()
                                                .border_color(rgba(0xffffff40))
                                                .font_family(variant.gpui_family)
                                                .font_weight(to_gpui_weight(variant.weight))
                                                .when(variant.italic, |d| d.italic())
                                                .text_size(px(26.0))
                                                .line_height(px(30.0))
                                                .text_color(rgb(text_hex))
                                                .whitespace_nowrap()
                                                .child(label),
                                        )
                                    })
                                    .when_some(info.artist_playcount, |col, plays| {
                                        let artist_rank = info.artist_all_time_rank;
                                        let label =
                                            format_lastfm_metric("ARTIST", plays, artist_rank);
                                        let text_hex = rank_highlight_color(artist_rank);
                                        col.child(
                                            div()
                                                .flex_1()
                                                .flex()
                                                .items_center()
                                                .px(px(18.0))
                                                .bg(rgba(0x000000bf))
                                                .border_1()
                                                .border_color(rgba(0xffffff40))
                                                .font_family(variant.gpui_family)
                                                .font_weight(to_gpui_weight(variant.weight))
                                                .when(variant.italic, |d| d.italic())
                                                .text_size(px(26.0))
                                                .line_height(px(30.0))
                                                .text_color(rgb(text_hex))
                                                .whitespace_nowrap()
                                                .child(label),
                                        )
                                    }),
                            )
                        })
                        // Stacked Album + Year + Location (h = 176px, fixed top-down alignment so Album & Year stay locked regardless of Location)
                        .child(
                            div()
                                .id("bottom-album-metadata")
                                .h(px(176.0))
                                .flex_1()
                                .min_w(px(0.0))
                                .pl(px(8.0))
                                .flex()
                                .flex_col()
                                .justify_start()
                                .gap(px(10.0))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                                        cx.stop_propagation();
                                        this.open_text_context_menu(event.position, cx);
                                    }),
                                )
                                .child(
                                    div()
                                        .pb(px(2.0))
                                        .font_family(variant.gpui_family)
                                        .font_weight(to_gpui_weight(variant.weight))
                                        .when(variant.italic, |d| d.italic())
                                        .text_size(px(album_size))
                                        .line_height(px(album_size * 1.12))
                                        .text_color(rgb(0xffffff))
                                        .truncate()
                                        .child(track.album.clone()),
                                )
                                .when_some(track.year, |col, year| {
                                    col.child(
                                        div()
                                            .pb(px(2.0))
                                            .font_family(variant.gpui_family)
                                            .font_weight(to_gpui_weight(variant.weight))
                                            .when(variant.italic, |d| d.italic())
                                            .text_size(px(year_size))
                                            .line_height(px(year_size * 1.12))
                                            .text_color(rgb(0xffffff))
                                            .truncate()
                                            .child(year.to_string()),
                                    )
                                })
                                .when_some(track.location.clone(), |col, loc| {
                                    col.child(
                                        div()
                                            .pb(px(2.0))
                                            .font_family(variant.gpui_family)
                                            .font_weight(to_gpui_weight(variant.weight))
                                            .when(variant.italic, |d| d.italic())
                                            .text_size(px(loc_size))
                                            .line_height(px(loc_size * 1.15))
                                            .text_color(rgb(0xffffff))
                                            .truncate()
                                            .child(loc),
                                    )
                                })
                                .when_some(playback.error.clone(), |col, err| {
                                    col.child(
                                        div()
                                            .font_family(UI_FONT_FAMILY)
                                            .mt(px(4.0))
                                            .px(px(12.0))
                                            .py(px(4.0))
                                            .bg(rgba(0x4c051999))
                                            .border_1()
                                            .border_color(rgba(0xf43f5e33))
                                            .text_size(px(12.0))
                                            .text_color(rgb(0xfb7185))
                                            .child(format!("Could not play track: {err}")),
                                    )
                                }),
                        ),
                )
                // Right side: Large Time Counter with extra right room (`pr(32px)`) so italic overhang never clips
                .child(
                    div()
                        .h(px(176.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .px(px(12.0))
                                .pr(px(32.0))
                                .font_family(variant.gpui_family)
                                .font_weight(to_gpui_weight(variant.weight))
                                .when(variant.italic, |d| d.italic())
                                .text_size(px(timer_size))
                                .line_height(px(timer_size * 1.05))
                                .text_color(rgba(0xffffffe6))
                                .whitespace_nowrap()
                                .child(timer_text),
                        ),
                ),
        )
        // 2. Hover Time Tooltip above bottom progress bar
        .when_some(hover_progress.filter(|_| duration > 0.0), |root, (secs, x_ratio)| {
            let clamped_ratio = x_ratio.clamp(0.03, 0.97);
            let tooltip_x = (vw * clamped_ratio - 28.0).max(8.0);
            root.child(
                div()
                    .font_family(UI_FONT_FAMILY)
                    .absolute()
                    .bottom(px(bar_h + 8.0))
                    .left(px(tooltip_x))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(rgba(0x09090be6))
                    .border_1()
                    .border_color(rgba(0xffffff26))
                    .text_size(px(12.0))
                    .text_color(rgb(0xf4f4f5))
                    .child(format_duration(secs)),
            )
        })
        // 3. Full-width edge-to-edge interactive bottom playback progress scrubber
        .child(
            div()
                .id("bottom-progress-bar")
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(bar_h))
                .bg(rgba(0xffffff1f))
                .cursor_pointer()
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.is_progress_hovered = *hovered;
                    if !*hovered && !this.is_scrubbing {
                        this.hover_progress = None;
                    }
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                    this.update_progress_hover(event.position, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.begin_progress_scrub(event.position, window, cx);
                    }),
                )
                .child(
                    div()
                        .h_full()
                        .w(px(vw * progress_pct))
                        .bg(accent_color)
                        .shadow(vec![
                            BoxShadow::new(px(0.0), px(0.0), glow_color).blur_radius(px(14.0)),
                        ]),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations_and_thousand_separators_cleanly() {
        assert_eq!(format_duration(0.0), "0:00");
        assert_eq!(format_duration(65.9), "1:05");
        assert_eq!(format_duration(612.0), "10:12");
        assert_eq!(format_thousands(42), "42");
        assert_eq!(format_thousands(1234), "1,234");
        assert_eq!(format_thousands(1234567), "1,234,567");
    }
}
