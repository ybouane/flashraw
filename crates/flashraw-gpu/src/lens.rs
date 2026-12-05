//! The lens correction kernel (`shaders/lens.wgsl`): resample a camera image held on the GPU
//! from a grid of source positions, apply radial gains and finish like the develop kernels.

use crate::context::GpuContext;
use crate::image::{GpuImage, GpuPixelFormat, GpuTile};
use crate::kernels::{LensGainParams, LensParams, Params};
use crate::policy::Algorithm;
use crate::run::{DevelopOutput, DevelopSpec, GpuRun, GpuTimings, buffer_init};
use flashraw_core::{Error, Orientation, Rect, Result};
use std::sync::Arc;

/// A radial gain tabulated over the squared radius (the CPU's table).
#[derive(Debug, Clone, Copy)]
pub struct LensGain<'a> {
    /// Optical centre, active-area pixels.
    pub center: [f32; 2],
    /// Factor on vertical offsets.
    pub aspect: f32,
    /// Table entries per squared pixel distance.
    pub scale: f32,
    /// The gains at the entries.
    pub values: &'a [f32],
    /// Clip to white after this gain (DNG opcodes).
    pub clip: bool,
}

/// One lens correction pass.
#[derive(Debug, Clone, Copy)]
pub struct LensSpec<'a> {
    /// Size of the corrected image before orientation.
    pub width: u32,
    pub height: u32,
    /// Output pixels between grid nodes (a power of two).
    pub cell: u32,
    /// Nodes per row, and rows of nodes.
    pub columns: u32,
    pub rows: u32,
    /// Source positions of red, green and blue at the nodes, row by row (active-area pixels).
    pub positions: [&'a [[f32; 2]]; 3],
    /// Origin of the output in the active area, and active pixels per output (and camera) pixel.
    pub origin: [f32; 2],
    pub step: f32,
    /// Gains applied at source positions, then at destination positions (four at most).
    pub source_gains: &'a [LensGain<'a>],
    pub destination_gains: &'a [LensGain<'a>],
    /// 0 bilinear, 1 bicubic, 2 Lanczos-3.
    pub filter: u32,
    /// Pixels the source does not cover are black instead of repeating its edge.
    pub black_outside: bool,
    /// The colour stage after the resampling: `wb` (the balance the camera image already has,
    /// read for the highlight handling), matrix, levels, curve, tone, orientation, output and
    /// `neutral_highlights`. `crop`, `half_size` and `edge` are not read. `None`: store the
    /// resampled values as linear f32 RGB (for images the application developed itself).
    pub finish: Option<DevelopSpec<'a>>,
}

