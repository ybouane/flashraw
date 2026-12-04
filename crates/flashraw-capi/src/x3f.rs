//! Sigma X3F (Foveon) accessors: the sensor planes as stored and the CAMF calibration block.

use crate::error::{FfiError, FfiResult, flashraw_status, guard, guard_silent, guard_value};
use crate::file::{file_ref, flashraw_file};
use flashraw::x3f::{CamfDocument, CamfKind, CamfValue, FoveonCoding, FoveonSamples, FoveonSensor};
use std::ffi::{CString, c_char, c_void};
use std::sync::Arc;

/// The sensor planes of an X3F file (opaque).
pub struct flashraw_foveon_sensor {
    sensor: FoveonSensor,
}

/// One layer of a Foveon sensor, filled by `flashraw_foveon_sensor_plane()`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_foveon_plane {
    /// `sizeof(flashraw_foveon_plane)`, set by the caller.
    pub size: u32,
    /// 0 bottom, 1 middle, 2 top.
    pub layer: u32,
    pub width: u32,
    pub height: u32,
    /// Samples from one row to the next.
    pub stride: u32,
    /// 1: `data` holds `int16_t` running sums (Huffman codings), 0: `uint16_t`.
    pub sample_signed: u32,
    /// Size of the developed frame the planes make up.
    pub frame_width: u32,
    pub frame_height: u32,
    /// 0 Huffman, 1 packed, 2 TRUE, 3 Quattro.
    pub coding: u32,
    /// `stride * height` samples, valid until `flashraw_foveon_sensor_free()`.
    pub data: *const c_void,
}

/// The CAMF block of an X3F file (opaque).
pub struct flashraw_camf {
    doc: Arc<CamfDocument>,
    /// NUL-terminated entry names.
    names: Vec<CString>,
}

/// One entry of the CAMF block, filled by `flashraw_camf_get_entry()`. Pointers are valid until
/// `flashraw_camf_free()`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct flashraw_camf_entry {
    /// `sizeof(flashraw_camf_entry)`, set by the caller.
    pub size: u32,
    /// 0 text, 1 properties, 2 matrix, 3 binary, 4 unknown.
    pub kind: u32,
    pub version: u32,
    /// Matrix element type code (0 i16, 1 i32, 2 u32, 3 f32, 5 u8, 6 u16), else -1.
    pub element: i32,
    pub name: *const c_char,
    /// The whole entry within `flashraw_camf_data()`, and its value's offset within the entry.
    pub offset: usize,
    pub length: usize,
    pub value_offset: usize,
    /// Matrix dimensions (outermost first).
    pub ndim: u32,
    pub dims: [u32; 8],
    /// The matrix elements (little-endian), the text, or the binary or unknown value; NULL
    /// for property lists.
    pub payload: *const u8,
    pub payload_len: usize,
}

/// Decode the sensor planes of a Sigma X3F file as stored: three layers at their own
/// resolutions, without repairs, offsets, gains, replication or colour conversion. Free the
/// handle with `flashraw_foveon_sensor_free()`. Other formats give
/// `FLASHRAW_ERROR_UNSUPPORTED_FORMAT`.
///
/// # Safety
/// `f` must be NULL or a live handle; `out` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_file_foveon_sensor(
    f: *const flashraw_file,
    out: *mut *mut flashraw_foveon_sensor,
) -> flashraw_status {
    guard(|| {
        if out.is_null() {
            return Err(FfiError::null("out"));
        }
        // SAFETY: `out` is writable (contract).
        unsafe { out.write(std::ptr::null_mut()) };
        // SAFETY: caller contract on `f`.
        let f = unsafe { file_ref(f) }?;
        let sensor = f.raw.foveon_sensor()?;
        // SAFETY: as above.
        unsafe { out.write(Box::into_raw(Box::new(flashraw_foveon_sensor { sensor }))) };
        Ok(())
    })
}

