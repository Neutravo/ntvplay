use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, Corners, IntoElement, PaintQuad, Pixels, Point, RenderImage, Size, Window, canvas, div,
    hsla, linear_color_stop, linear_gradient, prelude::*, px,
};

pub const STROBE_IN_MS: f32 = 680.0;
pub const STROBE_OUT_MS: f32 = 280.0;
pub const STROBE_CLEANUP_MS: u64 = 720;

pub struct PhotoTransitionState {
    pub displayed: Option<Arc<RenderImage>>,
    pub displayed_key: Option<String>,
    pub outgoing: Option<Arc<RenderImage>>,
    pub transition_started_at: Option<Instant>,
    pending_drops: Vec<Arc<RenderImage>>,
}

impl PhotoTransitionState {
    pub fn new() -> Self {
        Self {
            displayed: None,
            displayed_key: None,
            outgoing: None,
            transition_started_at: None,
            pending_drops: Vec::new(),
        }
    }

    /// Sets the active background photo, triggering a 720ms *Stage Strobe Cut* overlap
    /// whenever the photo key changes. Queues displaced images for safe GPU atlas cleanup.
    pub fn set_photo(&mut self, key: Option<String>, image: Option<Arc<RenderImage>>) {
        if key == self.displayed_key {
            if let Some(unused) = image {
                self.pending_drops.push(unused);
            }
            return;
        }

        if let Some(prev_out) = self.outgoing.take() {
            self.pending_drops.push(prev_out);
        }

        if let Some(prev_disp) = self.displayed.take() {
            self.outgoing = Some(prev_disp);
            self.transition_started_at = Some(Instant::now());
        } else {
            self.transition_started_at = Some(Instant::now());
        }

        self.displayed = image;
        self.displayed_key = key;
    }

    pub fn gc_atlas(&mut self, window: &mut Window) {
        if let Some(started) = self.transition_started_at {
            if started.elapsed() >= Duration::from_millis(STROBE_CLEANUP_MS) {
                if let Some(old_out) = self.outgoing.take() {
                    self.pending_drops.push(old_out);
                }
                self.transition_started_at = None;
            }
        }
        for img in self.pending_drops.drain(..) {
            let _ = window.drop_image(img);
        }
    }
}

/// Evaluates incoming/outgoing opacity, scale, and stage strobe white flash overlay
/// matching `photo-strobe-in` (680ms) and `photo-strobe-out` (280ms) in `src/index.css`.
pub fn evaluate_strobe_envelope(elapsed_ms: Option<f32>) -> (f32, f32, f32, f32) {
    let Some(ms) = elapsed_ms else {
        // Steady state: incoming at 0.75 opacity, scale 1.0, outgoing 0.0, flash 0.0
        return (0.75, 1.0, 0.0, 0.0);
    };

    // Outgoing opacity (280ms): 0.75 -> 0.95 @ 45% -> 0.0 @ 100%
    let out_alpha = if ms >= STROBE_OUT_MS {
        0.0
    } else {
        let p = (ms / STROBE_OUT_MS).clamp(0.0, 1.0);
        if p < 0.45 {
            let k = p / 0.45;
            0.75 + (0.95 - 0.75) * k
        } else {
            let k = (p - 0.45) / 0.55;
            0.95 * (1.0 - k)
        }
    };

    // Incoming opacity & scale (680ms cubic-out): 0 -> 0.92 @ 22% -> 0.75 @ 100%, scale 1.035 -> 1.0
    let (in_alpha, in_scale) = if ms >= STROBE_IN_MS {
        (0.75, 1.0)
    } else {
        let p = (ms / STROBE_IN_MS).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - p).powi(3);
        let alpha = if p < 0.22 {
            (p / 0.22) * 0.92
        } else {
            let k = (p - 0.22) / 0.78;
            0.92 + (0.75 - 0.92) * k
        };
        let scale = 1.035 + (1.0 - 1.035) * ease;
        (alpha, scale)
    };

    // Concert white strobe flash burst (simulates brightness(2.8) contrast(1.4) cut on GPU)
    let flash_alpha = if ms >= 260.0 {
        0.0
    } else if ms < 48.0 {
        (ms / 48.0) * 0.26
    } else {
        let decay = (ms - 48.0) / 212.0;
        0.26 * (1.0 - decay).powi(2)
    };

    (in_alpha, in_scale, out_alpha, flash_alpha)
}

