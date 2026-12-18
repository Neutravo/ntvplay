// Powdery, gaseous, 7-octave volumetric concert smoke with 3-tap Beer-Lambert self-shadowing
// Ported faithfully from music-player's ConcertSmokeBackground.tsx GLSL shader to WGSL.

struct SmokeUniforms {
    resolution: vec2<f32>,
    time: f32,
    bass_flash: f32,
    // xyz = color A, w = treble_flash
    color_a_and_treble: vec4<f32>,
    // xyz = color B
    color_b: vec4<f32>,
    // xyz = color C
    color_c: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: SmokeUniforms;

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    // Oversized fullscreen triangle; uv.y = 0 at bottom, uv.y = 1 at top (matching WebGL orientation)
    var pos = vec2<f32>(-1.0, -1.0);
    if (idx == 1u) {
        pos = vec2<f32>(3.0, -1.0);
    } else if (idx == 2u) {
        pos = vec2<f32>(-1.0, 3.0);
    }
    var out: VertexOut;
    out.clip_pos = vec4<f32>(pos, 0.0, 1.0);
    out.uv = pos * 0.5 + vec2<f32>(0.5, 0.5);
    return out;
}

fn hash21(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);
    p3 = p3 + dot(p3, p3.yzx + vec3<f32>(33.33));
    return fract((p3.x + p3.y) * p3.z);
}

fn grad2(cell: vec2<f32>) -> vec2<f32> {
    let ic = bitcast<vec2<u32>>(vec2<i32>(cell));
    var h = ic.x * 0x27d4eb2du ^ ic.y * 0x165667b1u;
    h = (h ^ (h >> 15u)) * 0x85ebca6bu;
    h = (h ^ (h >> 13u)) * 0xc2b2ae35u;
    h = h ^ (h >> 16u);
    let angle = f32(h & 0x00ffffffu) * (6.2831853 / 16777216.0);
    return vec2<f32>(cos(angle), sin(angle));
}

// Isotropic C^2 2D Simplex Gradient Noise (eliminates square-grid value-noise creases)
fn noise(p: vec2<f32>) -> f32 {
    const K1: f32 = 0.366025404; // (sqrt(3) - 1) / 2
    const K2: f32 = 0.211324865; // (3 - sqrt(3)) / 6

    let i = floor(p + (p.x + p.y) * K1);
    let a = p - i + (i.x + i.y) * K2;
    let o = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), a.x > a.y);
    let b = a - o + vec2<f32>(K2, K2);
    let c = a - 1.0 + 2.0 * K2;

    let h = max(
        vec3<f32>(0.5) - vec3<f32>(dot(a, a), dot(b, b), dot(c, c)),
        vec3<f32>(0.0),
    );
    let h4 = h * h * h * h;
    let n = dot(
        h4,
        vec3<f32>(
            dot(a, grad2(i)),
            dot(b, grad2(i + o)),
            dot(c, grad2(i + vec2<f32>(1.0, 1.0))),
        ),
    );
    return clamp(0.5 + 0.5 * (68.0 * n), 0.0, 1.0);
}

const ROT: mat2x2<f32> = mat2x2<f32>(0.80, -0.60, 0.60, 0.80);
const SMOKE_FBM_INV_NORM: f32 = 0.9324853;
const CLOUD_BASE_INV_NORM: f32 = 0.9958928;
const LIGHT_DIR: vec2<f32> = vec2<f32>(0.06111013, 0.99813104);
const BEAM_L_DIR: vec2<f32> = vec2<f32>(0.21486284, -0.9766442);
const BEAM_C_DIR: vec2<f32> = vec2<f32>(-0.019996002, -0.9998001);
const BEAM_R_DIR: vec2<f32> = vec2<f32>(-0.23337296, -0.9723873);

// 7-octave high-detail gaseous fBm
fn smoke_fbm(p_in: vec2<f32>) -> f32 {
    var p = p_in;
    var value = 0.0;
    var amp = 0.50;
    for (var i = 0; i < 7; i = i + 1) {
        value = value + amp * noise(p);
        p = ROT * p * 2.07 + vec2<f32>(13.1, 7.7);
        amp = amp * 0.54;
    }
    return value * SMOKE_FBM_INV_NORM;
}

// Lighter 4-octave version for soft large-scale cloud envelope & shadow taps
fn cloud_base(p_in: vec2<f32>) -> f32 {
    var p = p_in;
    var value = 0.0;
    var amp = 0.52;
    for (var i = 0; i < 4; i = i + 1) {
        value = value + amp * noise(p);
        p = ROT * p * 2.02 + vec2<f32>(5.3, 11.9);
        amp = amp * 0.52;
    }
    return value * CLOUD_BASE_INV_NORM;
}

