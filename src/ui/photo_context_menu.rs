use gpui::{
    BoxShadow, Context, Filter, IntoElement, MouseButton, div, prelude::*, px, rgb, rgba,
};

use crate::fonts::UI_FONT_FAMILY;
use crate::ui::stage::ImmersiveStageView;

#[derive(Debug, Clone)]
pub struct PhotoContextMenuState {
    pub x: f32,
    pub y: f32,
    /// Relative path of the exact photo awaiting the second confirmation click.
    pub confirm_delete_rel: Option<String>,
}

impl PhotoContextMenuState {
    pub fn open_at(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            confirm_delete_rel: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_photo_context_menu(
    menu: &PhotoContextMenuState,
    artist: &str,
    current_photo_rel: Option<&str>,
    is_already_default: bool,
    vw: f32,
    vh: f32,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let menu_w = 340.0;
    let menu_h = 220.0;
    let left = menu.x.min((vw - menu_w - 16.0).max(12.0)).max(12.0);
    let top = menu.y.min((vh - menu_h - 16.0).max(12.0)).max(12.0);
    let has_photo = current_photo_rel.is_some();
    let confirm_delete =
        has_photo && menu.confirm_delete_rel.as_deref() == current_photo_rel;

    let default_label = if is_already_default {
        format!("Default photo for {artist}  ✓")
    } else {
        format!("Set as default photo for {artist}")
    };

    div()
        .id("photo-context-menu-layer")
        .font_family(UI_FONT_FAMILY)
        .absolute()
        .inset_0()
        .child(
            div()
                .id("photo-menu-card")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(menu_w))
                .py(px(8.0))
                .rounded(px(12.0))
                .bg(rgba(0x09090bf5))
                .border_1()
                .border_color(rgba(0xffffff2e))
                .backdrop_filter(vec![Filter::Blur(px(20.0))])
                .shadow(vec![
                    BoxShadow::new(px(0.0), px(14.0), rgba(0x000000b8)).blur_radius(px(36.0)),
                ])
                .text_size(px(20.0))
                .text_color(rgb(0xf4f4f5))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        // Section 1: TRACK
                        .child(
                            div()
                                .px(px(16.0))
                                .pt(px(6.0))
                                .pb(px(4.0))
                                .text_size(px(12.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgba(0x9ca3afff))
                                .child("TRACK"),
                        )
                        .child(
                            div()
                                .id("stage-menu-edit-tags")
                                .px(px(16.0))
                                .py(px(10.0))
                                .cursor_pointer()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .hover(|s| s.bg(rgba(0xffffff1f)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_tag_editor_modal(cx);
                                    }),
                                )
                                .child("Edit Tags..."),
                        )
                        .child(div().my(px(6.0)).h(px(1.0)).bg(rgba(0xffffff1c)))
                        // Section 2: PHOTO
                        .child(
                            div()
                                .px(px(16.0))
                                .pt(px(6.0))
                                .pb(px(4.0))
                                .text_size(px(12.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgba(0x9ca3afff))
                                .child("PHOTO"),
                        )
                        .child(if has_photo {
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .id("photo-menu-set-default")
                                        .px(px(16.0))
                                        .py(px(10.0))
                                        .cursor_pointer()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .hover(|s| s.bg(rgba(0xffffff1f)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.set_current_photo_as_artist_default(cx);
                                            }),
                                        )
                                        .child(default_label),
                                )
                                .child(div().my(px(4.0)).h(px(1.0)).bg(rgba(0xffffff1c)))
                                .child(
                                    div()
                                        .id("photo-menu-delete-perm")
                                        .px(px(16.0))
                                        .py(px(10.0))
                                        .cursor_pointer()
                                        .text_color(if confirm_delete {
                                            rgb(0xff6b6b)
                                        } else {
                                            rgb(0xfca5a5)
                                        })
                                        .bg(if confirm_delete {
                                            rgba(0xef44442e)
                                        } else {
                                            rgba(0x00000000)
                                        })
                                        .hover(|s| s.bg(rgba(0xef444438)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.handle_delete_current_photo_click(cx);
                                            }),
                                        )
                                        .child(if confirm_delete {
                                            "Click again to delete permanently"
                                        } else {
                                            "Delete photo permanently"
                                        }),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .px(px(16.0))
                                .py(px(10.0))
                                .text_color(rgb(0xa1a1aa))
                                .child("No local photo loaded for this artist")
                                .into_any_element()
                        }),
                ),
        )
}
