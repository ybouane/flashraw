//! Adapter/device management: lazy, cached, async initialisation (with a blocking
//! wrapper on native), adapter classification, pipeline cache and small helpers
//! shared by the kernels.

use crate::kernels;
use crate::oneshot;
use flashraw_core::{Error, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Coarse adapter class used by backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdapterClass {
    Discrete,
    /// Integrated / unified-memory GPU (e.g. Apple Silicon).
    Integrated,
    Virtual,
    /// Software rasteriser (llvmpipe, lavapipe, WARP, SwiftShader). Never auto-selected.
    Software,
    /// The platform does not say (common on WebGPU, where adapter info is redacted).
    Unknown,
}

impl AdapterClass {
    pub fn name(self) -> &'static str {
        match self {
            AdapterClass::Discrete => "discrete",
            AdapterClass::Integrated => "integrated",
            AdapterClass::Virtual => "virtual",
            AdapterClass::Software => "software",
            AdapterClass::Unknown => "unknown",
        }
    }
}

/// Description of the adapter in use.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuAdapterInfo {
    pub name: String,
    pub backend: String,
    pub driver: String,
    pub class: AdapterClass,
    /// GPU timestamp queries are available (kernel times are measured on the GPU).
    pub timestamps: bool,
    pub max_buffer_size: u64,
    pub max_storage_binding: u64,
}

impl std::fmt::Display for GpuAdapterInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}, {})", self.name, self.backend, self.class.name())
    }
}

/// Kernel entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kernel {
    Unpack,
    Normalize,
    Develop,
    DevelopHalf,
    /// Edge-aware demosaic passes (bind group 1, see `shaders/edge.wgsl`), in dispatch order.
    EdgeMosaic,
    EdgeG0,
    EdgeRgb,
    EdgeBayerD1,
    EdgeBayerV2,
    EdgeXtransD1,
    /// AHD demosaic passes (same bind group, after `EdgeMosaic`, before `EdgeDevelop`).
    AhdGreen,
    AhdLab,
    AhdHom,
    AhdBlend,
    EdgeDevelop,
    /// The output of the noise reduction (`shaders/denoise_encode.wgsl`, bind group 1 of planes).
    DenoiseEncode,
    /// The lens correction (`shaders/lens.wgsl`, bind group 1 of its grid and gains).
    Lens,
}

impl Kernel {
    fn is_edge(self) -> bool {
        matches!(
            self,
            Kernel::EdgeMosaic
                | Kernel::EdgeG0
                | Kernel::EdgeRgb
                | Kernel::EdgeBayerD1
                | Kernel::EdgeBayerV2
                | Kernel::EdgeXtransD1
                | Kernel::AhdGreen
                | Kernel::AhdLab
                | Kernel::AhdHom
                | Kernel::AhdBlend
                | Kernel::EdgeDevelop
        )
    }
}

/// A specialised pipeline: kernel + override constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PipelineKey {
    pub kernel: Kernel,
    pub input_mode: u32,
    pub order: u32,
    pub use_lut: bool,
    /// Develop only.
    pub layout: u32,
    pub out_mode: u32,
}

