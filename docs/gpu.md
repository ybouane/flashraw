# GPU backend

FlashRaw's optional GPU backend (`flashraw-gpu`, enabled with the `gpu` feature of
`flashraw`) runs the post-decode pipeline as wgpu compute shaders. It works on Vulkan,
Metal, DX12 and GL natively, and on WebGPU in the browser.

It does **not** replace the decoders. Entropy decoding (lossless JPEG, vendor Huffman
coders, …) is sequential and stays on the CPU. The GPU takes over where the work is
data-parallel:

* unpacking uniformly bit-packed payloads, read straight from the file bytes;
* black/white normalisation;
* the fused develop: demosaic → white balance → colour matrix → sRGB → orientation;
* the edge-aware demosaic of Bayer and X-Trans frames, as several passes ending in the same encoder.

## Architecture

```
crates/flashraw-gpu/
  src/context.rs   adapter/device management (lazy, cached, async + blocking), adapter class,
                   pipeline cache (override-specialised), buffer pool, error capture
  src/run.rs       GpuFrame/GpuInput (what to upload), GpuOp (what to compute), GpuContext::run,
                   band planner (tiling) and the pipelined band loop
  src/image.rs     GpuImage (device-resident result, single buffer or tiles), download, to_texture
  src/kernels.rs   Params block (mirrors WGSL), calibration/CFA/sRGB tables, scalar reference model
  src/policy.rs    cost model for Backend::Auto + one-time GPU calibration
shaders/           WGSL sources (shared by native and browser builds, include_str!'d)
  common.wgsl      bindings, Params, packed bit extraction, linearisation, normalisation
  unpack.wgsl      packed/u16 → u16 (+ LUT)
  normalize.wgsl   → black-subtracted, white-normalised f32
  develop.wgsl     fused develop (bilinear `develop`, 2x2 `develop_half`)
  edge.wgsl        edge-aware and AHD demosaics: one entry point per stage (see "Edge-aware demosaic")
  to_texture.wgsl  RGBA8 buffer → rgba8unorm storage texture (interop)
crates/flashraw/src/gpu.rs   facade: backend selection, GPU decode path, RawFrame::download
```

**Device management.** `flashraw_gpu::context()` creates the global context on first
use (native: blocking via `pollster`). `init().await` does the same asynchronously and
is required in the browser. The context requests the high-performance adapter with the
adapter's own limits (a 60 MP RGBA8 frame is 240 MB, beyond WebGPU's defaults).
It also requests:

* `TIMESTAMP_QUERY`, when available, for kernel timings;
* `MAPPABLE_PRIMARY_BUFFERS` on integrated/unified-memory adapters.

