// Type definitions for the `flashraw` npm package.

// ---------------------------------------------------------------------------------- inputs

/** Anything FlashRaw can read: bytes (copied once into WASM memory), a Blob/File (streamed),
 * or — in Node.js — a file path / file: URL. */
export type RawInput = ArrayBuffer | SharedArrayBuffer | ArrayBufferView | Blob | string | URL;

export interface InitOptions {
  /** Force the SIMD (`true`) or scalar fallback (`false`) binary. Default: runtime detection. */
  simd?: boolean;
  /** Directory URL holding `flashraw_simd.wasm` / `flashraw.wasm` (e.g. a CDN path). */
  baseUrl?: string | URL;
  /** Explicit module source: bytes, a compiled `WebAssembly.Module`, a `Response`, or a URL.
   * It must match the selected build (pass `threads: false` for a single-threaded binary,
   * `gpu: true` for the WebGPU binary). */
  wasm?: BufferSource | WebAssembly.Module | Response | Promise<Response> | URL | string;
  /**
   * Multithreaded build: `true`/`'auto'` (default: when cross-origin isolated in browsers, always
   * in Node.js; falls back to single-threaded otherwise), `false` (single-threaded), or a thread
   * count. Node.js: `FLASHRAW_WASM_THREADS`.
   */
  threads?: boolean | number | 'auto';
  /** Load the WebGPU build (`flashraw_simd_gpu.wasm`; single-threaded). Default false. */
  gpu?: boolean;
  /** Custom URL of `thread-worker.browser.js` / `thread-worker.node.js` (threads). */
  threadWorkerUrl?: string | URL;
  /**
   * JPEG XL DNG support (DNG 1.7 compression 52546), which lives in separate, larger binaries
   * (`flashraw_simd_jxl.wasm`, `flashraw_simd_threads_jxl.wasm`):
   * - `'auto'` (default): load the small build; the first decode of a JPEG XL DNG loads the
   *   matching JPEG XL variant (once) and decodes that file with it. Other files never load it.
   * - `'always'`: load the JPEG XL variant of the selected build up front, instead of the small one.
   * - `'never'`: never load it; decoding a JPEG XL DNG throws `UnsupportedCompressionError`.
   * Requires the SIMD build. Node.js: `FLASHRAW_WASM_JPEGXL`.
   */
  jpegxl?: JpegXlMode;
  /** Explicit module source of the JPEG XL variant (like `wasm`; must match the threaded or
   * single-threaded selection). */
  jpegxlWasm?: BufferSource | WebAssembly.Module | Response | Promise<Response> | URL | string;
}

export type JpegXlMode = 'auto' | 'always' | 'never';

export interface BuildInfo {
  version: string;
  /** Whether the loaded binary was compiled with SIMD128. */
  simd: boolean;
  simdLevel: string;
  /** Whether the binary includes the WebGPU backend. */
  gpu: boolean;
  gpuAvailable: boolean;
  /** Whether the loaded binary is the multithreaded build. */
  threads: boolean;
  /** Whether the loaded binary includes the JPEG XL codec (`jpegxl: 'always'`). */
  jpegxl: boolean;
  jpegxlMode: JpegXlMode;
  /** Why JPEG XL DNGs cannot be decoded (null when they can, loading the variant if needed). */
  jpegxlReason: string | null;
  /** Worker threads started (0 when single-threaded). */
  threadCount: number;
  maxSamples: number;
  /** SIMD128 (`simd`) or scalar (`fallback`) code. */
  variant: 'simd' | 'fallback';
  /** The binary in use. */
  binary: WasmBinary;
  simdSupported: boolean;
  /** Why the scalar binary is used. */
  fallbackReason: string | null;
  /** Why the multithreaded build is not used (null when it is). */
  threadsReason: string | null;
  /** Why the WebGPU build requested with `gpu: true` could not be loaded. */
  gpuReason: string | null;
  initMs: number;
}

/** `simd`: flashraw_simd.wasm, `fallback`: flashraw.wasm, `threads`: flashraw_simd_threads.wasm,
 * `gpu`: flashraw_simd_gpu.wasm, `simd-jxl`: flashraw_simd_jxl.wasm, `threads-jxl`:
 * flashraw_simd_threads_jxl.wasm. */
export type WasmBinary = 'simd' | 'fallback' | 'threads' | 'gpu' | 'simd-jxl' | 'threads-jxl';

export interface Limits {
  /** Maximum width*height*channels of a decoded image (default 400M on WASM). */
  maxSamples?: number;
  /** Maximum width or height (default 65535). */
  maxDimension?: number;
  /** Maximum pixels of a decode's result (default: no limit of its own). */
  maxOutputPixels?: number;
  /** Maximum estimated working memory of a decode in bytes (default: no limit). */
  maxMemory?: number;
}

/** One layer of a Sigma X3F sensor as stored: `stride * height` samples. */
export interface FoveonPlane {
  layer: 'bottom' | 'middle' | 'top';
  width: number;
  height: number;
  stride: number;
  /** `Uint16Array` for the difference codings, `Int16Array` (running sums) for Huffman. */
  data: Uint16Array | Int16Array;
}

export interface FoveonSensor {
  coding: 'huffman' | 'packed' | 'true' | 'quattro';
  frameWidth: number;
  frameHeight: number;
  /** Bottom, middle, top: without repairs, offsets, gains or replication. */
  planes: [FoveonPlane, FoveonPlane, FoveonPlane];
}

export interface CamfMatrix {
  element: 'i16' | 'i32' | 'u32' | 'f32' | 'u8' | 'u16';
  shape: number[];
  dimNames: string[];
  data: Int16Array | Int32Array | Uint32Array | Float32Array | Uint8Array | Uint16Array;
}

export interface CamfEntry {
  name: string;
  kind: 'text' | 'properties' | 'matrix' | 'binary' | 'unknown';
  version: number;
  /** The whole entry within `CamfDocument.data`. */
  offset: number;
  size: number;
  valueOffset: number;
  value: string | [string, string][] | CamfMatrix | Uint8Array | null;
}

/** The complete CAMF calibration block of an X3F file. */
export interface CamfDocument {
  compression: number;
  version: number;
  header: number[];
  data: Uint8Array;
  warnings: string[];
  entries: CamfEntry[];
}

export interface OpenOptions {
  limits?: Limits;
  /** X3F: how much of the CAMF block to read (default `'essential'`). */
  camf?: 'essential' | 'none' | 'full';
  /** X3F: fail on a damaged CAMF block. */
  strictCamf?: boolean;
  /** Options for the implicit `init()` (only honoured by the first initialisation). */
  init?: InitOptions;
}

// ------------------------------------------------------------------------------- metadata

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type CfaLetter = 'R' | 'G' | 'B' | 'C' | 'M' | 'Y' | 'W' | 'E';

export interface CfaInfo {
  /** Row-major pattern, e.g. "RGGB" or a 36-letter X-Trans pattern. Anchored at buffer (0,0). */
  pattern: string;
  width: number;
  height: number;
  colors: CfaLetter[];
}

export type SensorLayout = 'bayer' | 'x-trans' | 'quad-bayer' | 'other-cfa' | 'monochrome' | 'linear' | 'foveon';

export interface BlackLevel {
  /** Repeat pattern size; `values` has rows*cols*samples entries, anchored at buffer (0,0). */
  rows: number;
  cols: number;
  samples: number;
  values: number[];
  mean: number;
  /** Per-row additive deltas (DNG BlackLevelDeltaV). */
  rowDeltas?: number[];
  /** Per-column additive deltas (DNG BlackLevelDeltaH). */
  colDeltas?: number[];
}

export interface ColorMatrix {
  /** EXIF LightSource / DNG CalibrationIlluminant code (21 = D65, 17 = Standard A, ...). */
  illuminant: number;
  /** Correlated colour temperature of the illuminant (K), when known. */
  temperature: number | null;
  rows: number;
  /** Row-major `rows x 3` values. */
  values: number[];
}

