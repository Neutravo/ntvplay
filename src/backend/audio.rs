use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use symphonia::core::audio::{SampleBuffer, SignalSpec};
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::backend::db::Database;
use crate::backend::dsp::{
    AudioDspSettings, EQ_BAND_COUNT, SpectrumAnalyzer, TenBandEqualizer, soft_limit,
};
use crate::backend::events::{BackendEvent, EventSender};
use crate::backend::lastfm;
use crate::backend::models::{PlaybackState, PlaybackStatus, Track};

/// Generation-tagged atomic stereo frame pushed through the SPSC ringbuffer.
/// Pairing `(gen, l, r)` in a single slot prevents L/R channel-swap races and
/// prevents stale buffer flushes from wiping newly loaded opening frames.
type StereoRingFrame = (u64, f32, f32);

#[allow(dead_code)]
pub enum AudioCommand {
    PlayQueue {
        tracks: Vec<Track>,
        start_index: usize,
        start_position_secs: f64,
        auto_play: bool,
    },
    Play,
    Pause,
    TogglePause,
    Next,
    Previous,
    Seek(f64),
    SetVolume(f32),
    SetMuted(bool),
    UpdateDspSettings(AudioDspSettings),
    RefreshTrackMetadata(Box<Track>),
    RefreshTracksMetadata(Vec<Track>),
    Stop,
}

/// Shared lock-free audio energy atomics read directly at 60+ Hz by the WGSL smoke GPU thread
/// in the same process (zero IPC, zero serialization, <8ms latency!).
#[derive(Clone)]
pub struct AudioEnergyAtomics {
    pub bass_bits: Arc<AtomicU32>,
    pub treble_bits: Arc<AtomicU32>,
    pub active_playing: Arc<AtomicBool>,
}

impl AudioEnergyAtomics {
    pub fn sample(&self) -> (f32, f32, bool) {
        (
            f32::from_bits(self.bass_bits.load(Ordering::Relaxed)),
            f32::from_bits(self.treble_bits.load(Ordering::Relaxed)),
            self.active_playing.load(Ordering::Relaxed),
        )
    }
}

pub struct AudioEngine {
    cmd_tx: Sender<AudioCommand>,
    state: Arc<Mutex<Arc<PlaybackState>>>,
    dsp_settings: Arc<Mutex<AudioDspSettings>>,
    energy: AudioEnergyAtomics,
}

impl AudioEngine {
    pub fn new(
        events: EventSender,
        db: Arc<Database>,
        initial_volume: f32,
        initial_muted: bool,
        initial_dsp: AudioDspSettings,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let sanitized_dsp = initial_dsp.sanitized();
        let safe_vol = if initial_volume.is_finite() {
            initial_volume.clamp(0.0, 1.0)
        } else {
            0.8
        };
        let initial_state = Arc::new(PlaybackState {
            volume: safe_vol,
            muted: initial_muted,
            ..Default::default()
        });
        let state = Arc::new(Mutex::new(initial_state));
        let dsp_settings = Arc::new(Mutex::new(sanitized_dsp.clone()));
        let energy = AudioEnergyAtomics {
            bass_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            treble_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            active_playing: Arc::new(AtomicBool::new(false)),
        };

        let state_clone = Arc::clone(&state);
        let dsp_clone = Arc::clone(&dsp_settings);
        let energy_clone = energy.clone();

        thread::Builder::new()
            .name("audio-engine".into())
            .spawn(move || {
                run_audio_thread(
                    events,
                    db,
                    cmd_rx,
                    state_clone,
                    dsp_clone,
                    energy_clone,
                    safe_vol,
                    initial_muted,
                    sanitized_dsp,
                );
            })
            .expect("Failed to spawn audio engine thread");

        Self {
            cmd_tx,
            state,
            dsp_settings,
            energy,
        }
    }

    pub fn send(&self, cmd: AudioCommand) -> Result<(), String> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| "Audio engine thread is not running".to_string())
    }

    pub fn get_state(&self) -> PlaybackState {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .clone()
    }

    #[allow(dead_code)]
    pub fn get_dsp_settings(&self) -> AudioDspSettings {
        self.dsp_settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn energy_atomics(&self) -> AudioEnergyAtomics {
        self.energy.clone()
    }
}

struct SharedAudioControls {
    volume_bits: AtomicU32,
    muted: AtomicBool,
    paused: AtomicBool,
    /// Monotonically incremented on seek/track-load/stop so the consumer discards stale
    /// frames without wiping newly queued frames from the new generation.
    active_gen: AtomicU64,
    /// Generation most recently acknowledged by the real-time consumer callback.
    consumer_gen: AtomicU64,
    frames_played: AtomicU64,
    eq_enabled: AtomicBool,
    eq_bands_bits: [AtomicU32; EQ_BAND_COUNT],
    /// Seqlock counter: odd while writing, even when consistent.
    eq_version: AtomicU64,
}

impl SharedAudioControls {
    fn new(volume: f32, muted: bool, dsp: &AudioDspSettings) -> Self {
        let eq_bands_bits = std::array::from_fn(|i| AtomicU32::new(dsp.eq.bands[i].to_bits()));
        let safe_vol = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.8
        };
        Self {
            volume_bits: AtomicU32::new(safe_vol.to_bits()),
            muted: AtomicBool::new(muted),
            paused: AtomicBool::new(true),
            active_gen: AtomicU64::new(0),
            consumer_gen: AtomicU64::new(0),
            frames_played: AtomicU64::new(0),
            eq_enabled: AtomicBool::new(dsp.eq.enabled),
            eq_bands_bits,
            // Start at even version 2 (0 means "never synced" on consumer)
            eq_version: AtomicU64::new(2),
        }
    }

    fn apply_eq(&self, enabled: bool, bands: &[f32; EQ_BAND_COUNT]) {
        // Odd = write in progress
        self.eq_version.fetch_add(1, Ordering::Release);
        fence(Ordering::Release);
        self.eq_enabled.store(enabled, Ordering::Relaxed);
        for (i, &g) in bands.iter().enumerate() {
            self.eq_bands_bits[i].store(g.to_bits(), Ordering::Relaxed);
        }
        // Even = consistent snapshot published
        self.eq_version.fetch_add(1, Ordering::Release);
    }

    /// Lock-free seqlock read. Returns `Some((version, enabled, bands))` only if a consistent
    /// snapshot was observed with no concurrent writer; otherwise returns `None` so the
    /// real-time audio callback never spins and simply retries on the next callback.
    fn try_read_eq(&self, last_ver: u64) -> Option<(u64, bool, [f32; EQ_BAND_COUNT])> {
        let v1 = self.eq_version.load(Ordering::Acquire);
        if v1 == last_ver || !v1.is_multiple_of(2) {
            return None;
        }
        let enabled = self.eq_enabled.load(Ordering::Relaxed);
        let bands =
            std::array::from_fn(|i| f32::from_bits(self.eq_bands_bits[i].load(Ordering::Relaxed)));
        fence(Ordering::Acquire);
        let v2 = self.eq_version.load(Ordering::Acquire);
        if v1 == v2 {
            Some((v1, enabled, bands))
        } else {
            None
        }
    }
}

