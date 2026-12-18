use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

pub const EQ_BAND_COUNT: usize = 10;
pub const EQ_FREQUENCIES: [f64; EQ_BAND_COUNT] = [
    32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

pub const FFT_SIZE: usize = 1024;
pub const SPECTRUM_BANDS: usize = 48;
pub const WAVEFORM_POINTS: usize = 64;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum VisualizerMode {
    #[default]
    Spectrum,
    Waveform,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EqConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub bands: [f32; EQ_BAND_COUNT],
}

fn default_true() -> bool {
    true
}

impl Default for EqConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bands: [0.0; EQ_BAND_COUNT],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDspSettings {
    #[serde(default)]
    pub eq: EqConfig,
    #[serde(default)]
    pub visualizer_mode: VisualizerMode,
}

impl Default for AudioDspSettings {
    fn default() -> Self {
        Self {
            eq: EqConfig::default(),
            visualizer_mode: VisualizerMode::Spectrum,
        }
    }
}

impl AudioDspSettings {
    pub fn sanitized(mut self) -> Self {
        self.eq.enabled = true;
        for b in &mut self.eq.bands {
            *b = if b.is_finite() {
                b.clamp(-12.0, 12.0)
            } else {
                0.0
            };
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualizerFrame {
    pub bands: Vec<f32>,
    pub waveform: Vec<f32>,
    pub peak: f32,
}

/// Transparent soft limiter: untouched below 0.92, smoothly saturates toward +-1.0 above.
#[inline]
pub fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    const THRESHOLD: f32 = 0.92;
    const HEADROOM: f32 = 1.0 - THRESHOLD;
    let abs_x = x.abs();
    if abs_x <= THRESHOLD {
        x
    } else {
        let excess = (abs_x - THRESHOLD) / HEADROOM;
        x.signum() * (THRESHOLD + HEADROOM * excess.tanh())
    }
}

#[derive(Debug, Clone, Copy)]
enum FilterKind {
    LowShelf,
    Peaking,
    HighShelf,
}

#[derive(Debug, Clone, Copy)]
struct StereoBiquad {
    bypass: bool,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1_l: f64,
    z2_l: f64,
    z1_r: f64,
    z2_r: f64,
}

impl StereoBiquad {
    fn identity() -> Self {
        Self {
            bypass: true,
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    /// Robert Bristow-Johnson Audio EQ Cookbook formulas
    fn configure(&mut self, kind: FilterKind, freq_hz: f64, gain_db: f64, q: f64, sample_rate: f64) {
        if !gain_db.is_finite()
            || !sample_rate.is_finite()
            || sample_rate <= 0.0
            || gain_db.abs() < 0.05
            || freq_hz >= sample_rate * 0.48
        {
            self.bypass = true;
            self.b0 = 1.0;
            self.b1 = 0.0;
            self.b2 = 0.0;
            self.a1 = 0.0;
            self.a2 = 0.0;
            return;
        }

        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();

        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::Peaking => {
                let alpha = sin_w0 / (2.0 * q);
                (
                    1.0 + alpha * a,
                    -2.0 * cos_w0,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos_w0,
                    1.0 - alpha / a,
                )
            }
            FilterKind::LowShelf => {
                let alpha = sin_w0 / 2.0 * ((a + 1.0 / a) * (1.0 / 0.9 - 1.0) + 2.0).sqrt();
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            FilterKind::HighShelf => {
                let alpha = sin_w0 / 2.0 * ((a + 1.0 / a) * (1.0 / 0.9 - 1.0) + 2.0).sqrt();
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
        };

        if !a0.is_finite() || a0.abs() < 1e-12 {
            self.bypass = true;
            self.b0 = 1.0;
            self.b1 = 0.0;
            self.b2 = 0.0;
            self.a1 = 0.0;
            self.a2 = 0.0;
            return;
        }
        self.bypass = false;
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }

    #[inline]
    fn process(&mut self, l: f64, r: f64) -> (f64, f64) {
        let l = if l.is_finite() { l } else { 0.0 };
        let r = if r.is_finite() { r } else { 0.0 };
        if self.bypass {
            return (l, r);
        }
        let out_l = self.b0 * l + self.z1_l;
        self.z1_l = self.b1 * l - self.a1 * out_l + self.z2_l;
        self.z2_l = self.b2 * l - self.a2 * out_l;

        let out_r = self.b0 * r + self.z1_r;
        self.z1_r = self.b1 * r - self.a1 * out_r + self.z2_r;
        self.z2_r = self.b2 * r - self.a2 * out_r;

        if !out_l.is_finite() || !out_r.is_finite() {
            self.reset();
            return (0.0, 0.0);
        }
        (out_l, out_r)
    }
}

pub struct TenBandEqualizer {
    enabled: bool,
    sample_rate: f64,
    filters: [StereoBiquad; EQ_BAND_COUNT],
}

impl TenBandEqualizer {
    pub fn new(sample_rate: f64) -> Self {
        let safe_rate = if sample_rate.is_finite() {
            sample_rate.max(8000.0)
        } else {
            44_100.0
        };
        Self {
            enabled: false,
            sample_rate: safe_rate,
            filters: [StereoBiquad::identity(); EQ_BAND_COUNT],
        }
    }

    pub fn update(&mut self, enabled: bool, bands_db: &[f32; EQ_BAND_COUNT]) {
        self.enabled = enabled;
        for i in 0..EQ_BAND_COUNT {
            let kind = match i {
                0 => FilterKind::LowShelf,
                9 => FilterKind::HighShelf,
                _ => FilterKind::Peaking,
            };
            let db = if bands_db[i].is_finite() {
                bands_db[i].clamp(-12.0, 12.0) as f64
            } else {
                0.0
            };
            self.filters[i].configure(kind, EQ_FREQUENCIES[i], db, 1.414, self.sample_rate);
        }
    }

    pub fn reset(&mut self) {
        for f in &mut self.filters {
            f.reset();
        }
    }

    #[inline]
    pub fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.enabled {
            return (l, r);
        }
        let mut fl = l as f64;
        let mut fr = r as f64;
        for f in &mut self.filters {
            (fl, fr) = f.process(fl, fr);
        }
        (fl as f32, fr as f32)
    }
}

pub struct SpectrumAnalyzer {
    ring: [f32; FFT_SIZE],
    write_pos: usize,
    hann: [f32; FFT_SIZE],
    twiddles: [(f32, f32); FFT_SIZE / 2],
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
    smoothed_bands: [f32; SPECTRUM_BANDS],
    band_ranges: [(usize, usize); SPECTRUM_BANDS],
}

impl SpectrumAnalyzer {
    pub fn new(sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8000)) as f32;
        let mut hann = [0.0f32; FFT_SIZE];
        for (i, w) in hann.iter_mut().enumerate() {
            let phase = (2.0 * std::f32::consts::PI * i as f32) / (FFT_SIZE - 1) as f32;
            *w = 0.5 * (1.0 - phase.cos());
        }

        let mut twiddles = [(1.0f32, 0.0f32); FFT_SIZE / 2];
        for (k, tw) in twiddles.iter_mut().enumerate() {
            let angle = -2.0 * std::f32::consts::PI * (k as f32) / (FFT_SIZE as f32);
            *tw = (angle.cos(), angle.sin());
        }

        let min_freq = 30.0_f32;
        let max_freq = (sr * 0.45).min(16_000.0);
        let ratio = (max_freq / min_freq).powf(1.0 / SPECTRUM_BANDS as f32);
        let max_bin = FFT_SIZE / 2 - 1;
        let mut band_ranges = [(1usize, 1usize); SPECTRUM_BANDS];

        let mut f_lo = min_freq;
        for range in &mut band_ranges {
            let f_hi = f_lo * ratio;
            let b_lo = ((f_lo * FFT_SIZE as f32) / sr).floor() as usize;
            let b_hi = ((f_hi * FFT_SIZE as f32) / sr).ceil() as usize;
            let lo = b_lo.clamp(1, max_bin);
            let hi = b_hi.clamp(lo, max_bin);
            *range = (lo, hi);
            f_lo = f_hi;
        }

        Self {
            ring: [0.0; FFT_SIZE],
            write_pos: 0,
            hann,
            twiddles,
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
            smoothed_bands: [0.0; SPECTRUM_BANDS],
            band_ranges,
        }
    }

    pub fn push_mono(&mut self, sample: f32) {
        self.ring[self.write_pos] = if sample.is_finite() { sample } else { 0.0 };
        self.write_pos = (self.write_pos + 1) % FFT_SIZE;
    }

    /// Zero-allocation silence decay used on the 125 Hz audio visualization hot path.
    pub fn decay_bands(&mut self) -> &[f32; SPECTRUM_BANDS] {
        for b in &mut self.smoothed_bands {
            *b *= 0.82;
            if *b < 0.002 || !b.is_finite() {
                *b = 0.0;
            }
        }
        &self.smoothed_bands
    }

    /// Zero-allocation spectrum computation used on the 125 Hz audio visualization hot path.
    pub fn compute_bands(&mut self) -> &[f32; SPECTRUM_BANDS] {
        for i in 0..FFT_SIZE {
            let sample = self.ring[(self.write_pos + i) % FFT_SIZE];
            self.re[i] = sample * self.hann[i];
            self.im[i] = 0.0;
        }

        fft_radix2(&mut self.re, &mut self.im, &self.twiddles);
        self.update_smoothed_bands();
        &self.smoothed_bands
    }

    #[allow(dead_code)]
    pub fn decay_silence(&mut self) -> VisualizerFrame {
        let bands = self.decay_bands().to_vec();
        VisualizerFrame {
            bands,
            waveform: vec![0.0; WAVEFORM_POINTS],
            peak: 0.0,
        }
    }

    #[allow(dead_code)]
    pub fn compute_frame(&mut self) -> VisualizerFrame {
        let mut peak = 0.0f32;
        let mut waveform = Vec::with_capacity(WAVEFORM_POINTS);
        let wf_bucket = FFT_SIZE / WAVEFORM_POINTS;
        let mut bucket_peak = 0.0f32;

        for i in 0..FFT_SIZE {
            let sample = self.ring[(self.write_pos + i) % FFT_SIZE];
            let abs_s = sample.abs();
            if abs_s > peak {
                peak = abs_s;
            }
            if abs_s >= bucket_peak.abs() {
                bucket_peak = sample;
            }
            if (i + 1) % wf_bucket == 0 && waveform.len() < WAVEFORM_POINTS {
                waveform.push(bucket_peak.clamp(-1.0, 1.0));
                bucket_peak = 0.0;
            }
            self.re[i] = sample * self.hann[i];
            self.im[i] = 0.0;
        }

        fft_radix2(&mut self.re, &mut self.im, &self.twiddles);
        self.update_smoothed_bands();

        VisualizerFrame {
            bands: self.smoothed_bands.to_vec(),
            waveform,
            peak: peak.clamp(0.0, 1.0),
        }
    }

    fn update_smoothed_bands(&mut self) {
        let norm = (FFT_SIZE as f32) * 0.25;
        for (idx, &(lo, hi)) in self.band_ranges.iter().enumerate() {
            let mut sum_mag = 0.0f32;
            let count = (hi - lo + 1) as f32;
            for bin in lo..=hi {
                let mag =
                    (self.re[bin] * self.re[bin] + self.im[bin] * self.im[bin]).sqrt() / norm;
                sum_mag += mag;
            }
            let avg_mag = (sum_mag / count).max(1e-6);
            let db = 20.0 * avg_mag.log10();
            let normalized = ((db + 62.0) / 58.0).clamp(0.0, 1.0);

            let prev = self.smoothed_bands[idx];
            self.smoothed_bands[idx] = if normalized > prev {
                prev * 0.15 + normalized * 0.85
            } else {
                prev * 0.78 + normalized * 0.22
            };
        }
    }
}

fn fft_radix2(re: &mut [f32], im: &mut [f32], twiddles: &[(f32, f32)]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n && twiddles.len() == n / 2);

    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let stride = n / len;

        let mut start = 0usize;
        while start < n {
            for k in 0..half {
                let (w_re, w_im) = twiddles[k * stride];
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let v_re = re[v_idx] * w_re - im[v_idx] * w_im;
                let v_im = re[v_idx] * w_im + im[v_idx] * w_re;

                re[v_idx] = re[u_idx] - v_re;
                im[v_idx] = im[u_idx] - v_im;
                re[u_idx] += v_re;
                im[u_idx] += v_im;
            }
            start += len;
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equalizer_boosts_target_band_and_bypasses_when_flat() {
        let sr = 48_000.0;
        let mut eq = TenBandEqualizer::new(sr);
        eq.update(true, &[0.0; EQ_BAND_COUNT]);

        let (l, r) = eq.process_frame(0.42, -0.25);
        assert!((l - 0.42).abs() < 1e-6);
        assert!((r + 0.25).abs() < 1e-6);

        let mut bands = [0.0; EQ_BAND_COUNT];
        bands[5] = 6.0;
        eq.update(true, &bands);

        let mut rms_in = 0.0f64;
        let mut rms_out = 0.0f64;
        for i in 0..4800 {
            let s = (2.0 * PI * 1000.0 * i as f64 / sr).sin() as f32 * 0.25;
            let (out_l, _) = eq.process_frame(s, s);
            if i >= 1000 {
                rms_in += (s as f64) * (s as f64);
                rms_out += (out_l as f64) * (out_l as f64);
            }
        }
        let ratio = (rms_out / rms_in).sqrt();
        assert!(ratio > 1.8 && ratio < 2.2, "Expected ~2.0x gain, got {ratio}");
    }

    #[test]
    fn fft_detects_1khz_sine_peak_in_middle_bands() {
        let sr = 48_000u32;
        let mut analyzer = SpectrumAnalyzer::new(sr);
        for i in 0..FFT_SIZE {
            let s = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr as f32).sin() * 0.8;
            analyzer.push_mono(s);
        }
        let frame = analyzer.compute_frame();
        let (peak_idx, &peak_val) = frame
            .bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap();
        assert!(peak_val > 0.5);
        assert!((20..=32).contains(&peak_idx));
    }

    #[test]
    fn soft_limiter_prevents_hard_clipping() {
        assert!((soft_limit(0.5) - 0.5).abs() < 1e-6);
        assert!(soft_limit(3.0) > 0.92 && soft_limit(3.0) <= 1.0);
        assert!(soft_limit(-3.0) < -0.92 && soft_limit(-3.0) >= -1.0);
    }

    #[test]
    fn sanitizes_nan_and_inf_without_poisoning_eq_or_limiter() {
        let mut settings = AudioDspSettings::default();
        settings.eq.bands[0] = f32::NAN;
        settings.eq.bands[1] = f32::INFINITY;
        settings.eq.bands[2] = f32::NEG_INFINITY;
        let clean = settings.sanitized();
        assert_eq!(clean.eq.bands[0], 0.0);
        assert_eq!(clean.eq.bands[1], 0.0);
        assert_eq!(clean.eq.bands[2], 0.0);

        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);

        let mut eq = TenBandEqualizer::new(48_000.0);
        let mut bands = [0.0f32; EQ_BAND_COUNT];
        bands[5] = 6.0;
        eq.update(true, &bands);

        let (nan_l, nan_r) = eq.process_frame(f32::NAN, f32::INFINITY);
        assert!(nan_l.is_finite() && nan_r.is_finite());

        // Subsequent normal audio must remain finite and non-poisoned
        let (ok_l, ok_r) = eq.process_frame(0.25, -0.25);
        assert!(ok_l.is_finite() && ok_r.is_finite());
    }
}
