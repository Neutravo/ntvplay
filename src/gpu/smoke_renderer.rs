use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use gpui::RenderImage;
use image::{Frame, ImageBuffer, Rgba};

use crate::backend::audio::AudioEnergyAtomics;

const SMOKE_SHADER_WGSL: &str = include_str!("../../shaders/concert_smoke.wgsl");

/// Resolution scale matching the original WebGL ConcertSmokeBackground (0.58x preserves soft powdery smoke at 3x lower GPU load).
const SMOKE_RENDER_SCALE: f32 = 0.58;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SmokeUniforms {
    resolution: [f32; 2],
    time: f32,
    bass_flash: f32,
    color_a_and_treble: [f32; 4],
    color_b: [f32; 4],
    color_c: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct SmokePalette {
    pub color_a: [f32; 3],
    pub color_b: [f32; 3],
    pub color_c: [f32; 3],
}

impl Default for SmokePalette {
    fn default() -> Self {
        // Default deep atmospheric stage palette (matches music-player DEFAULT_PALETTE)
        Self {
            color_a: [0.32, 0.16, 0.58],
            color_b: [0.14, 0.36, 0.62],
            color_c: [0.58, 0.18, 0.36],
        }
    }
}

fn clamp_smoke_dimensions(logical_width: f32, logical_height: f32) -> (u32, u32) {
    // Keep aspect ratio faithful while capping offscreen size to <= 1088x640 for fast <1ms GPU atlas upload even on 4K/5K displays
    let mut w = (logical_width * SMOKE_RENDER_SCALE).round();
    let mut h = (logical_height * SMOKE_RENDER_SCALE).round();
    if w > 1088.0 {
        let scale = 1088.0 / w;
        w = 1088.0;
        h = (h * scale).round();
    }
    if h > 640.0 {
        let scale = 640.0 / h;
        h = 640.0;
        w = (w * scale).round();
    }
    let w = (w as u32).clamp(160, 1088);
    let h = (h as u32).clamp(90, 640);
    (w, h)
}

fn compute_simulated_pulse(wall_time: f32) -> (f32, f32) {
    let beat_phase = (wall_time * (122.0 / 60.0)).fract();
    let kick = if beat_phase < 0.14 {
        (1.0 - beat_phase / 0.14).powf(1.8) * 0.92
    } else {
        0.0
    };
    let hat_phase = (wall_time * (244.0 / 60.0) + 0.5).fract();
    let hat = if hat_phase < 0.11 {
        (1.0 - hat_phase / 0.11).powf(2.0) * 0.85
    } else {
        0.0
    };
    (kick, hat)
}

pub struct SmokeSharedControls {
    target_width: AtomicU32,
    target_height: AtomicU32,
    speed_bits: AtomicU32,
    flash_intensity_bits: AtomicU32,
    /// Direct lock-free shared atomics from `AudioEngine` (zero IPC, zero per-frame lock!)
    live_audio: OnceLock<AudioEnergyAtomics>,
    bass_bits: AtomicU32,
    treble_bits: AtomicU32,
    playing: AtomicBool,
    simulated_pulse: AtomicBool,
    /// Pauses GPU rendering while window is hidden in system tray.
    suspended: AtomicBool,
    palette: Mutex<SmokePalette>,
    latest_frame: Mutex<Option<Arc<RenderImage>>>,
    frames_rendered: AtomicU64,
    last_render_us: AtomicU32,
    gpu_fps_tenths: AtomicU32,
    adapter_name: Mutex<String>,
    shutdown: AtomicBool,
}

impl SmokeSharedControls {
    pub fn set_viewport_size(&self, logical_width: f32, logical_height: f32) {
        let (w, h) = clamp_smoke_dimensions(logical_width, logical_height);
        self.target_width.store(w, Ordering::Relaxed);
        self.target_height.store(h, Ordering::Relaxed);
    }

    pub fn set_suspended(&self, suspended: bool) {
        self.suspended.store(suspended, Ordering::Relaxed);
    }

    pub fn set_speed(&self, speed: f32) {
        let speed = if speed.is_finite() {
            speed.clamp(0.15, 4.5)
        } else {
            1.0
        };
        self.speed_bits.store(speed.to_bits(), Ordering::Relaxed);
    }

    pub fn speed(&self) -> f32 {
        f32::from_bits(self.speed_bits.load(Ordering::Relaxed))
    }

    #[allow(dead_code)]
    pub fn set_flash_intensity(&self, intensity: f32) {
        let intensity = if intensity.is_finite() {
            intensity.clamp(0.0, 2.6)
        } else {
            1.0
        };
        self.flash_intensity_bits
            .store(intensity.to_bits(), Ordering::Relaxed);
    }

    pub fn flash_intensity(&self) -> f32 {
        f32::from_bits(self.flash_intensity_bits.load(Ordering::Relaxed))
    }

    #[allow(dead_code)]
    pub fn set_audio_energy(&self, bass: f32, treble: f32) {
        self.bass_bits.store(bass.to_bits(), Ordering::Relaxed);
        self.treble_bits.store(treble.to_bits(), Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Relaxed);
    }

    pub fn attach_live_audio(&self, atomics: AudioEnergyAtomics) {
        let _ = self.live_audio.set(atomics);
        self.simulated_pulse.store(false, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn set_simulated_pulse(&self, enabled: bool) {
        self.simulated_pulse.store(enabled, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn simulated_pulse(&self) -> bool {
        self.simulated_pulse.load(Ordering::Relaxed)
    }

    pub fn set_palette(&self, palette: SmokePalette) {
        if let Ok(mut guard) = self.palette.lock() {
            *guard = palette;
        }
    }

    pub fn take_latest_frame(&self) -> Option<Arc<RenderImage>> {
        self.latest_frame.lock().ok().and_then(|mut g| g.take())
    }

    #[allow(dead_code)]
    pub fn frames_rendered(&self) -> u64 {
        self.frames_rendered.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn last_render_ms(&self) -> f32 {
        self.last_render_us.load(Ordering::Relaxed) as f32 / 1000.0
    }

    #[allow(dead_code)]
    pub fn gpu_fps(&self) -> f32 {
        self.gpu_fps_tenths.load(Ordering::Relaxed) as f32 / 10.0
    }

    #[allow(dead_code)]
    pub fn current_resolution(&self) -> (u32, u32) {
        (
            self.target_width.load(Ordering::Relaxed),
            self.target_height.load(Ordering::Relaxed),
        )
    }

    #[allow(dead_code)]
    pub fn adapter_name(&self) -> String {
        self.adapter_name
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "initializing...".to_string())
    }
}

pub struct SmokeRendererHandle {
    pub controls: Arc<SmokeSharedControls>,
}

impl Drop for SmokeRendererHandle {
    fn drop(&mut self) {
        self.controls.shutdown.store(true, Ordering::Relaxed);
    }
}

impl SmokeRendererHandle {
    pub fn spawn(initial_w: f32, initial_h: f32) -> Self {
        let (w, h) = clamp_smoke_dimensions(initial_w, initial_h);

        let controls = Arc::new(SmokeSharedControls {
            target_width: AtomicU32::new(w),
            target_height: AtomicU32::new(h),
            speed_bits: AtomicU32::new(1.0f32.to_bits()),
            flash_intensity_bits: AtomicU32::new(1.0f32.to_bits()),
            live_audio: OnceLock::new(),
            bass_bits: AtomicU32::new(0.0f32.to_bits()),
            treble_bits: AtomicU32::new(0.0f32.to_bits()),
            playing: AtomicBool::new(true),
            simulated_pulse: AtomicBool::new(true),
            suspended: AtomicBool::new(false),
            palette: Mutex::new(SmokePalette::default()),
            latest_frame: Mutex::new(None),
            frames_rendered: AtomicU64::new(0),
            last_render_us: AtomicU32::new(0),
            gpu_fps_tenths: AtomicU32::new(0),
            adapter_name: Mutex::new("Initializing wgpu...".to_string()),
            shutdown: AtomicBool::new(false),
        });

        let thread_controls = Arc::clone(&controls);
        thread::Builder::new()
            .name("smoke-wgpu".into())
            .spawn(move || run_smoke_gpu_thread(thread_controls))
            .expect("Failed to spawn smoke-wgpu thread");

        Self { controls }
    }
}

struct OffscreenTarget {
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback_buffer: wgpu::Buffer,
}

impl OffscreenTarget {
    fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let unpadded_bytes_per_row = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("concert_smoke_target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Bgra8Unorm directly matches gpui::RenderImage byte order with zero CPU channel swizzle
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("concert_smoke_readback"),
            size: (padded_bytes_per_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        Self {
            width,
            height,
            padded_bytes_per_row,
            texture,
            view,
            readback_buffer,
        }
    }
}

struct WgpuSmokeEngine {
    adapter_name: String,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    target: OffscreenTarget,
}

impl WgpuSmokeEngine {
    fn new(width: u32, height: u32) -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            // PRIMARY enables Vulkan (Linux/Windows), DX12 (Windows), and Metal (macOS), with GL fallback
            backends: wgpu::Backends::PRIMARY | wgpu::Backends::GL,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });

        let adapter = futures_executor::block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
            },
        ))
        .map_err(|e| format!("Failed to request wgpu adapter: {e}"))?;

        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?})", info.name, info.backend);

        let (device, queue) = futures_executor::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("concert_smoke_device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults()
                    .using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            },
        ))
        .map_err(|e| format!("Failed to request wgpu device: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("concert_smoke_wgsl"),
            source: wgpu::ShaderSource::Wgsl(SMOKE_SHADER_WGSL.into()),
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("concert_smoke_uniforms"),
            size: std::mem::size_of::<SmokeUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("concert_smoke_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("concert_smoke_bg"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("concert_smoke_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("concert_smoke_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let target = OffscreenTarget::new(&device, width, height);

        Ok(Self {
            adapter_name,
            device,
            queue,
            pipeline,
            uniform_buffer,
            bind_group,
            target,
        })
    }

    fn resize_if_needed(&mut self, width: u32, height: u32) {
        if self.target.width != width || self.target.height != height {
            self.target = OffscreenTarget::new(&self.device, width, height);
        }
    }

    fn render_frame(&mut self, uniforms: &SmokeUniforms) -> Result<Arc<RenderImage>, String> {
        self.queue
            .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(uniforms));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("concert_smoke_encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("concert_smoke_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }

        encoder.copy_texture_to_buffer(
            self.target.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.target.readback_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.target.padded_bytes_per_row),
                    rows_per_image: Some(self.target.height),
                },
            },
            wgpu::Extent3d {
                width: self.target.width,
                height: self.target.height,
                depth_or_array_layers: 1,
            },
        );

        let submission = self.queue.submit(Some(encoder.finish()));

        let slice = self.target.readback_buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });

        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|e| format!("wgpu poll failed: {e}"))?;

        rx.recv()
            .map_err(|e| format!("map_async channel closed: {e}"))?
            .map_err(|e| format!("map_async failed: {e:?}"))?;

        let width = self.target.width;
        let height = self.target.height;
        let padded = self.target.padded_bytes_per_row as usize;
        let unpadded = (width * 4) as usize;

        let total_len = unpadded * height as usize;
        let mut pixels = Vec::with_capacity(total_len);
        {
            let data = slice.get_mapped_range();
            if padded == unpadded {
                pixels.extend_from_slice(&data[..total_len]);
            } else {
                for row in 0..height as usize {
                    let src_start = row * padded;
                    pixels.extend_from_slice(&data[src_start..src_start + unpadded]);
                }
            }
        }
        self.target.readback_buffer.unmap();

        let img_buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_raw(width, height, pixels)
                .ok_or_else(|| "Failed to build BGRA ImageBuffer".to_string())?;
        Ok(Arc::new(RenderImage::new(vec![Frame::new(img_buf)])))
    }
}