export interface ColorMatrices {
  /** XYZ → camera matrices (DNG ColorMatrix1/2/3 or camera database). */
  color: ColorMatrix[];
  /** Camera → XYZ(D50) (DNG ForwardMatrix). */
  forward: ColorMatrix[];
  /** DNG CameraCalibration. */
  calibration: ColorMatrix[];
  analogBalance: number[];
  source: 'file' | 'camera-db' | 'none';
}

/** EXIF orientation code: 1 = normal, 3 = 180°, 6 = 90° CW, 8 = 270° CW, 2/4/5/7 = mirrored. */
export type Orientation = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8;

/** Which record `RawMetadata.orientation` was taken from. */
export type OrientationSource = 'exif' | 'maker-note' | 'camera-profile' | 'default';

/** How a camera's standard and vendor orientation records are combined (from the camera database). */
export type OrientationPolicy =
  | 'exif-only'
  | 'makernote-preferred'
  | 'makernote-when-exif-normal'
  | 'canon-auto-rotate-aware';

/** The orientation records found in the file and how `orientation` was resolved from them. */
export interface OrientationInfo {
  /** Standard TIFF/EXIF Orientation; `null` when missing or invalid (e.g. 0). */
  exif: Orientation | null;
  /** Vendor record: MakerNote (Canon CameraOrientation, Nikon edit rotation) or the EXIF of the camera's own embedded JPEG (Kodak). */
  makerNote: Orientation | null;
  /** Camera Auto Rotate setting (`true` = on), when recorded. */
  autoRotate: boolean | null;
  /** The orientation to apply; equal to `RawMetadata.orientation`. */
  resolved: Orientation;
  source: OrientationSource;
  policy: OrientationPolicy;
}

export type PreviewKind = 'thumbnail' | 'preview' | 'full-size';
export type PreviewEncoding = 'jpeg' | 'rgb8' | 'ycbcr422' | 'jpeg-xl' | 'heif';

export interface PreviewDescriptor {
  index: number;
  kind: PreviewKind;
  encoding: PreviewEncoding;
  /** `image/jpeg`, `image/jxl`, `image/heif`, or `application/x-flashraw-rgb8` for raw RGB. */
  mimeType: string;
  width: number;
  height: number;
  byteLength: number;
  /** Byte offset inside the RAW file. */
  offset: number;
  /**
   * Orientation to apply to this preview's stored pixels, resolved independently of the RAW
   * image (a preview with its own EXIF orientation, or one already rendered rotated, differs).
   */
  orientation: Orientation;
}

export interface CameraInfo {
  /** Human-friendly "Make Model" using canonical names. */
  name: string;
  make: string;
  model: string;
  canonicalMake: string;
  canonicalModel: string;
  uniqueModel: string | null;
  serial: string | null;
  firmware: string | null;
}

export interface LensInfo {
  make: string | null;
  model: string | null;
  serial: string | null;
  /** Min/max focal length (mm). */
  focalRange: [number, number] | null;
  /** Max aperture at min/max focal length. */
  apertureRange: [number, number] | null;
}

export interface ExposureInfo {
  iso: number | null;
  /** Seconds. */
  exposureTime: number | null;
  fNumber: number | null;
  /** mm. */
  focalLength: number | null;
  focalLength35mm: number | null;
  exposureBias: number | null;
  flash: number | null;
  meteringMode: number | null;
  exposureProgram: number | null;
}

export interface GpsInfo {
  latitude: number | null;
  longitude: number | null;
  altitude: number | null;
  timestamp: string | null;
}

export type RawFormatName =
  | 'DNG' | 'CR2' | 'CR3' | 'CRW' | 'NEF' | 'NRW' | 'ARW' | 'SR2' | 'SRF' | 'RAF' | 'RW2' | 'ORF' | 'PEF'
  | 'IIQ' | 'MOS' | '3FR' | 'FFF' | 'MRW' | 'SRW' | 'X3F' | 'KDC' | 'DCR' | 'DCS' | 'ERF' | 'MEF' | 'MDC'
  | 'RAW' | 'ARI' | 'other';

/** Normalised metadata, available right after `open()` without decoding pixels. */
export interface RawMetadata {
  format: RawFormatName;
  camera: CameraInfo;
  software: string | null;
  artist: string | null;
  copyright: string | null;
  lens: LensInfo;
  exposure: ExposureInfo;
  /** `YYYY-MM-DDTHH:MM:SS[.sss][±HH:MM]` when available. */
  captureTime: string | null;
  gps: GpsInfo | null;
  /** Orientation to apply to the RAW image (resolved; see `orientationInfo`). */
  orientation: Orientation;
  /** Standard and vendor orientation records and how `orientation` was chosen. */
  orientationInfo: OrientationInfo;
  /** Image size after the default crop. */
  width: number;
  height: number;
  /** Full sensor buffer size (incl. masked borders). */
  rawWidth: number;
  rawHeight: number;
  bitsPerSample: number;
  /** Payload compression, e.g. "uncompressed", "lossless-jpeg", "canon-crx". */
  compression: string;
  /** e.g. "1.4.0.0" for DNG files. */
  dngVersion: string | null;
  cfa: CfaInfo | null;
  layout: SensorLayout;
  blackLevel: BlackLevel;
  /** Saturation per channel. */
  whiteLevel: number[];
  /** As-shot multipliers [R, G, B, G2], normalised to G = 1. */
  whiteBalance: [number, number, number, number] | null;
  /** True when the camera already applied `whiteBalance` to the samples (Sony lossless YCbCr
   * M/S, Nikon sNEF): RGB outputs develop with unit multipliers; do not apply it again. */
  whiteBalanceApplied: boolean;
  colorMatrices: ColorMatrices;
  previews: PreviewDescriptor[];
  /** Vendor-specific extras (mode names, quality, crop mode, ...). */
  extra: Record<string, string>;
  /** DNG rendering hints FlashRaw does not apply itself; `null` for non-DNG files. */
  dng: DngExtras | null;
  /** DNG opcode lists with parameters, known before decoding (`[]` when there are none). */
  opcodes: OpcodeInfo[];
}

/** DNG camera-profile tags (presence and table sizes; the tables are not decoded). */
export interface DngProfileInfo {
  name: string | null;
  embedPolicy: number | null;
  /** ProfileHueSatMapDims `[hue, sat, val]` when HueSatMap data exists. */
  hueSatMapDims: [number, number, number] | null;
  /** Number of ProfileHueSatMapData tables: 0, 1, 2 (or 3 with DNG 1.6 triple illuminant). */
  hueSatMapCount: number;
  /** ProfileLookTableDims `[hue, sat, val]` when ProfileLookTableData exists. */
  lookTableDims: [number, number, number] | null;
  /** ProfileToneCurve present. */
  toneCurve: boolean;
  /** The `[input, output]` points of ProfileToneCurve. */
  toneCurvePoints: [number, number][] | null;
  /** BaselineExposureOffset (stops). */
  baselineExposureOffset: number | null;
}

/** DNG rendering hints from IFD0 / the raw IFD. */
export interface DngExtras {
  /** BaselineExposure in stops (signed). */
  baselineExposure: number | null;
  baselineNoise: number | null;
  baselineSharpness: number | null;
  /** LinearResponseLimit (fraction of white where the sensor stops being linear). */
  linearResponseLimit: number | null;
  /** AsShotNeutral as stored (camera RGB of the neutral). */
  asShotNeutral: number[] | null;
  /** AsShotWhiteXY chromaticity (used instead of AsShotNeutral by some writers). */
  asShotWhiteXY: [number, number] | null;
  /** DefaultUserCrop as fractions of the default-cropped image: top, left, bottom, right. */
  defaultUserCrop: [number, number, number, number] | null;
  /** DefaultScale (horizontal, vertical). */
  defaultScale: [number, number] | null;
  /** NoiseProfile: (scale, offset) pairs per plane. */
  noiseProfile: number[] | null;
  profile: DngProfileInfo;
  /** The DNG gain table map; its gains are `FlashRaw.gainTableMap()`. */
  gainTableMap: GainTableMapInfo | null;
}

