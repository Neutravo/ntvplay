use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, div, prelude::*, px, rgb, rgba,
};

use crate::fonts::to_gpui_weight;
use crate::generated_fonts::FontVariantSpec;
use crate::ui::stage::ImmersiveStageView;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeroOffset {
    /// Horizontal offset in viewport-width percentage (`vw`), clamped to `[-45.0, 60.0]`
    pub x_vw: f32,
    /// Vertical offset in viewport-height percentage (`vh`), clamped to `[-42.0, 45.0]`
    pub y_vh: f32,
}

impl Default for HeroOffset {
    fn default() -> Self {
        Self {
            x_vw: 0.0,
            y_vh: 0.0,
        }
    }
}

impl HeroOffset {
    pub fn clamped(self) -> Self {
        let x = if self.x_vw.is_finite() {
            self.x_vw.clamp(-45.0, 60.0)
        } else {
            0.0
        };
        let y = if self.y_vh.is_finite() {
            self.y_vh.clamp(-42.0, 45.0)
        } else {
            0.0
        };
        Self { x_vw: x, y_vh: y }
    }

    pub fn serialize(self) -> String {
        format!("{:.3},{:.3}", self.x_vw, self.y_vh)
    }

    pub fn deserialize(raw: &str) -> Option<Self> {
        let (x, y) = raw.split_once(',')?;
        let x_vw = x.trim().parse::<f32>().ok().filter(|v| v.is_finite())?;
        let y_vh = y.trim().parse::<f32>().ok().filter(|v| v.is_finite())?;
        Some(Self { x_vw, y_vh }.clamped())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeroTextAlign {
    Left,
    Center,
    #[default]
    Right,
}

impl HeroTextAlign {
    pub const ALL: [HeroTextAlign; 3] = [
        HeroTextAlign::Left,
        HeroTextAlign::Center,
        HeroTextAlign::Right,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HeroTextAlign::Left => "left",
            HeroTextAlign::Center => "center",
            HeroTextAlign::Right => "right",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HeroTextAlign::Left => "Left",
            HeroTextAlign::Center => "Center",
            HeroTextAlign::Right => "Right",
        }
    }

    pub fn from_setting(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("left") => HeroTextAlign::Left,
            Some("center") => HeroTextAlign::Center,
            _ => HeroTextAlign::Right,
        }
    }
}

pub fn clamp_hero_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return 1.0;
    }
    ((scale * 100.0).round() / 100.0).clamp(0.35, 2.20)
}

#[allow(clippy::too_many_arguments)]
pub fn render_hero_block(
    artist: &str,
    title: &str,
    variant: &FontVariantSpec,
    hero_offset: HeroOffset,
    hero_scale: f32,
    hero_align: HeroTextAlign,
    is_selected: bool,
    vw: f32,
    vh: f32,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    // Matches CSS: `fixed top-[42%] right-[49%]` + `transform: translate(offset.x vw, offset.y vh)`
    let top_px = vh * (0.42 + hero_offset.y_vh / 100.0);
    let right_px = vw * (0.49 - hero_offset.x_vw / 100.0);

    // Matches CSS: `calc(clamp(4.2rem, 8.5vw, 10.8rem) * heroScale)` and `calc(clamp(3.15rem, 6.35vw, 8.1rem) * heroScale)`
    let artist_size = (vw * 0.085).clamp(67.2, 172.8) * hero_scale;
    let artist_lh = artist_size * 0.96;
    let title_size = (vw * 0.0635).clamp(50.4, 129.6) * hero_scale;
    let title_lh = title_size * 1.02;

    let artist_str = artist.to_string();
    let artist_shadow_str = artist_str.clone();
    let title_str = title.to_string();
    let title_shadow_str = title_str.clone();

    let mut root = div()
        .id("stage-hero-block")
        .absolute()
        .top(px(top_px))
        .right(px(right_px))
        .flex()
        .flex_col()
        .cursor_grab();
    root = match hero_align {
        HeroTextAlign::Left => root.items_start(),
        HeroTextAlign::Center => root.items_center(),
        HeroTextAlign::Right => root.items_end(),
    };
    root
        .when(is_selected, |d| {
            d.px(px(16.0))
                .py(px(8.0))
                .bg(rgba(0x00000048))
                .border_1()
                .border_color(rgba(0xffffff73))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.begin_hero_drag(event, window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.open_text_context_menu(event.position, cx);
            }),
        )
        // Artist single-line shrink-wrapped row with crisp dark stage drop-shadow
        .child(
            div()
                .relative()
                .font_family(variant.gpui_family)
                .font_weight(to_gpui_weight(variant.weight))
                .when(variant.italic, |d| d.italic())
                .text_size(px(artist_size))
                .line_height(px(artist_lh))
                .whitespace_nowrap()
                .child(
                    div()
                        .absolute()
                        .top(px(5.0))
                        .left(px(3.0))
                        .text_color(rgba(0x000000cc))
                        .whitespace_nowrap()
                        .child(artist_shadow_str),
                )
                .child(
                    div()
                        .relative()
                        .text_color(rgb(0xffffff))
                        .whitespace_nowrap()
                        .child(artist_str),
                ),
        )
        // Song title single-line shrink-wrapped row with crisp dark stage drop-shadow
        .child(
            div()
                .relative()
                .mt(px(8.0))
                .font_family(variant.gpui_family)
                .font_weight(to_gpui_weight(variant.weight))
                .when(variant.italic, |d| d.italic())
                .text_size(px(title_size))
                .line_height(px(title_lh))
                .whitespace_nowrap()
                .child(
                    div()
                        .absolute()
                        .top(px(4.0))
                        .left(px(2.0))
                        .text_color(rgba(0x000000c2))
                        .whitespace_nowrap()
                        .child(title_shadow_str),
                )
                .child(
                    div()
                        .relative()
                        .text_color(rgba(0xe5e5e5f2))
                        .whitespace_nowrap()
                        .child(title_str),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hero_offset_and_scale_clamp_and_roundtrip() {
        let off = HeroOffset {
            x_vw: 88.0,
            y_vh: -90.0,
        }
        .clamped();
        assert_eq!(off.x_vw, 60.0);
        assert_eq!(off.y_vh, -42.0);

        let raw = off.serialize();
        let parsed = HeroOffset::deserialize(&raw).unwrap();
        assert!((parsed.x_vw - 60.0).abs() < 1e-3);
        assert!((parsed.y_vh + 42.0).abs() < 1e-3);

        assert_eq!(clamp_hero_scale(0.1), 0.35);
        assert_eq!(clamp_hero_scale(3.0), 2.20);
    }

    #[test]
    fn rejects_nan_and_inf_in_hero_offset_and_scale() {
        assert!(HeroOffset::deserialize("NaN,0.0").is_none());
        assert!(HeroOffset::deserialize("0.0,inf").is_none());
        let sanitized = HeroOffset {
            x_vw: f32::NAN,
            y_vh: f32::INFINITY,
        }
        .clamped();
        assert_eq!(sanitized, HeroOffset::default());
        assert_eq!(clamp_hero_scale(f32::NAN), 1.0);
        assert_eq!(clamp_hero_scale(f32::INFINITY), 1.0);
    }
}