fn run_smoke_gpu_thread(controls: Arc<SmokeSharedControls>) {
    let init_w = controls.target_width.load(Ordering::Relaxed);
    let init_h = controls.target_height.load(Ordering::Relaxed);

    let mut engine = match WgpuSmokeEngine::new(init_w, init_h) {
        Ok(e) => {
            if let Ok(mut name) = controls.adapter_name.lock() {
                name.clone_from(&e.adapter_name);
            }
            e
        }
        Err(err) => {
            eprintln!("ConcertSmoke wgpu disabled: {err}");
            if let Ok(mut name) = controls.adapter_name.lock() {
                *name = format!("GPU Error: {err}");
            }
            return;
        }
    };

    // Drift-free ~62.5 Hz cadence so a fresh GPU frame is always ready before every 60 Hz display VSync (minimizing audio-to-photon latency)
    let target_frame_time = Duration::from_micros(16_000);
    let mut next_deadline = Instant::now();
    let mut last_instant = Instant::now();
    let mut fps_window_start = Instant::now();
    let mut fps_counter: u32 = 0;
    let mut sim_time: f32 = 0.0;
    let mut smooth_speed: f32 = controls.speed();
    let mut wall_time: f32 = 0.0;
    let mut bass_flash: f32 = 0.0;
    let mut treble_flash: f32 = 0.0;
    let mut cur_palette = SmokePalette::default();

    while !controls.shutdown.load(Ordering::Relaxed) {
        if controls.suspended.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(120));
            last_instant = Instant::now();
            next_deadline = last_instant;
            continue;
        }

        let frame_start = Instant::now();
        let dt = frame_start
            .duration_since(last_instant)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        last_instant = frame_start;
        wall_time += dt;

        // Smooth inertial velocity easing so speed changes glide continuously without step jerks
        let target_speed = controls.speed();
        let speed_blend = 1.0 - (-dt * 7.0).exp();
        smooth_speed += (target_speed - smooth_speed) * speed_blend;
        sim_time += dt * smooth_speed;

        let (abs_bass, abs_treble) = if let Some(audio) = controls.live_audio.get() {
            let (b, t, is_playing) = audio.sample();
            if is_playing {
                (b, t)
            } else if controls.simulated_pulse.load(Ordering::Relaxed) {
                compute_simulated_pulse(wall_time)
            } else {
                (0.0, 0.0)
            }
        } else if controls.playing.load(Ordering::Relaxed) {
            if controls.simulated_pulse.load(Ordering::Relaxed) {
                compute_simulated_pulse(wall_time)
            } else {
                (
                    f32::from_bits(controls.bass_bits.load(Ordering::Relaxed)),
                    f32::from_bits(controls.treble_bits.load(Ordering::Relaxed)),
                )
            }
        } else {
            (0.0, 0.0)
        };

        // Identical non-linear response curve & attack/decay envelope as ConcertSmokeBackground.tsx
        let norm_bass = ((abs_bass - 0.34) / 0.66).clamp(0.0, 1.0);
        let norm_treble = ((abs_treble - 0.24) / 0.68).clamp(0.0, 1.0);
        let target_bass = norm_bass.powf(3.2);
        let target_treble = norm_treble.powf(3.0);

        let bass_rate = if target_bass > bass_flash { 58.0 } else { 14.0 };
        let treble_rate = if target_treble > treble_flash { 68.0 } else { 18.0 };
        bass_flash += (target_bass - bass_flash) * (1.0 - (-dt * bass_rate).exp());
        treble_flash += (target_treble - treble_flash) * (1.0 - (-dt * treble_rate).exp());
        if bass_flash < 0.001 {
            bass_flash = 0.0;
        }
        if treble_flash < 0.001 {
            treble_flash = 0.0;
        }

        if let Ok(target) = controls.palette.lock() {
            for i in 0..3 {
                cur_palette.color_a[i] += (target.color_a[i] - cur_palette.color_a[i]) * 0.03;
                cur_palette.color_b[i] += (target.color_b[i] - cur_palette.color_b[i]) * 0.03;
                cur_palette.color_c[i] += (target.color_c[i] - cur_palette.color_c[i]) * 0.03;
            }
        }

        let w = controls.target_width.load(Ordering::Relaxed);
        let h = controls.target_height.load(Ordering::Relaxed);
        engine.resize_if_needed(w, h);

        let flash_gain = controls.flash_intensity();
        let uniforms = SmokeUniforms {
            resolution: [w as f32, h as f32],
            time: sim_time,
            bass_flash: bass_flash * flash_gain,
            color_a_and_treble: [
                cur_palette.color_a[0],
                cur_palette.color_a[1],
                cur_palette.color_a[2],
                treble_flash * flash_gain,
            ],
            color_b: [
                cur_palette.color_b[0],
                cur_palette.color_b[1],
                cur_palette.color_b[2],
                0.0,
            ],
            color_c: [
                cur_palette.color_c[0],
                cur_palette.color_c[1],
                cur_palette.color_c[2],
                0.0,
            ],
        };

        if let Ok(frame) = engine.render_frame(&uniforms) {
            if let Ok(mut slot) = controls.latest_frame.lock() {
                *slot = Some(frame);
            }
            controls.frames_rendered.fetch_add(1, Ordering::Relaxed);
            let elapsed_us = frame_start.elapsed().as_micros().min(u32::MAX as u128) as u32;
            controls.last_render_us.store(elapsed_us, Ordering::Relaxed);
            fps_counter += 1;
            let fps_elapsed = fps_window_start.elapsed();
            if fps_elapsed >= Duration::from_millis(500) {
                let tenths = ((fps_counter as f32 / fps_elapsed.as_secs_f32()) * 10.0).round() as u32;
                controls.gpu_fps_tenths.store(tenths, Ordering::Relaxed);
                fps_counter = 0;
                fps_window_start = Instant::now();
            }
        }

        next_deadline += target_frame_time;
        let now = Instant::now();
        if next_deadline > now {
            thread::sleep(next_deadline - now);
        } else {
            next_deadline = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wgsl_smoke_shader_compiles_and_renders_valid_frame() {
        let mut engine = WgpuSmokeEngine::new(256, 144)
            .expect("Expected a wgpu Vulkan/GL adapter for ConcertSmoke WGSL test");
        let uniforms = SmokeUniforms {
            resolution: [256.0, 144.0],
            time: 4.2,
            bass_flash: 0.45,
            color_a_and_treble: [0.35, 0.18, 0.62, 0.35],
            color_b: [0.15, 0.40, 0.65, 0.0],
            color_c: [0.60, 0.20, 0.38, 0.0],
        };
        let frame = engine
            .render_frame(&uniforms)
            .expect("Expected WGSL smoke frame to render");
        let bytes = frame.as_bytes(0).expect("Frame 0 missing");
        assert_eq!(bytes.len(), 256 * 144 * 4);
        let non_zero_alpha = bytes.chunks_exact(4).filter(|px| px[3] > 5).count();
        assert!(
            non_zero_alpha > 1000,
            "Expected visible volumetric smoke pixels, found only {non_zero_alpha}"
        );
    }
}