struct ActiveDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    src_sample_rate: u32,
    src_channels: usize,
    eof: bool,
    resample_pos: f64,
    prev_left: f32,
    prev_right: f32,
    sample_buf: Option<(u64, SignalSpec, SampleBuffer<f32>)>,
    scratch_stereo: Vec<f32>,
    pending_stereo: Vec<f32>,
    pending_offset: usize,
    decoded_out_frames: u64,
}

impl ActiveDecoder {
    fn open(path: &str, seek_secs: f64) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|e| format!("Unsupported or invalid audio file: {e}"))?;

        let mut format = probed.format;

        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| "No supported audio track found".to_string())?;

        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let src_sample_rate = codec_params.sample_rate.unwrap_or(44_100);
        if !(4_000..=768_000).contains(&src_sample_rate) {
            return Err(format!("Unsupported audio sample rate: {src_sample_rate} Hz"));
        }
        let src_channels = codec_params.channels.map(|c| c.count()).unwrap_or(2);

        let mut decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|e| format!("Unsupported audio codec: {e}"))?;

        if seek_secs > 0.1 {
            let _ = format.seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time: Time::from(seek_secs),
                    track_id: Some(track_id),
                },
            );
            decoder.reset();
        }

        Ok(Self {
            format,
            decoder,
            track_id,
            src_sample_rate,
            src_channels,
            eof: false,
            resample_pos: 0.0,
            prev_left: 0.0,
            prev_right: 0.0,
            sample_buf: None,
            scratch_stereo: Vec::new(),
            pending_stereo: Vec::new(),
            pending_offset: 0,
            decoded_out_frames: 0,
        })
    }

    fn seek(&mut self, target_secs: f64) -> Result<(), String> {
        self.format
            .seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time: Time::from(target_secs.max(0.0)),
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| format!("Seek failed: {e}"))?;
        self.decoder.reset();
        self.eof = false;
        self.resample_pos = 0.0;
        self.pending_stereo.clear();
        self.pending_offset = 0;
        self.decoded_out_frames = 0;
        Ok(())
    }

    fn next_stereo_frame(&mut self, out_rate: u32) -> Option<(f32, f32)> {
        while self.pending_offset + 1 >= self.pending_stereo.len() {
            if self.eof || !self.decode_next_stereo(out_rate) {
                return None;
            }
        }
        let l = self.pending_stereo[self.pending_offset];
        let r = self.pending_stereo[self.pending_offset + 1];
        self.pending_offset += 2;
        self.decoded_out_frames += 1;
        Some((l, r))
    }

    fn decode_next_stereo(&mut self, out_rate: u32) -> bool {
        self.pending_stereo.clear();
        self.pending_offset = 0;

        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof = true;
                    return false;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(_) => {
                    self.eof = true;
                    return false;
                }
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => {
                    self.eof = true;
                    return false;
                }
            };

            let spec = *decoded.spec();
            let frames = decoded.frames();
            if frames == 0 || !(4_000..=768_000).contains(&spec.rate) {
                continue;
            }

            let ch = spec.channels.count().max(1);
            self.src_channels = ch;
            self.src_sample_rate = spec.rate;

            let needed_cap = decoded.capacity() as u64;
            let reuse = self
                .sample_buf
                .as_ref()
                .is_some_and(|(cap, prev_spec, _)| *cap >= needed_cap && *prev_spec == spec);
            if !reuse {
                self.sample_buf = Some((needed_cap, spec, SampleBuffer::<f32>::new(needed_cap, spec)));
            }
            let Some((_, _, ref mut sample_buf)) = self.sample_buf else {
                continue;
            };
            sample_buf.copy_interleaved_ref(decoded);
            let samples = sample_buf.samples();

            if self.src_sample_rate == out_rate {
                self.pending_stereo.clear();
                self.pending_stereo.reserve(frames * 2);
                if ch == 1 {
                    for &s in samples {
                        self.pending_stereo.push(s);
                        self.pending_stereo.push(s);
                    }
                } else if ch == 2 {
                    self.pending_stereo.extend_from_slice(&samples[..frames * 2]);
                } else {
                    for frame in samples.chunks_exact(ch) {
                        self.pending_stereo.push(frame[0]);
                        self.pending_stereo.push(frame[1]);
                    }
                }
            } else {
                self.scratch_stereo.clear();
                self.scratch_stereo.reserve(frames * 2);
                if ch == 1 {
                    for &s in samples {
                        self.scratch_stereo.push(s);
                        self.scratch_stereo.push(s);
                    }
                } else if ch == 2 {
                    self.scratch_stereo.extend_from_slice(&samples[..frames * 2]);
                } else {
                    for frame in samples.chunks_exact(ch) {
                        self.scratch_stereo.push(frame[0]);
                        self.scratch_stereo.push(frame[1]);
                    }
                }
                self.resample_scratch_into_pending(out_rate);
            }
            return true;
        }
    }

    fn resample_scratch_into_pending(&mut self, out_rate: u32) {
        self.pending_stereo.clear();
        let in_frames = self.scratch_stereo.len() / 2;
        if in_frames == 0 {
            return;
        }
        let safe_out = out_rate.max(8_000);
        let step = self.src_sample_rate as f64 / safe_out as f64;
        if !step.is_finite() || step <= 0.0 {
            return;
        }
        // Cap per-packet resampled frames to prevent OOM on corrupt packets
        let max_out_frames = (in_frames.saturating_mul(64)).min(1_048_576);
        let est_out = (((in_frames as f64 / step).ceil() as usize).saturating_add(4)).min(max_out_frames);
        self.pending_stereo.reserve(est_out * 2);

        let mut produced = 0usize;
        while (self.resample_pos as usize) < in_frames && produced < max_out_frames {
            let idx = self.resample_pos as usize;
            let frac = (self.resample_pos - idx as f64) as f32;

            let (l0, r0) = if idx == 0 {
                (self.prev_left, self.prev_right)
            } else {
                (
                    self.scratch_stereo[(idx - 1) * 2],
                    self.scratch_stereo[(idx - 1) * 2 + 1],
                )
            };
            let l1 = self.scratch_stereo[idx * 2];
            let r1 = self.scratch_stereo[idx * 2 + 1];

            self.pending_stereo.push(l0 + (l1 - l0) * frac);
            self.pending_stereo.push(r0 + (r1 - r0) * frac);

            self.resample_pos += step;
            produced += 1;
        }

        self.resample_pos = (self.resample_pos - in_frames as f64).max(0.0);
        self.prev_left = self.scratch_stereo[(in_frames - 1) * 2];
        self.prev_right = self.scratch_stereo[(in_frames - 1) * 2 + 1];
    }
}

struct AudioOutput {
    _stream: Stream,
    sample_rate: u32,
}

fn probe_default_output_sample_rate() -> u32 {
    let host = cpal::default_host();
    host.default_output_device()
        .and_then(|d| d.default_output_config().ok())
        .map(|c| c.sample_rate().0)
        .filter(|&r| (8_000..=768_000).contains(&r))
        .unwrap_or(48_000)
}