/// Fill `out` with layer `index` (0 bottom, 1 middle, 2 top). `out->size` must be
/// `sizeof(flashraw_foveon_plane)`.
///
/// # Safety
/// `s` must be NULL or a live handle; `out` must be NULL or point to a writable struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_foveon_sensor_plane(
    s: *const flashraw_foveon_sensor,
    index: u32,
    out: *mut flashraw_foveon_plane,
) -> flashraw_status {
    guard(|| {
        // SAFETY: caller contract.
        let s = unsafe { s.as_ref() }.ok_or_else(|| FfiError::null("sensor"))?;
        // SAFETY: caller contract.
        let out = unsafe { output(out, "flashraw_foveon_plane") }?;
        let p = s.sensor.planes.get(index as usize).ok_or_else(|| FfiError::invalid("plane index above 2"))?;
        let (signed, data) = match &p.samples {
            FoveonSamples::U16(v) => (0, v.as_ptr().cast()),
            FoveonSamples::I16(v) => (1, v.as_ptr().cast()),
            _ => return Err(FfiError::not_available("unknown sample type")),
        };
        *out = flashraw_foveon_plane {
            size: out.size,
            layer: index,
            width: p.width,
            height: p.height,
            stride: p.stride,
            sample_signed: signed,
            frame_width: s.sensor.frame_width,
            frame_height: s.sensor.frame_height,
            coding: match s.sensor.coding {
                FoveonCoding::Huffman => 0,
                FoveonCoding::Packed => 1,
                FoveonCoding::True => 2,
                _ => 3,
            },
            data,
        };
        Ok(())
    })
}

/// Free a sensor handle (NULL is allowed).
///
/// # Safety
/// `s` must be NULL or a handle not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_foveon_sensor_free(s: *mut flashraw_foveon_sensor) {
    guard_silent((), || {
        if !s.is_null() {
            // SAFETY: created by Box::into_raw and not yet freed (contract).
            drop(unsafe { Box::from_raw(s) });
        }
    })
}

/// The complete CAMF calibration block of an X3F file (decoded once per file). Free the handle
/// with `flashraw_camf_free()`. `FLASHRAW_ERROR_NOT_AVAILABLE` when there is none.
///
/// # Safety
/// `f` must be NULL or a live handle; `out` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_file_camf(f: *const flashraw_file, out: *mut *mut flashraw_camf) -> flashraw_status {
    guard(|| {
        if out.is_null() {
            return Err(FfiError::null("out"));
        }
        // SAFETY: `out` is writable (contract).
        unsafe { out.write(std::ptr::null_mut()) };
        // SAFETY: caller contract on `f`.
        let f = unsafe { file_ref(f) }?;
        let doc = f.raw.camf()?.ok_or_else(|| FfiError::not_available("the file has no CAMF block"))?;
        let names = doc.entries.iter().map(|e| CString::new(e.name.replace('\0', "")).unwrap_or_default()).collect();
        // SAFETY: as above.
        unsafe { out.write(Box::into_raw(Box::new(flashraw_camf { doc, names }))) };
        Ok(())
    })
}

/// # Safety
/// `c` must be NULL or a live handle.
unsafe fn camf_ref<'a>(c: *const flashraw_camf) -> FfiResult<&'a flashraw_camf> {
    // SAFETY: caller contract.
    unsafe { c.as_ref() }.ok_or_else(|| FfiError::null("camf"))
}

/// The whole decompressed block; stores its length in `*len`.
///
/// # Safety
/// `c` must be NULL or a live handle; `len` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_data(c: *const flashraw_camf, len: *mut usize) -> *const u8 {
    guard_value(std::ptr::null(), || {
        // SAFETY: caller contract.
        let c = unsafe { camf_ref(c) }?;
        if len.is_null() {
            return Err(FfiError::null("len"));
        }
        // SAFETY: `len` is writable (contract).
        unsafe { len.write(c.doc.data.len()) };
        Ok(c.doc.data.as_ptr())
    })
}

/// The block's coding (2, 4 or 5); 0 for a NULL handle.
///
/// # Safety
/// `c` must be NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_compression(c: *const flashraw_camf) -> u32 {
    // SAFETY: caller contract.
    guard_value(0, || Ok(unsafe { camf_ref(c) }?.doc.compression))
}

/// Number of entries.
///
/// # Safety
/// `c` must be NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_entry_count(c: *const flashraw_camf) -> usize {
    // SAFETY: caller contract.
    guard_value(0, || Ok(unsafe { camf_ref(c) }?.doc.entries.len()))
}

