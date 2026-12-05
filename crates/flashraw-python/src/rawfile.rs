//! The native `RawFile`: input handling, decoding with the GIL released, zero-copy outputs.

use crate::{convert, invalid, make_error, to_pyerr};
use flashraw::x3f::{CamfMode, CamfValue, FoveonSamples};
use flashraw::{
    Backend, ColorSpace, CorruptionPolicy, DecodeOptions, Demosaic, FlashRaw, Highlights, Limits, OpenOptions,
    OutputFormat, OutputProfile, PreviewInfo, RawFrame, RawPixelData, Rect, RenderingIntent, WhiteBalanceMode,
};
use numpy::ndarray::{ArrayD, IxDyn};
use numpy::{Element, PyArray};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyMemoryView, PyString, PyTuple};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{RwLock, RwLockReadGuard};

/// What keeps the input bytes alive while the decoder borrows them.
enum Keep {
    /// The decoder owns its input (memory map or copied buffer).
    Nothing,
    /// An immutable `bytes` object.
    Bytes(#[allow(dead_code)] Py<PyBytes>),
}

struct Inner {
    // Field order matters: `raw` borrows from `_keep` and must be dropped first.
    raw: FlashRaw<'static>,
    _keep: Keep,
}

/// How the input reached the decoder (reported as `RawFile.source`).
#[derive(Clone, Copy)]
enum SourceKind {
    /// Borrowed from a Python object without a copy.
    Borrowed,
    /// Memory-mapped from a path.
    Mapped,
    /// Copied once (mutable buffers).
    Copied,
}

/// An opened RAW file (native half of `flashraw.RawFile`).
#[pyclass(module = "flashraw._flashraw", name = "_RawFile", frozen)]
pub struct RawFile {
    inner: RwLock<Option<Inner>>,
    limits: Limits,
    source: SourceKind,
    byte_length: usize,
}

/// A path argument: `str` or `os.PathLike`.
pub fn as_path(obj: &Bound<'_, PyAny>) -> PyResult<Option<PathBuf>> {
    if obj.is_instance_of::<PyString>() || obj.hasattr("__fspath__")? {
        return Ok(Some(obj.extract::<PathBuf>()?));
    }
    Ok(None)
}

/// The bytes of a bytes-like object as an immutable `bytes` object, and whether they were
/// borrowed without a copy: `bytes` itself, or a contiguous `memoryview` covering a whole
/// `bytes` object. Anything else that exports a buffer (`bytearray`, `mmap`, arrays, partial
/// views) is copied once into a new `bytes` object, because its memory could change while a
/// decode runs without the GIL.
pub fn as_bytes_object<'py>(obj: &Bound<'py, PyAny>) -> PyResult<(Bound<'py, PyBytes>, bool)> {
    if let Ok(b) = obj.cast::<PyBytes>() {
        return Ok((b.clone(), true));
    }
    let py = obj.py();
    let mv = PyMemoryView::from(obj).map_err(|_| {
        invalid(
            py,
            format!(
                "expected a path, bytes-like object or binary file object, got {}",
                obj.get_type().name().map(|n| n.to_string()).unwrap_or_default()
            ),
        )
    })?;
    let base = mv.getattr("obj")?;
    if let Ok(b) = base.cast::<PyBytes>() {
        let whole =
            mv.getattr("c_contiguous")?.is_truthy()? && mv.getattr("nbytes")?.extract::<usize>()? == b.as_bytes().len();
        if whole {
            return Ok((b.clone(), true));
        }
    }
    Ok((mv.call_method0("tobytes")?.cast_into::<PyBytes>()?, false))
}

enum Failure {
    Closed,
    Flash(flashraw::Error),
    Panic(String),
}

impl Failure {
    fn into_pyerr(self, py: Python<'_>) -> PyErr {
        match self {
            Failure::Closed => closed_error(py),
            Failure::Flash(e) => to_pyerr(py, e),
            Failure::Panic(m) => make_error(py, "Internal", &format!("internal error: {m}"), None, None),
        }
    }
}

fn closed_error(py: Python<'_>) -> PyErr {
    make_error(py, "Closed", "the RawFile is closed", None, None)
}

/// Run `f`, turning a panic into an `Internal` failure instead of unwinding into Python.
fn guarded<T>(f: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            Err(Failure::Panic(msg))
        }
    }
}

