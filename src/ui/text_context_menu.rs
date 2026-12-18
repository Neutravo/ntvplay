use gpui::{
    BoxShadow, Context, Filter, IntoElement, MouseButton, SharedString, div, prelude::*, px, rgb,
    rgba,
};

use crate::fonts::{
    UI_FONT_FAMILY, all_fonts, is_protected_ui_font, resolve_font_variant, to_gpui_weight,
};
use crate::ui::hero_block::HeroTextAlign;
use crate::ui::stage::ImmersiveStageView;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuRootSection {
    Size,
    Align,
    Font,
}

#[derive(Debug, Clone)]
pub struct TextContextMenuState {
    pub x: f32,
    pub y: f32,
    pub active_root: Option<ContextMenuRootSection>,
    pub hovered_font_id: Option<String>,
    pub confirm_delete_font: bool,
}

impl TextContextMenuState {
    pub fn open_at(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            active_root: None,
            hovered_font_id: None,
            confirm_delete_font: false,
        }
    }
}

/// Computes `(root_left, root_top, open_sub_left, open_variant_left)` clamped inside `(vw, vh)`.
pub fn compute_menu_placement(x: f32, y: f32, vw: f32, vh: f32) -> (f32, f32, bool, bool) {
    let menu_w = 310.0;
    let menu_h = 290.0;
    let left = x.min((vw - menu_w - 16.0).max(12.0)).max(12.0);
    let top = y.min((vh - menu_h - 16.0).max(12.0)).max(12.0);
    let open_sub_left = left + menu_w + 286.0 > vw;
    let open_variant_left = open_sub_left || left + menu_w + 556.0 > vw;
    (left, top, open_sub_left, open_variant_left)
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_context_menu(
    menu: &TextContextMenuState,
    hero_scale: f32,
    hero_align: HeroTextAlign,
    artist_name: &str,
    committed_font_id: &str,
    committed_variant_id: &str,
    deleted_fonts: &[String],
    vw: f32,
    vh: f32,
    cx: &mut Context<ImmersiveStageView>,
) -> impl IntoElement {
    let (left, top, open_sub_left, open_variant_left) =
        compute_menu_placement(menu.x, menu.y, vw, vh);

    let root_w = 310.0;
    let sub_w = 274.0;
    let var_w = 254.0;
    let max_list_h = (vh * 0.60).clamp(240.0, 620.0);

    let sub_x = if open_sub_left {
        (left - sub_w - 6.0).max(8.0)
    } else {
        left + root_w + 6.0
    };
    let size_sub_w = 230.0;
    let size_sub_x = if open_sub_left {
        (left - size_sub_w - 6.0).max(8.0)
    } else {
        left + root_w + 6.0
    };
    let var_x = if open_variant_left {
        if open_sub_left {
            (sub_x - var_w - 6.0).max(8.0)
        } else {
            (left - var_w - 6.0).max(8.0)
        }
    } else {
        sub_x + sub_w + 6.0
    };

    let card_shadow = || {
        vec![BoxShadow::new(px(0.0), px(14.0), rgba(0x000000b8)).blur_radius(px(36.0))]
    };

    let active_root = menu.active_root;
    let hovered_fid = menu.hovered_font_id.clone();
    let committed_fid_owned = committed_font_id.to_string();
    let committed_vid_owned = committed_variant_id.to_string();

    div()
        .id("text-context-menu-layer")
        .font_family(UI_FONT_FAMILY)
        .absolute()
        .inset_0()
        // Root Menu Card (Font Size > / Font Family >)
        .child(
            div()
                .id("text-menu-root-card")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(root_w))
                .py(px(8.0))
                .rounded(px(12.0))
                .bg(rgba(0x09090bf5))
                .border_1()
                .border_color(rgba(0xffffff2e))
                .backdrop_filter(vec![Filter::Blur(px(20.0))])
                .shadow(card_shadow())
                .text_size(px(23.0))
                .text_color(rgb(0xf4f4f5))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                // a) Font Size >
                .child(
                    div()
                        .id("text-menu-root-size")
                        .px(px(16.0))
                        .py(px(10.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(if active_root == Some(ContextMenuRootSection::Size) {
                            rgba(0xffffff26)
                        } else {
                            rgba(0x00000000)
                        })
                        .hover(|s| s.bg(rgba(0xffffff1f)))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.set_context_menu_root(Some(ContextMenuRootSection::Size), cx);
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_context_menu_root(Some(ContextMenuRootSection::Size), cx);
                            }),
                        )
                        .child("Font Size")
                        .child(
                            div()
                                .text_size(px(18.0))
                                .text_color(rgb(0xa1a1aa))
                                .child("▸"),
                        ),
                )
                // b) Font Family >
                .child(
                    div()
                        .id("text-menu-root-font")
                        .px(px(16.0))
                        .py(px(10.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(if active_root == Some(ContextMenuRootSection::Font) {
                            rgba(0xffffff26)
                        } else {
                            rgba(0x00000000)
                        })
                        .hover(|s| s.bg(rgba(0xffffff1f)))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.set_context_menu_root(Some(ContextMenuRootSection::Font), cx);
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_context_menu_root(Some(ContextMenuRootSection::Font), cx);
                            }),
                        )
                        .child("Font Family")
                        .child(
                            div()
                                .text_size(px(18.0))
                                .text_color(rgb(0xa1a1aa))
                                .child("▸"),
                        ),
                )
                // c) Text Align > (Left / Center / Right)
                .child(
                    div()
                        .id("text-menu-root-align")
                        .px(px(16.0))
                        .py(px(10.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(if active_root == Some(ContextMenuRootSection::Align) {
                            rgba(0xffffff26)
                        } else {
                            rgba(0x00000000)
                        })
                        .hover(|s| s.bg(rgba(0xffffff1f)))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.set_context_menu_root(Some(ContextMenuRootSection::Align), cx);
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_context_menu_root(Some(ContextMenuRootSection::Align), cx);
                            }),
                        )
                        .child("Text Align")
                        .child(
                            div()
                                .text_size(px(18.0))
                                .text_color(rgb(0xa1a1aa))
                                .child("▸"),
                        ),
                )
                // Divider + Per-Artist Default Font & Permanent Font Deletion
                .child(div().my(px(5.0)).h(px(1.0)).bg(rgba(0xffffff1c)))
                .child(
                    div()
                        .id("text-menu-set-artist-font")
                        .px(px(16.0))
                        .py(px(10.0))
                        .cursor_pointer()
                        .text_size(px(19.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .hover(|s| s.bg(rgba(0xffffff1f)))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.set_context_menu_root(None, cx);
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_current_font_as_artist_default(cx);
                            }),
                        )
                        .child(format!("Default font for {artist_name}")),
                )
                .when(!is_protected_ui_font(committed_font_id), |card| {
                    let confirm = menu.confirm_delete_font;
                    card.child(
                        div()
                            .id("text-menu-delete-font")
                            .px(px(16.0))
                            .py(px(10.0))
                            .cursor_pointer()
                            .text_size(px(19.0))
                            .text_color(if confirm {
                                rgb(0xff6b6b)
                            } else {
                                rgb(0xfca5a5)
                            })
                            .bg(if confirm {
                                rgba(0xef44442e)
                            } else {
                                rgba(0x00000000)
                            })
                            .hover(|s| s.bg(rgba(0xef444438)))
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.set_context_menu_root(None, cx);
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.handle_delete_current_font_click(cx);
                                }),
                            )
                            .child(if confirm {
                                "Click again to delete font"
                            } else {
                                "Delete font permanently"
                            }),
                    )
                }),
        )
        // Level 2c: Text Align Submenu (Left / Center / Right)
        .when(active_root == Some(ContextMenuRootSection::Align), |layer| {
            layer.child(
                div()
                    .id("text-menu-align-sub")
                    .absolute()
                    .left(px(size_sub_x))
                    .top(px(top + 96.0))
                    .w(px(size_sub_w))
                    .py(px(8.0))
                    .rounded(px(12.0))
                    .bg(rgba(0x09090bf5))
                    .border_1()
                    .border_color(rgba(0xffffff2e))
                    .backdrop_filter(vec![Filter::Blur(px(20.0))])
                    .shadow(card_shadow())
                    .text_size(px(22.0))
                    .text_color(rgb(0xf4f4f5))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(HeroTextAlign::ALL.into_iter().map(|align| {
                        let is_active = align == hero_align;
                        div()
                            .id(format!("text-menu-align-{}", align.as_str()))
                            .px(px(16.0))
                            .py(px(10.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(if is_active {
                                rgba(0xffffff1f)
                            } else {
                                rgba(0x00000000)
                            })
                            .hover(|s| s.bg(rgba(0xffffff24)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.preview_hero_align(Some(align), cx);
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_hero_align(align, cx);
                                }),
                            )
                            .child(align.label())
                            .child(
                                div()
                                    .text_size(px(18.0))
                                    .text_color(rgb(0xffffff))
                                    .child(if is_active { "✓" } else { "" }),
                            )
                    })),
            )
        })
        // Level 2a: Font Size Submenu (+ Increase / - Decrease)
        .when(active_root == Some(ContextMenuRootSection::Size), |layer| {
            let pct_label = format!("{}%", (hero_scale * 100.0).round() as i32);
            layer.child(
                div()
                    .id("text-menu-size-sub")
                    .absolute()
                    .left(px(size_sub_x))
                    .top(px(top))
                    .w(px(size_sub_w))
                    .py(px(8.0))
                    .rounded(px(12.0))
                    .bg(rgba(0x09090bf5))
                    .border_1()
                    .border_color(rgba(0xffffff2e))
                    .backdrop_filter(vec![Filter::Blur(px(20.0))])
                    .shadow(card_shadow())
                    .text_size(px(22.0))
                    .text_color(rgb(0xf4f4f5))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("text-menu-size-inc")
                            .px(px(16.0))
                            .py(px(10.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .hover(|s| s.bg(rgba(0xffffff24)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.adjust_hero_scale(0.08, cx);
                                }),
                            )
                            .child("+  Increase")
                            .child(
                                div()
                                    .text_size(px(17.0))
                                    .text_color(rgb(0xa1a1aa))
                                    .child(pct_label),
                            ),
                    )
                    .child(
                        div()
                            .id("text-menu-size-dec")
                            .px(px(16.0))
                            .py(px(10.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .hover(|s| s.bg(rgba(0xffffff24)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.adjust_hero_scale(-0.08, cx);
                                }),
                            )
                            .child("−  Decrease"),
                    ),
            )
        })
        // Level 2b: Font Family Scrollable List (with live hover preview!)
        .when(active_root == Some(ContextMenuRootSection::Font), |layer| {
            let fonts: Vec<_> = all_fonts()
                .iter()
                .filter(|f| !deleted_fonts.iter().any(|d| d == f.id))
                .collect();
            let list_top = top.min((vh - max_list_h - 12.0).max(12.0));

            let layer = layer.child(
                div()
                    .id("text-menu-font-list")
                    .absolute()
                    .left(px(sub_x))
                    .top(px(list_top))
                    .w(px(sub_w))
                    .max_h(px(max_list_h))
                    .overflow_y_scroll()
                    .py(px(8.0))
                    .rounded(px(12.0))
                    .bg(rgba(0x09090bf5))
                    .border_1()
                    .border_color(rgba(0xffffff2e))
                    .backdrop_filter(vec![Filter::Blur(px(20.0))])
                    .shadow(card_shadow())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .children(fonts.iter().map(|font| {
                        let fid = font.id.to_string();
                        let def_vid = font.default_variant_id.to_string();
                        let is_selected = fid == committed_fid_owned;
                        let is_hovered = hovered_fid.as_deref() == Some(font.id);
                        let (_, preview_var) =
                            resolve_font_variant(font.id, Some(font.default_variant_id));
                        let has_multi_variants = font.variants.len() > 1;

                        let fid_h = fid.clone();
                        let vid_h = def_vid.clone();
                        let fid_c = fid.clone();
                        let vid_c = def_vid.clone();

                        div()
                            .id(SharedString::from(format!("ctx-font-{}", font.id)))
                            .px(px(16.0))
                            .py(px(8.0))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .bg(if is_hovered {
                                rgba(0xffffff29)
                            } else if is_selected {
                                rgba(0xffffff14)
                            } else {
                                rgba(0x00000000)
                            })
                            .hover(|s| s.bg(rgba(0xffffff24)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.hover_context_menu_font(&fid_h, &vid_h, cx);
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !has_multi_variants {
                                        this.commit_font_and_close(&fid_c, &vid_c, cx);
                                    } else {
                                        this.hover_context_menu_font(&fid_c, &vid_c, cx);
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .font_family(preview_var.gpui_family)
                                    .font_weight(to_gpui_weight(preview_var.weight))
                                    .when(preview_var.italic, |d| d.italic())
                                    .text_size(px(21.0))
                                    .line_height(px(26.0))
                                    .text_color(rgb(0xffffff))
                                    .truncate()
                                    .child(font.label),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .text_size(px(15.0))
                                    .text_color(rgb(0xd4d4d8))
                                    .when(is_selected, |d| d.child("✓"))
                                    .when(has_multi_variants, |d| {
                                        d.child(div().text_color(rgb(0xa1a1aa)).child("▸"))
                                    }),
                            )
                    })),
            );

            // Level 3: Variants Submenu for Hovered Font Family
            if let Some(ref hfid) = hovered_fid {
                let (hfont, _) = resolve_font_variant(hfid, None);
                if !hfont.variants.is_empty() {
                    return layer.child(
                        div()
                            .id("text-menu-variant-list")
                            .absolute()
                            .left(px(var_x))
                            .top(px(list_top))
                            .w(px(var_w))
                            .max_h(px(max_list_h))
                            .overflow_y_scroll()
                            .py(px(8.0))
                            .rounded(px(12.0))
                            .bg(rgba(0x09090bf5))
                            .border_1()
                            .border_color(rgba(0xffffff2e))
                            .backdrop_filter(vec![Filter::Blur(px(20.0))])
                            .shadow(card_shadow())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                            .children(hfont.variants.iter().map(|variant| {
                                let fid = hfont.id.to_string();
                                let vid = variant.id.to_string();
                                let is_active_var =
                                    fid == committed_fid_owned && vid == committed_vid_owned;
                                let fid_h = fid.clone();
                                let vid_h = vid.clone();
                                let fid_c = fid.clone();
                                let vid_c = vid.clone();

                                div()
                                    .id(SharedString::from(format!(
                                        "ctx-var-{}-{}",
                                        hfont.id, variant.id
                                    )))
                                    .px(px(16.0))
                                    .py(px(8.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .bg(if is_active_var {
                                        rgba(0xffffff2e)
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .hover(|s| s.bg(rgba(0xffffff24)))
                                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                        if *hovered {
                                            this.preview_variant_only(&fid_h, &vid_h, cx);
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.commit_font_and_close(&fid_c, &vid_c, cx);
                                        }),
                                    )
                                    .child(
                                        div()
                                            .font_family(variant.gpui_family)
                                            .font_weight(to_gpui_weight(variant.weight))
                                            .when(variant.italic, |d| d.italic())
                                            .text_size(px(21.0))
                                            .line_height(px(26.0))
                                            .text_color(rgb(0xffffff))
                                            .truncate()
                                            .child(variant.label),
                                    )
                                    .when(is_active_var, |d| {
                                        d.child(
                                            div()
                                                .text_size(px(15.0))
                                                .text_color(rgb(0xffffff))
                                                .child("✓"),
                                        )
                                    })
                            })),
                    );
                }
            }

            layer
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_placement_clamps_and_flips_near_right_edge() {
        let (l1, t1, sub_l1, var_l1) = compute_menu_placement(100.0, 120.0, 1920.0, 1080.0);
        assert_eq!(l1, 100.0);
        assert_eq!(t1, 120.0);
        assert!(!sub_l1);
        assert!(!var_l1);

        let (l2, _, sub_l2, var_l2) = compute_menu_placement(1850.0, 500.0, 1920.0, 1080.0);
        assert!(l2 <= 1920.0 - 260.0 - 16.0);
        assert!(sub_l2);
        assert!(var_l2);
    }
}