Device errors never panic. They are captured with error scopes and an
uncaptured-error handler, and returned as `Error::GpuUnavailable`. Set
`FLASHRAW_GPU=off` to disable the backend; `WGPU_BACKEND` selects a wgpu backend.
A lost or hung device is handled separately (see [Device loss](#device-loss-and-hung-devices)).

**Pipelines** are specialised with WGSL `override` constants (input mode, pack order,
LUT, CFA layout, output mode), so per-file branches are compiled out. They are cached
per context.

**Buffers.** Large allocations are pooled (≤ 1 GB kept). Every binding names an
explicit size, so a pooled buffer larger than the binding limit is still usable. On Apple Silicon a fresh
200 MB buffer costs several milliseconds of page mapping and zero-fill: before pooling,
"kernel" time for a 47 MP develop was 16.6 ms, and with pooling 5.8 ms.
* **Unified memory** (`MAPPABLE_PRIMARY_BUFFERS`): input is written straight into the
  storage buffer and output is mapped in place, with no staging copies.
* **Elsewhere:** one reused mapped staging buffer is used per direction.

Downloads copy out of the mapping with several threads, because the fresh destination
`Vec` page-faults.

## Kernels

Every kernel has a CPU scalar reference and an equivalence test
(`crates/flashraw-gpu/tests/equivalence.rs`). GPU tests print `skipped` and pass when
no adapter exists.

| Kernel | Reference | Equivalence |
|---|---|---|
| packed unpack: every `PackOrder` (MSB bytes, LSB bytes, MSB16, MSB32) × 1..16 bits, arbitrary/unaligned row stride, truncated payloads, windows | `flashraw_codecs::packed::unpack_row_scalar` per row | **bit-exact** (768 GPU cases + the scalar model across all depths/orders/strides, which also runs without a GPU) |
| linearisation LUT (`v → lut[min(v, len-1)]`, fused into fetch) | DNG decoder's curve application | **bit-exact** |
| normalise (per-position black pattern = lcm(CFA, black repeat), row/col deltas, per-colour white, origin-anchored) | `process::normalize` | ≤ 1e-5 (measured: 0) |
| develop (bilinear Bayer, 3x3 same-colour for X-Trans/other CFAs, RGB planes, mono; WB, clip, matrix) → linear f32 | `process::develop` | ≤ 1e-4 (measured ≤ 3.6e-7) |
| develop → sRGB RGBA8 with all 8 EXIF orientations | `process::develop_rgba8` | ±1 on < 0.1 % of samples (synthetic: 0; real files ≤ 0.0002 %) |
| develop → 16-bit sRGB (`Rgb16`, oriented), linear 16-bit, linear half floats, with and without exposure/black/white points | `process::develop_encoded` | one code / one half-float ULP on < 1 % of samples (Metal: ≤ 0.21 % synthetic, ≤ 0.07 % on real files; software Vulkan: 0) |
| half-size 2x2 superpixel | `process::develop` (HalfSize) | same as above |
| highlight reconstruction (`Highlights::Reconstruct`; the field is built on the CPU from the sensor data, which then also unpacks it, and applied per pixel on the GPU) | `ClipField::apply` and `process::finish_pixel` | linear f32 within 2·10⁻³, more only on < 0.1 % of samples (synthetic) |
| blend highlight mode (`Highlights::Blend`), reconstruction with a lens correction or of four-colour and camera-balanced data | not implemented on the GPU (`neutral` is) | same: CPU fallback, `NotAvailable` for GPU-resident outputs |
| edge-aware demosaic, Bayer and X-Trans ([edge-aware-demosaic](design/edge-aware-demosaic.md), [section below](#edge-aware-demosaic)) | `process::develop` with `Demosaic::EdgeAware` | max 1.3e-6, mean 5e-8 (linear f32, synthetic, bound 5e-4 / 1e-6); real files: 1 code of 65535 on < 0.1 % of the samples |
| DNG camera profiles (`camera_profile`: forward matrices, hue/sat map, look table, tone curve) | not implemented on the GPU (CPU only, see [colour management](color-management.md)) | same: CPU fallback, `NotAvailable` for GPU-resident outputs |
| standard tone (`tone: Tone::Standard`, the default; [design note](design/tone.md)) | `process::ToneMap` (the same table and arithmetic in the develop kernel) | RGBA8 within 3 codes, more than 1 on at most 0.1 % of samples; 16-bit within 64 codes (the curve is steep in the shadows) |
| luma and chroma noise reduction (`luma_noise_reduction`, `chroma_noise_reduction`; [section below](#noise-reduction), [design note](design/noise-reduction.md)) | `flashraw::denoise::apply` | linear f32: mean ≤ 2e-6, 99.9th percentile ≤ 1e-4 (measured 2e-7 and 6e-6 on Metal and Vulkan); RGBA8 within 3 codes, more than 1 on at most 0.1 % (measured: none); chunked runs bit-identical to one chunk |

The GPU path reproduces the CPU semantics exactly:
* **Bilinear demosaic:** a site's own colour is the centre sample. Each other colour is
  the mean of the same-colour samples in the 3x3 neighbourhood; at borders only
  in-bounds samples count.
* **Same arithmetic as the CPU:**
  * interior sites multiply by a host-computed `1/count`, as in the CPU fast path;
  * Bayer sums in the same order as the CPU fast path;
  * white balance, then clip, then the matrix.
* **sRGB encode** uses the same 4097-entry LUT, indexed by
  `trunc(clamp(v, 0, 1) * 4096)`; the 16-bit encode interpolates the same 16385-entry curve
  table as the CPU.
* **Colour spaces**: the output matrix is folded into the camera matrix on the host, so the
  shader multiplies by the same 3x3 as for sRGB; non-sRGB curves upload their tables instead of
  the sRGB ones (a 16385-entry 8-bit table indexed by `trunc(clamp(v, 0, 1) * srgb_n)` and the
  16385-entry 16-bit table), and results match the CPU within the same tolerances. Output ICC
  profiles are applied by the CPU pipeline (a GPU decode with `output_profile` runs on the CPU;
  GPU-resident outputs refuse a profile). See [color-management.md](color-management.md).
* **Half floats** are converted with the CPU's integer algorithm (round to nearest even,
  saturating at ±65504), not `pack2x16float`, which needs an optional shader capability and
  leaves rounding to the implementation.
* **Levels** (`exposure`, `black_point`, `white_point`) apply after the matrix as
  `v * scale - offset`, like the CPU.

Remaining differences are FMA/division rounding of a few ULP in f32.

**Packed addressing.** The payload is uploaded as u32 words. A sample at bit
`i * bits` of row `y` is assembled from up to 3 logical bytes:
* `MSB16`/`MSB32` read physical byte `k ^ 1` / `k ^ 3`, relative to the row start;
* bytes past the row's data or the payload read as 0. These are the semantics of the
  CPU bit pumps reading a row slice, which also makes truncated files decode like the
  CPU.

For byte orders there is a fast path: a two-word fetch plus a funnel shift.

**Fusion.** `develop` reads packed bits, u16 or f32 directly. Each 16x16 workgroup
stages its 18x18 neighbourhood of *normalised* samples in workgroup memory, then
demosaics. The steps run in one dispatch with no full-size intermediates:
unpack → linearise → normalise → demosaic → WB → clip → matrix → sRGB → orientation →
store.

## Noise reduction

With `luma_noise_reduction` or `chroma_noise_reduction` set, the develop kernel delivers linear RGB and
`GpuContext::denoise` runs the CPU method of [the design note](design/noise-reduction.md) on it, then encodes it with
the develop kernels' tone, curves and orientation (`shaders/denoise_encode.wgsl`), so GPU-resident outputs take it
too. The kernels are in `shaders/denoise.wgsl`:

* the split into luminance and two colour differences, the pyramids of 2x2 averages, the Laplacian recomposition and
  the guided filter, one kernel per step;
* the noise estimate: the DCT of the measured blocks on the GPU, then one read-back of their luma means and squared
  coefficients for the sorting and medians, which run on the CPU (the CPU code, all levels in parallel);
* the DCT passes: a workgroup transforms the blocks that cover 48 output columns of one block row in workgroup
  memory and sums them per column before one vertical inverse transform per column; a second kernel sums the block
  rows per sample. Every sum runs in a fixed order (no floating-point atomics in WGSL).

Planes that exceed one storage binding are stored in row chunks with a 16-row halo copied between neighbours after
every kernel that writes them, and the block rows of a pass run in bands whose buffers fit 128 MB; this keeps every
binding within the adapter's limit (128 MiB by default in WebGPU). The noise reduction holds about 8 (luma) to 12.5
(both) floats per pixel on the device besides its input and output. Timings (Apple M1 Ultra: 0.13 s for both
strengths on a 24 MP frame, against 0.35 s for the CPU path on the same machine) are in the design note.

## Edge-aware demosaic

`Demosaic::EdgeAware` (Bayer and X-Trans; other patterns, several components per pixel and four-colour
sensors develop bilinearly, as on the CPU) runs on the GPU for every RGB output, including the `Gpu*` resident
ones. Method: [edge-aware-demosaic](design/edge-aware-demosaic.md); CPU reference:
`crates/flashraw/src/edgeaware/mod.rs`. `Demosaic::Ppg`, `Demosaic::Rcd`, `Highlights::Blend` and `WhiteBalanceMode::Auto` still run on the
CPU.

It is several dispatches per band instead of one fused kernel, because every stage needs the stage before it in a
neighbourhood. `shaders/edge.wgsl` (compiled together with `common.wgsl` and `develop.wgsl`, bind group 1 for the
scratch buffer and the filter tables) has one entry point per stage:

| Pass | Reads | Writes (planes of the scratch buffer) |
|---|---|---|
| `edge_mosaic` | source samples (unpack, linearise, normalise as in `develop`) | white balanced mosaic, clipped at 1 |
| `edge_g0` | mosaic (7x7, workgroup memory) | `sqrt(G0)`, the first green estimate |
| `edge_rgb` | mosaic, `sqrt(G0)` (3x3 gradients, workgroup memory) | the four-direction weights and the weighted sum of the 7x7 filters per missing colour: R, G, B |
| `edge_bayer_d1` (Bayer) or `edge_xtrans_d1` (X-Trans) | R, G, B | pass 1 of the colour differences R-G and B-G: the luminance-gated mean of the measured ones (Bayer) or the 3x3 median (X-Trans) |
| `edge_bayer_v2` (both) | R, G, B, pass-1 differences | pass 2: the luminance-gated mean of the pass-1 differences |
| `develop_edge` | cleaned RGB | optional smoothing, white balance of the border, matrix, levels, encoding, orientation: the existing `finish` |

AHD (`Demosaic::Ahd`, the default on Bayer sensors) uses the same bind group and scratch layout with 11 planes and a
border of 6 pixels: `edge_mosaic`, then `ahd_green` (green along rows and columns), `ahd_lab` (perceptual coordinates of
both candidates), `ahd_hom` (thresholds and homogeneity counts), `ahd_blend` (the candidates blended by their summed
homogeneity, into the planes `develop_edge` reads, smoothing off). AHD decides with thresholds, so GPU rounding can
change a count: see [the AHD notes](design/ahd-demosaic.md) for the measured differences.

* **Filter tables** are uploaded once per CFA period (`GpuContext::edge_table`, ~95 KB for X-Trans) from the same
  `bayer.bin` / `xtrans.bin` the CPU uses; the directional filters are transposed so that the four directions of a
  tap are one `vec4` (this took the X-Trans kernel from 187 ms to 70 ms on a 40 MP frame, `rgb16` output).
* **Borders.** Pixels closer than `edgeaware::HALO` (8) to the frame (or region window) border are bilinear, with the
  bilinear arithmetic of `develop`, as on the CPU. The edge-aware passes only run over the interior pixels of the
  band plus an 8-pixel margin.
* **Smoothing weight `beta`** comes from the noise of the frame (48 rows, `Plan::set_noise_from`). It is computed on
  the host from the same normalised rows the CPU uses (for packed files the 48 rows are unpacked on the host) and
  passed as a uniform, so the GPU and the CPU always agree on whether a frame is smoothed.
* **Memory and bands.** The passes keep 8 `f32` planes per pixel in one scratch buffer (32 bytes per pixel, a 40 MP
  frame would need 1.3 GB): a band is limited to 512 MB of scratch (and to one storage binding), so an 18 MP
  frame runs in 2 bands and a 40 MP one in 3 on the M1 Ultra, each band reading `halo` extra rows. Bands do not
  change the result (tested with 11 bands of 12 rows).
* **Fallbacks.** If the CFA is not Bayer or X-Trans, or the frame has more than one component per pixel, the GPU develops
  bilinear exactly like the CPU does for `EdgeAware`.

Equivalence with the CPU (`crates/flashraw-gpu/tests/edge_aware.rs`, GPU tests skip without an adapter): the GPU
performs the same operations in the same order, so only fused multiply-add contraction and division / `sqrt`
rounding differ. Apple M1 Ultra (Metal):

* synthetic sharp-edged scenes, RGGB / GBRG / BGGR / X-Trans / shifted X-Trans, sensor origins that are not a multiple
  of the pattern, crops, region windows, frames from 12x9 to 203x141, banded, clean (`beta` = 0) and noisy (`beta` =
  0.5): max |diff| of the linear f32 output **1.3e-6**, mean **4.6e-8** (bound in the test: 5e-4 / 1e-6); `Rgba8` within
  one code on < 0.2 % of the samples (the test's bounds);
* real files (Canon EOS Rebel T2i CR2, 18 MP Bayer; Fujifilm X-T50 RAF, 40 MP X-Trans), `rgb16` and `linear-rgb16`
  through the CLI: max **1 code of 65535**, 0.02 % to 0.08 % of the samples differ by that one code.

Timings, `flashraw benchmark --output rgba8` (median of 10, Apple M1 Ultra, 20 CPU threads; entropy decoding
is CPU in both columns):

| File | Demosaic | CPU post-process ms | GPU kernel ms | GPU compute ms (wall) | `decode` total, CPU / GPU ms |
|---|---|---|---|---|---|
| Canon EOS Rebel T2i, 17.9 MP Bayer | bilinear | 27.6 | 4.3 | 5.0 | 57.5 / 43.0 |
| | edge-aware | 252.8 | 26.8 (2 bands) | 34.3 | 292.2 / 71.0 |
| Fujifilm X-T50, 39.8 MP X-Trans | bilinear | 81.0 | 8.4 | 11.9 | 167.2 / 107.0 |
| | edge-aware | 356.6 | 52.5 (3 bands) | 55.1 | 441.6 / 139.8 |

The GPU edge-aware kernels cost about 6x the bilinear kernel (CPU: 4.4x on X-Trans, 9.2x on Bayer on this machine),
so the GPU (wall-clock compute) is 7.4x (Bayer) and 6.5x (X-Trans) faster than the 20-thread CPU post-process and
4.1x / 3.2x faster on the whole decode. Per pass on the Bayer frame (kernel time, from runs with passes left out):
mosaic 1.3 ms, `G0` 8 ms, weights and filters 12 to 18 ms, chroma passes 5 to 9 ms, final encode 4 ms. `Backend::Auto` estimates the edge-aware develop as
`EDGE_CPU_FACTOR` (5) times the bilinear one on the CPU and `EDGE_GPU_FACTOR` (6) times on the GPU
(`policy::decide`). Not measured: discrete GPUs, Vulkan, DX12 and the browser (WebGPU).

## Data path

`DecodeOptions { backend: Gpu | Auto, output }`:

1. **Upload.**
   * If the format exposes `packed_payload()` (e.g. uncompressed DNG), the file bytes
     are uploaded and unpacked on the GPU. Region decodes window into the payload.
   * Otherwise (entropy-coded payloads, black level measured from masked pixels, float
     data), the CPU decodes and the u16/f32 samples are uploaded once.
2. **Compute.** One dispatch per band. There is one band unless the frame exceeds the
   adapter's buffer limits (see [Tiling](#tiling-frames-beyond-the-adapter-limits)).
3. **Output.** Downloaded for `RawU16`, `NormalizedF32`, `LinearRgbF32`, `Rgba8`, `Rgb16`,
   `LinearRgb16` and `LinearRgbF16`. The three 16-bit RGB outputs are computed as 16-bit
   RGBA (two 32-bit words per pixel, so no two invocations share a word) and the fourth
   sample is dropped while copying out of the device buffer (`GpuImage::download_rgb`):
   the host never holds a 4-channel copy. They have no GPU-resident variant.
   The `Gpu*` variants (`GpuRawU16`, `GpuNormalizedF32`, `GpuLinearRgbF32`, `GpuRgba8`)
   leave it on the device and return `RawPixelData::Gpu(Arc<GpuImage>)`.
   `RawFrame::download()` / `download_async()` convert later.

`DecodeStatistics` reports:
* `GpuCompile` (creating pipelines, only on the first decode that needs them), `GpuUpload`,
  `GpuCompute` and `GpuDownload` stage times (wall clock, each synchronised). Drivers may defer
  part of the compilation to the first dispatch, which then shows in `GpuCompute`;
* `backend.gpu_adapter`;
* `backend.postprocess`, e.g. `GPU Apple M1 Ultra (Metal, integrated), kernel 5.80 ms [auto: …]`.
  The kernel time comes from GPU timestamps when supported.
* `backend.decode`: `GPU unpack (…)` when the GPU unpacked the payload.
* `, N bands` appended to `backend.postprocess` when the frame was tiled.

## Tiling (frames beyond the adapter limits)

Frames of any size work. When the input or the output of a run does not fit in one
storage binding, `GpuContext::run` processes the frame in horizontal bands.

**Band planning** (`run.rs`, `BandGeometry::plan`). The budget per binding is
`min(max_storage_buffer_binding_size, max_buffer_size, 4 GB)` (32-bit addressing), or
the cap set with `GpuContext::override_limits`. A band is a range of *computed rows*:
frame rows for unpack/normalise, developed rows for develop. The planner picks the
largest row count whose input and output both fit the budget:

| Kernel | Input rows read for computed rows `[y0, y1)` | Band granularity |
|---|---|---|
| unpack, normalise | `[y0, y1)` | 2 rows when a row holds an odd number of u16 samples, so bands start on whole output words |
| develop (bilinear / 3x3 same-colour) | `[crop_y + y0 − 1, crop_y + y1 + 1)` (±1-row halo) | multiples of the 16-row workgroup tile |
| develop half-size | `[crop_y + 2·y0, crop_y + 2·y1)` (whole 2x2 blocks) | multiples of 16 rows |

Bands span the full width, so no column halo is needed. The number of rows per band is
also bounded by `max_compute_workgroups_per_dimension`.

**Coordinates stay global.** Each band gets its own `Params` (one uniform buffer,
256-byte stride). `width`/`height`, `origin`, the crop and the developed size are those
of the whole frame. The CFA phase, black pattern, row/column deltas and border handling
are therefore exactly those of an untiled run. Only two things are band-relative:

* **The source fetch.** `src_y` is the frame row of the first uploaded row; the kernel
  reads row `y − src_y` of the band's upload.
* **The store.** `band_y`/`band_end` select the rows the dispatch computes.
  `dst_x`/`dst_y`/`dst_stride`/`dst_off` locate the output rectangle bound at `dst`.

As a result, the banded output is **bit-identical** to the untiled one (tested).

**Input per band.** Each band uploads only the rows it needs:

* **Packed payloads:** bytes `[(win.y + in0) · row_stride, (win.y + in1 − 1) · row_stride +
  max(row_stride, row_bytes))`, clipped to the payload.
  * The slice is uploaded from the 4-byte-aligned address below its start, and
    `src_offset` skips the alignment bytes.
  * `src_len` keeps the "bytes past the payload read as 0" rule for truncated files.
  * Large packed files therefore still skip the CPU decode.
* **u16/f32 rasters:** whole raster rows `[win.y + in0, win.y + in1)`; `src_x` windows
  the columns.

Region decodes also benefit: they upload only the rows of the region.

**Output.** One of three layouts:

1. **Single binding** (output ≤ budget): one buffer, bound whole by every band.
2. **Sub-range binding** (output ≤ `max_buffer_size`, row bands): one buffer. Each band
   binds only the byte range it writes. The range starts at an offset aligned to
   `min_storage_buffer_offset_alignment`, and `dst_off` absorbs the remainder. The
   result is an ordinary single-buffer `GpuImage`.
3. **Tiled** (output > `max_buffer_size`, or rotated RGBA8 output > budget): one buffer
   per band, and the `GpuImage` is tiled (see below).

**Orientation.** A band of developed rows `[y0, y1)` covers this part of the RGBA8
output (`dw`, `dh` = developed size):

| EXIF orientation | Output rectangle |
|---|---|
| 1, 2 | rows `[y0, y1)` |
| 3, 4 | rows `[dh − y1, dh − y0)` |
| 5, 8 | columns `[y0, y1)`, full height |
| 6, 7 | columns `[dh − y1, dh − y0)`, full height |

Column bands are not contiguous in a row-major buffer. Rotated outputs larger than one
binding therefore use the tiled layout, with full-height column tiles.

**Tiled `GpuImage`.**
* **Shape:** `is_tiled()` is true, `buffer()` returns `None`, and `tiles()` returns the
  `GpuTile { rect, buffer }` list in image order. Tiles are disjoint and cover the image.
* **Tile layout:** each tile holds the pixels of `rect`, row-major, with
  `rect.width * channels` samples per row, starting at byte 0. The element format is
  the same as for an untiled image.
* **Your own pipeline:** bind each tile's buffer and offset your coordinates by
  `rect.x`/`rect.y`.
* **Built-in helpers:**
  * `download()` reassembles the frame on the host (contiguous copies for row tiles,
    row by row for column tiles);
  * `to_texture()` writes every tile into one texture (one dispatch per tile, offset
    by `rect`);
  * `into_tiles()` takes ownership of the buffers.

**Pipelining.** Bands alternate between two upload slots. The host fills the slot for
band N+1 while the GPU runs band N. Before mapping a slot, FlashRaw waits only for the
submission that last used it (band N−1), not for the whole queue. What a slot is
depends on the memory model:
* **Unified memory:** the storage buffer itself (mapped write).
* **Elsewhere:** a mapped staging buffer, copied into the storage buffer at the start
  of the band's command buffer; inputs under 1 MB use `write_buffer`.

Output, slot and staging buffers come from the pool. Timings with several bands:
* `GpuTimings::upload_ms` counts only host copies; waiting for a slot is part of
  `compute_ms`;
* `kernel_ms` sums the per-band GPU timestamps.

**Limit override.** `GpuContext::override_limits(max_binding, max_buffer)` caps the
binding and buffer sizes FlashRaw plans with (4 KB minimum). It bounds peak device
memory. The tests and the benchmark also use it to force tiling on adapters with large
limits.

## Device loss and hung devices

A driver reset, a platform watchdog, an unplugged eGPU or a closed browser tab group can take
the device away at any time.

* **Detection.** FlashRaw installs wgpu's device-lost callback on its own device. On native,
  every wait is bounded: when a submission does not complete within the stall timeout (20 s,
  `GpuContext::set_stall_timeout_ms`), the device counts as hung and is given up. Waits never
  last for ever.
* **The error** is `Error::GpuDeviceLost` (kind `GpuDeviceLost`; C
  `FLASHRAW_ERROR_GPU_DEVICE_LOST`; Python `GpuDeviceLostError` and JavaScript
  `GpuDeviceLostError`, both subclasses of the GPU-unavailable error). Pending and later work on
  the context, downloads of resident images included, fails with it.
* **`Backend::Auto` retries on the CPU** with the same settings after a lost, hung, failing or
  out-of-memory GPU, when the output is host memory. The input is the opened file, which the GPU
  path never modifies. `frame.stats.backend.gpu_fallback` says why (it also says why a forced
  `Backend::Gpu` ran on the CPU for settings only the CPU develops, see
  [What runs where](#what-runs-where)). Nothing is retried on the GPU within a decode.
* **A forced GPU** (`Backend::Gpu`, GPU-resident outputs) returns the error: a resident result
  has no CPU equivalent.
* **Afterwards** the lost context and everything cached in it (pipelines, buffers, tables,
  measurements) are dropped, and the next decode creates a new device, at most twice per process;
  after that the GPU is left alone.
* **Application devices** (`GpuContext::from_device`): wgpu keeps one device-lost callback per
  device, so FlashRaw does not take yours. Call `GpuContext::mark_lost` from it. FlashRaw does
  not replace such a context; install a new one with `set_context`.
* **Browser.** `npm` watches `GPUDevice.lost`, and gives each GPU decode a watchdog
  (`gpuTimeoutMs`, default 60 s) that destroys the device, which rejects everything waiting on
  it. With `fallback: 'cpu'` (the default) the CPU then decodes. WebKit returns a detached buffer
  where other browsers throw on a destroyed device; FlashRaw guards the buffers of its device so
  that the decode still settles. The browser checks (`npm/tests/browser/run.mjs`) were run with
  WebGPU on an Apple M1 Ultra in Chrome 158 and in WebKit 26.6, and with Chromium's software
  adapter on Linux. Not run: Windows (Direct3D 12) and integrated or discrete PC GPUs.

**Bounded submissions.** One band is one queue submission, and bands are sized for about 150 ms
of GPU time each (`GpuContext::set_submission_target_ms`), not only for the binding limits: the
speed comes from the device's earlier runs of the same kernel, else from its calibration, else
from a deliberately low default for adapters of unknown class. Demosaic bands carry their halo
rows, so the result does not depend on the band size, and a band is never shorter than eight
halos. At most two bands are queued at a time, and a cancelled decode stops between them. The
noise reduction splits its passes into submissions the same way.

## Backend selection (`Backend::Auto`)

Three things are chosen independently: the **backend** (`DecodeOptions::backend`), the
**demosaic** (`DecodeOptions::demosaic`) and what happens on failure. The backend never changes
the demosaic or any other setting: a fallback runs the same settings on the CPU.

Hard rules first:

* `RawU16`/`RawF32` outputs never touch the GPU. They are transfer-bound: the GPU loses
  even for packed payloads (table below). Sensor-data decodes never initialise a GPU.
* RGB outputs with a DNG camera profile (`DecodeOptions::camera_profile`) decode on the CPU,
  like the edge-aware demosaic, the blend highlight mode and the automatic white
  balance: the hue/sat tables and tone curve have no GPU kernel. `Backend::Gpu` with a
  profile falls back to the CPU too, and GPU-resident outputs fail with `NotAvailable`.
* Frames < 2 MP stay on the CPU (fixed overheads dominate).
* **Software adapters are refused.** An adapter is software when its type says so
  (`DeviceType::Cpu`; in the browser `GPUAdapterInfo.isFallbackAdapter`) or its name or driver is
  that of a known rasteriser (llvmpipe, lavapipe, softpipe, SwiftShader, WARP / Microsoft Basic
  Render Driver). `Auto` never picks one. `Backend::Gpu` and GPU-resident outputs fail with
  `GpuUnavailable` on one unless `DecodeOptions::allow_software_gpu` is set (CLI
  `--allow-software-gpu`, JavaScript `allowSoftwareGpu`). Allowed, it is much slower than the
  CPU pipeline.
* `Gpu*` (resident) outputs always use the GPU.
* In the browser, synchronous `decode()` stays on the CPU; use `decode_gpu_async`.

Otherwise a cost model compares estimated end-to-end times:

```
cpu = [samples / cpu_unpack if packed] + pixels / cpu_develop        (or normalize / half rates)
      [+ pixels / cpu_develop * (6.9 luma + 8.4 chroma)]             (noise reduction)
      [+ pixels / cpu_develop * 6.5]                                 (lens correction)
gpu = overhead + (bands - 1) * band_overhead
      + upload_bytes / upload_bw + samples / gpu_develop + out_bytes / download_bw
      [+ pixels / gpu_develop * (12 luma + 13.5 chroma) + 8 ms]      (noise reduction)
      [+ pixels / gpu_develop * 4]                                   (lens correction)
use GPU if gpu < 0.85 * cpu
```

The noise reduction factors are its measured cost at strength 0.5 relative to the develop step on an Apple M1
Ultra (CPU: 6.9 and 8.4; on x86-64 with AVX2 the CPU factors are 14 and 20, so the lower ones favour the CPU). On
the M1 Ultra the estimates for a 24 MP frame with both strengths are 210 ms on the GPU and 386 ms on the CPU
(measured 160 and 391 ms), and Auto takes the GPU. A lens correction (asked for, or a warp a DNG requires)
adds its resampling the same way: on the M1 Ultra 5 to 6 ms per megapixel on the CPU and about 1 ms on the GPU.

There is no size cut-off: frames beyond the adapter's limits run tiled.
* `bands` comes from `GpuContext::estimate_bands` (input and output size against the
  binding budget).
* `band_overhead` is measured by the calibration, which runs its frame in 8 bands and
  compares with one band.

* Where a decode of the same kind (bilinear, half-size, edge-aware, AHD, unpack, normalise) has
  run on this context before, its measured speed replaces the `samples / gpu_develop` term.
* The **GPU numbers** come from a one-time micro-benchmark per context. A 512x512 probe runs
  first: a device slower than 50 Mpx/s there is not benchmarked further (adapter information is
  often incomplete in browsers, and the large runs would take seconds on such a device). The
  full benchmark takes about 100 ms on the M1 Ultra, including pipeline compilation, and runs:
  * a synthetic 2048x2048 12-bit packed frame through develop, half-size, unpack and
    normalise;
  * transfers at two sizes, to separate fixed cost from bandwidth. A transfer is the
    host copy plus the non-kernel part of the compute wall time, which includes device
    copies on discrete GPUs;
  * the 8-band run;
  * a download.
* The **CPU numbers** come from timing the CPU kernels on a 2048x1024 frame (about
  15 ms, cached per thread count).
* `FLASHRAW_GPU_CALIBRATION=static` uses conservative per-class defaults instead.
* `flashraw::gpu::calibrate()` runs both calibrations up front, and
  `flashraw::gpu::auto_decision(&raw, &opts)` explains a decision.

One-time costs in a fresh process (M1 Ultra): device creation ≈ 30 ms, GPU calibration
≈ 80 ms, CPU calibration ≈ 15 ms. Auto pays these only for RGB/normalised outputs of
frames ≥ 2 MP. A one-shot CLI conversion therefore may not benefit; long-running
applications do.

## Interop

**What a resident image is.** Size, channels and element type are `GpuImage::width`, `height`,
`channels` and `format`; orientation is applied where the matching host output applies it. Colour
is the frame's: `RawFrame::color_space` and the output asked for say it (`GpuRgba8` is encoded with
that space's transfer curve, `GpuLinearRgbF32` is linear). Buffers belong to the context's device
and can be used on that device only. On native, a decode returns after its submissions have
completed, and work you submit to the same queue is ordered after FlashRaw's. A lost device
invalidates the image (see [Device loss](#device-loss-and-hung-devices)). Settings the GPU does not
implement fail for resident outputs rather than returning a host image.

* **Native wgpu.** Hand FlashRaw your device with
  `flashraw_gpu::set_context(Arc::new(GpuContext::from_device(device, queue, &adapter_info)))`.
  Outputs are then created on your device.
  * `GpuImage::buffer()` is a `STORAGE | COPY_SRC` buffer (plus `MAP_READ` on unified
    memory). RGBA8 is one `u32` per pixel (`R | G<<8 | B<<16 | A<<24`); f32 RGB is
    3 floats per pixel; u16 is two samples per word.
  * For tiled images (larger than one storage binding) `buffer()` returns `None`; use
    `GpuImage::tiles()` instead (see Tiling).
  * `GpuImage::to_texture()` produces an `Rgba8Unorm` texture
    (`TEXTURE_BINDING | STORAGE_BINDING | COPY_SRC`).
  * Buffers come from FlashRaw's pool and are recycled when the `GpuImage` is dropped.
    Keep it alive while the GPU uses the buffer, or take ownership with `into_buffer()`
    (untiled) or `into_tiles()`.
    `flashraw_gpu::wgpu` re-exports the wgpu version used.
  * **Noise reduction of your own images.** Wrap a linear RGB image you made on the same device with
    `GpuImage::from_buffer(&ctx, buffer, width, height, 3, GpuPixelFormat::F32)` (3 floats per pixel, rows
    without padding, `STORAGE | COPY_SRC`), or `GpuImage::from_tiles` for full-width row bands; the buffers stay
    yours (they are not recycled). `flashraw::gpu::denoise_linear(&image, luma, chroma, noise).await`
    (`denoise_linear_blocking` on native) runs the noise reduction of `luma_noise_reduction` and
    `chroma_noise_reduction` on it and returns linear f32 RGB plus the `NoiseModels` it measured. The input is in
    the state FlashRaw denoises its own develop: linear, after white balance, the colour matrix and exposure, before
    any tone curve, sharpening or local adjustment, in linear sRGB primaries (the Rec. 709 luma weights split the
    planes; values outside 0 to 1 are fine). Pass the models back to denoise the same image at other strengths
    without measuring it again: the measurement (the noise estimate and its one read-back) is skipped, and the
    result is the same bit for bit. Measure again when the input's noise changes (another white balance or
    exposure, another photo); models measured with a strength of 0 for a plane are measured again when that plane
    is denoised. The lower-level `GpuContext::denoise_cached` takes a `DenoiseSpec` (other outputs, tone,
    orientation).
* **WebGPU (browser).** The crate builds for `wasm32-unknown-unknown`
  (`cargo check -p flashraw-gpu --target wasm32-unknown-unknown`, and `flashraw` with
  `--no-default-features --features gpu,simd`). The same WGSL runs through wgpu's
  WebGPU backend.
  * Call `flashraw::gpu::init().await`, then `raw.decode_gpu_async(opts).await`
    (synchronous waits are impossible on the main thread).
  * Downloads are `download_async`.
  * `flashraw_gpu::wgsl_sources()` exposes the kernel sources for hand-written JS
    pipelines.

## Benchmarks

Apple M1 Ultra (20 CPU threads, 64-core GPU, Metal, unified memory).
`cargo bench -p flashraw-gpu --bench gpu_pipeline`, median of 7 decodes after one
warm-up. Times are wall-clock for `FlashRaw::decode` (file already opened/mmapped).

The CPU side is FlashRaw's own SIMD + multithreaded path. Both sides do the same work:
the identical bilinear algorithm, checked by the equivalence tests.
* **GPU (download):** upload + kernel + copy back into a `Vec`.
* **GPU (resident):** the `Gpu*` outputs, which wait for completion but don't download.

Stages are per-run medians: upload / compute wall / kernel (GPU timestamps) / download.

| File | MP | Payload | Case | CPU ms | GPU ms (download) | GPU ms (resident) | Auto ms (choice) | GPU up / compute / kernel / down |
|---|---|---|---|---|---|---|---|---|
| Leica Q2 | 47.4 | packed 14-bit | unpack (raw u16) | **2.3** | 6.4 | 3.4 | 2.2 (CPU) | 2.6 / 1.4 / 0.9 / 2.4 |
| Leica Q2 | 47.4 | packed 14-bit | RAW→RGBA8 | 34.5 | 13.9 | **8.5** | 13.9 (GPU) | 2.7 / 6.3 / 5.8 / 4.9 |
| Leica Q2 | 47.4 | packed 14-bit | RAW→RGBA8 half | 23.7 | 6.9 | **5.3** | 6.4 (GPU) | 2.6 / 2.7 / 2.1 / 1.2 |
| Nokia Lumia 1020 | 38.3 | packed 10-bit | unpack (raw u16) | **2.2** | 5.4 | 2.5 | 2.1 (CPU) | 1.8 / 1.4 / 1.0 / 2.2 |
| Nokia Lumia 1020 | 38.3 | packed 10-bit | RAW→RGBA8 | 27.8 | 11.4 | **6.6** | 11.4 (GPU) | 1.8 / 5.2 / 4.8 / 4.3 |
| Nokia Lumia 1020 | 38.3 | packed 10-bit | RAW→RGBA8 half | 19.7 | 5.2 | **3.5** | 5.1 (GPU) | 1.9 / 2.2 / 1.7 / 1.1 |
| Leica CL | 24.6 | packed 14-bit | unpack (raw u16) | **1.4** | 4.0 | 2.2 | 1.4 (CPU) | 1.7 / 1.0 / 0.6 / 1.3 |
| Leica CL | 24.6 | packed 14-bit | RAW→RGBA8 | 19.2 | 7.7 | **4.8** | 7.7 (GPU) | 1.8 / 3.5 / 3.0 / 2.5 |
| Leica CL | 24.6 | packed 14-bit | RAW→RGBA8 half | 12.8 | 4.4 | **2.8** | 3.7 (GPU) | 1.4 / 2.3 / 1.8 / 0.7 |
| Leica M9 | 18.1 | packed 16-bit | unpack (raw u16) | **1.3** | 3.4 | 1.9 | 1.2 (CPU) | 1.6 / 0.8 / 0.3 / 1.1 |
| Leica M9 | 18.1 | packed 16-bit | RAW→RGBA8 | 13.8 | 6.5 | **3.8** | 6.4 (GPU) | 1.6 / 2.7 / 2.2 / 2.2 |
| Leica M9 | 18.1 | packed 16-bit | RAW→RGBA8 half | 9.9 | 3.8 | **2.4** | 3.0 (GPU) | 1.2 / 2.0 / 1.6 / 0.6 |
| Pentax 645Z | 52.0 | lossless JPEG | RAW→RGBA8 | 278.0 | 261.1 | **258.1** | 262.8 (GPU) | 3.6 / 12.5 / 11.9 / 5.4 |
| Pentax 645Z | 52.0 | lossless JPEG | RAW→RGBA8 half | 265.5 | 252.9 | **252.7** | 252.0 (GPU) | 3.3 / 4.8 / 4.2 / 1.7 |
| Pentax K-1 | 36.6 | lossless JPEG | RAW→RGBA8 | 177.6 | 168.9 | **163.8** | 166.4 (GPU) | 2.6 / 9.0 / 8.4 / 4.3 |
| Pentax K-1 | 36.6 | lossless JPEG | RAW→RGBA8 half | 168.2 | 157.5 | **157.2** | 158.1 (GPU) | 2.8 / 3.5 / 3.0 / 1.2 |

Reading the numbers:

* **Packed RAW → RGBA8: the GPU wins 2.5× with download and 4× resident.** The whole
  47 MP pipeline is 5.8 ms of kernel time, against 34.5 ms on 20 CPU threads.
* **Raw u16 unpack: the GPU loses.** The CPU unpacks 47 MP in 2.3 ms; that is memory
  bandwidth on a 20-core machine. The GPU needs 6.4 ms, of which upload + download are
  5 ms. Even resident (3.4 ms) it doesn't pay. Auto never uses the GPU for raw outputs.
* **Entropy-coded files: the GPU only shaves the post-processing.** Lossless-JPEG
  decoding (~150–250 ms here, single-stream) dominates, and the GPU saves 9–15 ms
  (5–6 %).
* **Kernel times after long CPU-only phases are ~2× higher than steady state.** On the
  LJPEG files, develop of 36.6 MP takes 8.4 ms in the table but 4.2 ms when back-to-back.
  Apple's GPU clocks down while the CPU decodes. Discrete GPUs behave similarly.
* **Benchmarks were not run on a discrete GPU or under WebGPU.** On PCIe the transfer
  stages are bounded by bus bandwidth (~25 GB/s); expect RAW → RGBA8 *with download*
  to be close to break-even and resident outputs to win. The calibration measures this
  and Auto adapts.
* `Backend::Cpu` vs `Backend::CpuSimd` only changes the unpack; the CPU develop is
  the same multithreaded fused pass for both (`flashraw benchmark --backend cpu
  --output rgba8` gives 33 ms for the Q2, `--backend gpu` 17 ms and `--backend auto`
  14 ms; each of those CLI numbers includes per-process warm-up).

### Tiling (forced bands)

On the M1 Ultra, both the storage-binding limit and the buffer limit are 4.29 GB, so
no real frame needs tiling there. To measure what tiling costs, the bands were forced:
* `FLASHRAW_BENCH_BAND_MB` caps the binding size;
* `FLASHRAW_BENCH_TILED=1` caps the buffer size too, so resident outputs are tiled
  (one buffer per band).

Same command as above, median of 7, RAW→RGBA8 bilinear. Half-size behaves the same way
and is omitted.

| File | MP | Bands config | Bands | CPU ms | GPU ms (download) | GPU ms (resident) |
|---|---|---|---|---|---|---|
| Phase One IQ4 150MP (IIQ L 14) | 154.0 | natural (untiled) | 1 | 149.9 | 94.2 | 77.1 |
| | | 64 MB bindings, one output buffer | 10 | 149.7 | 82.8 | 74.0 |
| | | 64 MB, tiled output | 10 | 148.1 | 92.7 | 73.8 |
| | | 16 MB bindings, one output buffer | 37 | 144.3 | 88.4 | 81.3 |
| | | 16 MB, tiled output | 37 | 143.2 | 99.0 | 75.7 |
| Fujifilm GFX100S II (uncompressed) | 103.4 | natural (untiled) | 1 | 75.7 | 31.1 | 18.6 |
| | | 64 MB bindings, one output buffer | 7 | 75.8 | 31.6 | 14.6 |
| | | 64 MB, tiled output | 7 | 77.5 | 33.5 | 20.7 |
| | | 16 MB bindings, one output buffer | 25 | 76.7 | 31.8 | 15.1 |
| | | 16 MB, tiled output | 25 | 77.2 | 37.8 | 22.4 |
| Hasselblad X2D 100C (3FR) | 105.3 | natural (untiled) | 1 | 79.8 | 44.1 | 28.9 |
| | | 64 MB bindings, one output buffer | 7 | 81.5 | 38.3 | 27.6 |
| | | 64 MB, tiled output | 7 | 79.4 | 39.4 | 32.3 |
| | | 16 MB bindings, one output buffer | 25 | 80.6 | 42.6 | 33.9 |
| | | 16 MB, tiled output | 25 | 77.8 | 47.7 | 31.7 |

Two more large files at natural limits (no tiling), RAW→RGBA8:

| File | MP | Payload | CPU ms | GPU ms (download) | GPU ms (resident) |
|---|---|---|---|---|---|
| Sony ILCE-7RM5 uncompressed | 61.2 | packed 14-bit | 44.1 | 17.2 | 11.1 |
| Light L16 linear DNG | 64.6 | 3 planes, uncompressed | 51.5 | 32.0 | 24.8 |

Reading the numbers:

* **Banding costs little.** With one output buffer and sub-range bindings, 7–37 bands
  are within run-to-run noise of the untiled run, and sometimes faster. Two effects
  explain it: the upload of band N+1 overlaps the kernel of band N, and the input
  slots are band-sized instead of frame-sized.
* **Tiled outputs cost more to read back.** Separate per-band buffers add 2–8 ms to
  100–150 MP downloads (one map per tile), and the summed per-band kernel timestamps
  are higher. FlashRaw only tiles the output when it must, so prefer adapters or caps
  where `max_buffer_size` allows the single-buffer layouts.
* **Two of these files include a CPU decode in every column.**
  * The IQ4 payload is entropy-coded.
  * The 3FR payload is packed, but its black level is measured from masked pixels, so
    the CPU decodes it first.
  * The GFX100S II payload is unpacked on the GPU.
* **No discrete GPU was available to measure.** On a discrete GPU, each band uses the
  staging path: a mapped staging buffer plus a device copy. Overlapping the PCIe upload
  of band N+1 with the kernel of band N should matter more there than on unified
  memory, but this is unmeasured.

## What runs where

One table for every setting. "CPU fallback" runs the same settings on the CPU, so nothing is dropped
or downgraded to stay on the GPU; for a GPU-resident output (`Gpu*`), which has no CPU equivalent, the
decode fails instead. The code is `needs_cpu` in `crates/flashraw/src/gpu.rs`, which names the first
column's settings in the error and in `frame.stats.backend.gpu_fallback`.

| Setting | GPU | `Backend::Auto` / `Backend::Gpu`, host output | Resident output |
|---|---|---|---|
| Raw outputs (`raw-u16`, `raw-f32`, `normalized`) | only for packed payloads, and only when forced (transfer-bound; the CPU unpacks 47 MP in 2.3 ms) | `Auto`: CPU; `Backend::Gpu`: GPU for packed `raw-u16`, CPU otherwise | `GpuRawU16`, `GpuNormalizedF32`: the GPU unpacks |
| Bilinear, half-size, AHD, edge-aware demosaic (default smoothing) | yes | GPU | GPU |
| PPG, RCD demosaic | no | CPU | `NotAvailable` |
| Edge-aware smoothing level other than `auto` | no | CPU | `NotAvailable` |
| `Highlights::Clip`, `Neutral` | yes | GPU | GPU |
| `Highlights::Reconstruct` | yes (field built on the CPU) | GPU | GPU |
| `Highlights::Blend` | no | CPU | `NotAvailable` |
| `Reconstruct` with a lens correction, or of four-colour, camera-balanced data or tiny regions | no | CPU | `NotAvailable` |
| White balance modes other than as shot, user multipliers | no | CPU | `NotAvailable` |
| Luma and chroma noise reduction | yes | GPU | GPU |
| Chromatic aberration estimate | no | CPU | `NotAvailable` |
| Lens correction of one pass | yes | GPU | GPU |
| Lens correction of several passes, of a region, with noise reduction or a gain table map | no | CPU | `NotAvailable` |
| DNG camera profile | no | CPU | `NotAvailable` |
| Output ICC profile | no (built-in colour spaces only) | CPU | `InvalidArgument` |
| DNG pixel opcodes (gain maps, bad pixels, ...) | no | CPU | required ones `NotAvailable`, optional ones skipped and reported pending |
| Required single warp or vignette in list 3 | yes (in the lens kernel) | GPU | GPU |
| Four-colour and staggered sensors | no | CPU | `NotAvailable` |
| Frames under 2 MP | (overheads dominate) | `Auto`: CPU | GPU |
| Software adapters | refused unless `allow_software_gpu` | `Auto` never uses one | `GpuUnavailable` unless allowed |

`Backend::Auto` choosing the CPU is not a fallback and records no reason. A forced `Backend::Gpu`
that the table sends to the CPU decodes there and says so: `frame.stats.backend.decode` starts with
`CPU`, `gpu_adapter` is empty and `gpu_fallback` names the settings that only the CPU develops (CLI
`--profile`, JavaScript `stats.backend.gpuFallback`, Python `stats.backend.gpu_fallback`). A lost or
hung device is recorded the same way.

## Limitations

* **Rendering scope:** the blend highlight mode, highlight reconstruction with a lens correction,
  the PPG and RCD demosaics, the white balance modes, the chromatic aberration correction and DNG camera profiles run on the
  CPU only. Lens correction runs on the GPU for single-pass plans
  ([design](design/lens-correction.md#resampling-and-performance)); of a region, with noise reduction
  or a gain table map, or with DNG pixel opcodes between the lens operations it uses the CPU.
  `FlashRaw::lens_sampling_grid` returns the source positions for a shader of your own.
* **Interop requires a shared device:** outputs live on the device of the context that
  produced them. Use `GpuContext::from_device` for zero-copy interop with your own
  device.
* **Buffer-size limits:** frames beyond the adapter's binding/buffer limits are tiled
  (see Tiling).
  * Only a band row larger than the binding budget is rejected
    (`Error::LimitExceeded`); that would take a row of about 1 GB.
  * Indices are 32-bit *per band*, so one band uploads at most 4 GB. Whole frames have
    no such limit.
  * `GpuImage::to_texture` is still bounded by `max_texture_dimension_2d`.
* **Tiled outputs are row or column bands only** (no 2-D tiles): a band spans the full
  width of the output, or the full height for rotated RGBA8.
* **Half-size mono:** for half-size develop of single-plane non-CFA images, the GPU
  returns the grey average. The CPU reference currently returns black (it averages a
  channel it never accumulates), so that case is excluded from equivalence tests.
  2-plane images also differ in half-size.
* **Synchronous decode in the browser:** sync `decode()` cannot use the GPU in the
  browser.
* **No CI GPU:** the Linux CI machine has no graphics card; its GPU tests run on Mesa
  lavapipe where installed (they allow the software adapter) and skip otherwise. The macOS run
  exercises a real GPU.