fn open_raw(source: impl Into<flashraw::Source<'static>>, options: OpenOptions) -> Result<FlashRaw<'static>, Failure> {
    let source = source.into();
    guarded(move || FlashRaw::open_with_options(source, options).map_err(Failure::Flash))
}

fn limits(
    max_samples: Option<u64>,
    max_dimension: Option<u32>,
    max_output_pixels: Option<u64>,
    max_memory: Option<u64>,
) -> Limits {
    let mut l = Limits::default();
    if let Some(n) = max_output_pixels {
        l = l.with_max_output_pixels(n);
    }
    if let Some(n) = max_memory {
        l = l.with_max_memory(n);
    }
    if let Some(s) = max_samples {
        l = l.with_max_samples(s);
    }
    if let Some(d) = max_dimension {
        l = l.with_max_dimension(d);
    }
    l
}

/// Shape of a frame's pixel array: `(h, w)` for one sample per pixel, else `(h, w, c)`.
fn shape(f: &RawFrame) -> Vec<usize> {
    let (h, w, c) = (f.height as usize, f.width as usize, f.cpp as usize);
    if c == 1 { vec![h, w] } else { vec![h, w, c] }
}

/// Move `v` into a NumPy array of `shape` without copying: the array's base object owns the
/// Rust allocation and frees it when the array is collected.
fn into_array<'py, T: Element>(py: Python<'py>, shape: &[usize], v: Vec<T>) -> PyResult<Bound<'py, PyAny>> {
    let a = ArrayD::from_shape_vec(IxDyn(shape), v)
        .map_err(|e| make_error(py, "Internal", &format!("pixel buffer does not match {shape:?}: {e}"), None, None))?;
    Ok(PyArray::from_owned_array(py, a).into_any())
}

/// Address of the first sample (for zero-copy checks).
fn data_address(d: &RawPixelData) -> usize {
    match d {
        RawPixelData::U8(v) => v.as_ptr() as usize,
        RawPixelData::U16(v) | RawPixelData::F16(v) => v.as_ptr() as usize,
        RawPixelData::F32(v) => v.as_ptr() as usize,
        #[allow(unreachable_patterns)]
        _ => 0,
    }
}

/// Run a decode with `opts.threads` worker threads in a pool owned by the calling thread.
///
/// The library shares one pool per thread count between all callers, so concurrent decodes
/// with the same explicit `threads` from several Python threads would queue on one pool (with
/// `threads=1`, run one at a time). A per-calling-thread pool keeps `threads` a per-decode
/// setting: each Python thread decoding with `threads=n` gets its own `n` workers. `None`
/// (all cores) uses the global pool shared by every decode.
fn with_pool<T: Send>(opts: &mut DecodeOptions, f: impl FnOnce(DecodeOptions) -> T + Send) -> T {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Arc;
    thread_local! {
        static POOLS: RefCell<HashMap<usize, Arc<rayon::ThreadPool>>> = RefCell::new(HashMap::new());
    }
    // `threads=1` runs on the calling thread inside the library; no pool is needed.
    let Some(n) = opts.threads.filter(|&n| n > 1) else { return f(opts.clone()) };
    let pool = POOLS.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(pool) = p.get(&n) {
            return Some(pool.clone());
        }
        let pool = Arc::new(rayon::ThreadPoolBuilder::new().num_threads(n).build().ok()?);
        p.insert(n, pool.clone());
        Some(pool)
    });
    match pool {
        // Inside `install` the library sees `n` threads and needs no pool of its own.
        Some(pool) => {
            let o = DecodeOptions { threads: None, ..opts.clone() };
            pool.install(|| f(o))
        }
        None => f(opts.clone()),
    }
}

/// Decode-time options parsed from Python arguments.
struct Request {
    opts: DecodeOptions,
    backend: String,
    /// `crop="active"`: raw outputs cropped to the active area.
    active: bool,
    tile: Option<usize>,
    /// `camera_profile="embedded"`: use the profile stored in the DNG.
    embedded_profile: bool,
}

fn is_raw_output(o: OutputFormat) -> bool {
    matches!(o, OutputFormat::RawU16 | OutputFormat::RawF32 | OutputFormat::NormalizedF32)
}

/// `crop="active"` on a raw output: decode the active area as a region (an explicit region
/// wins). The frame's `origin` and CFA phase then describe the cropped buffer.
fn apply_active_crop(raw: &FlashRaw<'_>, r: &mut Request) {
    let o = &mut r.opts;
    if r.active && o.region.is_none() && is_raw_output(o.output) {
        let f = raw.frame_info();
        let a = f.active_area;
        if a.width > 0 && a.height > 0 && (a.width, a.height) != (f.width, f.height) {
            o.region = Some(a);
        }
    }
}

/// The bytes of numbers in native order.
fn ne_bytes<const N: usize>(
    py: Python<'_>,
    values: impl ExactSizeIterator<Item = [u8; N]>,
) -> PyResult<Bound<'_, PyBytes>> {
    PyBytes::new_with(py, values.len() * N, |out| {
        for (o, v) in out.chunks_exact_mut(N).zip(values) {
            o.copy_from_slice(&v);
        }
        Ok(())
    })
}