/**
 * Shape and placement of a DNG gain table map (`ProfileGainTableMap`, `ProfileGainTableMap2`):
 * `pointsV * pointsH` tables of `pointsN` entries, placed at `origin + i * spacing` (fractions of
 * the active area), indexed by `inputWeights` applied to `(R, G, B, min, max)` in linear
 * ProPhoto RGB after the baseline exposure, raised to `gamma`.
 */
export interface GainTableMapInfo {
  pointsV: number;
  pointsH: number;
  pointsN: number;
  spacingV: number;
  spacingH: number;
  originV: number;
  originH: number;
  inputWeights: [number, number, number, number, number];
  gamma: number;
  /** 1 (`ProfileGainTableMap`) or 2. */
  version: 1 | 2;
}

/** What one decode did with one DNG opcode (`frame.opcodeStatus`). */
export interface OpcodeStatus {
  list: 1 | 2 | 3;
  /** Position in the list. */
  index: number;
  id: number;
  name: string;
  optional: boolean;
  previewSkippable: boolean;
  /**
   * `'pending'`: still to be applied by whoever continues from the frame (the output stops before
   * the opcode's stage, or `applyOpcodes: false`). `'skipped'`: optional, and not asked for or not
   * possible.
   */
  state: 'applied' | 'pending' | 'skipped';
  /** Why it was not applied; empty when it was. */
  reason: string;
}

/** One DNG opcode (OpcodeList1/2/3). */
export interface OpcodeInfo {
  list: 1 | 2 | 3;
  /** DNG opcode id (1 = WarpRectilinear ... 13 = ScalePerColumn). */
  id: number;
  /** e.g. 'WarpRectilinear', 'FixVignetteRadial', 'GainMap'; unknown ids are 'Opcode<id>'. */
  name: string;
  optional: boolean;
  previewOnly: boolean;
  /**
   * Whether a developed decode with default settings applies it: opcodes the file requires and
   * optional pixel opcodes are, optional warps only with `lensCorrection`. Lists 1 and 2 apply to
   * `normalized` and RGB outputs, list 3 to RGB outputs; `frame.opcodeStatus` says what one
   * decode did.
   */
  applied: boolean;
  /** Decoded parameters for the opcodes an editor implements itself, else null. */
  params: WarpRectilinearParams | FixVignetteRadialParams | null;
}

/** Lens distortion / lateral CA model (DNG §6.2.1); `center` in relative image coordinates. */
export interface WarpRectilinearParams {
  kind: 'WarpRectilinear';
  /** One entry per plane (1 = all planes, else R, G, B). */
  planes: { kr: [number, number, number, number]; kt: [number, number] }[];
  center: [number, number];
}

/** Radial vignette gain `1 + k0 r^2 + ... + k4 r^10` (DNG §6.2.3). */
export interface FixVignetteRadialParams {
  kind: 'FixVignetteRadial';
  k: [number, number, number, number, number];
  center: [number, number];
}

/** Geometry and calibration of the sensor buffer (known before decoding). */
export interface FrameInfo {
  width: number;
  height: number;
  channels: number;
  bitsPerSample: number;
  sampleFormat: 'u16' | 'f32';
  cfa: CfaInfo | null;
  layout: SensorLayout;
  activeArea: Rect;
  crop: Rect;
  maskedAreas: Rect[];
  blackLevel: BlackLevel;
  /** When true, `blackLevel` is measured from masked areas at decode time. */
  blackFromMasked: boolean;
  whiteLevel: number[];
  whiteBalance: [number, number, number, number] | null;
  /** See `RawMetadata.whiteBalanceApplied`. */
  whiteBalanceApplied: boolean;
  colorMatrices: ColorMatrices;
  orientation: Orientation;
  pixelAspect: number;
  compression: string;
}

export type RandomAccess =
  | { kind: 'sequential' }
  | { kind: 'rows' }
  | { kind: 'strips'; rows: number }
  | { kind: 'tiles'; width: number; height: number }
  | { kind: 'blocks' };

export interface FileCapabilities {
  randomAccess: RandomAccess;
  /** Number of independently decodable tiles/strips. */
  tiles: number;
  previews: number;
  /** Uniformly bit-packed payload (GPU-unpackable). */
  gpuUnpack: boolean;
  /** Floating-point samples (float DNG). */
  float: boolean;
}

export interface TileInfo {
  index: number;
  rect: Rect;
  offset: number;
  byteLength: number;
}

// --------------------------------------------------------------------------------- decoding

/**
 * - `raw-u16`, `raw-f32`: sensor samples as stored. `normalized`: black/white-normalised samples.
 * - `linear-rgb` (f32), `linear-rgb-f16` (half floats as `Uint16Array` bits, half the memory),
 *   `linear-rgb16` (`[0, 1]` → `[0, 65535]` integers): demosaiced, white-balanced linear sRGB
 *   primaries in the sensor orientation (`frame.orientation` says what to apply).
 * - `rgba8` (`Uint8ClampedArray`, for `ImageData`) and `rgb16` (`Uint16Array`, 3 channels):
 *   display-ready sRGB with the orientation applied.
 */
export type OutputFormat =
  | 'raw-u16'
  | 'raw-f32'
  | 'normalized'
  | 'linear-rgb'
  | 'linear-rgb16'
  | 'linear-rgb-f16'
  | 'rgba8'
  | 'rgb16';

/** Outputs left on the GPU (WebGPU build, `init({ gpu: true })`): a `GpuFrame`. */
export type GpuOutputFormat = 'gpu-raw-u16' | 'gpu-normalized' | 'gpu-linear-rgb' | 'gpu-rgba8';

/** Host output with the same content as a GPU output (`'gpu-rgba8'` → `'rgba8'`). */
export type HostOutput<O extends OutputFormat | GpuOutputFormat> = O extends `gpu-${infer H extends OutputFormat}` ? H : O;

/**
 * What `decode()` resolves to: a `DecodedFrame`, or for `gpu-*` outputs a `GpuFrame` (or the
 * host-output `DecodedFrame` when WebGPU was unavailable and `fallback` is `'cpu'`).
 */
export type DecodeResult<O extends OutputFormat | GpuOutputFormat, S extends SampleType = 'f32'> = O extends GpuOutputFormat
  ? GpuFrame<O> | DecodedFrame<HostOutput<O>>
  : O extends OutputFormat
    ? DecodedFrame<O, S>
    : never;

/**
 * Sample type of `normalized` and `linear-rgb` outputs: `f16` = IEEE half floats as `Uint16Array`
 * bits (`dataType: 'f16'`).
 */
export type SampleType = 'f32' | 'f16';

// WebGPU types resolve to the real ones when they are in scope (e.g. `@webgpu/types`), else `object`.
type WebGpuType<K extends string> = K extends keyof typeof globalThis
  ? (typeof globalThis)[K] extends { prototype: infer P }
    ? P
    : object
  : object;
export type FlashRawGPUBuffer = WebGpuType<'GPUBuffer'>;
export type FlashRawGPUTexture = WebGpuType<'GPUTexture'>;
export type FlashRawGPUDevice = WebGpuType<'GPUDevice'>;

/**
 * - `auto`: fastest available (WASM SIMD when loaded; GPU once available).
 * - `cpu`: portable scalar reference kernels. `cpu-simd`: explicit SIMD kernels.
 * - `gpu` / `webgpu`: WebGPU compute (falls back per `fallback`).
 */
export type Backend = 'auto' | 'cpu' | 'scalar' | 'cpu-simd' | 'simd' | 'gpu' | 'webgpu';

/** See `DecodeOptions.corruptionPolicy`. */
export type CorruptionPolicy = 'recover' | 'strict';