fn sample_smoke_density(p: vec2<f32>, uv: vec2<f32>, t: f32) -> f32 {
    let gentle_drift = vec2<f32>(
        cloud_base(p * 0.75 + vec2<f32>(t * 0.12, -t * 0.08)) - 0.5,
        cloud_base(p * 0.75 + vec2<f32>(-t * 0.09, -t * 0.14) + vec2<f32>(4.2, 8.1)) - 0.5,
    ) * 0.36;

    let bank_a = smoke_fbm(p * 1.45 + gentle_drift + vec2<f32>(t * 0.14, -t * 0.19));
    let bank_b = smoke_fbm(
        p * 2.25 - gentle_drift * 0.7 + vec2<f32>(-t * 0.18, -t * 0.13) + vec2<f32>(9.4, 3.1),
    );
    let wisps = smoke_fbm(p * 3.85 + vec2<f32>(t * 0.28, -t * 0.31) + vec2<f32>(2.1, 14.3));

    let mass = bank_a * 0.56 + bank_b * 0.34 + wisps * 0.22;

    // Note: in WGSL smoothstep(edge0, edge1, x) requires edge0 < edge1, so invert descending smoothstep(1.12, 0.28, uv.y) -> 1.0 - smoothstep(0.28, 1.12, uv.y)
    let vertical_envelope = (1.0 - smoothstep(0.28, 1.12, uv.y)) * 0.85 + 0.18;
    let density = smoothstep(0.36, 0.78, mass * vertical_envelope + 0.08);
    let upper_haze = smoothstep(0.46, 0.84, bank_b * 0.6 + wisps * 0.4)
        * smoothstep(0.15, 0.95, uv.y)
        * 0.36;

    return clamp(density + upper_haze, 0.0, 1.0);
}

fn sample_smoke_shadow(p: vec2<f32>, uv: vec2<f32>, t: f32) -> f32 {
    let a = cloud_base(p * 1.45 + vec2<f32>(t * 0.14, -t * 0.19));
    let b = cloud_base(p * 2.25 + vec2<f32>(-t * 0.18, -t * 0.13) + vec2<f32>(9.4, 3.1));
    let mass = a * 0.62 + b * 0.38;
    let vertical_envelope = (1.0 - smoothstep(0.28, 1.12, uv.y)) * 0.85 + 0.18;
    return smoothstep(0.34, 0.78, mass * vertical_envelope + 0.08);
}