impl RawFile {
    /// Open from a path, bytes-like object or binary file object.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        py: Python<'_>,
        source: &Bound<'_, PyAny>,
        max_samples: Option<u64>,
        max_dimension: Option<u32>,
        camf: &str,
        strict_camf: bool,
        max_output_pixels: Option<u64>,
        max_memory: Option<u64>,
    ) -> PyResult<Self> {
        let limits = limits(max_samples, max_dimension, max_output_pixels, max_memory);
        let camf = match camf {
            "none" => CamfMode::None,
            "essential" => CamfMode::Essential,
            "full" => CamfMode::Full,
            other => {
                return Err(invalid(py, format!("camf must be \"none\", \"essential\" or \"full\", not {other:?}")));
            }
        };
        let options = OpenOptions::default().with_limits(limits).with_camf(camf).with_strict_camf(strict_camf);
        let path = if source.is_instance_of::<PyBytes>() { None } else { as_path(source)? };
        if let Some(path) = path {
            let raw = py
                .detach(|| {
                    let f = std::fs::File::open(&path).map_err(|e| Failure::Flash(e.into()))?;
                    // SAFETY: a read-only mapping that FlashRaw never writes through; as for
                    // `FlashRaw::open_path`, parsing is bounds-checked against the length
                    // captured here (a concurrent truncation by another process could fault).
                    let m = unsafe { memmap2::Mmap::map(&f) }.map_err(|e| Failure::Flash(e.into()))?;
                    open_raw(m, options)
                })
                .map_err(|f| f.into_pyerr(py))?;
            return Ok(Self::new(raw, Keep::Nothing, limits, SourceKind::Mapped));
        }
        let is_buffer = source.is_instance_of::<PyBytes>() || PyMemoryView::from(source).is_ok();
        if !is_buffer && source.hasattr("read")? {
            let data = source.call_method0("read")?;
            if data.hasattr("read")? || as_path(&data)?.is_some() {
                return Err(invalid(py, "`read()` must return a bytes-like object"));
            }
            return Self::open_bytes(py, &data, options);
        }
        Self::open_bytes(py, source, options)
    }

    fn open_bytes(py: Python<'_>, source: &Bound<'_, PyAny>, options: OpenOptions) -> PyResult<Self> {
        let limits = options.limits;
        let (b, borrowed) = as_bytes_object(source)?;
        let bytes = b.as_bytes();
        // SAFETY: a `bytes` object is immutable and kept alive by `Keep::Bytes`, stored next to
        // the decoder and dropped after it (see `Inner`); its data never moves.
        let slice: &'static [u8] = unsafe { std::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
        let raw = py.detach(|| open_raw(slice, options)).map_err(|f| f.into_pyerr(py))?;
        let kind = if borrowed { SourceKind::Borrowed } else { SourceKind::Copied };
        Ok(Self::new(raw, Keep::Bytes(b.unbind()), limits, kind))
    }

    fn new(raw: FlashRaw<'static>, keep: Keep, limits: Limits, source: SourceKind) -> Self {
        let byte_length = raw.bytes().len();
        RawFile { inner: RwLock::new(Some(Inner { raw, _keep: keep })), limits, source, byte_length }
    }

    fn read(&self) -> RwLockReadGuard<'_, Option<Inner>> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` on the open file (under the GIL; for cheap accessors).
    fn with<T>(&self, py: Python<'_>, f: impl FnOnce(&FlashRaw<'static>) -> PyResult<T>) -> PyResult<T> {
        let g = self.read();
        let inner = g.as_ref().ok_or_else(|| closed_error(py))?;
        f(&inner.raw)
    }

    pub fn metadata<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let v = self.with(py, |raw| Ok(convert::metadata(raw)))?;
        convert::to_py(py, &v)
    }

    #[allow(clippy::too_many_arguments)] // one per Python keyword argument
    fn parse_request(
        py: Python<'_>,
        output: &str,
        backend: &str,
        threads: Option<usize>,
        region: Option<(u32, u32, u32, u32)>,
        crop: Option<&Bound<'_, PyAny>>,
        (demosaic, highlights, white_balance): (&str, &str, &str),
        apply_opcodes: bool,
        corruption_policy: &str,
        levels: (f32, f32, f32),
        preview_fallback: bool,
        color: (&str, Option<&[u8]>, &str, bool),
        limits: Limits,
    ) -> PyResult<Request> {
        let out = OutputFormat::parse(output).ok_or_else(|| {
            invalid(
                py,
                format!(
                    "unknown output {output:?} (expected raw-u16, raw-f32, normalized, linear-rgb, linear-rgb16, \
                     linear-rgb-f16, rgba8 or rgb16)"
                ),
            )
        })?;
        if out.is_gpu_resident() {
            return Err(invalid(
                py,
                format!(
                    "GPU-resident output {output:?} is not available from Python; use `backend=\"gpu\"` with a host output"
                ),
            ));
        }
        let be = Backend::parse(backend)
            .ok_or_else(|| invalid(py, format!("unknown backend {backend:?} (expected auto, cpu, simd or gpu)")))?;
        let dm = Demosaic::parse(demosaic).ok_or_else(|| {
            invalid(
                py,
                format!(
                    "unknown demosaic {demosaic:?} (expected bilinear, half-size, edge-aware, ahd, ppg, rcd or auto)"
                ),
            )
        })?;
        let hl = Highlights::parse(highlights).ok_or_else(|| {
            invalid(
                py,
                format!("unknown highlights {highlights:?} (expected auto, clip, neutral, blend or reconstruct)"),
            )
        })?;
        let wbm = WhiteBalanceMode::parse(white_balance).ok_or_else(|| {
            invalid(py, format!("unknown white_balance {white_balance:?} (expected as-shot, auto or daylight)"))
        })?;
        let policy = CorruptionPolicy::parse(corruption_policy).ok_or_else(|| {
            invalid(py, format!("unknown `corruption_policy` {corruption_policy:?} (expected recover or strict)"))
        })?;
        if threads == Some(0) {
            return Err(invalid(py, "`threads` must be at least 1 (or None for all cores)"));
        }
        let (mut crop_rgb, mut active) = (true, false);
        if let Some(c) = crop.filter(|c| !c.is_none()) {
            if let Ok(b) = c.extract::<bool>() {
                crop_rgb = b;
            } else if c.extract::<String>().is_ok_and(|s| s == "active") {
                active = true;
            } else {
                return Err(invalid(py, "`crop` must be True, False or \"active\""));
            }
        }
        let region = match region {
            None => None,
            Some((x, y, w, h)) => {
                let r = Rect::new(x, y, w, h);
                if r.is_empty() {
                    return Err(invalid(py, format!("region {r} is empty")));
                }
                Some(r)
            }
        };
        let (color_space, profile, intent, bpc) = color;
        let color_space = ColorSpace::parse(color_space).ok_or_else(|| {
            invalid(
                py,
                format!(
                    "unknown color_space {color_space:?} (expected srgb, display-p3, adobe-rgb, prophoto or rec2020)"
                ),
            )
        })?;
        let output_profile = match profile {
            Some(bytes) => {
                let intent = RenderingIntent::parse(intent).ok_or_else(|| {
                    invalid(
                        py,
                        format!("unknown intent {intent:?} (expected perceptual, relative, saturation or absolute)"),
                    )
                })?;
                Some(OutputProfile::new(bytes).with_intent(intent).with_black_point_compensation(bpc))
            }
            None => None,
        };
        let opts = DecodeOptions {
            color_space,
            output_profile,
            backend: be,
            output: out,
            threads,
            region,
            crop: crop_rgb,
            demosaic: dm,
            highlights: hl,
            tone: flashraw::Tone::Auto,
            white_balance: wbm,
            white_balance_multipliers: None,
            noise_reduction: flashraw::NoiseReduction::Auto,
            luma_noise_reduction: 0.0,
            chroma_noise_reduction: 0.0,
            chromatic_aberration: false,
            apply_opcodes,
            lens_correction: None,
            allow_software_gpu: false,
            apply_gain_table_map: false,
            limits,
            corruption_policy: policy,
            exposure: levels.0,
            black_point: levels.1,
            white_point: levels.2,
            preview_fallback,
            camera_profile: None,
            cancel: None,
        };
        Ok(Request { opts, backend: be.name().to_string(), active, tile: None, embedded_profile: false })
    }

    /// Decode with the GIL released; returns `(array, info)`.
    fn run_decode<'py>(&self, py: Python<'py>, mut req: Request) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
        let (mut frame, call_ms) = py
            .detach(|| {
                let g = self.read();
                let inner = g.as_ref().ok_or(Failure::Closed)?;
                let raw = &inner.raw;
                guarded(|| {
                    apply_active_crop(raw, &mut req);
                    if req.embedded_profile {
                        req.opts.camera_profile = Some(raw.embedded_camera_profile().ok_or_else(|| {
                            Failure::Flash(flashraw::Error::InvalidArgument(
                                "the file has no embedded camera profile".into(),
                            ))
                        })?);
                    }
                    let t0 = std::time::Instant::now();
                    let frame = with_pool(&mut req.opts, |opts| match req.tile {
                        Some(i) => raw.decode_tile(i, opts),
                        None => raw.decode(opts),
                    })
                    .map_err(Failure::Flash)?;
                    Ok((frame, t0.elapsed().as_secs_f64() * 1e3))
                })
            })
            .map_err(|f| f.into_pyerr(py))?;
        #[cfg(feature = "gpu")]
        if frame.as_gpu().is_some() {
            frame = py.detach(|| frame.download()).map_err(|e| to_pyerr(py, e))?;
        }
        let mut info = convert::frame(&frame, &req.backend);
        info["data_address"] = serde_json::json!(data_address(&frame.data));
        info["stats"]["call_ms"] = serde_json::json!(call_ms);
        let icc = frame.icc_profile().map(|p| PyBytes::new(py, p));
        let shape = shape(&frame);
        let data = std::mem::replace(&mut frame.data, RawPixelData::U8(Vec::new()));
        let array = match data {
            RawPixelData::U8(v) => into_array(py, &shape, v)?,
            RawPixelData::U16(v) => into_array(py, &shape, v)?,
            // Half floats: the u16 bit patterns viewed as float16 (no copy).
            RawPixelData::F16(v) => into_array(py, &shape, v)?.call_method1("view", ("float16",))?,
            RawPixelData::F32(v) => into_array(py, &shape, v)?,
            #[allow(unreachable_patterns)]
            _ => return Err(make_error(py, "NotAvailable", "the frame is not in host memory", None, None)),
        };
        let info = convert::to_py(py, &info)?;
        if let Some(icc) = icc {
            info.set_item("icc_profile", icc)?;
        }
        Ok((array, info))
    }

    /// Resolve a preview selector: `"largest"`, `"smallest"` or an index.
    fn select_preview<'r>(
        py: Python<'_>,
        raw: &'r FlashRaw<'_>,
        which: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<(usize, &'r PreviewInfo)> {
        let all = raw.previews();
        let none = || make_error(py, "NotAvailable", "the file has no embedded preview", None, None);
        let pick = |p: Option<&PreviewInfo>| -> PyResult<(usize, &'r PreviewInfo)> {
            let p = p.ok_or_else(none)?;
            let i = all.iter().position(|x| std::ptr::eq(x, p)).unwrap_or(0);
            Ok((i, &all[i]))
        };
        let Some(which) = which.filter(|w| !w.is_none()) else { return pick(raw.preview()) };
        if let Ok(i) = which.extract::<i64>() {
            let n = all.len() as i64;
            let j = if i < 0 { i + n } else { i };
            if j < 0 || j >= n {
                return Err(make_error(
                    py,
                    "NotAvailable",
                    &format!("preview {i} out of range ({n} previews)"),
                    None,
                    None,
                ));
            }
            return Ok((j as usize, &all[j as usize]));
        }
        match which.extract::<String>()?.as_str() {
            "largest" | "preview" => pick(raw.preview()),
            "smallest" | "thumbnail" => pick(raw.thumbnail()),
            s => Err(invalid(
                py,
                format!("unknown preview selector {s:?} (expected \"largest\", \"smallest\" or an index)"),
            )),
        }
    }
}