/** Output colour spaces (`DecodeOptions.colorSpace`); aliases such as `'p3'` and `'romm'` are accepted too. */
export type ColorSpace = 'srgb' | 'display-p3' | 'adobe-rgb' | 'prophoto' | 'rec2020';

/** ICC rendering intent (`DecodeOptions.intent`). */
export type RenderingIntent = 'perceptual' | 'relative' | 'saturation' | 'absolute';

/** Where a frame's pixels come from: the sensor data, or the embedded preview (`previewFallback`). */
export type FrameSource = 'sensor' | 'preview';

/** Structured cause of corrupt sensor data (`CorruptFileError.corrupt`, `DecodeWarning`). */
export interface CorruptInfo {
  /**
   * `truncated`: the data runs past the end of the file; `invalid-unit`: a compressed strip/tile
   * failed to decode; `preview-fallback` (warnings only): the sensor data could not be decoded and
   * the frame holds the embedded full-size preview (`previewFallback: true`).
   */
  kind: 'truncated' | 'invalid-unit' | 'preview-fallback';
  /** Which part of the payload. */
  unit: 'strip' | 'tile' | 'plane' | 'payload';
  /** Strip/tile/plane index (null for `payload`). */
  index: number | null;
  /** `truncated`: file offset where the unit starts. */
  offset?: number;
  /** `truncated`: bytes the unit needs. */
  expected?: number;
  /** `truncated`: bytes present before the end of the file. */
  available?: number;
  /** `truncated`: length of the input. */
  fileLength?: number;
  /** `invalid-unit`, `preview-fallback`: what the decoder reported. */
  message?: string;
}

/** A repair made under `corruptionPolicy: 'recover'`, or the preview substitution of `previewFallback`. */
export interface DecodeWarning extends Omit<CorruptInfo, 'message'> {
  /** Output samples left zero because their data is missing or invalid. */
  samplesFilled: number;
  /** Readable description, e.g. "recovered truncated strip 17: 48291 / 131072 bytes available; ...". */
  message: string;
}

/** Lens correction settings (`decode({ lensCorrection })`). Everything defaults to on, strength 1. */
export interface LensCorrectionOptions {
  distortion?: boolean;
  chromaticAberration?: boolean;
  vignetting?: boolean;
  /** 0 to 2. */
  distortionStrength?: number;
  chromaticAberrationStrength?: number;
  vignettingStrength?: number;
  /** `'preserve'` (default): same size; `'auto'`: crop to the recorded area; `'expand'`: keep the whole field of view. */
  crop?: 'preserve' | 'auto' | 'expand';
  /** Default `'bicubic'`. */
  resampling?: 'bilinear' | 'bicubic' | 'lanczos3';
  /** Also apply interpretations that samples do not confirm. */
  allowExperimental?: boolean;
  /**
   * `'on'` (default): correct what is asked for, whatever the camera was set to; `'camera'`:
   * only what the camera corrected in its own picture; `'off'`: nothing.
   */
  policy?: 'on' | 'camera' | 'off';
}

export type LensSource = 'dng' | 'sony' | 'panasonic' | 'olympus' | 'fujifilm' | 'nikon' | 'canon';

export type CorrectionStatus =
  | 'available'
  | 'already-applied'
  | 'unsupported-layout'
  | 'unvalidated-model'
  | 'invalid-metadata'
  | 'not-present';

/** What a file records about its lens (`FlashRaw#lensCorrections()`). */
export interface LensCorrections {
  source: LensSource | null;
  distortion: CorrectionInfo;
  chromaticAberration: CorrectionInfo;
  vignetting: CorrectionInfo;
}

/** One correction of a file. */
export interface CorrectionInfo {
  status: CorrectionStatus;
  /** Whether the camera corrected this in its own picture; `null` where the file does not say. */
  cameraSetting: boolean | null;
  note: string | null;
}

/** What a decode's lens correction did. */
export interface LensReport {
  source: LensSource | null;
  distortion: boolean;
  chromaticAberration: boolean;
  vignetting: boolean;
  /** `[x, y, width, height]` of the image in the corrected coordinates of the active area. */
  area: [number, number, number, number];
  /** Pixels the sensor did not record. */
  invalidPixels: number;
  /** What was not corrected, and why. */
  notes: string[];
}

