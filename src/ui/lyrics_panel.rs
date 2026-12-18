use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, SharedString, div, prelude::*, px, rgb, rgba,
};

use crate::backend::lyrics::TrackLyrics;
use crate::fonts::UI_FONT_FAMILY;
use crate::ui::stage::ImmersiveStageView;

/// Determines the currently active synced `.lrc` line index for `position_secs`.
pub fn active_synced_line_index(lyrics: &TrackLyrics, position_secs: f64) -> Option<usize> {
    if !lyrics.synced || lyrics.lines.is_empty() {
        return None;
    }
    let mut active = None;
    for (idx, line) in lyrics.lines.iter().enumerate() {
        if let Some(ts) = line.time_secs {
            if position_secs + 0.12 >= ts {
                active = Some(idx);
            } else {
                break;
            }
        }
    }
    active
}

#[allow(clippy::too_many_arguments)]
pub fn render_lyrics_panel(
    lyrics: &TrackLyrics,
    visible: bool,
    position_secs: f64,
    selection: Option<(usize, usize)>,
    vw: f32,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    // When invisible (`0%` transparency via middle-click / Ctrl+L), render nothing interactive
    // so clicks & scroll wheel pass straight through to the stage!
    if !visible || lyrics.lines.is_empty() {
        return div().into_any_element();
    }

    let panel_w = (vw * 0.26).clamp(260.0, 448.0);
    let active_idx = active_synced_line_index(lyrics, position_secs);
    let norm_sel = selection.map(|(a, b)| (a.min(b), a.max(b)));

    div()
        .id("stage-lyrics-panel")
        .font_family(UI_FONT_FAMILY)
        .absolute()
        .top(px(24.0))
        .left(px(24.0))
        .bottom(px(208.0))
        .w(px(panel_w))
        .pr(px(16.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Consume left-click & scroll wheel inside the lyrics area so scrolling or selecting
        // lyrics never triggers stage pause or smoke-speed changes
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_scroll_wheel(|_, _, cx| {
            cx.stop_propagation();
        })
        .children(lyrics.lines.iter().enumerate().map(|(idx, line)| {
            let text = if line.text.trim().is_empty() {
                "\u{00A0}".to_string()
            } else {
                line.text.clone()
            };
            let shadow_text = text.clone();
            let is_selected = norm_sel
                .map(|(lo, hi)| idx >= lo && idx <= hi)
                .unwrap_or(false);
            let is_active_lrc = active_idx == Some(idx);

            div()
                .id(SharedString::from(format!("lyric-line-{idx}")))
                .relative()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .cursor_text()
                .when(is_selected, |d| d.bg(rgba(0xffffff2e)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.begin_lyrics_selection(idx, event.modifiers.shift, cx);
                    }),
                )
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.extend_lyrics_selection_on_drag(idx, cx);
                    }
                }))
                .child(
                    div()
                        .absolute()
                        .top(px(4.0))
                        .left(px(7.0))
                        .right(px(5.0))
                        .text_size(px(18.0))
                        .line_height(px(27.0))
                        .text_color(rgba(0x000000d9))
                        .child(shadow_text),
                )
                .child(
                    div()
                        .relative()
                        .text_size(px(18.0))
                        .line_height(px(27.0))
                        .text_color(if is_active_lrc {
                            rgb(0xffffff)
                        } else {
                            rgba(0xf5f5f5f0)
                        })
                        .child(text),
                )
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::lyrics::LyricsLine;

    #[test]
    fn resolves_active_synced_lyric_line() {
        let lyrics = TrackLyrics {
            synced: true,
            source: "lrc".to_string(),
            lines: vec![
                LyricsLine {
                    time_secs: Some(5.0),
                    text: "Line 1".to_string(),
                },
                LyricsLine {
                    time_secs: Some(12.5),
                    text: "Line 2".to_string(),
                },
            ],
        };
        assert_eq!(active_synced_line_index(&lyrics, 2.0), None);
        assert_eq!(active_synced_line_index(&lyrics, 6.0), Some(0));
        assert_eq!(active_synced_line_index(&lyrics, 13.0), Some(1));
    }
}