/// `(distortion, aberration, vignetting, their strengths, crop, resampling, experimental,
/// policy)`.
type LensArgs<'py> = (
    bool,
    bool,
    bool,
    (f32, f32, f32),
    Bound<'py, pyo3::types::PyString>,
    Bound<'py, pyo3::types::PyString>,
    bool,
    Bound<'py, pyo3::types::PyString>,
);

fn lens_options(py: Python<'_>, a: LensArgs<'_>) -> PyResult<flashraw::lens::LensCorrectionOptions> {
    use flashraw::lens::{LensCorrectionOptions, LensCrop, LensPolicy, Resampling};
    let (distortion, chromatic_aberration, vignetting, strengths, crop, resampling, allow_experimental, policy) = a;
    let policy = policy.to_cow()?;
    let crop = crop.to_cow()?;
    let resampling = resampling.to_cow()?;
    Ok(LensCorrectionOptions {
        policy: LensPolicy::from_name(&policy)
            .ok_or_else(|| invalid(py, format!("unknown lens policy {policy:?} (expected on, camera or off)")))?,
        distortion,
        chromatic_aberration,
        vignetting,
        distortion_strength: strengths.0,
        chromatic_aberration_strength: strengths.1,
        vignetting_strength: strengths.2,
        crop: LensCrop::from_name(&crop)
            .ok_or_else(|| invalid(py, format!("unknown lens crop {crop:?} (expected preserve, auto or expand)")))?,
        resampling: Resampling::from_name(&resampling).ok_or_else(|| {
            invalid(py, format!("unknown resampling {resampling:?} (expected bilinear, bicubic or lanczos3)"))
        })?,
        allow_experimental,
    })
}