/// A device plus everything FlashRaw needs to run its kernels on it.
///
/// Create one with [`GpuContext::new`] (default adapter), or wrap an application's
/// existing device with [`GpuContext::from_device`] so that FlashRaw outputs live on
/// the same device as the rest of the app (required for zero-copy interop).
pub struct GpuContext {
    pub(crate) adapter: Option<wgpu::Adapter>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) info: GpuAdapterInfo,
    pub(crate) layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    /// Bind group 1 of the edge-aware kernels: parameters, filter tables, scratch planes.
    pub(crate) edge_layout: wgpu::BindGroupLayout,
    edge_pipeline_layout: wgpu::PipelineLayout,
    /// Filter tables of the edge-aware demosaic per CFA period (uploaded once).
    edge_tables: Mutex<HashMap<u32, Arc<wgpu::Buffer>>>,
    pub(crate) tex_layout: wgpu::BindGroupLayout,
    tex_pipeline: OnceLock<wgpu::ComputePipeline>,
    /// The noise reduction's plane kernels (`shaders/denoise.wgsl`): parameters and seven planes.
    pub(crate) dn_layout: wgpu::BindGroupLayout,
    dn_pipeline_layout: wgpu::PipelineLayout,
    dn_module: OnceLock<wgpu::ShaderModule>,
    dn_pipelines: Mutex<HashMap<&'static str, wgpu::ComputePipeline>>,
    /// Bind group 1 of the lens correction: parameters, grid, gain tables, counter.
    pub(crate) lens_layout: wgpu::BindGroupLayout,
    lens_pipeline_layout: wgpu::PipelineLayout,
    /// Bind group 1 of the noise reduction's output kernel: parameters and the three planes.
    pub(crate) enc_layout: wgpu::BindGroupLayout,
    enc_pipeline_layout: wgpu::PipelineLayout,
    modules: Mutex<HashMap<Kernel, wgpu::ShaderModule>>,
    pipelines: Mutex<HashMap<PipelineKey, wgpu::ComputePipeline>>,
    pub(crate) srgb: Vec<u32>,
    pub(crate) last_error: Arc<Mutex<Option<String>>>,
    lost: Arc<Lost>,
    stall_timeout_ms: AtomicU64,
    submission_target_ms: AtomicU64,
    /// Submissions left before an injected loss (0 = none planned).
    lose_after: AtomicU64,
    stalled: AtomicBool,
    /// Time each kernel on its own (see `set_kernel_profiling`).
    pub(crate) kernel_profiling: AtomicBool,
    /// Submissions made since the context was created.
    submissions: AtomicU64,
    /// Held around every call that makes wgpu retire finished work (submit and poll).
    /// wgpu 30 reads the fence and then looks at its queue without a lock in between: when
    /// another thread retires work there, a wait that had timed out panics ("If the queue is
    /// empty, the current submission index ... should be at least the wait submission
    /// index").
    retire: Mutex<()>,
    pub(crate) compile_ns: AtomicU64,
    pub(crate) calibration: OnceLock<crate::policy::GpuCalibration>,
    /// Measured speed per kind of kernel, work items per ms.
    pub(crate) observed: Mutex<HashMap<crate::policy::Algorithm, f64>>,
    /// Storage buffers are host-mappable (unified memory): no staging copies.
    pub(crate) uma: bool,
    /// Recycled buffers (large allocations are expensive: page mapping + zero-fill).
    pool: Mutex<Vec<wgpu::Buffer>>,
    /// Caps below the adapter limits (0 = none), see [`GpuContext::override_limits`].
    binding_cap: AtomicU64,
    buffer_cap: AtomicU64,
}

/// Upper bound of memory kept in the buffer pool.
const POOL_MAX_BYTES: u64 = 1 << 30;

impl std::fmt::Debug for GpuContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuContext").field("adapter", &self.info).finish()
    }
}

fn classify(t: wgpu::DeviceType) -> AdapterClass {
    match t {
        wgpu::DeviceType::DiscreteGpu => AdapterClass::Discrete,
        wgpu::DeviceType::IntegratedGpu => AdapterClass::Integrated,
        wgpu::DeviceType::VirtualGpu => AdapterClass::Virtual,
        wgpu::DeviceType::Cpu => AdapterClass::Software,
        wgpu::DeviceType::Other => AdapterClass::Unknown,
    }
}

/// Names of software rasterisers, for adapters whose type does not say so. WARP reports itself
/// as "Microsoft Basic Render Driver".
fn is_software_name(text: &str) -> bool {
    let n = text.to_ascii_lowercase();
    ["llvmpipe", "lavapipe", "softpipe", "swiftshader", "swrast", "basic render driver", "software rasterizer"]
        .iter()
        .any(|s| n.contains(s))
        || n.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| word == "warp")
}

/// The class of an adapter from its type and, because some platforms leave the type open, its
/// name and driver strings. A browser's `GPUAdapterInfo.isFallbackAdapter` arrives as
/// [`wgpu::DeviceType::Cpu`].
fn class_of(ai: &wgpu::AdapterInfo) -> AdapterClass {
    if [&ai.name, &ai.driver, &ai.driver_info].iter().any(|t| is_software_name(t)) {
        AdapterClass::Software
    } else {
        classify(ai.device_type)
    }
}

/// Set once a device cannot be used any more.
#[derive(Default)]
pub(crate) struct Lost {
    flag: AtomicBool,
    reason: Mutex<String>,
}