export interface DecodeOptions {
  backend?: Backend;
  /** What to do when `backend: "gpu"` / a `gpu-*` output is unavailable: decode on the CPU (default) or throw. */
  fallback?: 'cpu' | 'error';
  /**
   * Let a forced GPU (`backend: "gpu"`, `gpu-*` outputs) use a fallback (software) adapter, which
   * is refused by default because it is far slower than the CPU. Default `false`.
   */
  allowSoftwareGpu?: boolean;
  /**
   * How long a GPU decode may take before the device is destroyed and the decode counts as lost
   * (`GpuDeviceLostError`, or the CPU with `fallback: "cpu"`). Default 60000.
   */
  gpuTimeoutMs?: number;
  /**
   * What to produce (required): `rgba8` or `rgb16` for a finished photo; `linear-rgb`,
   * `linear-rgb-f16` or `linear-rgb16` for linear light; `raw-u16`, `raw-f32` or `normalized` for
   * the sensor data. A setting that does not apply to the output throws `InvalidArgumentError`.
   * `gpu-*` outputs stay on the GPU (WebGPU build).
   */
  output: OutputFormat | GpuOutputFormat;
  /**
   * Demosaic for RGB outputs. `half-size` = 2x2 binning (fast); `edge-aware` = directionally
   * weighted filters for Bayer and X-Trans sensors (much cleaner, several times slower); `ahd` =
   * homogeneity-directed interpolation for Bayer sensors (also on WebGPU); `ppg` = patterned pixel grouping and
   * `rcd` = ratio-corrected (experimental), both Bayer sensors only and CPU only; `auto` = the best validated algorithm
   * for the sensor (AHD on Bayer, edge-aware on X-Trans, bilinear otherwise; may change between minor versions), the
   * default; `bilinear` = the fastest.
   */
  demosaic?: 'bilinear' | 'half-size' | 'edge-aware' | 'ahd' | 'ppg' | 'rcd' | 'auto';
  /**
   * Clipped highlights of RGB outputs. `auto` (default) is the recommended handling, today
   * `clip`. `clip` clamps each channel, leaving a colour
   * cast on partly clipped pixels; `neutral` fades pixels at or near sensor saturation to white;
   * `blend` also scales pixels that exceed the white level after white balance down together,
   * which keeps their colour; `reconstruct` also rebuilds clipped channels from the colours around them (`blend` is CPU only, and `reconstruct` with a lens correction: the WebGPU build falls back to the CPU for them).
   */
  highlights?: 'auto' | 'clip' | 'neutral' | 'blend' | 'reconstruct';
  /**
   * Tone of the display outputs (`rgba8`, `rgb16`). `standard` (their default) applies the camera's
   * brightness offset (the DNG baseline exposure, for other formats the offset the camera database
   * measured for the model), then an S-curve that lifts the mid-tones and rolls the highlights off
   * to white, without shifting hues: a natural photographic look (skipped with a
   * camera profile that has its own tone curve). `linear` applies no tone curve (the output before
   * 0.5.0).
   */
  tone?: 'auto' | 'linear' | 'standard';
  /**
   * White balance of RGB outputs. `as-shot` (default) uses the camera's balance; `daylight` is D65
   * from the file's colour calibration; `auto` refines
   * the camera's balance over the near-neutral areas of the frame (CPU only: the WebGPU build falls back to
   * the CPU for it).
   */
  whiteBalance?: 'as-shot' | 'auto' | 'daylight';
  /**
   * `[red, green, blue]` multipliers of the camera RGB, replacing `whiteBalance` (three-colour
   * sensors and linear files; CPU only: the WebGPU build falls back to the CPU for it).
   */
  whiteBalanceMultipliers?: [number, number, number];
  /**
   * Smoothing of `demosaic: 'edge-aware'`: `auto` (default, from the frame's noise), `off`, `low`,
   * `medium` or `high` (any other level than `auto` runs on the CPU).
   */
  noiseReduction?: 'auto' | 'off' | 'low' | 'medium' | 'high';
  /**
   * Brightness noise reduction of RGB outputs, `0` (default, none) to `1`. The noise is measured on
   * the image itself; `0.5` is a moderate setting that keeps the finest grain, `1` removes all the
   * noise it measures. Runs on the CPU and in the WebGPU build.
   */
  lumaNoiseReduction?: number;
  /**
   * Colour noise reduction of RGB outputs, `0` (default, none) to `1`; `0.5` matches the colour
   * noise reduction raw developers apply by default. Runs on the CPU and in the WebGPU build.
   */
  chromaNoiseReduction?: number;
  /**
   * Correct the lateral chromatic aberration of Bayer frames (RGB outputs): the radial scale of
   * the red and blue planes against green is estimated from the frame and corrected before
   * demosaicing. CPU only (the WebGPU build falls back to the CPU for it). Default `false`.
   */
  chromaticAberration?: boolean;
  /**
   * RGB outputs: crop to the default crop (default true). Raw outputs (`raw-u16`, `raw-f32`,
   * `normalized`) are never cropped by `true`; `'active'` crops them to `frameInfo.activeArea`
   * (like `region: activeArea`): `origin` reports the buffer position, `cfa` is anchored at
   * the origin, `blackLevel`/`maskedAreas` keep buffer semantics (black patterns stay anchored at
   * buffer (0, 0); masked-area black levels are still measured from the masked areas).
   * An explicit `region` wins. On RGB outputs `'active'` behaves like `true`.
   */
  crop?: boolean | 'active';
  /**
   * `normalized` and `linear-rgb` only: `'f16'` returns IEEE half floats (as `Uint16Array` bits,
   * round to nearest even, saturating at 65504; `dataType: 'f16'`) — half the memory and upload
   * size of `'f32'` (default). `normalized` is converted in place in WASM memory; `linear-rgb`
   * is developed straight to halves (the `linear-rgb-f16` output, reported as `linear-rgb`).
   */
  sampleType?: SampleType;
  /**
   * RGB outputs: exposure in EV (stops), applied to linear values after the colour conversion
   * and before `blackPoint`/`whitePoint` and the output encoding (range [-32, 32], default 0).
   * A convenience control: no tone curve or highlight recovery.
   */
  exposure?: number;
  /** RGB outputs: linear value (after exposure) mapped to black. Default 0. */
  blackPoint?: number;
  /**
   * RGB outputs: linear value (after exposure) mapped to white; must be above `blackPoint`.
   * Integer outputs clip outside [black, white]; float outputs keep the values. Default 1.
   */
  whitePoint?: number;
  /**
   * Apply the DNG opcode lists (bad pixels, lens-shading gain maps, vignetting, required warps)
   * in their specified stages; a required opcode that cannot be applied fails the decode.
   * `false` leaves every opcode to the caller (`frame.opcodeStatus` lists them as pending).
   * Optional warps are applied only through `lensCorrection`. Sensor outputs hold the samples
   * as stored either way. Default true.
   */
  applyOpcodes?: boolean;
  /**
   * RGB outputs: correct distortion, chromatic aberration and vignetting from the calibration
   * the camera embedded in the file. `true` applies what the file supports; an object chooses
   * parts, strengths, cropping and resampling. `frame.lensCorrection` says what was done.
   * Also on WebGPU (`backend: "gpu"`), except for regions, noise reduction and DNGs with pixel
   * opcodes, which use the CPU. Default `false`.
   */
  lensCorrection?: boolean | LensCorrectionOptions;
  /**
   * `linear-rgb` outputs: multiply each pixel by the gain of the file's DNG gain table map (the
   * local tone mapping of ProRAW and other phone DNGs), for doing your own tone mapping. The
   * baseline exposure is used to look the gain up but not applied: apply it
   * (`metadata.dng.baselineExposure + metadata.dng.profile.baselineExposureOffset`) and the file's
   * tone curve (`metadata.dng.profile.toneCurvePoints`) afterwards. Files without a map are
   * unchanged and the display outputs apply it anyway (`tone: 'standard'`); `linear-rgb16` is
   * rejected. Default false.
   */
  applyGainTableMap?: boolean;
  /**
   * Truncated or corrupt sensor data. `'recover'` (default): decode every complete sample,
   * zero-fill the rest and report it in `frame.warnings` (`frame.incomplete` is then true).
   * `'strict'`: throw a `CorruptFileError` whose `corrupt` field describes the problem.
   * Recovery covers uncompressed/packed strips, tiles and payloads, compressed DNG
   * strips/tiles and Nikon/Pentax Huffman and Samsung SRW streams cut short by the end of
   * the file; other compressed streams throw under both policies.
   */
  corruptionPolicy?: CorruptionPolicy;
  /**
   * RGB outputs (`rgba8`, `linear-rgb`) of files whose sensor data cannot be decoded
   * (`UnsupportedCompressionError`, a mode FlashRaw does not implement yet): return the embedded
   * full-size preview instead of throwing. The frame then has `source: 'preview'` and a
   * `preview-fallback` warning; its levels and colour fields describe the 8-bit preview. Needs a
   * preview covering at least 90% of the default crop; never applies to raw outputs or regions.
   * Default false (throw).
   */
  previewFallback?: boolean;
  /**
   * Colour space of the RGB outputs (default `'srgb'`). The linear outputs get its primaries;
   * `rgba8` and `rgb16` also its transfer curve. `frame.iccProfile` is the matching ICC profile.
   */
  colorSpace?: ColorSpace;
  /**
   * RGB outputs: convert to this ICC profile (the bytes of a `.icc` file) instead of
   * `colorSpace`. Matrix/TRC profiles cost nothing extra; profiles with lookup tables take a
   * second, slower pass and only the display outputs (`rgba8`, `rgb16`). Invalid profiles
   * reject with `InvalidArgumentError`. Not available with the GPU backend (the CPU is used).
   */
  outputProfile?: Uint8Array | ArrayBuffer;
  /**
   * RGB outputs: render with a DNG camera profile: the bytes of a `.dcp` file, or `'embedded'` for
   * the profile stored in the DNG being decoded (rejects with `InvalidArgumentError` when it has
   * none). The profile's colour matrices replace the file's, and its hue/sat map, look table and
   * tone curve are applied; `exposure` and the black and white points come after. Three-colour
   * sensors only. CPU only: the WebGPU build falls back to the CPU for it.
   */
  cameraProfile?: Uint8Array | ArrayBuffer | 'embedded';
  /** Rendering intent for `outputProfile` (default `'perceptual'`). */
  intent?: RenderingIntent;
  /** Black point compensation for `outputProfile` (profiles with lookup tables; default false). */
  blackPointCompensation?: boolean;
  /** Decode only this region (sensor-buffer coordinates). */
  region?: Rect;
  limits?: Limits;
  /**
   * Return a view into WASM memory instead of a copy. The frame must then be released with
   * `free()` (or `using`), and `frame.data` must be re-read after other FlashRaw calls.
   */
  zeroCopy?: boolean;
}

export type StageName =
  | 'containerParse' | 'metadata' | 'entropyDecode' | 'unpack' | 'predictor' | 'calibration'
  | 'postprocess' | 'gpuCompile' | 'gpuUpload' | 'gpuCompute' | 'gpuDownload' | 'preview';

export interface Timings {
  /** Total time inside FlashRaw (incl. container parse at open), ms. */
  totalMs: number;
  stages: Partial<Record<StageName, number>>;
  /** Copying the pixels out of WASM memory, ms (0 for zero-copy frames). */
  copyMs: number;
  /** Wall time of the JS `decode()` call, ms. */
  wallMs: number;
}