/// Fill `out` with entry `index`. `out->size` must be `sizeof(flashraw_camf_entry)`.
///
/// # Safety
/// `c` must be NULL or a live handle; `out` must be NULL or point to a writable struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_get_entry(
    c: *const flashraw_camf,
    index: usize,
    out: *mut flashraw_camf_entry,
) -> flashraw_status {
    guard(|| {
        // SAFETY: caller contract.
        let c = unsafe { camf_ref(c) }?;
        // SAFETY: caller contract.
        let out = unsafe { output(out, "flashraw_camf_entry") }?;
        let e = c.doc.entries.get(index).ok_or_else(|| FfiError::invalid("entry index out of range"))?;
        let mut r = flashraw_camf_entry {
            size: out.size,
            kind: match e.kind {
                CamfKind::Text => 0,
                CamfKind::Properties => 1,
                CamfKind::Matrix => 2,
                CamfKind::Binary => 3,
                _ => 4,
            },
            version: e.version,
            element: -1,
            name: c.names[index].as_ptr(),
            offset: e.range.start,
            length: e.range.len(),
            value_offset: e.value.start - e.range.start,
            ndim: 0,
            dims: [0; 8],
            payload: std::ptr::null(),
            payload_len: 0,
        };
        let payload = match c.doc.value(e) {
            Some(CamfValue::Matrix(m)) => {
                use flashraw::x3f::CamfElement as El;
                r.element = match m.element {
                    El::I16 => 0,
                    El::I32 => 1,
                    El::U32 => 2,
                    El::F32 => 3,
                    El::U8 => 5,
                    El::U16 => 6,
                    _ => -1,
                };
                r.ndim = m.dims.len() as u32;
                for (o, d) in r.dims.iter_mut().zip(&m.dims) {
                    *o = d.size;
                }
                Some(m.data)
            }
            Some(CamfValue::Text(t)) => Some(t),
            Some(CamfValue::Binary(b) | CamfValue::Unknown(b)) => Some(b),
            _ => None,
        };
        if let Some(p) = payload {
            r.payload = p.as_ptr();
            r.payload_len = p.len();
        }
        *out = r;
        Ok(())
    })
}

/// Number of pairs of the property list at entry `index` (0 for other entries).
///
/// # Safety
/// `c` must be NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_property_count(c: *const flashraw_camf, index: usize) -> usize {
    guard_value(0, || {
        // SAFETY: caller contract.
        let c = unsafe { camf_ref(c) }?;
        let e = c.doc.entries.get(index).ok_or_else(|| FfiError::invalid("entry index out of range"))?;
        Ok(match c.doc.value(e) {
            Some(CamfValue::Properties(p)) => p.len(),
            _ => 0,
        })
    })
}

/// Pair `pair` of the property list at entry `index`: `*key` and `*value` point to
/// NUL-terminated strings inside the block.
///
/// # Safety
/// `c` must be NULL or a live handle; `key` and `value` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_property(
    c: *const flashraw_camf,
    index: usize,
    pair: usize,
    key: *mut *const c_char,
    value: *mut *const c_char,
) -> flashraw_status {
    guard(|| {
        // SAFETY: caller contract.
        let c = unsafe { camf_ref(c) }?;
        if key.is_null() || value.is_null() {
            return Err(FfiError::null("key or value"));
        }
        let e = c.doc.entries.get(index).ok_or_else(|| FfiError::invalid("entry index out of range"))?;
        let Some(CamfValue::Properties(pairs)) = c.doc.value(e) else {
            return Err(FfiError::invalid("the entry is not a property list"));
        };
        let (k, v) = pairs.get(pair).ok_or_else(|| FfiError::invalid("pair index out of range"))?;
        // The strings are NUL-terminated inside the block (the parser requires it).
        // SAFETY: the out pointers are writable (contract).
        unsafe {
            key.write(k.as_ptr().cast());
            value.write(v.as_ptr().cast());
        }
        Ok(())
    })
}

/// Free a CAMF handle (NULL is allowed).
///
/// # Safety
/// `c` must be NULL or a handle not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flashraw_camf_free(c: *mut flashraw_camf) {
    guard_silent((), || {
        if !c.is_null() {
            // SAFETY: created by Box::into_raw and not yet freed (contract).
            drop(unsafe { Box::from_raw(c) });
        }
    })
}

/// A caller's output struct whose first field holds its size, which must be ours.
///
/// # Safety
/// `p` must be NULL or point to a writable struct starting with a `uint32_t` size.
unsafe fn output<'a, T>(p: *mut T, what: &str) -> FfiResult<&'a mut T> {
    if p.is_null() {
        return Err(FfiError::null("out"));
    }
    // SAFETY: the first field is a readable u32 (contract).
    let size = unsafe { (p as *const u32).read_unaligned() } as usize;
    if size != std::mem::size_of::<T>() {
        return Err(FfiError::invalid(format!("`{what}.size` is {size}, expected {}", std::mem::size_of::<T>())));
    }
    // SAFETY: the struct is writable and of our size.
    Ok(unsafe { &mut *p })
}