pub fn render_photo_backdrop(state: &PhotoTransitionState) -> impl IntoElement {
    let elapsed_ms = state
        .transition_started_at
        .map(|t| t.elapsed().as_secs_f32() * 1000.0);
    let (in_alpha, in_scale, out_alpha, flash_alpha) = evaluate_strobe_envelope(elapsed_ms);

    div()
        .absolute()
        .inset_0()
        // Outgoing photo layer during Stage Strobe Cut
        .when_some(
            state.outgoing.as_ref().filter(|_| out_alpha > 0.005),
            |root, img| {
                let img = Arc::clone(img);
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(out_alpha)
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    paint_stage_photo(window, bounds, Arc::clone(&img), 1.0);
                                },
                            )
                            .size_full(),
                        ),
                )
            },
        )
        // Incoming / active photo layer
        .when_some(
            state.displayed.as_ref().filter(|_| in_alpha > 0.005),
            |root, img| {
                let img = Arc::clone(img);
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(in_alpha)
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    paint_stage_photo(window, bounds, Arc::clone(&img), in_scale);
                                },
                            )
                            .size_full(),
                        ),
                )
            },
        )
        // Stage Strobe Cut bright flash burst
        .when(flash_alpha > 0.004, |root| {
            root.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(hsla(0.0, 0.0, 1.0, flash_alpha)),
            )
        })
}

fn paint_stage_photo(
    window: &mut Window,
    viewport: Bounds<Pixels>,
    photo: Arc<RenderImage>,
    strobe_scale: f32,
) {
    let img_size = photo.size(0);
    let iw = (img_size.width.0 as f32).max(1.0);
    let ih = (img_size.height.0 as f32).max(1.0);
    let vw = f32::from(viewport.size.width).max(1.0);
    let vh = f32::from(viewport.size.height).max(1.0);
    let vx = f32::from(viewport.origin.x);
    let vy = f32::from(viewport.origin.y);

    // Right-anchored full-height portrait/stage photo + soft 70%->99% left alpha fade into #09090b
    let base_h = vh * strobe_scale;
    let base_w = iw * (base_h / ih);
    let draw_x = vx + vw - base_w;
    let draw_y = vy + (vh - base_h) * 0.5;
    let image_bounds = Bounds {
        origin: Point::new(px(draw_x), px(draw_y)),
        size: Size::new(px(base_w), px(base_h)),
    };
    let clip_bounds = viewport.intersect(&image_bounds);
    let _ = window.paint_image(
        clip_bounds,
        image_bounds,
        Corners::default(),
        0.0,
        photo,
        0,
        false,
    );

    // Soft left-edge fade mask over the leftmost 30% of the photo into stage #09090b (#09090b -> transparent)
    let fade_w = (base_w * 0.30).max(24.0);
    let mid_w = fade_w * 0.52;
    let stage_dark_solid = hsla(240.0 / 360.0, 0.10, 0.039, 1.0); // #09090b
    let stage_dark_mid = hsla(240.0 / 360.0, 0.10, 0.039, 0.45);
    let stage_dark_clear = hsla(240.0 / 360.0, 0.10, 0.039, 0.0);

    let left_half = Bounds {
        origin: Point::new(px(draw_x), px(vy)),
        size: Size::new(px(mid_w), px(vh)),
    }
    .intersect(&viewport);
    if left_half.size.width > Pixels::ZERO {
        window.paint_quad(
            PaintQuad::new(left_half).background(linear_gradient(
                90.0,
                linear_color_stop(stage_dark_solid, 0.0),
                linear_color_stop(stage_dark_mid, 1.0),
            )),
        );
    }

    let right_half = Bounds {
        origin: Point::new(px(draw_x + mid_w), px(vy)),
        size: Size::new(px(fade_w - mid_w), px(vh)),
    }
    .intersect(&viewport);
    if right_half.size.width > Pixels::ZERO {
        window.paint_quad(
            PaintQuad::new(right_half).background(linear_gradient(
                90.0,
                linear_color_stop(stage_dark_mid, 0.0),
                linear_color_stop(stage_dark_clear, 1.0),
            )),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strobe_envelope_peaks_and_settles_to_steady_state() {
        let (in_a0, in_s0, out_a0, flash0) = evaluate_strobe_envelope(Some(30.0));
        assert!(in_a0 > 0.1 && in_s0 > 1.02);
        assert!(out_a0 > 0.75);
        assert!(flash0 > 0.1);

        let (in_done, scale_done, out_done, flash_done) = evaluate_strobe_envelope(Some(700.0));
        assert!((in_done - 0.75).abs() < 1e-4);
        assert!((scale_done - 1.0).abs() < 1e-4);
        assert_eq!(out_done, 0.0);
        assert_eq!(flash_done, 0.0);
    }
}