export interface BackendReport {
  /** Backend that was asked for. */
  requested: string;
  /** What ran: `cpu` or `gpu`. */
  kind: 'cpu' | 'gpu';
  /** e.g. "CPU WASM SIMD128 x1 thread". */
  decode: string;
  postprocess: string | null;
  simd: string;
  threads: number;
  gpuAdapter: string | null;
  /** Why a decode given to the GPU ran on the CPU after all (`Backend::Auto` retries). */
  gpuFallback: string | null;
  /** Why the requested backend was not used (e.g. GPU not built / no WebGPU). */
  fallbackReason: string | null;
  /** The WASM binary that decoded the frame (`'simd-jxl'` / `'threads-jxl'` for JPEG XL DNGs
   * opened with the small build). */
  binary: WasmBinary;
  /** Whether that binary includes the JPEG XL codec. */
  jpegxl: boolean;
}

export interface FrameData {
  'raw-u16': Uint16Array<ArrayBuffer>;
  'raw-f32': Float32Array<ArrayBuffer>;
  normalized: Float32Array<ArrayBuffer>;
  'linear-rgb': Float32Array<ArrayBuffer>;
  'linear-rgb16': Uint16Array<ArrayBuffer>;
  /** IEEE half floats as bits. */
  'linear-rgb-f16': Uint16Array<ArrayBuffer>;
  rgba8: Uint8ClampedArray<ArrayBuffer>;
  rgb16: Uint16Array<ArrayBuffer>;
}

/** `data` of a frame: `FrameData[O]`, or `Uint16Array` half floats for `normalized` / `linear-rgb` + `sampleType: 'f16'`. */
export type FrameDataFor<O extends OutputFormat, S extends SampleType = 'f32'> = O extends 'normalized' | 'linear-rgb'
  ? S extends 'f16'
    ? Uint16Array<ArrayBuffer>
    : FrameData[O]
  : FrameData[O];

/** Element type of `data`. */
export type DataType = 'u8' | 'u16' | 'f16' | 'f32';

/** Decoded frame metadata (no pixels): what the worker pool returns alongside `data`. */
export interface FrameFields<O extends OutputFormat = OutputFormat> {
  width: number;
  height: number;
  /** Samples per pixel: 1 (CFA), 3 (linear RGB outputs, rgb16, linear DNG), 4 (rgba8). */
  channels: number;
  output: O;
  dataType: DataType;
  bitsPerSample: number;
  /** CFA pattern for raw outputs (anchored at the frame origin's sensor position). */
  cfa: CfaInfo | null;
  layout: SensorLayout;
  activeArea: Rect;
  crop: Rect;
  /** Position of this frame in sensor-buffer coordinates (non-zero for regions/tiles). */
  origin: { x: number; y: number };
  maskedAreas: Rect[];
  blackLevel: BlackLevel;
  whiteLevel: number[];
  whiteBalance: [number, number, number, number] | null;
  /** See `RawMetadata.whiteBalanceApplied`. */
  whiteBalanceApplied: boolean;
  /**
   * Why `whiteBalance` or `whiteBalanceMultipliers` was not followed and the camera's balance was
   * kept (for example on a Foveon sensor); `null` when it was.
   */
  whiteBalanceIgnored: string | null;
  colorMatrices: ColorMatrices;
  /** Orientation still to apply (always 1 for rgba8 and rgb16, which are already oriented). */
  orientation: Orientation;
  backend: BackendReport;
  timings: Timings;
  inputBytes: number;
  outputBytes: number;
  /** DNG opcode lists: what was applied and what was not (empty without lists). */
  opcodes: string[];
  /** The file's DNG opcodes and what this decode did with each. */
  opcodeStatus: OpcodeStatus[];
  /** True when some samples hold no decoded data (recovered from truncated or corrupt input). */
  incomplete: boolean;
  /** Repairs made under `corruptionPolicy: 'recover'`; empty for a complete decode. */
  warnings: DecodeWarning[];
  /** `'preview'` when `previewFallback` substituted the embedded preview; `'sensor'` otherwise. */
  source: FrameSource;
  /**
   * Linear RGB outputs: what the finished photo does next. Multiply by `2 ** exposure`, then apply
   * `curve` (`[input, output]` points from 0 to 1, interpolate linearly). `null` for other
   * outputs, preview frames and camera profiles with their own tone curve.
   */
  toneHint: { exposure: number; curve: [number, number][] } | null;
  /** What the lens correction did; `null` when none was asked for and the file requires no warp. */
  lensCorrection: LensReport | null;
  /** Colour space of the RGB samples (`'custom'` after `outputProfile`; `'srgb'` for raw outputs). */
  colorSpace: ColorSpace | 'custom';
  /** ICC profile describing the RGB samples, for tagging files; null for raw outputs and preview frames. */
  iccProfile: Uint8Array | null;
}

/** A decoded frame as returned by `FlashRaw#decode`. */
export declare class DecodedFrame<O extends OutputFormat = OutputFormat, S extends SampleType = 'f32'> {
  private constructor();
  readonly width: number;
  readonly height: number;
  readonly channels: number;
  readonly output: O;
  readonly dataType: DataType;
  readonly bitsPerSample: number;
  readonly cfa: CfaInfo | null;
  readonly layout: SensorLayout;
  readonly activeArea: Rect;
  readonly crop: Rect;
  readonly origin: { x: number; y: number };
  readonly maskedAreas: Rect[];
  readonly blackLevel: BlackLevel;
  readonly whiteLevel: number[];
  readonly whiteBalance: [number, number, number, number] | null;
  /** See `RawMetadata.whiteBalanceApplied`. */
  readonly whiteBalanceApplied: boolean;
  /**
   * Why `whiteBalance` or `whiteBalanceMultipliers` was not followed and the camera's balance was
   * kept (for example on a Foveon sensor); `null` when it was.
   */
  readonly whiteBalanceIgnored: string | null;
  readonly colorMatrices: ColorMatrices;
  readonly orientation: Orientation;
  readonly backend: BackendReport;
  readonly timings: Timings;
  readonly inputBytes: number;
  readonly outputBytes: number;
  /** DNG opcode lists: what was applied and what was not (empty without lists). */
  readonly opcodes: string[];
  /** The file's DNG opcodes and what this decode did with each. */
  readonly opcodeStatus: OpcodeStatus[];
  /** True when some samples hold no decoded data (recovered from truncated or corrupt input). */
  readonly incomplete: boolean;
  /** Repairs made under `corruptionPolicy: 'recover'` (the default); empty for a complete decode. */
  readonly warnings: DecodeWarning[];
  /** `'preview'` when `previewFallback` substituted the embedded preview; `'sensor'` otherwise. */
  readonly source: FrameSource;
  /** Colour space of the RGB samples (`'custom'` after `outputProfile`; `'srgb'` for raw outputs). */
  readonly colorSpace: ColorSpace | 'custom';
  /**
   * ICC profile describing the RGB samples, for tagging files: a display-curve profile for
   * `rgba8` / `rgb16`, a linear one for the linear outputs, or the `outputProfile` used.
   * Null for raw outputs and preview frames.
   */
  readonly iccProfile: Uint8Array | null;
  /** Pixels, row-major, `channels` interleaved samples per pixel. */
  readonly data: FrameDataFor<O, S>;
  /** True while `data` is a view into WASM memory (`zeroCopy: true`). */
  readonly zeroCopy: boolean;
  /** Copy the pixels out of WASM memory and free the WASM buffer (zero-copy frames). */
  detach(): FrameDataFor<O, S>;
  /** Free the WASM buffer of a zero-copy frame (no-op otherwise). */
  free(): void;
  [Symbol.dispose](): void;
  /** `new ImageData(data, width, height)` for `rgba8` frames. */
  toImageData(): ImageData;
  toJSON(): FrameFields<O>;
}

/**
 * A decoded image resident on the GPU (`output: 'gpu-*'`, WebGPU build). Lives on FlashRaw's
 * device (`getGpuDevice()`). `free()` returns the buffer to FlashRaw's pool.
 */
