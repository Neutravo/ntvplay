use std::path::Path;

use image::imageops::FilterType;
use image::{DynamicImage, ImageReader, Limits};

use crate::gpu::smoke_renderer::SmokePalette;

const MAX_IMAGE_DIM_LIMIT: u32 = 8192;
const MAX_IMAGE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// Decodes a local image with strict dimension and memory limits to guard against
/// decompression bombs, then optionally downscales if either dimension exceeds `max_dim`.
pub fn decode_bounded_image(path: &Path, max_dim: u32) -> Option<DynamicImage> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM_LIMIT);
    limits.max_image_height = Some(MAX_IMAGE_DIM_LIMIT);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    if max_dim > 0 && (img.width() > max_dim || img.height() > max_dim) {
        Some(img.resize(max_dim, max_dim, FilterType::Triangle))
    } else {
        Some(img)
    }
}

/// Native Rust port of `src/utils/colorExtractor.ts` (12 hue buckets, diversity >= 42 deg,
/// harmonious B&W cover fallback, plus accent & glow colors for bottom strip & progress bar).
#[derive(Debug, Clone, Copy)]
pub struct DynamicPalette {
    pub bg_primary: [u8; 3],
    pub bg_secondary: [u8; 3],
    pub accent: [u8; 3],
    pub glow: [u8; 4], // RGBA (alpha ~ 0.38 * 255 = 97)
    pub smoke: SmokePalette,
}

impl Default for DynamicPalette {
    fn default() -> Self {
        Self {
            bg_primary: [18, 20, 32],
            bg_secondary: [10, 11, 16],
            accent: [148, 163, 255],
            glow: [129, 140, 248, 90],
            smoke: SmokePalette {
                color_a: [0.24, 0.56, 0.92],
                color_b: [0.64, 0.34, 0.95],
                color_c: [0.95, 0.42, 0.58],
            },
        }
    }
}

pub fn extract_palette_from_file(path: &Path) -> DynamicPalette {
    match decode_bounded_image(path, 512) {
        Some(img) => extract_palette_from_image(&img),
        None => DynamicPalette::default(),
    }
}

pub fn extract_palette_from_image(img: &DynamicImage) -> DynamicPalette {
    let thumb = img.resize_exact(64, 64, FilterType::Triangle);
    const BUCKETS: usize = 12;
    let mut bucket_weight = [0.0f64; BUCKETS];
    let mut bucket_hue_sum = [0.0f64; BUCKETS];
    let mut bucket_sat_sum = [0.0f64; BUCKETS];
    let mut bucket_lum_sum = [0.0f64; BUCKETS];

    let mut total_r = 0.0f64;
    let mut total_g = 0.0f64;
    let mut total_b = 0.0f64;
    let mut count = 0u64;

    let mut best_score = -1.0f64;
    let mut best_rgb = [148u8, 163, 255];

    let thumb_rgba = thumb.to_rgba8();
    for px in thumb_rgba.pixels() {
        let [r, g, b, a] = px.0;
        if a < 180 {
            continue;
        }
        total_r += r as f64;
        total_g += g as f64;
        total_b += b as f64;
        count += 1;

        let (h, s, l) = rgb_to_hsl(r as f64, g as f64, b as f64);
        let lum_score = (1.0 - (l - 0.5).abs() * 1.6).max(0.0);
        let score = s * 1.45 + lum_score;
        if score > best_score && l > 0.14 && l < 0.88 {
            best_score = score;
            best_rgb = [r, g, b];
        }

        if s > 0.14 && l > 0.08 && l < 0.92 {
            let idx = ((((h.rem_euclid(360.0)) / 360.0) * BUCKETS as f64).floor() as usize) % BUCKETS;
            let w = (0.35 + s * 1.8) * (0.4 + lum_score);
            bucket_weight[idx] += w;
            bucket_hue_sum[idx] += h * w;
            bucket_sat_sum[idx] += s * w;
            bucket_lum_sum[idx] += l * w;
        }
    }

    if count == 0 {
        return DynamicPalette::default();
    }

    let avg_r = total_r / count as f64;
    let avg_g = total_g / count as f64;
    let avg_b = total_b / count as f64;

    let (dom_h, dom_s, _) = rgb_to_hsl(avg_r, avg_g, avg_b);
    let (acc_h, acc_s, _) = rgb_to_hsl(best_rgb[0] as f64, best_rgb[1] as f64, best_rgb[2] as f64);

    #[derive(Clone, Copy)]
    struct HslCandidate {
        weight: f64,
        h: f64,
        s: f64,
        l: f64,
    }

    let mut ranked: Vec<HslCandidate> = (0..BUCKETS)
        .filter_map(|idx| {
            let w = bucket_weight[idx];
            if w <= 1.5 {
                return None;
            }
            Some(HslCandidate {
                weight: w,
                h: bucket_hue_sum[idx] / w,
                s: bucket_sat_sum[idx] / w,
                l: bucket_lum_sum[idx] / w,
            })
        })
        .collect();
    ranked.sort_by(|a, b| b.weight.total_cmp(&a.weight));

    let mut picked: Vec<(f64, f64, f64)> = Vec::with_capacity(3);
    for cand in ranked {
        if picked.iter().all(|&(ph, _, _)| hue_distance(ph, cand.h) >= 42.0) {
            picked.push((
                cand.h,
                (cand.s * 1.15).clamp(0.45, 0.92),
                cand.l.clamp(0.44, 0.68),
            ));
            if picked.len() == 3 {
                break;
            }
        }
    }

    if picked.is_empty() {
        if acc_s < 0.14 {
            picked.push((215.0, 0.28, 0.62));
            picked.push((35.0, 0.42, 0.56));
            picked.push((240.0, 0.22, 0.48));
        } else {
            picked.push((acc_h, acc_s.clamp(0.50, 0.88), 0.56));
        }
    }
    if picked.len() == 1 {
        let (bh, bs, _) = picked[0];
        picked.push(((bh + 46.0).rem_euclid(360.0), (bs * 0.92).max(0.45), 0.54));
    }
    if picked.len() == 2 {
        let (bh, bs, _) = picked[0];
        let (sh, _, _) = picked[1];
        let mut third_h = (bh + 150.0).rem_euclid(360.0);
        if hue_distance(third_h, sh) < 40.0 {
            third_h = (bh + 215.0).rem_euclid(360.0);
        }
        picked.push((third_h, (bs * 0.85).clamp(0.42, 0.85), 0.52));
    }

    let smoke = SmokePalette {
        color_a: hsl_to_norm_rgb(picked[0].0, picked[0].1, picked[0].2),
        color_b: hsl_to_norm_rgb(picked[1].0, picked[1].1, picked[1].2),
        color_c: hsl_to_norm_rgb(picked[2].0, picked[2].1, picked[2].2),
    };

    let bg_primary = hsl_to_rgb_u8(acc_h, (acc_s * 0.7).clamp(0.22, 0.55), 0.13);
    let bg_secondary = hsl_to_rgb_u8(dom_h, (dom_s * 0.55).clamp(0.15, 0.45), 0.05);
    let accent = hsl_to_rgb_u8(acc_h, acc_s.clamp(0.45, 0.84), 0.68);
    let glow_rgb = hsl_to_rgb_u8(acc_h, acc_s.clamp(0.45, 0.85), 0.52);

    DynamicPalette {
        bg_primary,
        bg_secondary,
        accent,
        glow: [glow_rgb[0], glow_rgb[1], glow_rgb[2], 97],
        smoke,
    }
}

fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let rn = r / 255.0;
    let gn = g / 255.0;
    let bn = b / 255.0;
    let max = rn.max(gn).max(bn);
    let min = rn.min(gn).min(bn);
    let mut h = 0.0;
    let mut s = 0.0;
    let l = (max + min) * 0.5;

    if (max - min).abs() > 1e-9 {
        let d = max - min;
        s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        if (max - rn).abs() < 1e-9 {
            h = (gn - bn) / d + if gn < bn { 6.0 } else { 0.0 };
        } else if (max - gn).abs() < 1e-9 {
            h = (bn - rn) / d + 2.0;
        } else {
            h = (rn - gn) / d + 4.0;
        }
        h /= 6.0;
    }

    (h * 360.0, s, l)
}

fn hsl_to_rgb_u8(h: f64, s: f64, l: f64) -> [u8; 3] {
    let hn = h.rem_euclid(360.0) / 360.0;
    if s <= 1e-9 {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return [v, v, v];
    }
    let hue2rgb = |p: f64, q: f64, mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    [
        (hue2rgb(p, q, hn + 1.0 / 3.0) * 255.0).round().clamp(0.0, 255.0) as u8,
        (hue2rgb(p, q, hn) * 255.0).round().clamp(0.0, 255.0) as u8,
        (hue2rgb(p, q, hn - 1.0 / 3.0) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn hsl_to_norm_rgb(h: f64, s: f64, l: f64) -> [f32; 3] {
    let [r, g, b] = hsl_to_rgb_u8(h, s, l);
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

fn hue_distance(a: f64, b: f64) -> f64 {
    let diff = (a - b).abs() % 360.0;
    if diff > 180.0 { 360.0 - diff } else { diff }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn extracts_distinct_vivid_palette_from_multicolor_cover() {
        let mut buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(32, 32);
        for (x, y, px) in buf.enumerate_pixels_mut() {
            *px = if x < 16 && y < 16 {
                Rgba([230, 40, 60, 255]) // Crimson
            } else if x >= 16 && y < 16 {
                Rgba([30, 180, 220, 255]) // Cyan
            } else {
                Rgba([240, 180, 30, 255]) // Amber
            };
        }
        let pal = extract_palette_from_image(&DynamicImage::ImageRgba8(buf));
        assert_ne!(pal.smoke.color_a, pal.smoke.color_b);
        assert_ne!(pal.smoke.color_b, pal.smoke.color_c);
    }

    #[test]
    fn monochrome_cover_produces_atmospheric_stage_colors() {
        let buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(16, 16, Rgba([120, 120, 120, 255]));
        let pal = extract_palette_from_image(&DynamicImage::ImageRgba8(buf));
        // Should fall back to moody silver/slate/amber stage hues rather than flat gray
        assert!(
            (pal.smoke.color_a[0] - pal.smoke.color_a[2]).abs() > 0.05,
            "Expected non-gray stage tint for monochrome cover"
        );
    }
}
