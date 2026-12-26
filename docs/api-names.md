# Names across the bindings

The same options carry different spellings in Rust, the command line, Python, JavaScript and C.
Parsers accept the aliases listed; the canonical name is the first one. Each row was checked against
`crates/flashraw/src/options.rs` (`parse` / `name`), the CLI `--help`, `python/flashraw/__init__.py`,
`npm/src/index.d.ts` and `crates/flashraw-capi/include/flashraw.h`.

## Values

| Concept | Rust | CLI | Python | JavaScript | C |
|---|---|---|---|---|---|
| Backend: automatic | `Backend::Auto` | `auto` | `"auto"` | `'auto'` | `FLASHRAW_BACKEND_AUTO` |
| Backend: scalar CPU | `Backend::Cpu` (`"cpu"`, alias `scalar`) | `cpu` | `"cpu"` | `'cpu'` (alias `'scalar'`) | `FLASHRAW_BACKEND_CPU` |
| Backend: CPU with SIMD unpack kernels | `Backend::CpuSimd` (`"simd"`, alias `cpu-simd`) | `simd` | `"simd"` | `'cpu-simd'` (alias `'simd'`) | `FLASHRAW_BACKEND_CPU_SIMD` |
| Backend: GPU | `Backend::Gpu` (`"gpu"`, alias `webgpu`) | `gpu` | `"gpu"` | `'gpu'` (alias `'webgpu'`) | `FLASHRAW_BACKEND_GPU` |
| Demosaic: 2x2 binning, half resolution | `Demosaic::HalfSize` (`"half-size"`, aliases `half`, `halfsize`) | `half` (also `half-size`) | `"half-size"` | `'half-size'` | `FLASHRAW_DEMOSAIC_HALF_SIZE` |
| Chromatic aberration correction (Bayer, CPU only): off (default) / on | `DecodeOptions::chromatic_aberration: bool` | `--chromatic-aberration` | `chromatic_aberration=False` / `True` | `chromaticAberration: false` / `true` | `chromatic_aberration` (`flashraw_decode_options`) |
| White balance: as shot (default) / refine the camera's over the near-neutral areas / daylight D65 (CPU only) | `WhiteBalanceMode::AsShot` / `Auto` / `Daylight` (`"as-shot"`, `"auto"`, `"daylight"`) | `--white-balance as-shot\|auto\|daylight` | `white_balance="as-shot"` / `"auto"` / `"daylight"` | `whiteBalance: 'as-shot'` / `'auto'` / `'daylight'` | `FLASHRAW_WHITE_BALANCE_AS_SHOT` / `_AUTO` / `_DAYLIGHT` (`flashraw_decode_options.white_balance`) |
| White balance multipliers R, G, B (replace the mode; CPU only) | `DecodeOptions::white_balance_multipliers: Option<[f32; 3]>` | `--wb-multipliers R,G,B` | `white_balance_multipliers=(r, g, b)` | `whiteBalanceMultipliers: [r, g, b]` | `white_balance_multipliers[3]` (all zero: unset) |
| Why a white balance setting was not followed (the camera's was kept) | `RawFrame::white_balance_ignored` | stderr, `white_balance_ignored` with `--json` | `Frame.white_balance_ignored` | `frame.whiteBalanceIgnored` | `white_balance_ignored` in `flashraw_frame_json()` |
| Lens correction from the file's calibration (RGB outputs): off (default) / on | `DecodeOptions::lens_correction: Option<LensCorrectionOptions>` | `--lens-correction[=distortion,ca,vignetting]` | `lens_correction=True` or `LensCorrection(...)` | `lensCorrection: true` or `{ ... }` | `lens_correction` = `FLASHRAW_LENS_*` flags |
| Lens correction and the camera's own settings: on (default: correct what is asked for) / camera (only what the camera corrected) / off | `LensPolicy::On` / `Camera` / `Off` | `--lens-policy on\|camera\|off` | `policy="on"` | `policy: 'on'` | `lens_policy` = `FLASHRAW_LENS_POLICY_*` |
| Lens correction output area: preserve (default) / auto / expand | `LensCrop::PreserveCanvas` / `AutoCrop` / `ExpandCanvas` | `--lens-crop preserve\|auto\|expand` | `crop="preserve"` | `crop: 'preserve'` | `lens_crop` = `FLASHRAW_LENS_CROP_*` |
| Lens correction resampling: bicubic (default) / bilinear / lanczos3 | `Resampling::Bicubic` / `Bilinear` / `Lanczos3` | `--lens-resampling` | `resampling="bicubic"` | `resampling: 'bicubic'` | `lens_resampling` = `FLASHRAW_LENS_RESAMPLING_*` |
| Lens correction strengths (0 to 2, default 1) | `distortion_strength`, `chromatic_aberration_strength`, `vignetting_strength` | `--lens-strength D,CA,V` | same as Rust | `distortionStrength`, `chromaticAberrationStrength`, `vignettingStrength` | `lens_distortion_strength`, `lens_aberration_strength`, `lens_vignetting_strength` |
| Edge-aware smoothing: auto (default) / off / low / medium / high (not auto: CPU only) | `DecodeOptions::noise_reduction: NoiseReduction` | `--noise-reduction auto\|off\|low\|medium\|high` | `noise_reduction="auto"` | `noiseReduction: 'auto'` | `FLASHRAW_NOISE_REDUCTION_*` (`flashraw_decode_options.noise_reduction`) |
| Luma and chroma noise reduction of RGB outputs, 0 (default, none) to 1 | `DecodeOptions::luma_noise_reduction: f32`, `chroma_noise_reduction: f32` | `--luma-noise-reduction 0.5`, `--chroma-noise-reduction 0.5` | `luma_noise_reduction=0.5`, `chroma_noise_reduction=0.5` | `lumaNoiseReduction: 0.5`, `chromaNoiseReduction: 0.5` | `luma_noise_reduction`, `chroma_noise_reduction` (`float`, `flashraw_decode_options`) |
| DNG camera profile (CPU only): none (default) / a `.dcp` file / the one embedded in the DNG | `DecodeOptions::camera_profile: Option<CameraProfile>` (`CameraProfile::from_dcp`, `FlashRaw::embedded_camera_profile`) | `--camera-profile FILE.dcp` / `--camera-profile embedded` | `camera_profile=bytes_or_path` / `"embedded"` | `cameraProfile: Uint8Array` / `'embedded'` | `camera_profile` + `camera_profile_len` / `camera_profile_embedded` (`flashraw_decode_options`) |
| Tone of the display outputs: auto (default: standard on `rgba8`/`rgb16`) / standard (camera brightness offset and an S-curve) / none | `DecodeOptions::tone: Tone` (`Tone::Auto` / `Standard` / `Linear`) | `--tone auto\|standard\|linear` | `tone="auto"` / `"standard"` / `"linear"` | `tone: 'auto'` / `'standard'` / `'linear'` | `FLASHRAW_TONE_AUTO` / `_STANDARD` / `_LINEAR` |
| Highlights: auto (default, today clip) / clip / fade clipped pixels to white / also keep the colour of pixels above white / rebuild clipped channels (blend: CPU only) | `Highlights::Auto` / `Clip` / `Neutral` / `Blend` / `Reconstruct` | `--highlights auto\|clip\|neutral\|blend\|reconstruct` | `highlights="auto"` / ... | `highlights: 'auto'` / ... | `FLASHRAW_HIGHLIGHTS_AUTO` / `_CLIP` / `_NEUTRAL` / `_BLEND` / `_RECONSTRUCT` |
| Demosaic: edge-aware (Bayer, X-Trans; CPU and GPU) | `Demosaic::EdgeAware` (`"edge-aware"`, alias `edgeaware`) | `edge-aware` | `"edge-aware"` | `'edge-aware'` | `FLASHRAW_DEMOSAIC_EDGE_AWARE` |
| Demosaic: homogeneity-directed (Bayer; other sensors edge-aware where available) | `Demosaic::Ahd` (`"ahd"`) | `ahd` | `"ahd"` | `'ahd'` | `FLASHRAW_DEMOSAIC_AHD` |
| Demosaic: best validated for the sensor, the default (AHD on Bayer, edge-aware on X-Trans, else bilinear) | `Demosaic::Auto` (`"auto"`) | `auto` | `"auto"` | `'auto'` | `FLASHRAW_DEMOSAIC_AUTO` |
| Demosaic: patterned pixel grouping (Bayer only, else an error; CPU only) | `Demosaic::Ppg` (`"ppg"`) | `ppg` | `"ppg"` | `'ppg'` | `FLASHRAW_DEMOSAIC_PPG` |
| Demosaic: ratio-corrected, experimental (Bayer only, else an error; CPU only) | `Demosaic::Rcd` (`"rcd"`) | `rcd` | `"rcd"` | `'rcd'` | `FLASHRAW_DEMOSAIC_RCD` |
| Demosaic: bilinear | `Demosaic::Bilinear` | `bilinear` | `"bilinear"` | `'bilinear'` | `FLASHRAW_DEMOSAIC_BILINEAR` |
| Output: sensor samples as stored | `OutputFormat::RawU16` (`"raw-u16"`, aliases `raw`, `u16`) | `raw-u16` | `"raw-u16"` | `'raw-u16'` | `FLASHRAW_OUTPUT_RAW_U16` |
| Output: sensor samples as f32 | `RawF32` (`"raw-f32"`) | `raw-f32` | `"raw-f32"` | `'raw-f32'` | `FLASHRAW_OUTPUT_RAW_F32` |
| Output: black-subtracted, white-normalised f32 | `NormalizedF32` (`"normalized"`) | `normalized` | `"normalized"` | `'normalized'` | `FLASHRAW_OUTPUT_NORMALIZED_F32` |
| Output: linear RGB f32 | `LinearRgbF32` (`"linear-rgb"`, aliases `linear-rgb-f32`, `rgb-f32`) | `linear-rgb` | `"linear-rgb"` | `'linear-rgb'` | `FLASHRAW_OUTPUT_LINEAR_RGB_F32` |
| Output: linear RGB 16-bit integers | `LinearRgb16` (`"linear-rgb16"`) | `linear-rgb16` | `"linear-rgb16"` | `'linear-rgb16'` | `FLASHRAW_OUTPUT_LINEAR_RGB16` |
| Output: linear RGB half floats | `LinearRgbF16` (`"linear-rgb-f16"`) | `linear-rgb-f16` | `"linear-rgb-f16"` | `'linear-rgb-f16'`, or `'linear-rgb'` with `sampleType: 'f16'` | `FLASHRAW_OUTPUT_LINEAR_RGB_F16` |
| Output: display sRGB 8-bit RGBA | `Rgba8` (`"rgba8"`, aliases `rgba`, `imagedata`) | `rgba8` | `"rgba8"` | `'rgba8'` | `FLASHRAW_OUTPUT_RGBA8` |
| Output: display sRGB 16-bit RGB | `Rgb16` (`"rgb16"`, aliases `srgb16`, `rgb-u16`) | `rgb16` | `"rgb16"` | `'rgb16'` | `FLASHRAW_OUTPUT_RGB16` |
| Output: GPU-resident | `GpuRawU16`, `GpuNormalizedF32`, `GpuLinearRgbF32`, `GpuRgba8` | - | - | `'gpu-raw-u16'`, `'gpu-normalized'`, `'gpu-linear-rgb'`, `'gpu-rgba8'` | - |
| Corruption policy | `CorruptionPolicy::Recover` / `Strict` | `--strict` (recover by default) | `corruption_policy="recover"` / `"strict"` | `corruptionPolicy: 'recover' \| 'strict'` | field of `flashraw_decode_options` |

`Backend::CpuSimd` differs from `Backend::Cpu` only in the unpack kernels (SSSE3/SSE4.1 on x86-64, NEON on
aarch64, SIMD128 on WebAssembly); the rest of the develop pipeline is the same compiled code.

## Options

| Concept | Rust (`DecodeOptions`) | CLI | Python (`decode`) | JavaScript (`decode`) |
|---|---|---|---|---|
| Output format | `output` | `--output` | `output` (first argument) | `output` |
| Backend | `backend` | `--backend` | `backend` | `backend` (+ `fallback: 'cpu' \| 'error'`) |
| Threads | `threads: Option<usize>` (`None` = all cores) | `--threads` | `threads` (`None` = all cores) | `init({ threads })`, not per decode |
| Region | `region: Option<Rect>` or `decode_region` | `--region x,y,w,h` | `region=` or `decode_region` | `region` |
| Tile | `decode_tile(index, opts)` | `--tile N` | `decode_tile(index)` | `decodeTile(index)` |
| Crop RGB outputs | `crop: bool` | (always cropped) | `crop=True \| "active"` (`"active"` is Python/JS only) | `crop: true \| 'active'` |
| Output (required: there is no default) | `DecodeOptions::new(OutputFormat)` | `--output` | first argument of `decode` | `output` | `output` (`FLASHRAW_OUTPUT_UNSPECIFIED` until set) |
| Tone hint of linear frames (exposure and curve the photo would use) | `RawFrame::tone_hint` | - | `frame.tone_hint` | `frame.toneHint` | `flashraw_frame_tone_hint()` |
| DNG opcodes | `apply_opcodes` | `--no-opcodes` | `apply_opcodes` | `applyOpcodes` |
| DNG gain table map on linear float outputs | `apply_gain_table_map` | `--gain-table-map` | `apply_gain_table_map` | `applyGainTableMap` |
| Gain table map and tone curve data | `metadata().dng.gain_table_map`, `.camera_profile.tone_curve` | `info` (shape only) | `metadata.dng.gain_table_map`, `.profile.tone_curve_points`, `raw.gain_table_map()` | `metadata.dng.gainTableMap`, `.profile.toneCurvePoints`, `await raw.gainTableMap()` |
| EXIF as a standalone TIFF stream, XMP packet | `FlashRaw::exif_bytes()`, `FlashRaw::xmp_bytes()` (`Option<&[u8]>`) | `flashraw exif FILE OUT`, `flashraw xmp FILE OUT` | `raw.exif_bytes`, `raw.xmp_bytes` (`bytes` or `None`) | `await raw.exifBytes()`, `await raw.xmpBytes()` (`Uint8Array` or `null`) |
| X3F sensor planes as stored; whole CAMF block | `FlashRaw::foveon_sensor()`, `FlashRaw::camf()`; open option `camf` | - | `raw.foveon_sensor()`, `raw.camf()`; `open(camf=)` | `await raw.foveonSensor()`, `await raw.camf()`; `open(_, { camf })` |
| Preview fallback | `preview_fallback` | `--preview-fallback` | `preview_fallback` | `previewFallback` |
| Cancel a decode | `cancel: Option<CancelToken>`, `Error::Cancelled` | (none) | `cancel=CancelToken()`, `CancelledError` | `signal` (an `AbortSignal`, worker pool only) |
| Colour space | `color_space: ColorSpace` | `--color-space` | `color_space` | `colorSpace` |
| ICC profile | `output_profile`, `RenderingIntent`, black point compensation | `--output-profile`, `--intent`, `--bpc` | `output_profile`, `intent`, `black_point_compensation` | `outputProfile`, `intent`, `blackPointCompensation` |
| Exposure, black and white point | `exposure`, `black_point`, `white_point` | `--exposure`, `--black-point`, `--white-point` | `exposure`, `black_point`, `white_point` | `exposure`, `blackPoint`, `whitePoint` |
| Limits | `Limits` (`max_samples` of sensor data, `max_dimension`, `max_output_pixels`, `max_memory`) | `--max-samples`, `--max-output-pixels`, `--max-memory` | `open(..., max_samples=, max_dimension=, max_output_pixels=, max_memory=)` | `open(input, { limits: { maxSamples, maxDimension, maxOutputPixels, maxMemory } })` |

Colour space names: `srgb`, `display-p3`, `adobe-rgb`, `prophoto`, `rec2020` in every binding (JavaScript also
accepts aliases such as `p3`, `romm`). Rendering intents: `perceptual`, `relative`, `saturation`, `absolute`.

## Words

| Thing | Rust | Python | JavaScript | C |
|---|---|---|---|---|
| An opened file | `FlashRaw` | `RawFile` (`flashraw.open`) | `FlashRaw` | `flashraw_file` |
| A decoded image | `RawFrame` | `Frame` | `DecodedFrame` (`GpuFrame` for GPU outputs) | `flashraw_frame` |
| Camera name | `metadata().camera()` returns a string | `metadata.camera.name` | `metadata.camera.name` (an object with `make`, `model`, `name`) | metadata accessors |