export declare class GpuFrame<O extends GpuOutputFormat = GpuOutputFormat> {
  private constructor();
  readonly width: number;
  readonly height: number;
  readonly channels: number;
  readonly output: O;
  readonly bitsPerSample: number;
  readonly cfa: CfaInfo | null;
  readonly layout: SensorLayout;
  readonly activeArea: Rect;
  readonly crop: Rect;
  readonly origin: { x: number; y: number };
  readonly maskedAreas: Rect[];
  readonly blackLevel: BlackLevel;
  readonly whiteLevel: number[];
  readonly whiteBalance: [number, number, number, number] | null;
  /** See `RawMetadata.whiteBalanceApplied`. */
  readonly whiteBalanceApplied: boolean;
  /**
   * Why `whiteBalance` or `whiteBalanceMultipliers` was not followed and the camera's balance was
   * kept (for example on a Foveon sensor); `null` when it was.
   */
  readonly whiteBalanceIgnored: string | null;
  readonly colorMatrices: ColorMatrices;
  readonly orientation: Orientation;
  readonly backend: BackendReport;
  readonly timings: Timings;
  readonly inputBytes: number;
  readonly outputBytes: number;
  /** DNG opcode lists: what was applied and what was not (empty without lists). */
  readonly opcodes: string[];
  /** The file's DNG opcodes and what this decode did with each. */
  readonly opcodeStatus: OpcodeStatus[];
  /** True when some samples hold no decoded data (recovered from truncated or corrupt input). */
  readonly incomplete: boolean;
  /** Repairs made under `corruptionPolicy: 'recover'` (the default); empty for a complete decode. */
  readonly warnings: DecodeWarning[];
  /** `'preview'` when `previewFallback` substituted the embedded preview; `'sensor'` otherwise. */
  readonly source: FrameSource;
  /** Colour space of the RGB samples (`'custom'` after `outputProfile`; `'srgb'` for raw outputs). */
  readonly colorSpace: ColorSpace | 'custom';
  /**
   * ICC profile describing the RGB samples, for tagging files: a display-curve profile for
   * `rgba8` / `rgb16`, a linear one for the linear outputs, or the `outputProfile` used.
   * Null for raw outputs and preview frames.
   */
  readonly iccProfile: Uint8Array | null;
  readonly gpuResident: true;
  /**
   * Storage buffer (`STORAGE | COPY_SRC`) holding the pixels; may be larger than `byteLength`.
   * Throws for frames beyond the adapter's buffer limits, which are stored in bands (use
   * `download()` or `createTexture()`).
   */
  readonly buffer: FlashRawGPUBuffer;
  /** Bytes of pixel data at the start of `buffer`. */
  readonly byteLength: number;
  /** `u16`: two samples per 32-bit word; `f32`; `rgba8`: one `R | G<<8 | B<<16 | A<<24` pixel per word. */
  readonly format: 'u16' | 'f32' | 'rgba8';
  /** The device owning `buffer`. */
  readonly device: FlashRawGPUDevice;
  /** `gpu-rgba8` only: a new `rgba8unorm` texture (TEXTURE_BINDING | STORAGE_BINDING | COPY_SRC), owned by the caller. */
  createTexture(): FlashRawGPUTexture;
  /** Read back into host memory. */
  download(): Promise<DecodedFrame<HostOutput<O>>>;
  /** Take ownership of `buffer` (no longer recycled; call `destroy()` on it). Frees this frame. */
  detachBuffer(): FlashRawGPUBuffer;
  free(): void;
  [Symbol.dispose](): void;
  toJSON(): Omit<FrameFields, 'output' | 'dataType'> & { output: O };
}

export interface PreviewOptions {
  /** `encoded` (default): the embedded bytes (usually JPEG). `rgba8`: decoded pixels. */
  format?: 'encoded' | 'rgba8';
  /** Pick a specific preview (see `metadata.previews`) instead of the largest/smallest. */
  index?: number;
  /** `encoded` only: return a view into the input buffer (valid until `close()`). */
  zeroCopy?: boolean;
}

export interface EncodedPreview extends PreviewDescriptor {
  format: 'encoded';
  /** The embedded image bytes; wrap in a Blob with `mimeType` to display. */
  data: Uint8Array<ArrayBuffer>;
}

export interface RgbaPreview extends PreviewDescriptor {
  format: 'rgba8';
  /** Decoded RGBA pixels (orientation NOT applied; see `orientation`). */
  data: Uint8ClampedArray<ArrayBuffer>;
  decodeMs: number;
}

export type Preview = EncodedPreview | RgbaPreview;
type PreviewFor<T extends PreviewOptions | undefined> = T extends { format: 'rgba8' } ? RgbaPreview : EncodedPreview;

/** An opened RAW file. */
export declare class FlashRaw {
  private constructor();
  /** Open from bytes (copied once into WASM memory), a Blob/File (streamed), or a path (Node.js). */
  static open(input: RawInput, options?: OpenOptions): Promise<FlashRaw>;
  /** Node.js only: open a file by path (read in chunks straight into WASM memory). */
  static openFile(path: string | URL, options?: OpenOptions): Promise<FlashRaw>;
  static init(options?: InitOptions): Promise<BuildInfo>;

  readonly closed: boolean;
  readonly metadata: RawMetadata;
  readonly frameInfo: FrameInfo;
  readonly capabilities: FileCapabilities;
  readonly tiles: TileInfo[];
  readonly format: RawFormatName;
  readonly previews: PreviewDescriptor[];
  readonly byteLength: number;
  readonly parseMs: number;
  /** The WASM binary serving this file (changes to the JPEG XL variant on the first decode of a
   * JPEG XL DNG in `jpegxl: 'auto'` mode). */
  readonly binary: WasmBinary;

  /** Largest embedded preview, or null if there is none. */
  preview<T extends PreviewOptions | undefined = undefined>(options?: T): Promise<PreviewFor<T> | null>;
  /** Smallest embedded preview, or null if there is none. */
  thumbnail<T extends PreviewOptions | undefined = undefined>(options?: T): Promise<PreviewFor<T> | null>;
  /**
   * EXIF metadata as a standalone TIFF stream (`II*\0` or `MM\0*`, what a JPEG's APP1 segment
   * holds after `Exif\0\0`): IFD0, the EXIF, GPS and interoperability directories and the maker
   * note, for EXIF libraries that read tags `metadata` does not. A copy; null when the file has none.
   */
  exifBytes(): Promise<Uint8Array | null>;
  /** The sensor planes of a Sigma X3F file as stored. */
  foveonSensor(): Promise<FoveonSensor>;
  /** The complete CAMF block of an X3F file, or `null`. */
  camf(): Promise<CamfDocument | null>;
  /**
   * The gains of the DNG gain table map (`pointsV * pointsH * pointsN` entries, a copy), or
   * `null` when the file has none. Its placement and input are `metadata.dng.gainTableMap`; to
   * have it applied instead, see the `applyGainTableMap` decode option.
   */
  gainTableMap(): Promise<Float32Array | null>;
  /** What the file records about its lens, and whether FlashRaw can correct it. */
  lensCorrections(): Promise<LensCorrections>;
  /** XMP packet (UTF-8 XML bytes, a copy), or null when the file has none. */
  xmpBytes(): Promise<Uint8Array | null>;

  decode<O extends OutputFormat | GpuOutputFormat, S extends SampleType = 'f32'>(
    options: DecodeOptions & { output: O; sampleType?: S },
  ): Promise<DecodeResult<O, S>>;
  decodeRegion<O extends OutputFormat | GpuOutputFormat, S extends SampleType = 'f32'>(
    region: Rect,
    options: Omit<DecodeOptions, 'region'> & { output: O; sampleType?: S },
  ): Promise<DecodeResult<O, S>>;
  decodeTile<O extends OutputFormat | GpuOutputFormat, S extends SampleType = 'f32'>(
    index: number,
    options: Omit<DecodeOptions, 'region'> & { output: O; sampleType?: S },
  ): Promise<DecodeResult<O, S>>;