impl GpuContext {
    /// Correct `camera`, a linear f32 RGB image of the whole active area (at `1 / step` of
    /// its resolution) on this device, such as [`crate::GpuOp::CameraRgb`] produces. Returns
    /// the result and the number of its pixels the source does not cover. The output must fit
    /// one storage binding.
    pub async fn lens(self: &Arc<Self>, camera: &GpuImage, spec: &LensSpec<'_>) -> Result<(GpuRun, u64)> {
        self.alive()?;
        let cancel = flashraw_core::cancel::current();
        let compiled_before = self.compile_ms();
        if camera.format != GpuPixelFormat::F32 || camera.channels != 3 {
            return Err(Error::InvalidArgument("the lens correction reads linear f32 RGB".into()));
        }
        let Some(source) = camera.buffer() else {
            return Err(Error::LimitExceeded("the camera image is tiled".into()));
        };
        let (w, h) = (spec.width, spec.height);
        let nodes = spec.columns as usize * spec.rows as usize;
        if w == 0
            || h == 0
            || !spec.cell.is_power_of_two()
            || spec.columns < 2
            || spec.rows < 2
            || spec.positions.iter().any(|p| p.len() != nodes)
            || spec.source_gains.len() + spec.destination_gains.len() > 4
            || spec.filter > 2
        {
            return Err(Error::InvalidArgument("inconsistent lens correction".into()));
        }

        // ---- The colour stage ----
        let mut p = Params { dev_w: w, dev_h: h, orientation: 1, wb: [1.0; 4], srgb_n: 4096, ..Default::default() };
        let mut tab: Vec<f32> = Vec::new();
        let mut lut: Vec<u32> = Vec::new();
        let (out_mode, out_w, out_h, channels, format) = match &spec.finish {
            None => (1, w, h, 3, GpuPixelFormat::F32),
            Some(d) => {
                p.wb = d.wb;
                p.highlights = u32::from(d.neutral_highlights);
                let m = d.cam_to_rgb;
                p.m0 = [m[0][0], m[0][1], m[0][2], 0.0];
                p.m1 = [m[1][0], m[1][1], m[1][2], 0.0];
                p.m2 = [m[2][0], m[2][1], m[2][2], 0.0];
                if let Some([scale, offset]) = d.levels {
                    p.levels = [scale, offset, 1.0, 0.0];
                }
                let oriented = |o: Orientation| if o.swaps_dimensions() { (h, w) } else { (w, h) };
                match d.output {
                    DevelopOutput::Rgba8 => {
                        p.orientation = d.orientation.exif();
                        let (ow, oh) = oriented(d.orientation);
                        (0, ow, oh, 4, GpuPixelFormat::Rgba8)
                    }
                    DevelopOutput::LinearRgbF32 => (1, w, h, 3, GpuPixelFormat::F32),
                    DevelopOutput::Rgb16 => {
                        p.orientation = d.orientation.exif();
                        let (ow, oh) = oriented(d.orientation);
                        (2, ow, oh, 4, GpuPixelFormat::U16)
                    }
                    DevelopOutput::LinearRgb16 => (3, w, h, 4, GpuPixelFormat::U16),
                    DevelopOutput::LinearRgbF16 => (4, w, h, 4, GpuPixelFormat::U16),
                }
            }
        };
        p.out_w = out_w;
        p.out_h = out_h;
        p.dst_stride = out_w;
        if let Some(d) = &spec.finish {
            crate::run::output_tables(self, &mut p, &mut tab, &mut lut, d.curve, d.tone, out_mode);
        }
        tab.push(0.0);
        lut.push(0);

        // ---- Grid and gains ----
        let positions: Vec<[f32; 2]> = spec.positions.iter().flat_map(|c| c.iter().copied()).collect();
        let mut gain_values: Vec<f32> = Vec::new();
        let mut l = LensParams {
            cam_w: camera.width,
            cam_h: camera.height,
            cell: spec.cell,
            columns: spec.columns,
            rows: spec.rows,
            filter_kind: spec.filter,
            area: [spec.origin[0], spec.origin[1], spec.step, 0.0],
            shared_positions: u32::from(
                spec.positions[0] == spec.positions[1] && spec.positions[2] == spec.positions[1],
            ),
            black_outside: u32::from(spec.black_outside),
            source_gains: spec.source_gains.len() as u32,
            destination_gains: spec.destination_gains.len() as u32,
            passthrough: u32::from(spec.finish.is_none()),
            ..Default::default()
        };
        for (slot, g) in l.gains.iter_mut().zip(spec.source_gains.iter().chain(spec.destination_gains)) {
            if g.values.len() < 2 {
                return Err(Error::InvalidArgument("empty gain table".into()));
            }
            *slot = LensGainParams {
                place: [g.center[0], g.center[1], g.aspect, g.scale],
                offset: gain_values.len() as u32,
                last: (g.values.len() - 1) as f32 - 0.001,
                clip: u32::from(g.clip),
                pad: 0,
            };
            gain_values.extend_from_slice(g.values);
        }
        gain_values.push(1.0);

        // ---- Bands: output rows per submission, and the camera rows each reads ----
        let px_bytes = channels as u64 * format.bytes_per_sample() as u64;
        let out_bytes = (out_w as u64 * out_h as u64 * px_bytes).div_ceil(4) * 4;
        let binding = self.max_binding_bytes();
        // An output beyond one binding is a tile per band, as the develop kernels leave it.
        let tiled = out_bytes > binding;
        let row_bytes = camera.width as u64 * 12;
        let limits = self.device.limits();
        let align = limits.min_storage_buffer_offset_alignment.max(4) as u64;
        // Camera rows `lo..hi` that output rows `j0..j1` sample: the nodes around them bound
        // every position; filters reach three rows further and supersampling a little more.
        let source_rows = |j0: u32, j1: u32| -> (u32, u32) {
            let (cell, columns) = (spec.cell, spec.columns as usize);
            let first = (j0 / cell).min(spec.rows - 2) as usize;
            let last = ((j1 - 1) / cell + 1).min(spec.rows - 1) as usize;
            let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
            for channel in spec.positions {
                for at in &channel[first * columns..(last + 1) * columns] {
                    let y = (at[1] - (spec.step - 1.0) * 0.5) * (1.0 / spec.step);
                    (min, max) = (min.min(y), max.max(y));
                }
            }
            let clamp = |v: f32| if v.is_finite() { v.clamp(0.0, camera.height as f32) } else { 0.0 };
            let lo = (clamp(min) as u32).saturating_sub(5).min(camera.height - 1);
            let hi = (clamp(max) as u32 + 7).min(camera.height).max(lo + 1);
            (lo, hi)
        };
        let target = (self.submission_pixels(Algorithm::Lens) / w as u64).clamp(16, h.max(16) as u64) as u32;
        let mut target = (target / 16 * 16).max(16);
        if tiled {
            // A band of developed rows is a band of output rows, or of columns when rotated.
            let band = w as u64 * px_bytes;
            let rows = (binding / band.max(1)).min(h as u64) as u32;
            if rows < 16 {
                return Err(Error::LimitExceeded("one band of the corrected image exceeds a GPU binding".into()));
            }
            target = target.min(rows / 16 * 16);
        }
        let whole_source = camera.height as u64 * row_bytes <= binding;
        let mut bands: Vec<(u32, u32, u64, u64)> = Vec::new(); // (y0, y1, offset, size)
        let mut y0 = 0;
        while y0 < h {
            let mut n = target.min(h - y0);
            loop {
                let (offset, size) = if whole_source {
                    (0, camera.height as u64 * row_bytes)
                } else {
                    let (lo, hi) = source_rows(y0, y0 + n);
                    let at = lo as u64 * row_bytes / align * align;
                    (at, hi as u64 * row_bytes - at)
                };
                if size <= binding {
                    bands.push((y0, y0 + n, offset, size));
                    break;
                }
                if n <= 16 {
                    return Err(Error::LimitExceeded("the lens correction's source rows exceed one binding".into()));
                }
                n = (n / 2 / 16 * 16).max(16);
            }
            y0 += n;
        }

        let dev = &self.device;
        let validation = dev.push_error_scope(wgpu::ErrorFilter::Validation);
        let oom = dev.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let storage = |label, data: &[u8]| buffer_init(dev, label, data, wgpu::BufferUsages::STORAGE);
        let grid = storage("flashraw.lens_grid", bytemuck::cast_slice(&positions));
        let gains = storage("flashraw.lens_gains", bytemuck::cast_slice(&gain_values));
        let tab = storage("flashraw.lens_tab", bytemuck::cast_slice(&tab));
        let lut = storage("flashraw.lens_lut", bytemuck::cast_slice(&lut));
        let counter = buffer_init(
            dev,
            "flashraw.lens_outside",
            &[0; 4],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let mut usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
        if self.uma {
            usage |= wgpu::BufferUsages::MAP_READ;
        }
        let parts: Vec<GpuTile> = if tiled {
            bands
                .iter()
                .map(|&(y0, y1, ..)| {
                    let rect = crate::run::band_rect(y0, y1, w, h, p.orientation);
                    let size = (rect.width as u64 * rect.height as u64 * px_bytes).div_ceil(4) * 4;
                    GpuTile { rect, buffer: self.acquire("flashraw.output", size, usage) }
                })
                .collect()
        } else {
            vec![GpuTile { rect: Rect::full(out_w, out_h), buffer: self.acquire("flashraw.output", out_bytes, usage) }]
        };
        let pipeline = self.lens_pipeline(out_mode);

        let t0 = flashraw_core::profile::now_ms();
        let mut in_flight: std::collections::VecDeque<wgpu::SubmissionIndex> = Default::default();
        for (band, &(y0, y1, offset, size)) in bands.iter().enumerate() {
            if in_flight.len() >= 2 {
                let _oldest = in_flight.pop_front();
                #[cfg(not(target_arch = "wasm32"))]
                self.drive(_oldest.as_ref(), &|| true)?;
                #[cfg(target_arch = "wasm32")]
                self.wait_idle().await?;
            }
            if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                self.wait_idle().await?;
                return Err(Error::Cancelled);
            }
            self.alive()?;
            let mut q = Params { band_y: y0, band_end: y1, ..p };
            let part = &parts[if tiled { band } else { 0 }];
            let mut part_bytes = out_bytes;
            if tiled {
                (q.dst_x, q.dst_y, q.dst_stride) = (part.rect.x, part.rect.y, part.rect.width);
                part_bytes = (part.rect.width as u64 * part.rect.height as u64 * px_bytes).div_ceil(4) * 4;
            }
            let mut lq = l;
            // The first camera row bound, and the word of its first sample in the binding.
            lq.row0 = offset.div_ceil(row_bytes) as u32;
            lq.src_word = ((lq.row0 as u64 * row_bytes - offset) / 4) as u32;
            let ubuf = buffer_init(dev, "flashraw.params", bytemuck::bytes_of(&q), wgpu::BufferUsages::UNIFORM);
            let lbuf = buffer_init(dev, "flashraw.lens_params", bytemuck::bytes_of(&lq), wgpu::BufferUsages::UNIFORM);
            let bg0 = dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("flashraw.lens"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: source,
                            offset,
                            size: wgpu::BufferSize::new(size),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 2, resource: tab.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: lut.as_entire_binding() },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &part.buffer,
                            offset: 0,
                            size: wgpu::BufferSize::new(part_bytes),
                        }),
                    },
                ],
            });
            let bg1 = dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("flashraw.lens_inputs"),
                layout: &self.lens_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: lbuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: grid.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: gains.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: counter.as_entire_binding() },
                ],
            });
            let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("flashraw.lens") });
            {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("flashraw.lens"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bg0, &[]);
                pass.set_bind_group(1, &bg1, &[]);
                pass.dispatch_workgroups(w.div_ceil(16), (y1 - y0).div_ceil(16), 1);
            }
            in_flight.push_back(self.submit(enc.finish()));
        }
        let read = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("flashraw.lens_read"),
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("flashraw.lens") });
        enc.copy_buffer_to_buffer(&counter, 0, &read, 0, 4);
        self.submit(enc.finish());
        let outside = self.read_mapped(&read, 4, bytemuck::pod_read_unaligned::<u32>).await?;
        let compile_ms = self.compile_ms() - compiled_before;
        let compute_ms = (flashraw_core::profile::now_ms() - t0 - compile_ms).max(0.0);
        let e2 = oom.pop().await;
        let e1 = validation.pop().await;
        self.alive()?;
        if let Some(e) = e2.or(e1) {
            return Err(Error::GpuUnavailable(format!("GPU error: {e}")));
        }
        if let Some(e) = self.take_error() {
            return Err(Error::GpuUnavailable(format!("GPU error: {e}")));
        }
        self.observe(Algorithm::Lens, w as u64 * h as u64, compute_ms);
        let image =
            GpuImage { ctx: self.clone(), parts, tiled, width: out_w, height: out_h, channels, format, pooled: true };
        let timings = GpuTimings { upload_ms: 0.0, compute_ms, kernel_ms: None, bands: bands.len() as u32, compile_ms };
        Ok((GpuRun { image, timings, kernels: Vec::new() }, outside as u64))
    }
}