#[pymethods]
impl RawFile {
    #[new]
    #[pyo3(signature = (source, max_samples=None, max_dimension=None, camf="essential", strict_camf=false,
        max_output_pixels=None, max_memory=None))]
    #[allow(clippy::too_many_arguments)]
    fn py_new(
        py: Python<'_>,
        source: &Bound<'_, PyAny>,
        max_samples: Option<u64>,
        max_dimension: Option<u32>,
        camf: &str,
        strict_camf: bool,
        max_output_pixels: Option<u64>,
        max_memory: Option<u64>,
    ) -> PyResult<Self> {
        RawFile::open(py, source, max_samples, max_dimension, camf, strict_camf, max_output_pixels, max_memory)
    }

    /// The Foveon sensor planes: `(coding, frame_width, frame_height, planes)`, each plane
    /// `(layer, width, height, stride, dtype, bytes)`.
    fn foveon_sensor<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let g = self.read();
        let inner = g.as_ref().ok_or_else(|| closed_error(py))?;
        let s = py
            .detach(|| guarded(|| inner.raw.foveon_sensor().map_err(Failure::Flash)))
            .map_err(|f| f.into_pyerr(py))?;
        let planes = PyList::empty(py);
        for p in &s.planes {
            let (dtype, bytes) = match &p.samples {
                FoveonSamples::U16(v) => ("uint16", ne_bytes(py, v.iter().map(|x| x.to_ne_bytes()))?),
                FoveonSamples::I16(v) => ("int16", ne_bytes(py, v.iter().map(|x| x.to_ne_bytes()))?),
                _ => return Err(invalid(py, "unknown sample type")),
            };
            planes.append((p.layer.name(), p.width, p.height, p.stride, dtype, bytes))?;
        }
        let coding = format!("{:?}", s.coding).to_lowercase();
        PyTuple::new(
            py,
            [
                coding.into_pyobject(py)?.into_any(),
                s.frame_width.into_pyobject(py)?.into_any(),
                s.frame_height.into_pyobject(py)?.into_any(),
                planes.into_any(),
            ],
        )
    }

    /// The complete CAMF block as a dict, or `None`.
    fn camf<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyDict>>> {
        let g = self.read();
        let inner = g.as_ref().ok_or_else(|| closed_error(py))?;
        let doc = py.detach(|| guarded(|| inner.raw.camf().map_err(Failure::Flash))).map_err(|f| f.into_pyerr(py))?;
        let Some(doc) = doc else { return Ok(None) };
        let out = PyDict::new(py);
        out.set_item("compression", doc.compression)?;
        out.set_item("version", doc.version)?;
        out.set_item("header", doc.header.to_vec())?;
        out.set_item("data", PyBytes::new(py, &doc.data))?;
        out.set_item("warnings", doc.warnings.clone())?;
        let entries = PyList::empty(py);
        for e in &doc.entries {
            let d = PyDict::new(py);
            d.set_item("name", &e.name)?;
            d.set_item("kind", e.kind.name())?;
            d.set_item("version", e.version)?;
            d.set_item("offset", e.range.start)?;
            d.set_item("size", e.range.len())?;
            d.set_item("value_offset", e.value.start - e.range.start)?;
            match doc.value(e) {
                Some(CamfValue::Text(t)) => d.set_item("value", String::from_utf8_lossy(t))?,
                Some(CamfValue::Properties(p)) => d.set_item("value", p)?,
                Some(CamfValue::Matrix(m)) => {
                    let value = (
                        m.element.name(),
                        m.shape(),
                        m.dims.iter().map(|d| d.name).collect::<Vec<_>>(),
                        PyBytes::new(py, m.data),
                    );
                    d.set_item("value", value)?;
                }
                Some(CamfValue::Binary(b) | CamfValue::Unknown(b)) => d.set_item("value", PyBytes::new(py, b))?,
                _ => d.set_item("value", py.None())?,
            }
            entries.append(d)?;
        }
        out.set_item("entries", entries)?;
        Ok(Some(out))
    }

    /// Normalised metadata as a dict.
    #[pyo3(name = "metadata")]
    fn py_metadata<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.metadata(py)
    }

    /// Sensor-buffer geometry and calibration as a dict.
    fn frame_info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let v = self.with(py, |raw| Ok(convert::frame_info(raw.frame_info())))?;
        convert::to_py(py, &v)
    }

    /// What the file supports, as a dict.
    fn capabilities<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let v = self.with(py, |raw| Ok(convert::capabilities(raw)))?;
        convert::to_py(py, &v)
    }

    /// Independently decodable tiles/strips, as a list of dicts.
    fn tiles<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let v = self.with(py, |raw| Ok(convert::units(&raw.units())))?;
        convert::to_py(py, &v)
    }

    /// Container format name (e.g. `"NEF"`).
    #[getter]
    fn format(&self, py: Python<'_>) -> PyResult<&'static str> {
        self.with(py, |raw| Ok(raw.format().name()))
    }

    /// Size of the input in bytes.
    #[getter]
    fn byte_length(&self) -> usize {
        self.byte_length
    }

    /// Milliseconds spent parsing the container in `open`.
    #[getter]
    fn parse_ms(&self, py: Python<'_>) -> PyResult<f64> {
        self.with(py, |raw| Ok(raw.parse_ms()))
    }

    /// How the input is held: `"borrowed"` (zero-copy view of a Python object), `"mapped"`
    /// (memory-mapped path) or `"copied"` (a mutable buffer copied once).
    #[getter]
    fn source(&self) -> &'static str {
        match self.source {
            SourceKind::Borrowed => "borrowed",
            SourceKind::Mapped => "mapped",
            SourceKind::Copied => "copied",
        }
    }

    /// Address of the first input byte (for zero-copy checks).
    #[getter]
    fn source_address(&self, py: Python<'_>) -> PyResult<usize> {
        self.with(py, |raw| Ok(raw.bytes().as_ptr() as usize))
    }

    #[getter]
    fn closed(&self) -> bool {
        self.read().is_none()
    }

    /// Release the input and the decoder (waits for running decodes; idempotent).
    fn close(&self, py: Python<'_>) {
        let taken = py.detach(|| self.inner.write().unwrap_or_else(|e| e.into_inner()).take());
        drop(taken);
    }

    /// Decode the sensor data. Returns `(array, info)`.
    #[pyo3(signature = (
        output, backend="auto", threads=None, region=None, crop=None, demosaic="auto",
        apply_opcodes=true, corruption_policy="recover", tile=None, exposure=0.0, black_point=0.0,
        white_point=1.0, preview_fallback=false, color_space="srgb", output_profile=None,
        intent="perceptual", black_point_compensation=false, highlights="auto", white_balance="as-shot",
        camera_profile=None, camera_profile_embedded=false, chromatic_aberration=false,
        noise_reduction="auto", white_balance_multipliers=None, luma_noise_reduction=0.0,
        chroma_noise_reduction=0.0, tone="auto", cancel=None, apply_gain_table_map=false,
        lens_correction=None, allow_software_gpu=false
    ))]
    #[allow(clippy::too_many_arguments)]
    fn decode<'py>(
        &self,
        py: Python<'py>,
        output: &str,
        backend: &str,
        threads: Option<usize>,
        region: Option<(u32, u32, u32, u32)>,
        crop: Option<&Bound<'py, PyAny>>,
        demosaic: &str,
        apply_opcodes: bool,
        corruption_policy: &str,
        tile: Option<usize>,
        exposure: f32,
        black_point: f32,
        white_point: f32,
        preview_fallback: bool,
        color_space: &str,
        output_profile: Option<&[u8]>,
        intent: &str,
        black_point_compensation: bool,
        highlights: &str,
        white_balance: &str,
        camera_profile: Option<&[u8]>,
        camera_profile_embedded: bool,
        chromatic_aberration: bool,
        noise_reduction: &str,
        white_balance_multipliers: Option<(f32, f32, f32)>,
        luma_noise_reduction: f32,
        chroma_noise_reduction: f32,
        tone: &str,
        cancel: Option<PyRef<'py, crate::cancel::PyCancelToken>>,
        apply_gain_table_map: bool,
        lens_correction: Option<LensArgs<'py>>,
        allow_software_gpu: bool,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
        if camera_profile.is_some() && camera_profile_embedded {
            return Err(invalid(py, "`camera_profile` is either a profile or \"embedded\", not both"));
        }
        let mut req = Self::parse_request(
            py,
            output,
            backend,
            threads,
            region,
            crop,
            (demosaic, highlights, white_balance),
            apply_opcodes,
            corruption_policy,
            (exposure, black_point, white_point),
            preview_fallback,
            (color_space, output_profile, intent, black_point_compensation),
            self.limits,
        )?;
        if tile.is_some() && req.opts.region.is_some() {
            return Err(invalid(py, "`tile` and `region` cannot be combined"));
        }
        req.tile = tile;
        req.opts.chromatic_aberration = chromatic_aberration;
        req.opts.noise_reduction = flashraw::NoiseReduction::parse(noise_reduction).ok_or_else(|| {
            invalid(
                py,
                format!("unknown noise_reduction {noise_reduction:?} (expected auto, off, low, medium or high)"),
            )
        })?;
        req.opts.white_balance_multipliers = white_balance_multipliers.map(|(r, g, b)| [r, g, b]);
        req.opts.luma_noise_reduction = luma_noise_reduction;
        req.opts.chroma_noise_reduction = chroma_noise_reduction;
        req.opts.tone = flashraw::Tone::parse(tone)
            .ok_or_else(|| invalid(py, format!("unknown tone {tone:?} (expected auto, linear or standard)")))?;
        req.opts.apply_gain_table_map = apply_gain_table_map;
        req.opts.lens_correction = lens_correction.map(|l| lens_options(py, l)).transpose()?;
        req.opts.allow_software_gpu = allow_software_gpu;
        req.embedded_profile = camera_profile_embedded;
        req.opts.cancel = cancel.map(|c| c.token.clone());
        if let Some(bytes) = camera_profile {
            req.opts.camera_profile = Some(flashraw::CameraProfile::from_dcp(bytes).map_err(|e| to_pyerr(py, e))?);
        }
        self.run_decode(py, req)
    }

    /// What the file records about its lens, as a dict.
    fn lens_corrections<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let found = self.with(py, |raw| Ok(raw.lens_corrections(&Default::default())))?;
        convert::to_py(py, &convert::lens_corrections(&found))
    }

    /// The gains of the DNG gain table map as native-endian float32 bytes, or `None`.
    fn gain_table_map_gains<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let gains = self.with(py, |raw| {
            Ok(raw.metadata().dng.as_ref().and_then(|d| d.gain_table_map.as_ref()).map(|m| m.gains.clone()))
        })?;
        gains.map(|g| ne_bytes(py, g.iter().map(|x| x.to_ne_bytes()))).transpose()
    }

    /// The EXIF metadata as a standalone TIFF stream, or `None`.
    fn exif_bytes<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.with(py, |raw| Ok(raw.exif_bytes().map(|b| PyBytes::new(py, b))))
    }

    /// The XMP packet, or `None`.
    fn xmp_bytes<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.with(py, |raw| Ok(raw.xmp_bytes().map(|b| PyBytes::new(py, b))))
    }

    /// The encoded bytes of an embedded preview (usually JPEG) and its description.
    #[pyo3(signature = (which=None))]
    fn preview_bytes<'py>(
        &self,
        py: Python<'py>,
        which: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<(Bound<'py, PyBytes>, Bound<'py, PyAny>)> {
        let (bytes, info) = self.with(py, |raw| {
            let (i, p) = Self::select_preview(py, raw, which)?;
            let b = raw.preview_bytes(p).map_err(|e| to_pyerr(py, e))?;
            let mut info = convert::preview(i, p);
            info["byte_length"] = serde_json::json!(b.len());
            Ok((PyBytes::new(py, b), info))
        })?;
        Ok((bytes, convert::to_py(py, &info)?))
    }

    /// Decode a JPEG or uncompressed RGB preview to an `(h, w, 3)` uint8 array (orientation
    /// not applied). Returns `(array, info)`.
    #[pyo3(signature = (which=None))]
    fn decode_preview<'py>(
        &self,
        py: Python<'py>,
        which: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
        let (index, info) = self.with(py, |raw| {
            let (i, p) = Self::select_preview(py, raw, which)?;
            Ok((i, convert::preview(i, p)))
        })?;
        let t0 = std::time::Instant::now();
        let img = py
            .detach(|| {
                let g = self.read();
                let inner = g.as_ref().ok_or(Failure::Closed)?;
                let raw = &inner.raw;
                guarded(|| raw.decode_preview_rgb(&raw.previews()[index]).map_err(Failure::Flash))
            })
            .map_err(|f| f.into_pyerr(py))?;
        let (w, h) = (img.width as usize, img.height as usize);
        if img.rgb.len() != w * h * 3 {
            return Err(make_error(
                py,
                "CorruptFile",
                &format!("preview has {} bytes for {w}x{h} RGB", img.rgb.len()),
                None,
                None,
            ));
        }
        let mut info = info;
        info["width"] = serde_json::json!(w);
        info["height"] = serde_json::json!(h);
        info["decode_ms"] = serde_json::json!(t0.elapsed().as_secs_f64() * 1e3);
        let array = into_array(py, &[h, w, 3], img.rgb)?;
        Ok((array, convert::to_py(py, &info)?))
    }
}