  /** Free the WASM memory of this file (idempotent). */
  close(): void;
  [Symbol.dispose](): void;
}

// ------------------------------------------------------------------------------- functions

export function init(options?: InitOptions): Promise<BuildInfo>;
/**
 * Select another build at run time (e.g. `{ gpu: true }` after the default threaded one), unlike
 * `init()`, which honours only its first options. Open handles keep the build they were opened
 * in; new handles use the new one. Every binary instantiated stays in memory for the life of the
 * page (wasm-bindgen glue holds its instance in module state; WebAssembly memory never shrinks)
 * and is reused when selected again. Rejects with `NotAvailableError` when asked for the SIMD
 * build after the scalar one or vice versa (they share one glue module); the previous selection
 * then stays in place.
 */
export function reinit(options?: InitOptions): Promise<BuildInfo>;
export function decodeRaw<O extends OutputFormat, S extends SampleType = 'f32'>(
  input: RawInput,
  options: OpenOptions & Omit<DecodeOptions, 'zeroCopy'> & { output: O; sampleType?: S },
): Promise<DecodedFrame<O, S>>;
export function readMetadata(input: RawInput, options?: OpenOptions): Promise<RawMetadata>;
export function extractPreview<T extends Omit<PreviewOptions, 'zeroCopy'> | undefined = undefined>(
  input: RawInput,
  options?: OpenOptions & T,
): Promise<PreviewFor<T> | null>;
export function extractThumbnail<T extends Omit<PreviewOptions, 'zeroCopy'> | undefined = undefined>(
  input: RawInput,
  options?: OpenOptions & T,
): Promise<PreviewFor<T> | null>;
/** Cheap detection: does this look like a RAW file FlashRaw understands? */
export function supportsFile(input: RawInput): Promise<boolean>;
/** Cheap detection: container format name, or null. */
export function detectFormat(input: RawInput): Promise<RawFormatName | null>;
/** Whether the JS engine supports WebAssembly SIMD128 (synchronous). */
export function simdSupported(): boolean;

export interface Capabilities {
  version: string | null;
  platform: 'browser' | 'worker' | 'node' | 'unknown';
  wasm: {
    loaded: boolean;
    variant: 'simd' | 'fallback' | null;
    binary: WasmBinary | null;
    initMs: number | null;
    error: string | null;
  };
  simd: { supported: boolean; active: boolean; level: string | null; fallbackReason: string | null };
  threads: {
    /** Multithreaded WASM (atomics + SharedArrayBuffer) build in use. */
    wasmThreads: boolean;
    /** Decoder worker threads in use (0 = single-threaded). */
    count: number;
    /** Why the multithreaded build is not in use (null when it is). */
    reason: string | null;
    sharedArrayBuffer: boolean;
    crossOriginIsolated: boolean;
    hardwareConcurrency: number;
    /** Worker-based parallelism (`flashraw/worker`) available. */
    workers: boolean;
  };
  gpu: {
    /** The WebGPU build is loaded (`init({ gpu: true })`). */
    compiled: boolean;
    webgpu: boolean;
    /** A WebGPU device was created (requested on first use; this call may request it). */
    available: boolean;
    reason: string | null;
    adapter: GpuAdapterInfo | null;
  };
  jpegxl: {
    mode: JpegXlMode | null;
    /** The selected binary has the JPEG XL codec (`'always'`). */
    compiled: boolean;
    /** A binary with the JPEG XL codec is loaded. */
    loaded: boolean;
    /** That binary (`'simd-jxl'` / `'threads-jxl'`), or null. */
    binary: WasmBinary | null;
    /** JPEG XL DNGs can be decoded (possibly after loading the variant). */
    available: boolean;
    /** Why they cannot, or why the last load failed. */
    reason: string | null;
  };
  outputs: (OutputFormat | GpuOutputFormat)[];
  backends: Backend[];
  limits: { maxSamples: number | null };
}

export interface GpuAdapterInfo {
  name: string;
  backend: string;
  driver: string;
  class: 'discrete' | 'integrated' | 'virtual' | 'software' | 'unknown';
  timestamps: boolean;
  maxBufferSize: number;
  maxStorageBinding: number;
  description: string;
}

export function getCapabilities(): Promise<Capabilities>;

/**
 * Use the multithreaded build with `count` threads (default: hardware concurrency). Call before
 * any other FlashRaw call; resolves to the thread count in use (0 = single-threaded; see
 * `getCapabilities().threads.reason`).
 */
export function initThreads(count?: number): Promise<number>;

/** Load the JPEG XL variant now instead of on the first JPEG XL decode; resolves to its binary
 * name. Rejects with `NotAvailableError` (`jpegxl: 'never'`, no SIMD, load failure). */
export function loadJpegXlSupport(): Promise<WasmBinary>;

export const JPEGXL_MODES: readonly JpegXlMode[];

/** The `GPUDevice` FlashRaw uses (WebGPU build), or null without WebGPU. Requests it if needed. */
export function getGpuDevice(): Promise<FlashRawGPUDevice | null>;

export const OUTPUTS: readonly OutputFormat[];
export const GPU_OUTPUTS: readonly GpuOutputFormat[];
export const BACKENDS: readonly Backend[];

// ---------------------------------------------------------------------------------- errors

export type ErrorKind =
  | 'UnsupportedFormat'
  | 'UnsupportedCompression'
  | 'CorruptFile'
  | 'InvalidMetadata'
  | 'CameraUnsupported'
  | 'GpuUnavailable'
  | 'GpuDeviceLost'
  | 'OutOfMemory'
  | 'LimitExceeded'
  | 'NotAvailable'
  | 'InvalidArgument'
  | 'Io'
  | 'Closed'
  | 'Cancelled'
  | 'Internal';

/** Base class of every error thrown by flashraw. */
export declare class FlashRawError extends Error {
  constructor(message: string, kind?: ErrorKind, options?: { cause?: unknown; corrupt?: CorruptInfo });
  readonly kind: ErrorKind;
  /** `CorruptFile` errors with a known cause (e.g. truncated sensor data): the details. */
  readonly corrupt?: CorruptInfo;
  toJSON(): { name: string; kind: ErrorKind; message: string; corrupt?: CorruptInfo };
}
declare class KindError<K extends ErrorKind> extends FlashRawError {
  constructor(message: string, options?: { cause?: unknown; corrupt?: CorruptInfo });
  readonly kind: K;
}
export declare class UnsupportedFormatError extends KindError<'UnsupportedFormat'> {}
export declare class UnsupportedCompressionError extends KindError<'UnsupportedCompression'> {}
export declare class CorruptFileError extends KindError<'CorruptFile'> {}
export declare class InvalidMetadataError extends KindError<'InvalidMetadata'> {}
export declare class CameraUnsupportedError extends KindError<'CameraUnsupported'> {}
export declare class GpuUnavailableError extends KindError<'GpuUnavailable' | 'GpuDeviceLost'> {}
/** The GPU was lost or stopped responding during a decode. */
export declare class GpuDeviceLostError extends GpuUnavailableError {
  readonly kind: 'GpuDeviceLost';
}
export declare class OutOfMemoryError extends KindError<'OutOfMemory'> {}
export declare class LimitExceededError extends KindError<'LimitExceeded'> {}
export declare class NotAvailableError extends KindError<'NotAvailable'> {}
export declare class InvalidArgumentError extends KindError<'InvalidArgument'> {}
export declare class IoError extends KindError<'Io'> {}
export declare class ClosedError extends KindError<'Closed'> {}
/** A decode stopped because the page asked it to (worker pool `signal`); no frame, the file is fine. */
export declare class CancelledError extends KindError<'Cancelled'> {}
/** WASM trap or unexpected failure; the handle that raised it becomes unusable. */
export declare class InternalError extends KindError<'Internal'> {}
export const ERROR_KINDS: readonly ErrorKind[];
export function errorFromKind(kind: ErrorKind | string, message: string, options?: { cause?: unknown }): FlashRawError;