fn setup_audio_output(
    mut consumer: ringbuf::HeapCons<StereoRingFrame>,
    mut viz_producer: ringbuf::HeapProd<f32>,
    controls: Arc<SharedAudioControls>,
) -> Result<AudioOutput, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "No default audio output device available".to_string())?;
    let default_config = device
        .default_output_config()
        .map_err(|e| format!("Failed to get default audio config: {e}"))?;

    let sample_rate = default_config.sample_rate().0;
    let channels = default_config.channels() as usize;
    if sample_rate == 0 || channels == 0 {
        return Err(format!(
            "Invalid audio output configuration: {sample_rate} Hz, {channels} channels"
        ));
    }
    let stream_config: StreamConfig = default_config.clone().into();

    let mut eq = TenBandEqualizer::new(sample_rate as f64);
    let mut last_eq_ver = 0u64;
    let mut local_gen = 0u64;
    let mut carried_frame: Option<StereoRingFrame> = None;

    let err_fn = |err| eprintln!("Audio output stream error: {err}");

    let stream = match default_config.sample_format() {
        SampleFormat::F32 => device
            .build_output_stream(
                &stream_config,
                move |data: &mut [f32], _| {
                    fill_output_buffer(
                        data,
                        channels,
                        &mut consumer,
                        &mut viz_producer,
                        &controls,
                        &mut eq,
                        &mut last_eq_ver,
                        &mut local_gen,
                        &mut carried_frame,
                        |s| s,
                    );
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Failed to build F32 stream: {e}"))?,
        SampleFormat::I16 => device
            .build_output_stream(
                &stream_config,
                move |data: &mut [i16], _| {
                    fill_output_buffer(
                        data,
                        channels,
                        &mut consumer,
                        &mut viz_producer,
                        &controls,
                        &mut eq,
                        &mut last_eq_ver,
                        &mut local_gen,
                        &mut carried_frame,
                        |s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16,
                    );
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Failed to build I16 stream: {e}"))?,
        SampleFormat::U16 => device
            .build_output_stream(
                &stream_config,
                move |data: &mut [u16], _| {
                    fill_output_buffer(
                        data,
                        channels,
                        &mut consumer,
                        &mut viz_producer,
                        &controls,
                        &mut eq,
                        &mut last_eq_ver,
                        &mut local_gen,
                        &mut carried_frame,
                        |s| ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16,
                    );
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Failed to build U16 stream: {e}"))?,
        other => return Err(format!("Unsupported output sample format: {other:?}")),
    };

    stream
        .play()
        .map_err(|e| format!("Failed to start audio stream: {e}"))?;

    Ok(AudioOutput {
        _stream: stream,
        sample_rate,
    })
}

#[allow(clippy::too_many_arguments)]
fn fill_output_buffer<T: Copy>(
    data: &mut [T],
    out_channels: usize,
    consumer: &mut ringbuf::HeapCons<StereoRingFrame>,
    viz_producer: &mut ringbuf::HeapProd<f32>,
    controls: &SharedAudioControls,
    eq: &mut TenBandEqualizer,
    last_eq_ver: &mut u64,
    local_gen: &mut u64,
    carried_frame: &mut Option<StereoRingFrame>,
    convert: impl Fn(f32) -> T,
) {
    let target_gen = controls.active_gen.load(Ordering::Acquire);
    if target_gen != *local_gen {
        eq.reset();
        controls.frames_played.store(0, Ordering::Release);
        *local_gen = target_gen;
        if carried_frame.is_some_and(|(g, _, _)| g < target_gen) {
            *carried_frame = None;
        }
        while carried_frame.is_none() {
            match consumer.try_pop() {
                Some((g, l, r)) if g >= target_gen => {
                    *carried_frame = Some((g, l, r));
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        controls.consumer_gen.store(target_gen, Ordering::Release);
    }

    if let Some((ver, enabled, bands)) = controls.try_read_eq(*last_eq_ver) {
        eq.update(enabled, &bands);
        *last_eq_ver = ver;
    }

    let zero = convert(0.0);
    if controls.paused.load(Ordering::Relaxed) {
        data.fill(zero);
        return;
    }

    let gain = if controls.muted.load(Ordering::Relaxed) {
        0.0
    } else {
        f32::from_bits(controls.volume_bits.load(Ordering::Relaxed))
    };

    let expected_gen = *local_gen;
    let mut played_now = 0u64;
    for frame in data.chunks_exact_mut(out_channels) {
        let next_stereo = loop {
            if let Some((g, l, r)) = carried_frame.take() {
                if g == expected_gen {
                    break Some((l, r));
                }
                continue;
            }
            match consumer.try_pop() {
                Some((g, l, r)) if g == expected_gen => break Some((l, r)),
                Some((g, l, r)) if g > expected_gen => {
                    *carried_frame = Some((g, l, r));
                    break None;
                }
                Some(_) => continue,
                None => break None,
            }
        };

        if let Some((raw_l, raw_r)) = next_stereo {
            let safe_l = if raw_l.is_finite() { raw_l } else { 0.0 };
            let safe_r = if raw_r.is_finite() { raw_r } else { 0.0 };
            let (eq_l, eq_r) = eq.process_frame(safe_l, safe_r);
            let l_out = soft_limit(eq_l * gain);
            let r_out = soft_limit(eq_r * gain);

            let viz_sample = if gain <= 0.0001 {
                0.0
            } else {
                soft_limit((eq_l + eq_r) * 0.5)
            };
            let _ = viz_producer.try_push(viz_sample);

            if out_channels == 1 {
                frame[0] = convert((l_out + r_out) * 0.5);
            } else {
                frame[0] = convert(l_out);
                frame[1] = convert(r_out);
                for ch in frame.iter_mut().skip(2) {
                    *ch = zero;
                }
            }
            played_now += 1;
        } else {
            frame.fill(zero);
        }
    }

    if played_now > 0 {
        controls.frames_played.fetch_add(played_now, Ordering::Relaxed);
    }
}

pub fn next_sequential_index(current: usize, queue_len: usize) -> Option<usize> {
    let next = current + 1;
    if next < queue_len { Some(next) } else { None }
}

struct PendingTransition {
    trigger_at_frame: u64,
    new_index: usize,
    initial_track_pos_secs: f64,
}

struct ScrobbleSession {
    track_id: i64,
    started_ts: i64,
    accumulated_secs: f64,
    last_tick: Instant,
    scrobbled: bool,
}

enum PersistJob {
    Session {
        volume: f32,
        muted: bool,
        track_id: Option<i64>,
        position_secs: f64,
        queue_ids: Option<Vec<i64>>,
    },
    Dsp(AudioDspSettings),
}

struct PendingSessionPersist {
    volume: f32,
    muted: bool,
    track_id: Option<i64>,
    position_secs: f64,
    queue_ids: Option<Vec<i64>>,
}

fn spawn_persist_worker(db: Arc<Database>) -> Sender<PersistJob> {
    let (tx, rx) = mpsc::channel::<PersistJob>();
    let _ = thread::Builder::new()
        .name("audio-persist".into())
        .spawn(move || {
            let mut last_saved_queue: Vec<i64> = Vec::new();
            while let Ok(first) = rx.recv() {
                let mut latest_session: Option<PendingSessionPersist> = None;
                let mut latest_dsp: Option<AudioDspSettings> = None;

                let mut ingest = |job: PersistJob| match job {
                    PersistJob::Session {
                        volume,
                        muted,
                        track_id,
                        position_secs,
                        queue_ids,
                    } => {
                        let merged_queue = queue_ids.or_else(|| {
                            latest_session.as_mut().and_then(|s| s.queue_ids.take())
                        });
                        latest_session = Some(PendingSessionPersist {
                            volume,
                            muted,
                            track_id,
                            position_secs,
                            queue_ids: merged_queue,
                        });
                    }
                    PersistJob::Dsp(dsp) => {
                        latest_dsp = Some(dsp);
                    }
                };

                ingest(first);
                // Coalesce bursts (e.g., volume/EQ drags) so SQLite writes never pile up
                while let Ok(more) = rx.try_recv() {
                    ingest(more);
                }

                if let Some(session) = latest_session {
                    if let Some(q) = session.queue_ids {
                        last_saved_queue = q;
                    }
                    let _ = db.save_playback_session(
                        session.volume,
                        session.muted,
                        session.track_id,
                        session.position_secs,
                        &last_saved_queue,
                    );
                }
                if let Some(dsp) = latest_dsp {
                    let _ = db.save_dsp_settings(&dsp);
                }
            }
        });
    tx
}

enum LastFmJob {
    NowPlaying(Track),
    Scrobble { track: Track, started_ts: i64 },
}

fn spawn_lastfm_worker(db: Arc<Database>, events: EventSender) -> SyncSender<LastFmJob> {
    let (tx, rx) = mpsc::sync_channel::<LastFmJob>(16);
    let _ = thread::Builder::new()
        .name("audio-lastfm".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                let Ok(cfg) = db.load_lastfm_config() else {
                    continue;
                };
                if cfg.session_key.trim().is_empty() {
                    continue;
                }
                match job {
                    LastFmJob::NowPlaying(track) => {
                        let _ = lastfm::update_now_playing(&cfg, &track);
                    }
                    LastFmJob::Scrobble { track, started_ts } => {
                        if lastfm::scrobble_track(&cfg, &track, started_ts).is_ok() {
                            let _ = events.try_send(BackendEvent::LastFmScrobbled(track.id));
                        }
                    }
                }
            }
        });
    tx
}

#[allow(clippy::too_many_arguments)]
fn run_audio_thread(
    events: EventSender,
    db: Arc<Database>,
    cmd_rx: Receiver<AudioCommand>,
    shared_state: Arc<Mutex<Arc<PlaybackState>>>,
    shared_dsp: Arc<Mutex<AudioDspSettings>>,
    energy: AudioEnergyAtomics,
    initial_volume: f32,
    initial_muted: bool,
    mut dsp_settings: AudioDspSettings,
) {
    let controls = Arc::new(SharedAudioControls::new(
        initial_volume,
        initial_muted,
        &dsp_settings,
    ));

    let persist_tx = spawn_persist_worker(Arc::clone(&db));
    let lastfm_tx = spawn_lastfm_worker(db, events.clone());

    let probed_rate = probe_default_output_sample_rate();
    let rb_frames = ((probed_rate as usize) * 2 / 5).max(19_200);
    let rb = HeapRb::<StereoRingFrame>::new(rb_frames);
    let (mut producer, consumer) = rb.split();

    let viz_rb = HeapRb::<f32>::new(8192);
    let (viz_producer, mut viz_consumer) = viz_rb.split();

    let output = setup_audio_output(consumer, viz_producer, Arc::clone(&controls));

    let (out_rate, _output_guard) = match output {
        Ok(o) => (o.sample_rate, Some(o)),
        Err(err) => {
            eprintln!("Audio output unavailable: {err}");
            let mut st_guard = shared_state.lock().unwrap_or_else(|e| e.into_inner());
            let mut next_st = (**st_guard).clone();
            next_st.error = Some(err);
            let next_arc = Arc::new(next_st);
            *st_guard = Arc::clone(&next_arc);
            drop(st_guard);
            let _ = events.try_send(BackendEvent::PlaybackStateChanged(next_arc));
            (44_100, None)
        }
    };

    let mut analyzer = SpectrumAnalyzer::new(out_rate);
    let mut viz_silence_emitted = true;

    let mut queue: Vec<Track> = Vec::new();
    let mut displayed_index: Option<usize> = None;
    let mut decoding_index: Option<usize> = None;

    let mut current_dec: Option<ActiveDecoder> = None;
    let mut current_dec_start_secs: f64 = 0.0;

    let mut preloaded_next: Option<(usize, ActiveDecoder)> = None;
    let mut preload_failed_for: Option<usize> = None;

    let mut pending_transitions: VecDeque<PendingTransition> = VecDeque::new();
    let mut end_of_queue_frame: Option<u64> = None;

    let mut current_gen: u64 = 0;
    let mut total_frames_pushed: u64 = 0;
    let mut track_start_frame: u64 = 0;
    let mut seek_offset_secs: f64 = 0.0;

    let mut last_emit = Instant::now();
    let mut last_viz_emit = Instant::now();
    let mut last_persist = Instant::now();
    let mut scrobble_session: Option<ScrobbleSession> = None;

    let current_hw_frames = |controls: &SharedAudioControls, cur_gen: u64| -> u64 {
        if controls.consumer_gen.load(Ordering::Acquire) == cur_gen {
            controls.frames_played.load(Ordering::Relaxed)
        } else {
            0
        }
    };

    let current_position_secs = |controls: &SharedAudioControls,
                                 cur_gen: u64,
                                 track_start_frame: u64,
                                 seek_offset_secs: f64|
     -> f64 {
        let hw_frames = current_hw_frames(controls, cur_gen);
        let delta_frames = hw_frames.saturating_sub(track_start_frame);
        seek_offset_secs + (delta_frames as f64 / out_rate as f64)
    };

    let emit_and_update = |shared: &Arc<Mutex<Arc<PlaybackState>>>,
                           events: &EventSender,
                           energy: &AudioEnergyAtomics,
                           status: PlaybackStatus,
                           queue: &[Track],
                           idx: Option<usize>,
                           pos: f64,
                           vol: f32,
                           muted: bool,
                           err: Option<String>| {
        energy
            .active_playing
            .store(status == PlaybackStatus::Playing, Ordering::Relaxed);
        let current_track = idx.and_then(|i| queue.get(i).cloned());
        let duration_secs = current_track
            .as_ref()
            .map(|t| t.duration_secs)
            .filter(|d| d.is_finite() && *d >= 0.0)
            .unwrap_or(0.0);
        let safe_pos = if pos.is_finite() { pos } else { 0.0 };
        let snapshot = Arc::new(PlaybackState {
            status,
            current_track,
            current_index: idx,
            queue_len: queue.len(),
            position_secs: if duration_secs > 0.0 {
                safe_pos.clamp(0.0, duration_secs)
            } else {
                safe_pos.max(0.0)
            },
            duration_secs,
            volume: vol,
            muted,
            error: err,
        });
        *shared.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&snapshot);
        let _ = events.try_send(BackendEvent::PlaybackStateChanged(snapshot));
    };

    let persist_session = |persist_tx: &Sender<PersistJob>,
                           vol: f32,
                           muted: bool,
                           queue: &[Track],
                           idx: Option<usize>,
                           pos: f64,
                           include_queue: bool| {
        let track_id = idx.and_then(|i| queue.get(i)).map(|t| t.id);
        let queue_ids = if include_queue {
            Some(queue.iter().map(|t| t.id).collect())
        } else {
            None
        };
        let _ = persist_tx.send(PersistJob::Session {
            volume: vol,
            muted,
            track_id,
            position_secs: if pos.is_finite() { pos.max(0.0) } else { 0.0 },
            queue_ids,
        });
    };

    let hard_load_track = |idx: usize,
                           start_pos: f64,
                           auto_play: bool,
                           include_queue: bool,
                           queue: &[Track],
                           current_dec: &mut Option<ActiveDecoder>,
                           current_dec_start_secs: &mut f64,
                           preloaded_next: &mut Option<(usize, ActiveDecoder)>,
                           preload_failed_for: &mut Option<usize>,
                           pending_transitions: &mut VecDeque<PendingTransition>,
                           end_of_queue_frame: &mut Option<u64>,
                           displayed_index: &mut Option<usize>,
                           decoding_index: &mut Option<usize>,
                           current_gen: &mut u64,
                           total_frames_pushed: &mut u64,
                           track_start_frame: &mut u64,
                           seek_offset_secs: &mut f64| {
        let next_gen = controls.active_gen.fetch_add(1, Ordering::AcqRel) + 1;
        *current_gen = next_gen;
        *total_frames_pushed = 0;
        *track_start_frame = 0;
        let safe_start = if start_pos.is_finite() {
            start_pos.max(0.0)
        } else {
            0.0
        };
        *seek_offset_secs = safe_start;
        *current_dec_start_secs = safe_start;
        *preloaded_next = None;
        *preload_failed_for = None;
        pending_transitions.clear();
        *end_of_queue_frame = None;

        if let Some(track) = queue.get(idx) {
            match ActiveDecoder::open(&track.path, safe_start) {
                Ok(dec) => {
                    *current_dec = Some(dec);
                    *displayed_index = Some(idx);
                    *decoding_index = Some(idx);
                    controls.paused.store(!auto_play, Ordering::Relaxed);
                    let status = if auto_play {
                        PlaybackStatus::Playing
                    } else {
                        PlaybackStatus::Paused
                    };
                    let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                    let muted = controls.muted.load(Ordering::Relaxed);
                    emit_and_update(
                        &shared_state,
                        &events,
                        &energy,
                        status,
                        queue,
                        *displayed_index,
                        *seek_offset_secs,
                        vol,
                        muted,
                        None,
                    );
                    persist_session(
                        &persist_tx,
                        vol,
                        muted,
                        queue,
                        *displayed_index,
                        *seek_offset_secs,
                        include_queue,
                    );
                }
                Err(e) => {
                    *current_dec = None;
                    *displayed_index = Some(idx);
                    *decoding_index = None;
                    controls.paused.store(true, Ordering::Relaxed);
                    let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                    let muted = controls.muted.load(Ordering::Relaxed);
                    emit_and_update(
                        &shared_state,
                        &events,
                        &energy,
                        PlaybackStatus::Stopped,
                        queue,
                        *displayed_index,
                        0.0,
                        vol,
                        muted,
                        Some(e),
                    );
                }
            }
        }
    };

    loop {
        loop {
            let is_active = (current_dec.is_some() || end_of_queue_frame.is_some())
                && !controls.paused.load(Ordering::Relaxed);
            let cmd = if is_active {
                match cmd_rx.try_recv() {
                    Ok(c) => c,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            } else if viz_silence_emitted {
                // Fully idle (paused/stopped and visualizer decayed): sleep with 0% CPU until next command
                match cmd_rx.recv() {
                    Ok(c) => c,
                    Err(_) => return,
                }
            } else {
                match cmd_rx.recv_timeout(Duration::from_millis(16)) {
                    Ok(c) => c,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            };

            match cmd {
                AudioCommand::PlayQueue {
                    tracks,
                    start_index,
                    start_position_secs,
                    auto_play,
                } => {
                    queue = tracks;
                    if queue.is_empty() || start_index >= queue.len() {
                        current_dec = None;
                        preloaded_next = None;
                        preload_failed_for = None;
                        pending_transitions.clear();
                        end_of_queue_frame = None;
                        displayed_index = None;
                        decoding_index = None;
                        controls.paused.store(true, Ordering::Relaxed);
                        current_gen = controls.active_gen.fetch_add(1, Ordering::AcqRel) + 1;
                        let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                        let muted = controls.muted.load(Ordering::Relaxed);
                        emit_and_update(
                            &shared_state,
                            &events,
                            &energy,
                            PlaybackStatus::Stopped,
                            &queue,
                            None,
                            0.0,
                            vol,
                            muted,
                            None,
                        );
                        persist_session(&persist_tx, vol, muted, &queue, None, 0.0, true);
                    } else {
                        hard_load_track(
                            start_index,
                            start_position_secs,
                            auto_play,
                            true,
                            &queue,
                            &mut current_dec,
                            &mut current_dec_start_secs,
                            &mut preloaded_next,
                            &mut preload_failed_for,
                            &mut pending_transitions,
                            &mut end_of_queue_frame,
                            &mut displayed_index,
                            &mut decoding_index,
                            &mut current_gen,
                            &mut total_frames_pushed,
                            &mut track_start_frame,
                            &mut seek_offset_secs,
                        );
                    }
                }
                AudioCommand::Play => {
                    if current_dec.is_some() || end_of_queue_frame.is_some() {
                        if controls.paused.load(Ordering::Relaxed) {
                            controls.paused.store(false, Ordering::Relaxed);
                            let pos = current_position_secs(
                                &controls,
                                current_gen,
                                track_start_frame,
                                seek_offset_secs,
                            );
                            let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                            let muted = controls.muted.load(Ordering::Relaxed);
                            emit_and_update(
                                &shared_state,
                                &events,
                                &energy,
                                PlaybackStatus::Playing,
                                &queue,
                                displayed_index,
                                pos,
                                vol,
                                muted,
                                None,
                            );
                            persist_session(
                                &persist_tx,
                                vol,
                                muted,
                                &queue,
                                displayed_index,
                                pos,
                                false,
                            );
                        }
                    } else if let Some(idx) = displayed_index {
                        hard_load_track(
                            idx,
                            0.0,
                            true,
                            false,
                            &queue,
                            &mut current_dec,
                            &mut current_dec_start_secs,
                            &mut preloaded_next,
                            &mut preload_failed_for,
                            &mut pending_transitions,
                            &mut end_of_queue_frame,
                            &mut displayed_index,
                            &mut decoding_index,
                            &mut current_gen,
                            &mut total_frames_pushed,
                            &mut track_start_frame,
                            &mut seek_offset_secs,
                        );
                    }
                }
                AudioCommand::Pause => {
                    if (current_dec.is_some() || end_of_queue_frame.is_some())
                        && !controls.paused.load(Ordering::Relaxed)
                    {
                        controls.paused.store(true, Ordering::Relaxed);
                        let pos = current_position_secs(
                            &controls,
                            current_gen,
                            track_start_frame,
                            seek_offset_secs,
                        );
                        let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                        let muted = controls.muted.load(Ordering::Relaxed);
                        emit_and_update(
                            &shared_state,
                            &events,
                            &energy,
                            PlaybackStatus::Paused,
                            &queue,
                            displayed_index,
                            pos,
                            vol,
                            muted,
                            None,
                        );
                        persist_session(
                            &persist_tx,
                            vol,
                            muted,
                            &queue,
                            displayed_index,
                            pos,
                            false,
                        );
                    }
                }
                AudioCommand::TogglePause => {
                    if current_dec.is_some() || end_of_queue_frame.is_some() {
                        let was_paused = controls.paused.load(Ordering::Relaxed);
                        controls.paused.store(!was_paused, Ordering::Relaxed);
                        let pos = current_position_secs(
                            &controls,
                            current_gen,
                            track_start_frame,
                            seek_offset_secs,
                        );
                        let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                        let muted = controls.muted.load(Ordering::Relaxed);
                        let status = if was_paused {
                            PlaybackStatus::Playing
                        } else {
                            PlaybackStatus::Paused
                        };
                        emit_and_update(
                            &shared_state,
                            &events,
                            &energy,
                            status,
                            &queue,
                            displayed_index,
                            pos,
                            vol,
                            muted,
                            None,
                        );
                        persist_session(
                            &persist_tx,
                            vol,
                            muted,
                            &queue,
                            displayed_index,
                            pos,
                            false,
                        );
                    } else if let Some(idx) = displayed_index {
                        hard_load_track(
                            idx,
                            0.0,
                            true,
                            false,
                            &queue,
                            &mut current_dec,
                            &mut current_dec_start_secs,
                            &mut preloaded_next,
                            &mut preload_failed_for,
                            &mut pending_transitions,
                            &mut end_of_queue_frame,
                            &mut displayed_index,
                            &mut decoding_index,
                            &mut current_gen,
                            &mut total_frames_pushed,
                            &mut track_start_frame,
                            &mut seek_offset_secs,
                        );
                    }
                }
                AudioCommand::Next => {
                    if let Some(idx) = displayed_index {
                        if let Some(next_idx) = next_sequential_index(idx, queue.len()) {
                            hard_load_track(
                                next_idx,
                                0.0,
                                true,
                                false,
                                &queue,
                                &mut current_dec,
                                &mut current_dec_start_secs,
                                &mut preloaded_next,
                                &mut preload_failed_for,
                                &mut pending_transitions,
                                &mut end_of_queue_frame,
                                &mut displayed_index,
                                &mut decoding_index,
                                &mut current_gen,
                                &mut total_frames_pushed,
                                &mut track_start_frame,
                                &mut seek_offset_secs,
                            );
                        }
                    }
                }
                AudioCommand::Previous => {
                    if let Some(idx) = displayed_index {
                        let pos = current_position_secs(
                            &controls,
                            current_gen,
                            track_start_frame,
                            seek_offset_secs,
                        );
                        let target_idx = if pos > 3.0 || idx == 0 { idx } else { idx - 1 };
                        hard_load_track(
                            target_idx,
                            0.0,
                            true,
                            false,
                            &queue,
                            &mut current_dec,
                            &mut current_dec_start_secs,
                            &mut preloaded_next,
                            &mut preload_failed_for,
                            &mut pending_transitions,
                            &mut end_of_queue_frame,
                            &mut displayed_index,
                            &mut decoding_index,
                            &mut current_gen,
                            &mut total_frames_pushed,
                            &mut track_start_frame,
                            &mut seek_offset_secs,
                        );
                    }
                }
                AudioCommand::Seek(raw_target) => {
                    let target = if raw_target.is_finite() {
                        raw_target.max(0.0)
                    } else {
                        0.0
                    };
                    if let Some(idx) = displayed_index {
                        if decoding_index != Some(idx) || current_dec.is_none() {
                            let was_playing = !controls.paused.load(Ordering::Relaxed);
                            hard_load_track(
                                idx,
                                target,
                                was_playing,
                                false,
                                &queue,
                                &mut current_dec,
                                &mut current_dec_start_secs,
                                &mut preloaded_next,
                                &mut preload_failed_for,
                                &mut pending_transitions,
                                &mut end_of_queue_frame,
                                &mut displayed_index,
                                &mut decoding_index,
                                &mut current_gen,
                                &mut total_frames_pushed,
                                &mut track_start_frame,
                                &mut seek_offset_secs,
                            );
                        } else if let Some(ref mut dec) = current_dec {
                            if dec.seek(target).is_ok() {
                                current_gen =
                                    controls.active_gen.fetch_add(1, Ordering::AcqRel) + 1;
                                total_frames_pushed = 0;
                                track_start_frame = 0;
                                seek_offset_secs = target;
                                current_dec_start_secs = seek_offset_secs;
                                pending_transitions.clear();
                                end_of_queue_frame = None;
                                let vol =
                                    f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                                let muted = controls.muted.load(Ordering::Relaxed);
                                let status = if controls.paused.load(Ordering::Relaxed) {
                                    PlaybackStatus::Paused
                                } else {
                                    PlaybackStatus::Playing
                                };
                                emit_and_update(
                                    &shared_state,
                                    &events,
                                    &energy,
                                    status,
                                    &queue,
                                    displayed_index,
                                    seek_offset_secs,
                                    vol,
                                    muted,
                                    None,
                                );
                                persist_session(
                                    &persist_tx,
                                    vol,
                                    muted,
                                    &queue,
                                    displayed_index,
                                    seek_offset_secs,
                                    false,
                                );
                            }
                        }
                    }
                }
                AudioCommand::SetVolume(v) => {
                    let clamped = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.8 };
                    controls
                        .volume_bits
                        .store(clamped.to_bits(), Ordering::Relaxed);
                    if clamped > 0.0 && controls.muted.load(Ordering::Relaxed) {
                        controls.muted.store(false, Ordering::Relaxed);
                    }
                    let pos = current_position_secs(
                        &controls,
                        current_gen,
                        track_start_frame,
                        seek_offset_secs,
                    );
                    let muted = controls.muted.load(Ordering::Relaxed);
                    let status = if current_dec.is_none() && end_of_queue_frame.is_none() {
                        PlaybackStatus::Stopped
                    } else if controls.paused.load(Ordering::Relaxed) {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    };
                    emit_and_update(
                        &shared_state,
                        &events,
                        &energy,
                        status,
                        &queue,
                        displayed_index,
                        pos,
                        clamped,
                        muted,
                        None,
                    );
                    persist_session(
                        &persist_tx,
                        clamped,
                        muted,
                        &queue,
                        displayed_index,
                        pos,
                        false,
                    );
                }
                AudioCommand::SetMuted(m) => {
                    controls.muted.store(m, Ordering::Relaxed);
                    let pos = current_position_secs(
                        &controls,
                        current_gen,
                        track_start_frame,
                        seek_offset_secs,
                    );
                    let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                    let status = if current_dec.is_none() && end_of_queue_frame.is_none() {
                        PlaybackStatus::Stopped
                    } else if controls.paused.load(Ordering::Relaxed) {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    };
                    emit_and_update(
                        &shared_state,
                        &events,
                        &energy,
                        status,
                        &queue,
                        displayed_index,
                        pos,
                        vol,
                        m,
                        None,
                    );
                    persist_session(&persist_tx, vol, m, &queue, displayed_index, pos, false);
                }
                AudioCommand::UpdateDspSettings(new_settings) => {
                    dsp_settings = new_settings.sanitized();
                    *shared_dsp.lock().unwrap_or_else(|e| e.into_inner()) = dsp_settings.clone();
                    controls.apply_eq(dsp_settings.eq.enabled, &dsp_settings.eq.bands);
                    let _ = persist_tx.send(PersistJob::Dsp(dsp_settings.clone()));
                }
                AudioCommand::RefreshTrackMetadata(updated_track) => {
                    let mut changed = false;
                    for item in &mut queue {
                        if item.id == updated_track.id {
                            item.clone_from(&updated_track);
                            changed = true;
                        }
                    }
                    if changed {
                        let pos = current_position_secs(
                            &controls,
                            current_gen,
                            track_start_frame,
                            seek_offset_secs,
                        );
                        let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                        let muted = controls.muted.load(Ordering::Relaxed);
                        let status = if current_dec.is_none() && end_of_queue_frame.is_none() {
                            PlaybackStatus::Stopped
                        } else if controls.paused.load(Ordering::Relaxed) {
                            PlaybackStatus::Paused
                        } else {
                            PlaybackStatus::Playing
                        };
                        emit_and_update(
                            &shared_state,
                            &events,
                            &energy,
                            status,
                            &queue,
                            displayed_index,
                            pos,
                            vol,
                            muted,
                            None,
                        );
                    }
                }
                AudioCommand::RefreshTracksMetadata(updated_list) => {
                    let by_id: HashMap<i64, &Track> =
                        updated_list.iter().map(|t| (t.id, t)).collect();
                    let mut changed = false;
                    for item in &mut queue {
                        if let Some(&fresh) = by_id.get(&item.id) {
                            item.clone_from(fresh);
                            changed = true;
                        }
                    }
                    if changed {
                        let pos = current_position_secs(
                            &controls,
                            current_gen,
                            track_start_frame,
                            seek_offset_secs,
                        );
                        let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                        let muted = controls.muted.load(Ordering::Relaxed);
                        let status = if current_dec.is_none() && end_of_queue_frame.is_none() {
                            PlaybackStatus::Stopped
                        } else if controls.paused.load(Ordering::Relaxed) {
                            PlaybackStatus::Paused
                        } else {
                            PlaybackStatus::Playing
                        };
                        emit_and_update(
                            &shared_state,
                            &events,
                            &energy,
                            status,
                            &queue,
                            displayed_index,
                            pos,
                            vol,
                            muted,
                            None,
                        );
                    }
                }
                AudioCommand::Stop => {
                    current_dec = None;
                    preloaded_next = None;
                    preload_failed_for = None;
                    pending_transitions.clear();
                    end_of_queue_frame = None;
                    decoding_index = None;
                    controls.paused.store(true, Ordering::Relaxed);
                    current_gen = controls.active_gen.fetch_add(1, Ordering::AcqRel) + 1;
                    total_frames_pushed = 0;
                    track_start_frame = 0;
                    seek_offset_secs = 0.0;
                    let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                    let muted = controls.muted.load(Ordering::Relaxed);
                    emit_and_update(
                        &shared_state,
                        &events,
                        &energy,
                        PlaybackStatus::Stopped,
                        &queue,
                        displayed_index,
                        0.0,
                        vol,
                        muted,
                        None,
                    );
                    persist_session(&persist_tx, vol, muted, &queue, displayed_index, 0.0, false);
                }
            }
        }

        if !controls.paused.load(Ordering::Relaxed) {
            if preloaded_next.is_none() {
                if let (Some(d_idx), Some(dec)) = (decoding_index, &current_dec) {
                    if let Some(next_idx) = next_sequential_index(d_idx, queue.len()) {
                        if preload_failed_for != Some(next_idx) {
                            let track_dur =
                                queue.get(d_idx).map(|t| t.duration_secs).unwrap_or(0.0);
                            let decoded_pos = current_dec_start_secs
                                + (dec.decoded_out_frames as f64 / out_rate as f64);
                            let should_preload =
                                track_dur <= 0.0 || (track_dur - decoded_pos) <= 6.0;

                            if should_preload {
                                if let Some(next_track) = queue.get(next_idx) {
                                    match ActiveDecoder::open(&next_track.path, 0.0) {
                                        Ok(next_dec) => {
                                            preloaded_next = Some((next_idx, next_dec));
                                        }
                                        Err(_) => {
                                            preload_failed_for = Some(next_idx);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            while producer.vacant_len() >= 128 {
                let mut pushed_any = false;

                if let Some(ref mut dec) = current_dec {
                    let mut hit_eof = false;
                    let mut frames_this_chunk = 0usize;

                    while producer.vacant_len() >= 1 && frames_this_chunk < 512 {
                        if let Some((l, r)) = dec.next_stereo_frame(out_rate) {
                            let _ = producer.try_push((current_gen, l, r));
                            total_frames_pushed += 1;
                            frames_this_chunk += 1;
                            pushed_any = true;
                        } else {
                            hit_eof = true;
                            break;
                        }
                    }

                    if hit_eof {
                        let next_ready = preloaded_next.take().or_else(|| {
                            decoding_index
                                .and_then(|d_idx| next_sequential_index(d_idx, queue.len()))
                                .and_then(|next_idx| {
                                    queue
                                        .get(next_idx)
                                        .and_then(|t| ActiveDecoder::open(&t.path, 0.0).ok())
                                        .map(|d| (next_idx, d))
                                })
                        });

                        if let Some((next_idx, next_dec)) = next_ready {
                            pending_transitions.push_back(PendingTransition {
                                trigger_at_frame: total_frames_pushed,
                                new_index: next_idx,
                                initial_track_pos_secs: 0.0,
                            });
                            current_dec = Some(next_dec);
                            current_dec_start_secs = 0.0;
                            decoding_index = Some(next_idx);
                            preload_failed_for = None;
                            pushed_any = true;
                        } else {
                            current_dec = None;
                            decoding_index = None;
                            end_of_queue_frame = Some(total_frames_pushed);
                        }
                    }
                }

                if !pushed_any {
                    break;
                }
            }

            let hw_frames = current_hw_frames(&controls, current_gen);
            let mut transitioned = false;
            while pending_transitions
                .front()
                .is_some_and(|front| hw_frames >= front.trigger_at_frame)
            {
                if let Some(tr) = pending_transitions.pop_front() {
                    displayed_index = Some(tr.new_index);
                    track_start_frame = tr.trigger_at_frame;
                    seek_offset_secs = tr.initial_track_pos_secs;
                    transitioned = true;
                }
            }

            if transitioned {
                let pos = current_position_secs(
                    &controls,
                    current_gen,
                    track_start_frame,
                    seek_offset_secs,
                );
                let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                let muted = controls.muted.load(Ordering::Relaxed);
                emit_and_update(
                    &shared_state,
                    &events,
                    &energy,
                    PlaybackStatus::Playing,
                    &queue,
                    displayed_index,
                    pos,
                    vol,
                    muted,
                    None,
                );
                persist_session(
                    &persist_tx,
                    vol,
                    muted,
                    &queue,
                    displayed_index,
                    pos,
                    false,
                );
                last_emit = Instant::now();
            }

            if let Some(end_frame) = end_of_queue_frame {
                if hw_frames >= end_frame || producer.occupied_len() < 32 {
                    end_of_queue_frame = None;
                    controls.paused.store(true, Ordering::Relaxed);
                    current_gen = controls.active_gen.fetch_add(1, Ordering::AcqRel) + 1;
                    total_frames_pushed = 0;
                    track_start_frame = 0;
                    seek_offset_secs = 0.0;
                    let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                    let muted = controls.muted.load(Ordering::Relaxed);
                    emit_and_update(
                        &shared_state,
                        &events,
                        &energy,
                        PlaybackStatus::Stopped,
                        &queue,
                        displayed_index,
                        0.0,
                        vol,
                        muted,
                        None,
                    );
                    persist_session(&persist_tx, vol, muted, &queue, displayed_index, 0.0, false);
                }
            }

            if last_emit.elapsed() >= Duration::from_millis(200)
                && !controls.paused.load(Ordering::Relaxed)
            {
                last_emit = Instant::now();
                let pos = current_position_secs(
                    &controls,
                    current_gen,
                    track_start_frame,
                    seek_offset_secs,
                );
                let vol = f32::from_bits(controls.volume_bits.load(Ordering::Relaxed));
                let muted = controls.muted.load(Ordering::Relaxed);
                emit_and_update(
                    &shared_state,
                    &events,
                    &energy,
                    PlaybackStatus::Playing,
                    &queue,
                    displayed_index,
                    pos,
                    vol,
                    muted,
                    None,
                );

                if last_persist.elapsed() >= Duration::from_secs(5) {
                    last_persist = Instant::now();
                    persist_session(
                        &persist_tx,
                        vol,
                        muted,
                        &queue,
                        displayed_index,
                        pos,
                        false,
                    );
                }

                if let Some(track) = displayed_index.and_then(|i| queue.get(i)) {
                    let now = Instant::now();
                    let need_new = scrobble_session
                        .as_ref()
                        .map(|s| s.track_id != track.id)
                        .unwrap_or(true);

                    if need_new {
                        let started_ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        scrobble_session = Some(ScrobbleSession {
                            track_id: track.id,
                            started_ts,
                            accumulated_secs: 0.0,
                            last_tick: now,
                            scrobbled: false,
                        });
                        let _ = lastfm_tx.try_send(LastFmJob::NowPlaying(track.clone()));
                    } else if let Some(ref mut sess) = scrobble_session {
                        let dt = now.duration_since(sess.last_tick).as_secs_f64().min(1.0);
                        sess.last_tick = now;
                        sess.accumulated_secs += dt;

                        if !sess.scrobbled {
                            if let Some(threshold) =
                                lastfm::scrobble_threshold_secs(track.duration_secs)
                            {
                                if sess.accumulated_secs >= threshold {
                                    sess.scrobbled = true;
                                    let _ = lastfm_tx.try_send(LastFmJob::Scrobble {
                                        track: track.clone(),
                                        started_ts: sess.started_ts,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        } else if let Some(ref mut sess) = scrobble_session {
            sess.last_tick = Instant::now();
        }

        // Ultra-low-latency (~8ms = 125 Hz) zero-allocation FFT energy update for direct GPU WGSL smoke reads
        if last_viz_emit.elapsed() >= Duration::from_millis(8) {
            last_viz_emit = Instant::now();
            let mut got_samples = false;
            while let Some(s) = viz_consumer.try_pop() {
                analyzer.push_mono(s);
                got_samples = true;
            }

            if !controls.paused.load(Ordering::Relaxed) && got_samples {
                let bands = analyzer.compute_bands();
                viz_silence_emitted = false;
                let (abs_bass, abs_treble) = compute_bass_treble_energy(bands);
                energy
                    .bass_bits
                    .store(abs_bass.to_bits(), Ordering::Relaxed);
                energy
                    .treble_bits
                    .store(abs_treble.to_bits(), Ordering::Relaxed);
            } else if !viz_silence_emitted {
                let bands = analyzer.decay_bands();
                let (abs_bass, abs_treble) = compute_bass_treble_energy(bands);
                energy
                    .bass_bits
                    .store(abs_bass.to_bits(), Ordering::Relaxed);
                energy
                    .treble_bits
                    .store(abs_treble.to_bits(), Ordering::Relaxed);
                if bands.iter().all(|&b| b <= 0.002) {
                    energy.bass_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                    energy
                        .treble_bits
                        .store(0.0f32.to_bits(), Ordering::Relaxed);
                    viz_silence_emitted = true;
                }
            }
        }

        if !controls.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(3));
        }
    }
}

fn compute_bass_treble_energy(bands: &[f32]) -> (f32, f32) {
    if bands.len() < 48 {
        return (0.0, 0.0);
    }
    let mut b_sum = 0.0f32;
    let mut b_max = 0.0f32;
    for &v in &bands[0..8] {
        b_sum += v;
        if v > b_max {
            b_max = v;
        }
    }
    let abs_bass = (b_sum / 8.0) * 0.55 + b_max * 0.45;

    let mut t_sum = 0.0f32;
    let mut t_max = 0.0f32;
    for &v in &bands[32..48] {
        t_sum += v;
        if v > t_max {
            t_max = v;
        }
    }
    let abs_treble = (t_sum / 16.0) * 0.55 + t_max * 0.45;
    (abs_bass, abs_treble)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequential_queue_advances_and_stops_at_end() {
        assert_eq!(next_sequential_index(0, 3), Some(1));
        assert_eq!(next_sequential_index(1, 3), Some(2));
        assert_eq!(next_sequential_index(2, 3), None);
        assert_eq!(next_sequential_index(0, 1), None);
    }
}