fn stage_spotlight(uv: vec2<f32>, origin: vec2<f32>, dir: vec2<f32>, spread: f32) -> f32 {
    let rel = uv - origin;
    let along = dot(rel, dir);
    if (along <= 0.0) {
        return 0.0;
    }
    let perp = abs(rel.x * (-dir.y) + rel.y * dir.x);
    let cone_width = 0.045 + along * spread;
    let ratio = perp / cone_width;
    let radial = exp(-(ratio * ratio) * 2.4);
    let falloff = exp(-along * 1.25) * smoothstep(0.0, 0.10, along);
    return radial * falloff;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let aspect = u.resolution.x / max(1.0, u.resolution.y);
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);

    let t = u.time * 0.11;
    let color_a = u.color_a_and_treble.xyz;
    let color_b = u.color_b.xyz;
    let color_c = u.color_c.xyz;
    let treble_flash = u.color_a_and_treble.w;

    // 1. Main powdery smoke density
    let density = sample_smoke_density(p, uv, t);

    // 2. 3-tap volumetric self-shadowing toward overhead stage lights (Beer-Lambert transmittance)
    var occ = 0.0;
    occ = occ + sample_smoke_shadow(p + LIGHT_DIR * 0.06, uv + vec2<f32>(0.0, 0.06), t) * 0.45;
    occ = occ + sample_smoke_shadow(p + LIGHT_DIR * 0.14, uv + vec2<f32>(0.0, 0.14), t) * 0.35;
    occ = occ + sample_smoke_shadow(p + LIGHT_DIR * 0.25, uv + vec2<f32>(0.0, 0.25), t) * 0.20;

    let transmittance = exp(-occ * 1.65);
    let powder_scatter = 1.0 - exp(-density * 2.6);
    let lit_factor = clamp(transmittance * 0.78 + powder_scatter * 0.38, 0.0, 1.25);

    // 3. Soft chromatic stage zones driven by the 3 album colors
    let sway = sin(t * 0.45) * 0.10;
    let zone_a = 1.0 - smoothstep(0.05, 1.05, length((uv - vec2<f32>(0.22 + sway, 0.48)) * vec2<f32>(1.1, 1.3)));
    let zone_b = 1.0 - smoothstep(0.05, 1.05, length((uv - vec2<f32>(0.52 - sway * 0.5, 0.38)) * vec2<f32>(1.05, 1.25)));
    let zone_c = 1.0 - smoothstep(0.05, 1.05, length((uv - vec2<f32>(0.82 + sway * 0.4, 0.50)) * vec2<f32>(1.1, 1.3)));

    let color_noise = cloud_base(p * 1.1 + vec2<f32>(t * 0.06, -t * 0.05));
    let w_a = 0.22 + zone_a * (0.95 + 0.35 * color_noise);
    let w_b = 0.22 + zone_b * (0.95 + 0.35 * (1.0 - color_noise));
    let w_c = 0.20 + zone_c * (0.90 + 0.30 * color_noise);
    let stage_color = (color_a * w_a + color_b * w_b + color_c * w_c) / (w_a + w_b + w_c);

    let hot_core_color = mix(stage_color * 1.28, vec3<f32>(1.0, 0.98, 0.96), 0.18);

    // 4. Overhead spotlight beams
    let beam_l = stage_spotlight(uv, vec2<f32>(0.28 + sway * 0.3, 1.06), BEAM_L_DIR, 0.26);
    let beam_c = stage_spotlight(uv, vec2<f32>(0.52 - sway * 0.2, 1.08), BEAM_C_DIR, 0.30);
    let beam_r = stage_spotlight(uv, vec2<f32>(0.74 + sway * 0.25, 1.06), BEAM_R_DIR, 0.26);
    let beams = (color_a * beam_l + color_b * beam_c + color_c * beam_r) * 0.56;

    // 5. Final volumetric composite
    let shadowed_smoke = stage_color * 0.34;
    let illuminated_smoke = mix(stage_color * 0.98, hot_core_color * 1.24, smoothstep(0.32, 1.0, lit_factor));
    let smoke_col = mix(shadowed_smoke, illuminated_smoke, clamp(lit_factor, 0.0, 1.0));

    var col = smoke_col * (0.30 + density * 0.85) + beams * (0.28 + density * 1.05);

    let luma = dot(col, vec3<f32>(0.299, 0.587, 0.114));
    col = mix(vec3<f32>(luma), col, 1.24);

    let micro_grain = (hash21(in.clip_pos.xy + vec2<f32>(fract(u.time) * 100.0)) - 0.5) * 0.018;
    col = col + micro_grain * (0.25 + density * 0.75);

    col = max(col, vec3<f32>(0.0));
    col = col / (col + vec3<f32>(0.68));
    col = pow(col, vec3<f32>(0.95));

    // 6. Bass-driven full-field white concert lightning
    let bass_lit = u.bass_flash * (0.28 + density * 0.95);
    col = col + vec3<f32>(1.0, 0.99, 1.0) * bass_lit * 0.68;

    // 7. Treble-driven organic smoky edge-frame lightning (skip 11 noise octaves when quiet or in screen interior)
    let edge_dist = min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y));
    var treble_lit = 0.0;
    if (treble_flash > 0.001 && edge_dist < 0.32) {
        let organic_edge = smoke_fbm(p * 2.9 + vec2<f32>(-u.time * 0.22, u.time * 0.17));
        let edge_wisps = cloud_base(p * 5.2 + vec2<f32>(u.time * 0.35, -u.time * 0.28));
        let warped_edge = edge_dist - (organic_edge - 0.38) * 0.17 - density * 0.055;
        let frame_mask = pow(1.0 - smoothstep(-0.03, 0.15, warped_edge), 1.85);
        let rim_texture = 0.45 + 0.55 * density + 0.35 * edge_wisps;
        treble_lit = frame_mask * rim_texture * treble_flash * 0.98;
        col = col + vec3<f32>(0.97, 0.99, 1.0) * treble_lit;
    }

    col = clamp(col, vec3<f32>(0.0), vec3<f32>(1.0));

    let beam_strength = (beam_l + beam_c + beam_r) * 0.32;
    let alpha = clamp(density * 0.68 + beam_strength + bass_lit * 0.58 + treble_lit * 0.85, 0.0, 0.92);

    // Output straight-alpha BGRA (GPUI polychrome sprite shader handles premultiplication during compositing)
    return vec4<f32>(col, alpha);
}