impl Lost {
    fn set(&self, reason: &str) {
        let mut r = self.reason.lock().unwrap_or_else(|e| e.into_inner());
        if !self.flag.swap(true, Ordering::AcqRel) {
            *r = reason.to_string();
        }
    }
    fn get(&self) -> Option<String> {
        self.flag.load(Ordering::Acquire).then(|| self.reason.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

/// How long the host waits for the GPU to finish one piece of work before giving the device up.
pub const DEFAULT_STALL_TIMEOUT_MS: u64 = 20_000;
/// The GPU time one submission is sized for: well under the watchdogs of the platforms (about
/// two seconds on Windows) and short enough that cancelling and the display stay responsive.
pub const DEFAULT_SUBMISSION_TARGET_MS: u64 = 150;

/// A fault to inject, for tests of the loss and timeout handling.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Destroy the device (a real loss) once this many more submissions have been made.
    LoseAfterSubmissions(u32),
    /// Behave as if submitted work never completed.
    Stall,
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

impl GpuContext {
    /// Request the default high-performance adapter and create a device.
    pub async fn new() -> Result<Self> {
        if disabled_by_env() {
            return Err(Error::GpuUnavailable("disabled by `FLASHRAW_GPU`".into()));
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| Error::GpuUnavailable(format!("no GPU adapter: {e}")))?;
        let mut features = wgpu::Features::empty();
        if adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            features |= wgpu::Features::TIMESTAMP_QUERY;
        }
        // Unified memory (Apple Silicon, most integrated GPUs): map storage buffers
        // directly instead of staging through extra copies.
        let integrated = adapter.get_info().device_type == wgpu::DeviceType::IntegratedGpu;
        if integrated && adapter.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) {
            features |= wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
        }
        // Large frames (60 MP RGBA8 is 240 MB) need more than the WebGPU default limits.
        let limits = adapter.limits();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("flashraw"),
                required_features: features,
                required_limits: limits,
                experimental_features: wgpu::ExperimentalFeatures::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(|e| Error::GpuUnavailable(format!("device request failed: {e}")))?;
        let info = adapter.get_info();
        let ctx = Self::build(Some(adapter), device, queue, &info);
        // This device is ours, so its loss callback is free to take. wgpu keeps one callback per
        // device: for an application's device it stays the application's (see `mark_lost`).
        let lost = ctx.lost.clone();
        ctx.device.set_device_lost_callback(move |reason, message| {
            lost.set(&format!("{reason:?}: {message}"));
        });
        Ok(ctx)
    }

    /// Use an application-owned device (e.g. the one a wgpu/WebGPU renderer already
    /// uses) so that GPU-resident outputs can be consumed without copies.
    /// `TIMESTAMP_QUERY` is used when the device was created with it.
    ///
    /// The device-lost callback of the device stays the application's: call
    /// [`GpuContext::mark_lost`] from it, so that FlashRaw stops using the device at once
    /// rather than after its own timeout.
    pub fn from_device(device: wgpu::Device, queue: wgpu::Queue, info: &wgpu::AdapterInfo) -> Self {
        Self::build(None, device, queue, info)
    }

    fn build(adapter: Option<wgpu::Adapter>, device: wgpu::Device, queue: wgpu::Queue, ai: &wgpu::AdapterInfo) -> Self {
        let class = class_of(ai);
        let limits = device.limits();
        let uma = device.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
        let info = GpuAdapterInfo {
            name: if ai.name.is_empty() { "WebGPU adapter".into() } else { ai.name.clone() },
            backend: format!("{:?}", ai.backend),
            driver: [ai.driver.as_str(), ai.driver_info.as_str()]
                .iter()
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" "),
            class,
            timestamps: device.features().contains(wgpu::Features::TIMESTAMP_QUERY),
            max_buffer_size: limits.max_buffer_size,
            max_storage_binding: limits.max_storage_buffer_binding_size,
        };
        let last_error: Arc<Mutex<Option<String>>> = Arc::default();
        {
            // Library code must not panic on device errors (wgpu's default handler does):
            // record them; operations check error scopes and this slot.
            let slot = last_error.clone();
            device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
                if let Ok(mut s) = slot.lock() {
                    *s = Some(e.to_string());
                }
            }));
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flashraw.kernels"),
            entries: &[
                uniform_entry(0),
                storage_entry(1, true),
                storage_entry(2, true),
                storage_entry(3, true),
                storage_entry(4, false),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flashraw.kernels"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let edge_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flashraw.edge"),
            entries: &[uniform_entry(0), storage_entry(1, true), storage_entry(2, false), storage_entry(3, true)],
        });
        let edge_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flashraw.edge"),
            bind_group_layouts: &[Some(&layout), Some(&edge_layout)],
            immediate_size: 0,
        });
        let dn_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flashraw.denoise"),
            entries: &[
                uniform_entry(0),
                storage_entry(1, true),
                storage_entry(2, true),
                storage_entry(3, true),
                storage_entry(4, true),
                storage_entry(5, true),
                storage_entry(6, false),
                storage_entry(7, false),
            ],
        });
        let dn_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flashraw.denoise"),
            bind_group_layouts: &[Some(&dn_layout)],
            immediate_size: 0,
        });
        let enc_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flashraw.denoise_encode"),
            entries: &[uniform_entry(0), storage_entry(1, true), storage_entry(2, true), storage_entry(3, true)],
        });
        let enc_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flashraw.denoise_encode"),
            bind_group_layouts: &[Some(&layout), Some(&enc_layout)],
            immediate_size: 0,
        });
        let lens_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flashraw.lens_inputs"),
            entries: &[uniform_entry(0), storage_entry(1, true), storage_entry(2, true), storage_entry(3, false)],
        });
        let lens_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flashraw.lens"),
            bind_group_layouts: &[Some(&layout), Some(&lens_layout)],
            immediate_size: 0,
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flashraw.to_texture"),
            entries: &[
                uniform_entry(0),
                storage_entry(1, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        GpuContext {
            adapter,
            device,
            queue,
            info,
            layout,
            pipeline_layout,
            edge_layout,
            edge_pipeline_layout,
            edge_tables: Mutex::default(),
            tex_layout,
            tex_pipeline: OnceLock::new(),
            dn_layout,
            dn_pipeline_layout,
            dn_module: OnceLock::new(),
            dn_pipelines: Mutex::default(),
            enc_layout,
            enc_pipeline_layout,
            lens_layout,
            lens_pipeline_layout,
            modules: Mutex::default(),
            pipelines: Mutex::default(),
            srgb: kernels::srgb_table(),
            last_error,
            lost: Arc::default(),
            stall_timeout_ms: AtomicU64::new(DEFAULT_STALL_TIMEOUT_MS),
            submission_target_ms: AtomicU64::new(DEFAULT_SUBMISSION_TARGET_MS),
            lose_after: AtomicU64::new(0),
            stalled: AtomicBool::new(false),
            kernel_profiling: AtomicBool::new(false),
            submissions: AtomicU64::new(0),
            retire: Mutex::new(()),
            compile_ns: AtomicU64::new(0),
            calibration: OnceLock::new(),
            observed: Mutex::default(),
            uma,
            pool: Mutex::default(),
            binding_cap: AtomicU64::new(0),
            buffer_cap: AtomicU64::new(0),
        }
    }

    /// A buffer of at least `size` bytes with exactly `usage`, recycled when possible.
    /// Large sizes are rounded up so that frames of similar size share buffers.
    pub(crate) fn acquire(&self, label: &str, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let size = size.max(4);
        {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            let best = pool
                .iter()
                .enumerate()
                .filter(|(_, b)| b.usage() == usage && b.size() >= size && b.size() <= size + size / 4 + (16 << 20))
                .min_by_key(|(_, b)| b.size())
                .map(|(i, _)| i);
            if let Some(i) = best {
                return pool.swap_remove(i);
            }
        }
        let granule: u64 = if size > (64 << 20) { 4 << 20 } else { 256 };
        // Never round past the adapter's buffer size limit.
        let rounded = (size.div_ceil(granule) * granule).min(self.info.max_buffer_size & !3).max(size);
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: rounded,
            usage,
            mapped_at_creation: false,
        })
    }

    /// Return a buffer to the pool (the caller guarantees no one else uses it any more).
    pub(crate) fn release(&self, b: wgpu::Buffer) {
        if b.size() < (1 << 20) {
            return; // small buffers are cheap to recreate
        }
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        pool.push(b);
        let mut total: u64 = pool.iter().map(|b| b.size()).sum();
        while total > POOL_MAX_BYTES && !pool.is_empty() {
            let old = pool.remove(0);
            total -= old.size();
            old.destroy();
        }
    }

    /// Free all pooled buffers.
    pub fn trim(&self) {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        for b in pool.drain(..) {
            b.destroy();
        }
    }

    /// True when storage buffers are mapped directly (unified memory).
    pub fn unified_memory(&self) -> bool {
        self.uma
    }

    pub fn info(&self) -> &GpuAdapterInfo {
        &self.info
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    /// The adapter, when this context created its own device.
    pub fn adapter(&self) -> Option<&wgpu::Adapter> {
        self.adapter.as_ref()
    }

    fn module(&self, k: Kernel) -> wgpu::ShaderModule {
        let mut m = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(k)
            .or_insert_with(|| {
                let (label, src) = match k {
                    Kernel::Unpack => ("flashraw.unpack", kernels::UNPACK_WGSL),
                    Kernel::Normalize => ("flashraw.normalize", kernels::NORMALIZE_WGSL),
                    Kernel::Develop | Kernel::DevelopHalf => ("flashraw.develop", kernels::DEVELOP_WGSL),
                    k if k.is_edge() => ("flashraw.edge", kernels::EDGE_WGSL),
                    Kernel::DenoiseEncode => ("flashraw.denoise_encode", kernels::DENOISE_ENCODE_WGSL),
                    Kernel::Lens => ("flashraw.lens", kernels::LENS_WGSL),
                    _ => unreachable!("every kernel has a module"),
                };
                self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(label),
                    source: wgpu::ShaderSource::Wgsl(src.into()),
                })
            })
            .clone()
    }

    /// A pipeline specialised with override constants (compiled once, cached).
    pub(crate) fn pipeline(&self, key: PipelineKey) -> wgpu::ComputePipeline {
        if let Some(p) = self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return p.clone();
        }
        // All edge-aware kernels share one module.
        let module = self.module(if key.kernel.is_edge() { Kernel::EdgeMosaic } else { key.kernel });
        let entry = match key.kernel {
            Kernel::Unpack => "unpack",
            Kernel::Normalize => "normalize",
            Kernel::Develop => "develop",
            Kernel::DevelopHalf => "develop_half",
            Kernel::EdgeMosaic => "edge_mosaic",
            Kernel::EdgeG0 => "edge_g0",
            Kernel::EdgeRgb => "edge_rgb",
            Kernel::EdgeBayerD1 => "edge_bayer_d1",
            Kernel::EdgeBayerV2 => "edge_bayer_v2",
            Kernel::EdgeXtransD1 => "edge_xtrans_d1",
            Kernel::AhdGreen => "ahd_green",
            Kernel::AhdLab => "ahd_lab",
            Kernel::AhdHom => "ahd_hom",
            Kernel::AhdBlend => "ahd_blend",
            Kernel::EdgeDevelop => "develop_edge",
            Kernel::DenoiseEncode => "denoise_encode",
            Kernel::Lens => "lens",
        };
        let mut constants: Vec<(&str, f64)> = vec![
            ("INPUT_MODE", key.input_mode as f64),
            ("ORDER", key.order as f64),
            ("USE_LUT", if key.use_lut { 1.0 } else { 0.0 }),
        ];
        if matches!(key.kernel, Kernel::Develop | Kernel::DevelopHalf | Kernel::DenoiseEncode | Kernel::Lens)
            || key.kernel.is_edge()
        {
            constants.push(("LAYOUT", key.layout as f64));
            constants.push(("OUT_MODE", key.out_mode as f64));
        }
        let t0 = flashraw_core::profile::now_ms();
        let p = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(match key.kernel {
                k if k.is_edge() => &self.edge_pipeline_layout,
                Kernel::DenoiseEncode => &self.enc_pipeline_layout,
                Kernel::Lens => &self.lens_pipeline_layout,
                _ => &self.pipeline_layout,
            }),
            module: &module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &constants,
                // Every workgroup-memory element is written before it is read.
                zero_initialize_workgroup_memory: false,
            },
            cache: None,
        });
        self.compiled_since(t0);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).insert(key, p.clone());
        p
    }

    fn compiled_since(&self, t0: f64) {
        let ns = (flashraw_core::profile::now_ms() - t0).max(0.0) * 1e6;
        self.compile_ns.fetch_add(ns as u64, Ordering::Relaxed);
    }

    /// Time spent creating pipelines so far, ms. (A driver may still defer compilation to the
    /// first dispatch; that part shows in the first run's compute time.)
    pub fn compile_ms(&self) -> f64 {
        self.compile_ns.load(Ordering::Relaxed) as f64 / 1e6
    }

    /// The lens correction kernel storing `out_mode` (see `shaders/develop.wgsl`).
    pub(crate) fn lens_pipeline(&self, out_mode: u32) -> wgpu::ComputePipeline {
        self.pipeline(PipelineKey {
            kernel: Kernel::Lens,
            input_mode: 1,
            order: 0,
            use_lut: false,
            layout: 2,
            out_mode,
        })
    }

    /// A kernel of the noise reduction's plane module (`shaders/denoise.wgsl`), compiled once.
    pub(crate) fn dn_pipeline(&self, entry: &'static str) -> wgpu::ComputePipeline {
        if let Some(p) = self.dn_pipelines.lock().unwrap_or_else(|e| e.into_inner()).get(entry) {
            return p.clone();
        }
        let module = self.dn_module.get_or_init(|| {
            self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("flashraw.denoise"),
                source: wgpu::ShaderSource::Wgsl(kernels::DENOISE_WGSL.into()),
            })
        });
        let t0 = flashraw_core::profile::now_ms();
        let p = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&self.dn_pipeline_layout),
            module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions {
                // Every workgroup-memory element is written before it is read.
                zero_initialize_workgroup_memory: false,
                ..Default::default()
            },
            cache: None,
        });
        self.compiled_since(t0);
        self.dn_pipelines.lock().unwrap_or_else(|e| e.into_inner()).insert(entry, p.clone());
        p
    }

    /// The filter tables of the edge-aware demosaic for a CFA of `period` (2 Bayer, 6 X-Trans) as
    /// `f32`: the canonical colours, then the `G0` filters, then the directional filters.
    /// Uploaded on first use and kept.
    pub(crate) fn edge_table(&self, period: u32, build: impl FnOnce() -> Vec<f32>) -> Arc<wgpu::Buffer> {
        let mut m = self.edge_tables.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(period)
            .or_insert_with(|| {
                Arc::new(crate::run::buffer_init(
                    &self.device,
                    "flashraw.edge_tables",
                    bytemuck::cast_slice(&build()),
                    wgpu::BufferUsages::STORAGE,
                ))
            })
            .clone()
    }

    pub(crate) fn tex_pipeline(&self) -> &wgpu::ComputePipeline {
        self.tex_pipeline.get_or_init(|| {
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("flashraw.to_texture"),
                source: wgpu::ShaderSource::Wgsl(kernels::TO_TEXTURE_WGSL.into()),
            });
            let layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("flashraw.to_texture"),
                bind_group_layouts: &[Some(&self.tex_layout)],
                immediate_size: 0,
            });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("to_texture"),
                layout: Some(&layout),
                module: &module,
                entry_point: Some("to_texture"),
                compilation_options: Default::default(),
                cache: None,
            })
        })
    }

    /// Why the device cannot be used any more, if it cannot.
    pub fn lost_reason(&self) -> Option<String> {
        self.lost.get()
    }

    /// Give the device up: every later and pending operation of this context fails with
    /// [`Error::GpuDeviceLost`]. For the device-lost callback of an application's device
    /// (see [`GpuContext::from_device`]).
    pub fn mark_lost(&self, reason: &str) {
        self.lost.set(reason);
    }

    /// `Err(GpuDeviceLost)` once the device is gone.
    pub(crate) fn alive(&self) -> Result<()> {
        match self.lost.get() {
            Some(r) => Err(Error::GpuDeviceLost(r)),
            None => Ok(()),
        }
    }

    /// How long to wait for submitted work before the device counts as hung
    /// (default [`DEFAULT_STALL_TIMEOUT_MS`], at least 10 ms). Native only: a browser's own
    /// watchdog reports a hung device as lost.
    pub fn set_stall_timeout_ms(&self, ms: u64) {
        self.stall_timeout_ms.store(ms.max(10), Ordering::Relaxed);
    }

    /// The GPU time one submission is sized for (default [`DEFAULT_SUBMISSION_TARGET_MS`]):
    /// frames are processed in tiles small enough for it.
    pub fn set_submission_target_ms(&self, ms: u64) {
        self.submission_target_ms.store(ms.max(1), Ordering::Relaxed);
    }

    pub fn submission_target_ms(&self) -> u64 {
        self.submission_target_ms.load(Ordering::Relaxed)
    }

    /// Number of queue submissions made through this context.
    pub fn submissions(&self) -> u64 {
        self.submissions.load(Ordering::Relaxed)
    }

    /// For profiling: put every kernel of a run in a compute pass of its own and time each with
    /// timestamp queries ([`GpuRun::kernels`](crate::GpuRun); needs `TIMESTAMP_QUERY`). Slightly
    /// slower than normal runs.
    pub fn set_kernel_profiling(&self, on: bool) {
        self.kernel_profiling.store(on, Ordering::Relaxed);
    }

    #[doc(hidden)]
    pub fn inject_fault(&self, fault: Fault) {
        match fault {
            Fault::LoseAfterSubmissions(n) => self.lose_after.store(n as u64 + 1, Ordering::Relaxed),
            Fault::Stall => self.stalled.store(true, Ordering::Relaxed),
        }
    }

    /// Submit one command buffer.
    pub(crate) fn submit(&self, commands: wgpu::CommandBuffer) -> wgpu::SubmissionIndex {
        self.submissions.fetch_add(1, Ordering::Relaxed);
        let index = {
            let _retiring = self.retire.lock().unwrap_or_else(|e| e.into_inner());
            self.queue.submit([commands])
        };
        if self.lose_after.load(Ordering::Relaxed) > 0 && self.lose_after.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.device.destroy();
            self.lost.set("destroyed (injected fault)");
        }
        index
    }

    /// Block until `ready` holds, driving the device; gives the device up when `submission`
    /// (`None`: the latest one) does not complete within the stall timeout.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drive(&self, submission: Option<&wgpu::SubmissionIndex>, ready: &dyn Fn() -> bool) -> Result<()> {
        use std::time::{Duration, Instant};
        let limit = Duration::from_millis(self.stall_timeout_ms.load(Ordering::Relaxed));
        // Short waits: other threads cannot submit while one waits.
        let slice = limit.min(Duration::from_millis(1));
        let start = Instant::now();
        loop {
            self.alive()?;
            let stalled = self.stalled.load(Ordering::Relaxed);
            let poll = {
                let _retiring = self.retire.lock().unwrap_or_else(|e| e.into_inner());
                self.device.poll(wgpu::PollType::Wait { submission_index: submission.cloned(), timeout: Some(slice) })
            };
            match poll {
                Ok(_) => {
                    if !stalled && ready() {
                        break;
                    }
                    // The work is done but the callback has not run: do not spin.
                    std::thread::sleep(Duration::from_millis(1));
                }
                // Let a waiting submitter in before the next wait.
                Err(wgpu::PollError::Timeout) => std::thread::sleep(Duration::from_micros(50)),
                Err(e) => self.lost.set(&format!("poll failed: {e}")),
            }
            if start.elapsed() >= limit {
                self.lost.set(&format!("no progress for {:.1} s", limit.as_secs_f64()));
            }
        }
        self.alive()
    }

    /// Wait until all submitted work has completed. On native this blocks in
    /// `Device::poll`; in the browser it yields to the event loop.
    pub async fn wait_idle(&self) -> Result<()> {
        self.alive()?;
        let (tx, rx) = oneshot::channel();
        self.queue.on_submitted_work_done(move || tx.send(()));
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.drive(None, &|| rx.is_ready())?;
            if rx.try_take().is_some() {
                return Ok(());
            }
        }
        let done = rx.await;
        self.alive()?;
        done.ok_or_else(|| Error::GpuDeviceLost("submitted work did not complete".into()))
    }

    /// Map `buffer[..size]` for reading and copy it out with `f`.
    pub(crate) async fn read_mapped<T>(
        &self,
        buffer: &wgpu::Buffer,
        size: u64,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Result<T> {
        self.alive()?;
        let (tx, rx) = oneshot::channel();
        buffer.map_async(wgpu::MapMode::Read, ..size, move |r| tx.send(r));
        #[cfg(not(target_arch = "wasm32"))]
        self.drive(None, &|| rx.is_ready())?;
        let r = match rx.try_take() {
            Some(r) => Some(r),
            None => rx.await,
        };
        self.mapping(r)?;
        let out = {
            let view = buffer
                .get_mapped_range(..size)
                .map_err(|e| Error::GpuUnavailable(format!("mapped range unavailable: {e}")))?;
            f(&view)
        };
        buffer.unmap();
        Ok(out)
    }

    fn mapping<E: std::fmt::Display>(&self, r: Option<std::result::Result<(), E>>) -> Result<()> {
        self.alive()?;
        match r {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(Error::GpuUnavailable(format!("buffer mapping failed: {e}"))),
            None => Err(Error::GpuUnavailable("buffer mapping was cancelled".into())),
        }
    }

    /// Map `buffer[..size]` for writing and fill it with `data` (zero-padded).
    ///
    /// `after` is the last submission that used the buffer (`None`: idle). Only that
    /// submission is waited for, so later work (e.g. the previous band's kernel) keeps
    /// running while the host fills the buffer. Returns the time spent copying (ms),
    /// excluding the wait for the buffer.
    pub(crate) async fn write_mapped(
        &self,
        buffer: &wgpu::Buffer,
        data: &[u8],
        after: Option<wgpu::SubmissionIndex>,
    ) -> Result<f64> {
        self.alive()?;
        let size = (data.len() as u64).div_ceil(4).max(1) * 4;
        let (tx, rx) = oneshot::channel();
        buffer.map_async(wgpu::MapMode::Write, ..size, move |r| tx.send(r));
        #[cfg(not(target_arch = "wasm32"))]
        {
            match &after {
                Some(i) => {
                    self.drive(Some(i), &|| true)?;
                    // The mapping callback may still be pending behind later submissions.
                    if !rx.is_ready() {
                        self.drive(None, &|| rx.is_ready())?;
                    }
                }
                None => self.drive(None, &|| rx.is_ready())?,
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = after;
        let r = match rx.try_take() {
            Some(r) => Some(r),
            None => rx.await,
        };
        self.mapping(r)?;
        let t0 = flashraw_core::profile::now_ms();
        {
            let mut view = buffer
                .get_mapped_range_mut(..size)
                .map_err(|e| Error::GpuUnavailable(format!("mapped range unavailable: {e}")))?;
            let bulk = data.len();
            view.slice(..bulk).copy_from_slice(data);
            if (bulk as u64) < size {
                view.slice(bulk..).fill(0);
            }
        }
        buffer.unmap();
        Ok(flashraw_core::profile::now_ms() - t0)
    }

    /// Take the last uncaptured device error, if any.
    pub(crate) fn take_error(&self) -> Option<String> {
        self.last_error.lock().ok()?.take()
    }

    /// Cap the storage-binding size and/or the buffer size FlashRaw plans with, below
    /// the adapter's limits (`None` restores the adapter limit). Frames are processed
    /// in bands that fit these caps, so this bounds the size of every buffer FlashRaw
    /// binds (useful to limit peak device memory, and to exercise tiling in tests).
    /// Values are rounded down to a multiple of 256 bytes, with a 4 KB minimum.
    pub fn override_limits(&self, max_binding: Option<u64>, max_buffer: Option<u64>) {
        let v = |o: Option<u64>| o.map(|b| (b & !255).max(4096)).unwrap_or(0);
        self.binding_cap.store(v(max_binding), Ordering::Relaxed);
        self.buffer_cap.store(v(max_buffer), Ordering::Relaxed);
    }

    /// Largest storage binding FlashRaw uses (adapter limit, caps, 32-bit addressing).
    pub fn max_binding_bytes(&self) -> u64 {
        let mut b = self.info.max_storage_binding.min(self.info.max_buffer_size).min(u32::MAX as u64 & !255);
        let cap = self.binding_cap.load(Ordering::Relaxed);
        if cap > 0 {
            b = b.min(cap);
        }
        b.min(self.max_buffer_bytes())
    }

    /// Largest single buffer FlashRaw allocates (adapter limit and cap).
    pub fn max_buffer_bytes(&self) -> u64 {
        let cap = self.buffer_cap.load(Ordering::Relaxed);
        if cap > 0 { self.info.max_buffer_size.min(cap) } else { self.info.max_buffer_size }
    }

    /// Number of bands a frame with `input_bytes` of upload and `output_bytes` of
    /// result needs on this device (an estimate for cost models; 1 = untiled).
    pub fn estimate_bands(&self, input_bytes: u64, output_bytes: u64) -> u32 {
        let b = self.max_binding_bytes().max(1);
        let out = if output_bytes <= b { 1 } else { output_bytes.div_ceil(b) };
        input_bytes.div_ceil(b).max(out).max(1).min(u32::MAX as u64) as u32
    }
}

/// `FLASHRAW_GPU=0|off|false|none` disables the GPU backend.
fn disabled_by_env() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        matches!(
            std::env::var("FLASHRAW_GPU").map(|v| v.to_ascii_lowercase()).as_deref(),
            Ok("0" | "off" | "false" | "none" | "cpu")
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

// ---- Global context -------------------------------------------------------------

#[derive(Default)]
struct Slot {
    ctx: Option<Arc<GpuContext>>,
    error: Option<String>,
    tried: bool,
    /// The context was installed by the application: FlashRaw does not replace it.
    external: bool,
    /// Devices created again after a loss.
    replaced: u32,
}

/// How often a lost device of FlashRaw's own is replaced before the GPU is left alone: a device
/// that keeps failing would otherwise cost every decode a timeout.
const MAX_REPLACEMENTS: u32 = 2;

impl Slot {
    /// What the slot holds, or `None` when a context should be created.
    fn current(&mut self) -> Option<Result<Arc<GpuContext>>> {
        if !self.tried {
            return None;
        }
        let Some(ctx) = &self.ctx else {
            return Some(Err(Error::GpuUnavailable(self.error.clone().unwrap_or_default())));
        };
        let Some(reason) = ctx.lost_reason() else { return Some(Ok(ctx.clone())) };
        if self.external {
            return Some(Err(Error::GpuDeviceLost(format!(
                "{reason}; install a context for a new device with `set_context`"
            ))));
        }
        if self.replaced >= MAX_REPLACEMENTS {
            return Some(Err(Error::GpuDeviceLost(format!(
                "{reason}; the GPU was lost {} times and is not tried again",
                self.replaced + 1
            ))));
        }
        self.replaced += 1;
        self.ctx = None;
        self.tried = false;
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn with_slot<T>(f: impl FnOnce(&mut Slot) -> T) -> T {
    static SLOT: OnceLock<Mutex<Slot>> = OnceLock::new();
    let mut g = SLOT.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

#[cfg(target_arch = "wasm32")]
fn with_slot<T>(f: impl FnOnce(&mut Slot) -> T) -> T {
    // wgpu's WebGPU objects are not Send/Sync; the browser main thread owns them.
    thread_local! { static SLOT: std::cell::RefCell<Slot> = Default::default(); }
    SLOT.with(|s| f(&mut s.borrow_mut()))
}

/// Initialise the global GPU context (idempotent). Required before any GPU work in
/// the browser, where initialisation cannot block. A lost device of FlashRaw's own is
/// replaced here, a limited number of times.
pub async fn init() -> Result<Arc<GpuContext>> {
    if let Some(r) = with_slot(Slot::current) {
        return r;
    }
    let r = GpuContext::new().await.map(Arc::new);
    with_slot(|s| {
        if let Some(c) = &s.ctx {
            return Ok(c.clone()); // initialised concurrently
        }
        s.tried = true;
        match r {
            Ok(c) => {
                s.ctx = Some(c.clone());
                Ok(c)
            }
            Err(e) => {
                s.error = Some(e.to_string());
                Err(e)
            }
        }
    })
}

/// The global GPU context, initialising it on first use (native: blocking).
/// In the browser this only returns a context after [`init`] has completed.
pub fn context() -> Result<Arc<GpuContext>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(r) = with_slot(Slot::current) {
            return r;
        }
        pollster::block_on(init())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let held = with_slot(|s| s.ctx.clone())
            .ok_or_else(|| Error::GpuUnavailable("call `flashraw_gpu::init().await` before using the GPU".into()))?;
        held.alive()?;
        Ok(held)
    }
}

/// The global context if it has been initialised and its device is not lost (never initialises).
pub fn try_context() -> Option<Arc<GpuContext>> {
    with_slot(|s| s.ctx.clone().filter(|c| c.lost_reason().is_none()))
}

/// Install an application-provided context (see [`GpuContext::from_device`]) as the
/// global one used by FlashRaw.
pub fn set_context(ctx: Arc<GpuContext>) {
    with_slot(|s| {
        s.ctx = Some(ctx);
        s.tried = true;
        s.error = None;
        s.external = true;
    })
}

/// Whether a GPU adapter is available (initialises the context on native).
pub fn available() -> bool {
    context().is_ok()
}

/// Adapter description of the global context.
pub fn adapter_info() -> Option<GpuAdapterInfo> {
    context().ok().map(|c| c.info.clone())
}
