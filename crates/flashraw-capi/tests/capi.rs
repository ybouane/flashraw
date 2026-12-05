//! Tests of the C ABI through the exported `extern "C"` functions, used exactly as C code
//! would: raw pointers, out-parameters, status codes and the thread-local last error.

#[path = "../../flashraw/tests/common/fixtures.rs"]
mod fixtures;

use fixtures::Fixtures;
use flashraw_capi::*;
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::ptr::{null, null_mut};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../npm/tests/fixtures").join(name)
}

fn cstr<'a>(p: *const c_char) -> Option<&'a str> {
    // SAFETY: the library returns NULL or valid NUL-terminated strings.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_str().unwrap())
}

/// The thread's last error message, checked against the message style: lower case at the
/// start unless the first word is an acronym or identifier, no trailing period or space.
fn last_error() -> String {
    let m = cstr(flashraw_last_error_message()).unwrap_or("").to_string();
    if !m.is_empty() {
        assert_eq!(m.trim(), m, "stray whitespace in {m:?}");
        assert!(!m.ends_with('.') || m.ends_with("..."), "trailing period in {m:?}");
        let word = m.split([' ', ':']).next().unwrap_or("");
        assert!(
            !word.starts_with(|c: char| c.is_uppercase())
                || word.chars().skip(1).any(|c| c.is_uppercase() || c.is_ascii_digit()),
            "capitalised message {m:?}"
        );
    }
    m
}

fn open_path(p: &std::path::Path) -> *mut flashraw_file {
    let c = CString::new(p.to_str().unwrap()).unwrap();
    let mut f = null_mut();
    // SAFETY: valid string and out pointer.
    let s = unsafe { flashraw_open_path(c.as_ptr(), null(), &mut f) };
    assert_eq!(s, flashraw_status::FLASHRAW_OK, "{}", last_error());
    assert!(!f.is_null());
    f
}

fn options() -> flashraw_decode_options {
    let mut o = std::mem::MaybeUninit::<flashraw_decode_options>::zeroed();
    // SAFETY: valid out pointer.
    assert_eq!(unsafe { flashraw_decode_options_init(o.as_mut_ptr()) }, flashraw_status::FLASHRAW_OK);
    // SAFETY: initialised by the call above.
    let mut o = unsafe { o.assume_init() };
    // No output is chosen by default; most tests look at the sensor data.
    assert_eq!(o.output, flashraw_output_format::FLASHRAW_OUTPUT_UNSPECIFIED as i32);
    o.output = flashraw_output_format::FLASHRAW_OUTPUT_RAW_U16 as i32;
    o
}

fn decode(f: *const flashraw_file, o: &flashraw_decode_options) -> Result<*mut flashraw_frame, flashraw_status> {
    let mut fr = null_mut();
    // SAFETY: live file, initialised options, valid out pointer.
    let s = unsafe { flashraw_decode(f, o, &mut fr) };
    if s == flashraw_status::FLASHRAW_OK { Ok(fr) } else { Err(s) }
}

fn fnv_u16(d: &[u16]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &v in d {
        for b in v.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// A 16x8 16-bit uncompressed DNG missing the last `missing` bytes of its strip.
fn truncated_dng(missing: usize) -> Vec<u8> {
    let e: [(u16, u16, u32, u32); 12] = [
        (0x0100, 4, 1, 16),
        (0x0101, 4, 1, 8),
        (0x0102, 3, 1, 16),
        (0x0103, 3, 1, 1),
        (0x0106, 3, 1, 32803),
        (0x0111, 4, 1, 8 + 2 + 12 * 12 + 4),
        (0x0115, 3, 1, 1),
        (0x0116, 4, 1, 8),
        (0x0117, 4, 1, 256),
        (0x828D, 3, 2, 2 | (2 << 16)),
        (0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2])),
        (0xC612, 1, 4, u32::from_le_bytes([1, 4, 0, 0])),
    ];
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend((e.len() as u16).to_le_bytes());
    for (tag, typ, count, v) in e {
        out.extend(tag.to_le_bytes());
        out.extend(typ.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(v.to_le_bytes());
    }
    out.extend(0u32.to_le_bytes());
    out.extend((0..128u16).flat_map(|i| (i * 31 + 1).to_le_bytes()));
    out.truncate(out.len() - missing);
    out
}

#[test]
fn version_and_probe() {
    assert_eq!(cstr(flashraw_version()), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(flashraw_abi_version(), FLASHRAW_ABI_VERSION);
    assert_eq!(flashraw_version_number() >> 16, env!("CARGO_PKG_VERSION_MAJOR").parse::<u32>().unwrap());
    let dng = std::fs::read(fixture("canon-a410-chdk.dng")).unwrap();
    // SAFETY: valid slices.
    unsafe {
        assert!(flashraw_supports(dng.as_ptr(), dng.len()));
        assert_eq!(cstr(flashraw_detect_format(dng.as_ptr(), dng.len())), Some("DNG"));
        assert!(!flashraw_supports(b"hello world".as_ptr(), 11));
        assert!(!flashraw_supports(null(), 0));
        assert!(flashraw_detect_format(null(), 0).is_null());
    }
    assert_eq!(cstr(flashraw_error_kind_name(3)), Some("CorruptFile"));
    assert_eq!(cstr(flashraw_error_kind_name(999)), Some("Unknown"));
    assert_eq!(cstr(flashraw_stage_name(2)), Some("Entropy decode"));
    assert_eq!(cstr(flashraw_output_format_name(4)), Some("rgba8"));
    assert!(flashraw_output_format_name(42).is_null());
    let mut o = -1;
    // SAFETY: valid string and out pointer.
    assert_eq!(unsafe { flashraw_output_format_parse(c"Linear_RGB".as_ptr(), &mut o) }, flashraw_status::FLASHRAW_OK);
    assert_eq!(o, flashraw_output_format::FLASHRAW_OUTPUT_LINEAR_RGB_F32 as i32);
}

#[test]
fn metadata_and_raw_decode_match_expected() {
    let f = open_path(&fixture("canon-a410-chdk.dng"));
    // SAFETY: `f` is a live handle for the whole block, freed at the end.
    unsafe {
        assert_eq!(cstr(flashraw_file_make(f)), Some("Canon"));
        assert_eq!(cstr(flashraw_file_canonical_model(f)), Some("PowerShot A410"));
        assert_eq!(cstr(flashraw_file_format_name(f)), Some("DNG"));
        assert_eq!(cstr(flashraw_file_string(f, 4)), Some("Canon PowerShot A410"));
        assert!(flashraw_file_string(f, 99).is_null());
        assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        assert_eq!((flashraw_file_raw_width(f), flashraw_file_raw_height(f)), (2144, 1560));
        assert_eq!(flashraw_file_cpp(f), 1);
        assert!((1..=8).contains(&flashraw_file_orientation(f)));
        assert_eq!(flashraw_file_sensor_layout(f), flashraw_sensor_layout::FLASHRAW_LAYOUT_BAYER as i32);
        let mut cfa = std::mem::zeroed::<flashraw_cfa>();
        assert!(flashraw_file_cfa(f, &mut cfa));
        assert_eq!((cfa.width, cfa.height, &cfa.colors[..4]), (2, 2, &[0u8, 1, 1, 2][..]));
        let mut white = [0u32; 8];
        let n = flashraw_file_white_level(f, white.as_mut_ptr(), white.len());
        assert!(n >= 1);
        assert_eq!(flashraw_file_white_level_max(f), 1023);
        assert!(!flashraw_file_white_balance_applied(f));
        let mut bi = flashraw_black_level::default();
        let mut bv = [0f32; 64];
        let nb = flashraw_file_black_level(f, &mut bi, bv.as_mut_ptr(), bv.len());
        assert_eq!(nb as u32, bi.count);
        assert!(bi.rows >= 1 && bi.cols >= 1);
        // Size query without a buffer.
        assert_eq!(flashraw_file_black_level(f, null_mut(), null_mut(), 0), nb);
        let mut active = flashraw_rect::default();
        assert_eq!(flashraw_file_active_area(f, &mut active), flashraw_status::FLASHRAW_OK);
        assert!(active.width > 0 && active.width <= 2144);
        let n_color = flashraw_file_color_matrix_count(f, 0);
        if n_color > 0 {
            let mut m = std::mem::zeroed::<flashraw_color_matrix>();
            assert_eq!(flashraw_file_color_matrix(f, 0, 0, &mut m), flashraw_status::FLASHRAW_OK);
            assert_eq!((m.rows, m.cols), (3, 3));
        }
        assert_eq!(
            flashraw_file_color_matrix(f, 0, 1000, &mut std::mem::zeroed()),
            flashraw_status::FLASHRAW_ERROR_NOT_AVAILABLE
        );
        assert_eq!(flashraw_file_color_matrix_count(f, 7), 0);
        assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);

        // JSON escape hatch.
        let j = flashraw_file_metadata_json(f);
        let v: serde_json::Value = serde_json::from_str(cstr(j).unwrap()).unwrap();
        flashraw_string_free(j);
        assert_eq!(v["format"], "DNG");
        assert_eq!(v["metadata"]["make"], "Canon");
        assert_eq!(v["frame_info"]["width"], 2144);
        assert_eq!(v["frame_info"]["white_balance_applied"], false);
        assert_eq!(v["abi_version"], 1);

        // Default decode: raw u16, full buffer, pinned hash.
        let fr = decode(f, &options()).unwrap();
        assert_eq!((flashraw_frame_width(fr), flashraw_frame_height(fr), flashraw_frame_cpp(fr)), (2144, 1560, 1));
        assert_eq!(flashraw_frame_sample_type(fr), flashraw_sample_type::FLASHRAW_SAMPLE_U16 as i32);
        assert_eq!(flashraw_frame_output_format(fr), 0);
        assert_eq!(flashraw_frame_sample_count(fr), 2144 * 1560);
        assert_eq!(flashraw_frame_data_len(fr), 2144 * 1560 * 2);
        let data = std::slice::from_raw_parts(flashraw_frame_data(fr) as *const u16, flashraw_frame_sample_count(fr));
        // As stored: the file's bad-pixel opcode (list 1) is left to developed outputs.
        assert_eq!(format!("{:016x}", fnv_u16(data)), "437b0ba5c16a94b6");
        assert!(!flashraw_frame_is_incomplete(fr));
        assert!(!flashraw_frame_white_balance_applied(fr));
        assert_eq!(flashraw_frame_warning_count(fr), 0);
        assert!(flashraw_frame_warning(fr, 0).is_null());
        assert!(cstr(flashraw_frame_backend(fr)).unwrap().starts_with("CPU"));
        assert!(flashraw_frame_postprocess_backend(fr).is_null());
        assert_eq!(flashraw_frame_color_at(fr, 0, 0), 0);
        assert_eq!(flashraw_frame_color_at(fr, 1, 1), 2);
        let mut st =
            flashraw_decode_stats { size: std::mem::size_of::<flashraw_decode_stats>() as u32, ..Default::default() };
        assert_eq!(flashraw_frame_stats(fr, &mut st), flashraw_status::FLASHRAW_OK);
        assert!(st.total_ms > 0.0 && st.threads >= 1);
        assert_eq!(st.output_bytes, 2144 * 1560 * 2);
        assert_eq!(st.size, std::mem::size_of::<flashraw_decode_stats>() as u32);
        let j = flashraw_frame_json(fr);
        let v: serde_json::Value = serde_json::from_str(cstr(j).unwrap()).unwrap();
        flashraw_string_free(j);
        assert_eq!(v["output"], "raw-u16");
        assert_eq!(v["incomplete"], false);
        flashraw_frame_free(fr);

        // Region decode.
        let mut o = options();
        o.use_region = 1;
        o.region = flashraw_rect { x: 100, y: 50, width: 64, height: 32 };
        let fr = decode(f, &o).unwrap();
        assert_eq!((flashraw_frame_width(fr), flashraw_frame_height(fr)), (64, 32));
        let (mut x, mut y) = (0, 0);
        assert_eq!(flashraw_frame_origin(fr, &mut x, &mut y), flashraw_status::FLASHRAW_OK);
        assert_eq!((x, y), (100, 50));
        flashraw_frame_free(fr);

        // RGB outputs.
        for (out, cpp, ty) in [
            (flashraw_output_format::FLASHRAW_OUTPUT_RGBA8, 4, flashraw_sample_type::FLASHRAW_SAMPLE_U8),
            (flashraw_output_format::FLASHRAW_OUTPUT_LINEAR_RGB_F32, 3, flashraw_sample_type::FLASHRAW_SAMPLE_F32),
            (flashraw_output_format::FLASHRAW_OUTPUT_NORMALIZED_F32, 1, flashraw_sample_type::FLASHRAW_SAMPLE_F32),
            (flashraw_output_format::FLASHRAW_OUTPUT_RAW_F32, 1, flashraw_sample_type::FLASHRAW_SAMPLE_F32),
            (flashraw_output_format::FLASHRAW_OUTPUT_RGB16, 3, flashraw_sample_type::FLASHRAW_SAMPLE_U16),
            (flashraw_output_format::FLASHRAW_OUTPUT_LINEAR_RGB16, 3, flashraw_sample_type::FLASHRAW_SAMPLE_U16),
            (flashraw_output_format::FLASHRAW_OUTPUT_LINEAR_RGB_F16, 3, flashraw_sample_type::FLASHRAW_SAMPLE_F16),
        ] {
            let mut o = options();
            o.output = out as i32;
            o.threads = 2;
            let fr = decode(f, &o).unwrap();
            assert_eq!(flashraw_frame_cpp(fr), cpp);
            assert_eq!(flashraw_frame_sample_type(fr), ty as i32);
            assert_eq!(flashraw_frame_output_format(fr), out as i32);
            let elem = match ty {
                flashraw_sample_type::FLASHRAW_SAMPLE_U8 => 1,
                flashraw_sample_type::FLASHRAW_SAMPLE_U16 | flashraw_sample_type::FLASHRAW_SAMPLE_F16 => 2,
                _ => 4,
            };
            assert_eq!(
                flashraw_frame_data_len(fr),
                (flashraw_frame_width(fr) * flashraw_frame_height(fr) * cpp) as usize * elem
            );
            flashraw_frame_free(fr);
        }
        // Exposure and black/white points: +1 EV doubles linear values.
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_LINEAR_RGB_F32 as i32;
        o.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_HALF_SIZE as i32;
        let base = decode(f, &o).unwrap();
        o.exposure = 1.0;
        let bright = decode(f, &o).unwrap();
        let n = flashraw_frame_sample_count(base);
        let a = std::slice::from_raw_parts(flashraw_frame_data(base) as *const f32, n);
        let b = std::slice::from_raw_parts(flashraw_frame_data(bright) as *const f32, n);
        assert!(a.iter().zip(b).all(|(x, y)| *y == *x * 2.0));
        flashraw_frame_free(base);
        flashraw_frame_free(bright);
        o.exposure = 0.0;
        o.black_point = 0.5;
        o.white_point = 0.5;
        let mut fr = null_mut();
        assert_eq!(flashraw_decode(f, &o, &mut fr), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        // Half-size demosaic.
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RGBA8 as i32;
        o.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_HALF_SIZE as i32;
        o.crop = 0;
        let fr = decode(f, &o).unwrap();
        assert!(flashraw_frame_width(fr) <= 2144 / 2 + 1);
        flashraw_frame_free(fr);
        flashraw_file_free(f);
    }
}

#[test]
fn color_spaces_and_profiles() {
    let f = open_path(&fixture("canon-5d3-lossy.dng"));
    // SAFETY: live handle until freed at the end; buffers outlive each call.
    unsafe {
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RGBA8 as i32;
        o.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_HALF_SIZE as i32;
        let srgb = decode(f, &o).unwrap();
        assert_eq!(flashraw_frame_color_space(srgb), flashraw_color_space::FLASHRAW_COLOR_SPACE_SRGB as i32);
        let mut len = 0usize;
        let p = flashraw_frame_icc_profile(srgb, &mut len);
        assert!(!p.is_null() && len > 128);
        assert_eq!(std::slice::from_raw_parts(p.add(36), 4), b"acsp");
        o.color_space = flashraw_color_space::FLASHRAW_COLOR_SPACE_DISPLAY_P3 as i32;
        let p3 = decode(f, &o).unwrap();
        assert_eq!(flashraw_frame_color_space(p3), flashraw_color_space::FLASHRAW_COLOR_SPACE_DISPLAY_P3 as i32);
        let n = flashraw_frame_sample_count(p3);
        let a = std::slice::from_raw_parts(flashraw_frame_data(srgb) as *const u8, n);
        let b = std::slice::from_raw_parts(flashraw_frame_data(p3) as *const u8, n);
        assert_ne!(a, b, "P3 differs from sRGB for a saturated scene");
        // The standalone profile getter matches the frame's profile.
        let need = flashraw_icc_profile(1, false, std::ptr::null_mut(), 0);
        let mut buf = vec![0u8; need];
        assert_eq!(flashraw_icc_profile(1, false, buf.as_mut_ptr(), buf.len()), need);
        let mut plen = 0usize;
        let pp = flashraw_frame_icc_profile(p3, &mut plen);
        assert_eq!(std::slice::from_raw_parts(pp, plen), &buf[..]);
        assert_eq!(flashraw_icc_profile(99, false, std::ptr::null_mut(), 0), 0);
        // Raw outputs carry no profile, and a colour space for them is refused.
        let mut raw = options();
        raw.color_space = flashraw_color_space::FLASHRAW_COLOR_SPACE_PROPHOTO as i32;
        assert_eq!(decode(f, &raw), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        let r = decode(f, &options()).unwrap();
        assert!(flashraw_frame_icc_profile(r, &mut len).is_null() && len == 0);
        for fr in [srgb, r] {
            flashraw_frame_free(fr);
        }
        // Unknown colour space and malformed profiles are errors, not crashes.
        o.color_space = 99;
        let mut fr = null_mut();
        assert_eq!(flashraw_decode(f, &o, &mut fr), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        o.color_space = 0;
        let junk = [0x42u8; 300];
        o.output_profile = junk.as_ptr();
        o.output_profile_len = junk.len();
        assert_eq!(flashraw_decode(f, &o, &mut fr), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        // A valid profile (the P3 one) is accepted when this build converts profiles.
        o.output_profile = buf.as_ptr();
        o.output_profile_len = buf.len();
        let st = flashraw_decode(f, &o, &mut fr);
        if flashraw_icc_supported() {
            assert_eq!(st, flashraw_status::FLASHRAW_OK);
            assert_eq!(flashraw_frame_color_space(fr), flashraw_color_space::FLASHRAW_COLOR_SPACE_CUSTOM as i32);
            let n = flashraw_frame_sample_count(fr);
            let c = std::slice::from_raw_parts(flashraw_frame_data(fr) as *const u8, n);
            let b = std::slice::from_raw_parts(flashraw_frame_data(p3) as *const u8, n);
            let worst = b.iter().zip(c).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
            assert!(worst <= 1, "profile path vs built-in P3: {worst}");
            flashraw_frame_free(fr);
        } else {
            assert_eq!(st, flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        }
        flashraw_frame_free(p3);
        flashraw_file_free(f);
    }
}

#[test]
fn camera_profiles() {
    let f = open_path(&fixture("canon-5d3-lossy.dng"));
    let plain = open_path(&fixture("canon-5d3-mlv.dng"));
    // SAFETY: live handles; buffers outlive the calls.
    unsafe {
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RGBA8 as i32;
        o.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_HALF_SIZE as i32;
        let base = decode(f, &o).unwrap();
        let data =
            |fr| std::slice::from_raw_parts(flashraw_frame_data(fr) as *const u8, flashraw_frame_sample_count(fr));
        // The embedded profile changes the colours.
        o.camera_profile_embedded = 1;
        let emb = decode(f, &o).unwrap();
        assert_ne!(data(base), data(emb));
        // The same profile as .dcp bytes renders identically.
        let dcp = flashraw::FlashRaw::open_path(fixture("canon-5d3-lossy.dng"))
            .unwrap()
            .embedded_camera_profile()
            .unwrap()
            .to_dcp();
        o.camera_profile_embedded = 0;
        o.camera_profile = dcp.as_ptr();
        o.camera_profile_len = dcp.len();
        let from_bytes = decode(f, &o).unwrap();
        assert_eq!(data(emb), data(from_bytes));
        // Both at once, junk bytes and a file without an embedded profile are errors.
        o.camera_profile_embedded = 1;
        assert_eq!(decode(f, &o).unwrap_err(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        let junk = [7u8; 64];
        o.camera_profile_embedded = 0;
        o.camera_profile = junk.as_ptr();
        o.camera_profile_len = junk.len();
        assert_eq!(decode(f, &o).unwrap_err(), flashraw_status::FLASHRAW_ERROR_UNSUPPORTED_FORMAT);
        o.camera_profile = null();
        o.camera_profile_len = 0;
        o.camera_profile_embedded = 1;
        assert_eq!(decode(plain, &o).unwrap_err(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        assert!(last_error().contains("no embedded camera profile"));
        // A caller built against the header before the field existed gets no profile.
        let mut old = options();
        old.output = flashraw_output_format::FLASHRAW_OUTPUT_RGBA8 as i32;
        old.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_HALF_SIZE as i32;
        old.size = std::mem::offset_of!(flashraw_decode_options, camera_profile) as u32;
        let unchanged = decode(f, &old).unwrap();
        assert_eq!(data(base), data(unchanged));
        for fr in [base, emb, from_bytes, unchanged] {
            flashraw_frame_free(fr);
        }
        flashraw_file_free(f);
        flashraw_file_free(plain);
    }
}

#[test]
fn previews_are_zero_copy() {
    let f = open_path(&fixture("canon-5d3-lossy.dng"));
    // SAFETY: live handle until freed at the end.
    unsafe {
        let n = flashraw_file_preview_count(f);
        assert_eq!(n, 3);
        let largest = flashraw_file_largest_preview(f);
        assert!(largest >= 0 && (largest as usize) < n);
        let mut info =
            flashraw_preview_info { size: std::mem::size_of::<flashraw_preview_info>() as u32, ..Default::default() };
        assert_eq!(flashraw_file_preview_info(f, largest as usize, &mut info), flashraw_status::FLASHRAW_OK);
        let mut len = 0usize;
        let p = flashraw_file_preview_bytes(f, largest as usize, &mut len);
        assert!(!p.is_null());
        assert_eq!(len as u64, info.length);
        if info.encoding == flashraw_preview_encoding::FLASHRAW_PREVIEW_JPEG as i32 {
            assert_eq!(std::slice::from_raw_parts(p, 2), &[0xFF, 0xD8]);
        }
        assert!(flashraw_file_preview_bytes(f, 99, &mut len).is_null());
        assert_eq!(len, 0);
        assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_ERROR_NOT_AVAILABLE);
        // An output struct with a bad size is rejected, not overrun.
        let mut bad = flashraw_preview_info::default();
        assert_eq!(flashraw_file_preview_info(f, 0, &mut bad), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        flashraw_file_free(f);
    }
}

#[test]
fn memory_sources() {
    let bytes = std::fs::read(fixture("canon-5d3-mlv.dng")).unwrap();
    // SAFETY: `bytes` outlives the borrowed handle, which is freed before it is dropped.
    unsafe {
        let mut f = null_mut();
        assert_eq!(flashraw_open_memory(bytes.as_ptr(), bytes.len(), null(), &mut f), flashraw_status::FLASHRAW_OK);
        let fr = decode(f, &options()).unwrap();
        let data = std::slice::from_raw_parts(flashraw_frame_data(fr) as *const u16, flashraw_frame_sample_count(fr));
        assert_eq!(format!("{:016x}", fnv_u16(data)), "ec88ca511154e121");
        flashraw_file_free(f);
        // Frames outlive their file.
        assert_eq!(flashraw_frame_width(fr), 1920);
        flashraw_frame_free(fr);

        let mut f = null_mut();
        let copy = bytes.clone();
        assert_eq!(flashraw_open_memory_copy(copy.as_ptr(), copy.len(), null(), &mut f), flashraw_status::FLASHRAW_OK);
        drop(copy);
        assert_eq!(cstr(flashraw_file_canonical_model(f)), Some("EOS 5D Mark III"));
        flashraw_file_free(f);
    }
}

#[test]
fn errors_and_null_pointers() {
    // SAFETY: deliberately invalid arguments the API must reject without UB (NULLs and bad
    // values only; no dangling pointers).
    unsafe {
        flashraw_clear_last_error();
        assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_OK);
        assert!(flashraw_last_error_message().is_null());

        let mut f = null_mut();
        assert_eq!(flashraw_open_path(null(), null(), &mut f), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        assert!(f.is_null());
        assert!(last_error().contains("NULL"));
        assert_eq!(cstr(flashraw_last_error_kind()), Some("InvalidArgument"));
        assert_eq!(
            flashraw_open_path(c"/x".as_ptr(), null(), null_mut()),
            flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT
        );
        assert_eq!(
            flashraw_open_path(c"/definitely/not/here.dng".as_ptr(), null(), &mut f),
            flashraw_status::FLASHRAW_ERROR_IO
        );
        assert_eq!(cstr(flashraw_last_error_kind()), Some("Io"));

        let junk = b"this is not a raw file at all, just text";
        assert_eq!(
            flashraw_open_memory(junk.as_ptr(), junk.len(), null(), &mut f),
            flashraw_status::FLASHRAW_ERROR_UNSUPPORTED_FORMAT
        );
        assert!(f.is_null());
        assert_eq!(flashraw_open_memory(null(), 10, null(), &mut f), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        assert_ne!(flashraw_open_memory(null(), 0, null(), &mut f), flashraw_status::FLASHRAW_OK);

        // Getters on NULL handles.
        assert_eq!(flashraw_file_raw_width(null()), 0);
        assert!(flashraw_file_make(null()).is_null());
        assert!(flashraw_file_metadata_json(null()).is_null());
        assert_eq!(flashraw_frame_width(null()), 0);
        assert!(flashraw_frame_data(null()).is_null());
        assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        flashraw_file_free(null_mut());
        flashraw_frame_free(null_mut());
        flashraw_string_free(null_mut());

        // Bad options are rejected before decoding.
        let f = open_path(&fixture("canon-a410-chdk.dng"));
        let mut fr = null_mut();
        assert_eq!(flashraw_decode(f, null(), null_mut()), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        let mut o = options();
        o.output = 77;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        assert!(last_error().contains("output format"));
        let mut o = options();
        o.size = 0;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        let mut o = options();
        o.use_region = 1;
        o.region = flashraw_rect { x: 99999, y: 0, width: 4, height: 4 };
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        let mut o = options();
        o.backend = flashraw_backend::FLASHRAW_BACKEND_GPU as i32;
        if !flashraw_gpu_available() {
            assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_GPU_UNAVAILABLE));
        }
        let mut o = options();
        o.max_samples = 100;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_LIMIT_EXCEEDED));
        // No options, or options without an output: nothing says what to produce.
        assert_eq!(flashraw_decode(f, null(), &mut fr), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        assert!(last_error().contains("output"));
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_UNSPECIFIED as i32;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        // A setting that does not apply to the output.
        let mut o = options();
        o.exposure = 1.0;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        assert!(last_error().contains("exposure"));
        // A linear frame carries the tone hint, other frames do not.
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_LINEAR_RGB_F32 as i32;
        let fr_linear = decode(f, &o).unwrap();
        let (mut ev, mut points, mut count) = (f64::NAN, std::ptr::null::<f32>(), 0usize);
        assert!(flashraw_frame_tone_hint(fr_linear, &mut ev, &mut points, &mut count));
        assert!(ev.is_finite() && count == 257 && *points == 0.0 && (*points.add(2 * count - 1) - 1.0).abs() < 1e-6);
        flashraw_frame_free(fr_linear);
        fr = decode(f, &options()).unwrap();
        assert!(!flashraw_frame_tone_hint(fr, &mut ev, &mut points, &mut count));
        flashraw_frame_free(fr);
        flashraw_file_free(f);
    }
}

#[test]
fn versioned_structs() {
    let f = open_path(&fixture("canon-a410-chdk.dng"));
    // SAFETY: live handle; option buffers are larger than the sizes they declare.
    unsafe {
        // A caller built against a newer header: extra zero bytes are accepted...
        #[repr(C)]
        struct Newer {
            base: flashraw_decode_options,
            extra: [u64; 4],
        }
        let mut n = Newer { base: options(), extra: [0; 4] };
        n.base.size = std::mem::size_of::<Newer>() as u32;
        n.base.output = flashraw_output_format::FLASHRAW_OUTPUT_RAW_F32 as i32;
        let mut fr = null_mut();
        assert_eq!(flashraw_decode(f, &n.base, &mut fr), flashraw_status::FLASHRAW_OK);
        assert_eq!(flashraw_frame_sample_type(fr), flashraw_sample_type::FLASHRAW_SAMPLE_F32 as i32);
        flashraw_frame_free(fr);
        // ...but options this version does not know are refused.
        n.extra[1] = 5;
        assert_eq!(flashraw_decode(f, &n.base, &mut fr), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        assert!(last_error().contains("unknown to this library version"));

        // Open options.
        let mut oo = std::mem::zeroed::<flashraw_open_options>();
        assert_eq!(flashraw_open_options_init(&mut oo), flashraw_status::FLASHRAW_OK);
        assert_eq!(oo.size as usize, std::mem::size_of::<flashraw_open_options>());
        oo.max_dimension = 100;
        let path = CString::new(fixture("canon-a410-chdk.dng").to_str().unwrap()).unwrap();
        let mut g = null_mut();
        let s = flashraw_open_path(path.as_ptr(), &oo, &mut g);
        // Either refused at open or at decode: the limit must apply.
        if s == flashraw_status::FLASHRAW_OK {
            assert_eq!(flashraw_decode(g, &options(), &mut fr), flashraw_status::FLASHRAW_ERROR_LIMIT_EXCEEDED);
            flashraw_file_free(g);
        } else {
            assert_eq!(s, flashraw_status::FLASHRAW_ERROR_LIMIT_EXCEEDED);
        }
        flashraw_file_free(f);
    }
}

#[test]
fn preview_fallback() {
    let path = CString::new(fixture("nikon-he-synthetic.nef").to_str().unwrap()).unwrap();
    // SAFETY: live handles, freed below.
    unsafe {
        let mut f = null_mut();
        assert_eq!(flashraw_open_path(path.as_ptr(), null(), &mut f), flashraw_status::FLASHRAW_OK);
        let mut o = options();
        assert_eq!(o.preview_fallback, 0);
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RGBA8 as i32;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_UNSUPPORTED_COMPRESSION));
        o.preview_fallback = 1;
        let fr = decode(f, &o).unwrap();
        assert_eq!(flashraw_frame_source(fr), flashraw_pixel_source::FLASHRAW_SOURCE_PREVIEW as i32);
        assert!(flashraw_frame_is_incomplete(fr));
        assert!(cstr(flashraw_frame_warning(fr, 0)).unwrap().contains("embedded full-size preview"));
        assert_eq!((flashraw_frame_width(fr), flashraw_frame_height(fr), flashraw_frame_cpp(fr)), (64, 48, 4));
        let j = flashraw_frame_json(fr);
        let v: serde_json::Value = serde_json::from_str(cstr(j).unwrap()).unwrap();
        flashraw_string_free(j);
        assert_eq!(v["source"], "preview");
        assert_eq!(v["warnings"][0]["kind"], "preview-fallback");
        flashraw_frame_free(fr);
        // Raw outputs never fall back: asking them to is an error.
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RAW_U16 as i32;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT));
        o.preview_fallback = 0;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_UNSUPPORTED_COMPRESSION));
        flashraw_file_free(f);
        assert_eq!(flashraw_frame_source(null()), flashraw_pixel_source::FLASHRAW_SOURCE_SENSOR as i32);
    }
}

#[test]
fn corruption_policies() {
    let bytes = truncated_dng(6);
    // SAFETY: `bytes` outlives the borrowed handle.
    unsafe {
        let mut f = null_mut();
        assert_eq!(flashraw_open_memory(bytes.as_ptr(), bytes.len(), null(), &mut f), flashraw_status::FLASHRAW_OK);
        let fr = decode(f, &options()).unwrap();
        assert!(flashraw_frame_is_incomplete(fr));
        assert_eq!(flashraw_frame_warning_count(fr), 1);
        assert!(cstr(flashraw_frame_warning(fr, 0)).unwrap().contains("strip"));
        assert_eq!(flashraw_frame_samples_filled(fr), 3);
        let j = flashraw_frame_json(fr);
        let v: serde_json::Value = serde_json::from_str(cstr(j).unwrap()).unwrap();
        flashraw_string_free(j);
        assert_eq!(v["warnings"][0]["kind"], "truncated");
        flashraw_frame_free(fr);

        let mut o = options();
        o.corruption_policy = flashraw_corruption_policy::FLASHRAW_CORRUPTION_STRICT as i32;
        assert_eq!(decode(f, &o), Err(flashraw_status::FLASHRAW_ERROR_CORRUPT_FILE));
        let detail: serde_json::Value = serde_json::from_str(cstr(flashraw_last_error_detail_json()).unwrap()).unwrap();
        assert_eq!(detail["kind"], "truncated");
        assert_eq!(detail["unit"], "strip");
        flashraw_file_free(f);
    }
}

#[test]
fn concurrent_decodes_of_one_file() {
    struct Shared(*mut flashraw_file);
    // SAFETY: the C API documents `const flashraw_file*` functions as thread-safe.
    unsafe impl Sync for Shared {}
    let f = Shared(open_path(&fixture("canon-5d3-mlv.dng")));
    let hashes: Vec<u64> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|i| {
                let f = &f;
                s.spawn(move || {
                    let mut o = options();
                    o.threads = 1 + i % 2;
                    let fr = decode(f.0, &o).unwrap();
                    // SAFETY: live frame.
                    let h = unsafe {
                        fnv_u16(std::slice::from_raw_parts(
                            flashraw_frame_data(fr) as *const u16,
                            flashraw_frame_sample_count(fr),
                        ))
                    };
                    // Errors are per thread: a failure here is not visible to the others.
                    // SAFETY: NULL argument, rejected.
                    assert_eq!(unsafe { flashraw_file_raw_width(null()) }, 0);
                    // SAFETY: live frame, freed once.
                    unsafe { flashraw_frame_free(fr) };
                    h
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(hashes.iter().all(|&h| format!("{h:016x}") == "ec88ca511154e121"));
    flashraw_clear_last_error();
    assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_OK);
    // SAFETY: freed once, no other users left.
    unsafe { flashraw_file_free(f.0) };
}

/// Truncations and byte mutations of real files: every call returns a status, never
/// crashes or unwinds.
#[test]
fn malformed_inputs_never_crash() {
    let mut inputs = vec![truncated_dng(0), truncated_dng(100), truncated_dng(200)];
    for name in ["canon-a410-chdk.dng", "bmpcc-tiles.dng"] {
        let b = std::fs::read(fixture(name)).unwrap();
        for frac in [0.001, 0.01, 0.1, 0.5, 0.9, 0.999] {
            inputs.push(b[..(b.len() as f64 * frac) as usize].to_vec());
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..6 {
            let mut m = b.clone();
            for _ in 0..32 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = (seed as usize) % m.len().min(4096);
                m[i] = (seed >> 32) as u8;
            }
            inputs.push(m);
        }
    }
    for input in &inputs {
        // SAFETY: `input` outlives the borrowed handle.
        unsafe {
            let mut f = null_mut();
            let s = flashraw_open_memory(input.as_ptr(), input.len(), null(), &mut f);
            if s != flashraw_status::FLASHRAW_OK {
                assert!(f.is_null());
                assert!(!flashraw_last_error_message().is_null());
                assert_ne!(s, flashraw_status::FLASHRAW_ERROR_INTERNAL, "{}", last_error());
                continue;
            }
            let j = flashraw_file_metadata_json(f);
            flashraw_string_free(j);
            for out in 0..5 {
                let mut o = options();
                o.output = out;
                let mut fr = null_mut();
                let s = flashraw_decode(f, &o, &mut fr);
                assert_ne!(s, flashraw_status::FLASHRAW_ERROR_INTERNAL, "{}", last_error());
                if s == flashraw_status::FLASHRAW_OK {
                    assert!(flashraw_frame_data_len(fr) > 0);
                    flashraw_frame_free(fr);
                } else {
                    assert!(fr.is_null());
                }
            }
            flashraw_file_free(f);
        }
    }
}

/// Camera-balanced images (Sony lossless YCbCr M/S, Nikon sNEF) report the flag on the
/// file and the frame, and keep the as-shot multipliers (skipped without `FLASHRAW_CORPUS`).
#[test]
fn camera_applied_white_balance() {
    let mut fx = Fixtures::new("capi white balance");
    for (rel, applied) in [
        ("Sony/ILCE-7RM5/7RM5-LosslessCompressedMedium.ARW", true),
        ("Nikon/D810/DSC_1888.NEF", true),
        ("Nikon/D810/DSC_1887.NEF", false),
    ] {
        let Some(p) = fx.get(rel) else { continue };
        let f = open_path(&p);
        // SAFETY: live handles, freed below.
        unsafe {
            assert_eq!(flashraw_file_white_balance_applied(f), applied, "{rel}");
            let mut wb = [0f32; 4];
            assert!(flashraw_file_white_balance(f, wb.as_mut_ptr()), "{rel}");
            let j = flashraw_file_metadata_json(f);
            let v: serde_json::Value = serde_json::from_str(cstr(j).unwrap()).unwrap();
            flashraw_string_free(j);
            assert_eq!(v["frame_info"]["white_balance_applied"], applied, "{rel}");
            let fr = decode(f, &options()).unwrap();
            assert_eq!(flashraw_frame_white_balance_applied(fr), applied, "{rel}");
            let mut fwb = [0f32; 4];
            assert!(flashraw_frame_white_balance(fr, fwb.as_mut_ptr()));
            assert_eq!(fwb, wb);
            flashraw_frame_free(fr);
            flashraw_file_free(f);
        }
    }
}

/// Every corpus file of a few formats opens and decodes through the C API like through
/// the Rust API (skipped without `FLASHRAW_CORPUS`).
#[test]
fn corpus_sample_matches_rust_api() {
    let mut fx = Fixtures::new("capi against rust");
    let mut files = Vec::new();
    let mut stack = vec![fx.root().to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.metadata().map(|m| m.len() < 40 << 20).unwrap_or(false) {
                files.push(p);
            }
        }
    }
    files.sort();
    fx.scanned("any corpus file (C API)", files.len());
    let step = (files.len() / 40).max(1);
    for p in files.iter().step_by(step) {
        let Ok(rust) = flashraw::FlashRaw::open_path(p) else { continue };
        let raw_u16 = flashraw::DecodeOptions::new(flashraw::OutputFormat::RawU16);
        let Ok(expected) = rust.decode(raw_u16) else { continue };
        let f = open_path(p);
        let fr = decode(f, &options()).unwrap_or_else(|s| panic!("{}: {s:?} {}", p.display(), last_error()));
        // SAFETY: live handles, freed below.
        unsafe {
            assert_eq!(flashraw_frame_width(fr), expected.width, "{}", p.display());
            assert_eq!(flashraw_frame_data_len(fr), expected.data.byte_len());
            if let Some(e) = expected.as_u16() {
                let d = std::slice::from_raw_parts(flashraw_frame_data(fr) as *const u16, e.len());
                assert!(d == e, "{}", p.display());
            }
            flashraw_frame_free(fr);
            flashraw_file_free(f);
        }
    }
}

#[test]
fn exif_and_xmp_bytes() {
    let f = open_path(&fixture("canon-5d3-mlv.dng"));
    let none = open_path(&fixture("bmpcc-tiles.dng"));
    // SAFETY: live handles until freed at the end.
    unsafe {
        let mut len = 0usize;
        let p = flashraw_file_exif_bytes(f, &mut len);
        assert!(!p.is_null() && len > 8);
        let b = std::slice::from_raw_parts(p, len);
        assert!(b.starts_with(b"II*\0") || b.starts_with(b"MM\0*"));
        // Cached: the same bytes on the second call.
        assert_eq!(flashraw_file_exif_bytes(f, &mut len), p);
        let x = flashraw_file_xmp_bytes(f, &mut len);
        assert!(!x.is_null());
        assert!(std::slice::from_raw_parts(x, len).starts_with(b"<?xpacket"));
        assert!(flashraw_file_exif_bytes(none, &mut len).is_null());
        assert_eq!(len, 0);
        assert_eq!(flashraw_last_error_code(), flashraw_status::FLASHRAW_ERROR_NOT_AVAILABLE);
        assert!(flashraw_file_xmp_bytes(none, &mut len).is_null());
        assert!(flashraw_file_exif_bytes(f, std::ptr::null_mut()).is_null());
        flashraw_file_free(f);
        flashraw_file_free(none);
    }
}

#[test]
fn cancel_tokens_stop_a_decode() {
    let f = open_path(&fixture("canon-a410-chdk.dng"));
    let token = flashraw_cancel_token_new();
    assert!(!token.is_null());
    // SAFETY: a live token.
    unsafe { assert_eq!(flashraw_cancel_token_is_cancelled(token), 0) };

    // A token nobody cancels changes nothing.
    let mut o = options();
    o.cancel = token;
    let fr = decode(f, &o).expect("an uncancelled token decodes normally");
    // SAFETY: a frame from the call above.
    unsafe { flashraw_frame_free(fr) };

    // Cancelled: the decode fails with its own status and kind, and returns no frame.
    // SAFETY: a live token.
    unsafe { flashraw_cancel_token_cancel(token) };
    // SAFETY: a live token.
    unsafe { assert_eq!(flashraw_cancel_token_is_cancelled(token), 1) };
    let s = decode(f, &o).expect_err("a cancelled token stops the decode");
    assert_eq!(s, flashraw_status::FLASHRAW_ERROR_CANCELLED);
    assert_eq!(cstr(flashraw_last_error_kind()), Some("Cancelled"));
    assert_eq!(cstr(flashraw_error_kind_name(s as i32)), Some("Cancelled"));
    last_error();

    // Without the token the same options decode again.
    let mut plain = options();
    plain.cancel = null();
    let fr = decode(f, &plain).expect("decodes without the token");
    // SAFETY: a frame from the call above; the token and file are live and unused elsewhere.
    unsafe {
        flashraw_frame_free(fr);
        flashraw_cancel_token_free(token);
        flashraw_file_free(f);
    }
    // NULL is accepted everywhere.
    // SAFETY: NULL handles are allowed.
    unsafe {
        flashraw_cancel_token_cancel(null());
        assert_eq!(flashraw_cancel_token_is_cancelled(null()), 0);
        flashraw_cancel_token_free(null_mut());
    }
}

#[test]
fn a_header_without_the_cancel_field_still_works() {
    // A caller built before `cancel` existed passes a shorter struct: the field takes its default (none).
    let f = open_path(&fixture("canon-a410-chdk.dng"));
    let mut old = options();
    old.size = std::mem::offset_of!(flashraw_decode_options, cancel) as u32;
    let fr = decode(f, &old).expect("decodes with the older layout");
    // SAFETY: handles from the calls above.
    unsafe {
        flashraw_frame_free(fr);
        flashraw_file_free(f);
    }
}

#[test]
fn lens_correction_options_and_reports() {
    let f = open_path(&fixture("canon-a410-chdk.dng"));
    let mut info = flashraw_lens_info {
        size: std::mem::size_of::<flashraw_lens_info>() as u32,
        source: -1,
        distortion: -1,
        chromatic_aberration: -1,
        vignetting: -1,
        distortion_camera_setting: 7,
        chromatic_aberration_camera_setting: 7,
        vignetting_camera_setting: 7,
    };
    // SAFETY: `f` is live for the whole test; the out pointers are valid.
    unsafe {
        assert_eq!(flashraw_file_lens_info(f, &mut info), flashraw_status::FLASHRAW_OK);
        assert_eq!(info.source, flashraw_lens_source::FLASHRAW_LENS_SOURCE_NONE as i32);
        assert_eq!(info.distortion, flashraw_correction_status::FLASHRAW_CORRECTION_NOT_PRESENT as i32);
        assert_eq!(info.distortion_camera_setting, -1);
        let mut o = options();
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RGBA8 as i32;
        o.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_HALF_SIZE as i32;
        let mut report = flashraw_lens_report {
            size: std::mem::size_of::<flashraw_lens_report>() as u32,
            applied: 99,
            area: [0; 4],
            invalid_pixels: 99,
        };
        // Not asked for: no report.
        let fr = decode(f, &o).unwrap();
        assert!(!flashraw_frame_lens_report(fr, &mut report));
        flashraw_frame_free(fr);
        o.lens_correction = FLASHRAW_LENS_DISTORTION | FLASHRAW_LENS_VIGNETTING;
        let fr = decode(f, &o).unwrap();
        assert!(flashraw_frame_lens_report(fr, &mut report));
        assert_eq!((report.applied, report.invalid_pixels), (0, 0));
        assert!(report.area[2] > 0 && report.area[3] > 0);
        flashraw_frame_free(fr);
        // Settings are checked, and only RGB outputs take them.
        o.lens_crop = 7;
        assert_eq!(decode(f, &o).unwrap_err(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        o.lens_crop = 0;
        o.lens_correction = 64;
        assert_eq!(decode(f, &o).unwrap_err(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        o.lens_correction = FLASHRAW_LENS_DISTORTION;
        o.output = flashraw_output_format::FLASHRAW_OUTPUT_RAW_U16 as i32;
        o.demosaic = flashraw_demosaic::FLASHRAW_DEMOSAIC_AUTO as i32;
        assert_eq!(decode(f, &o).unwrap_err(), flashraw_status::FLASHRAW_ERROR_INVALID_ARGUMENT);
        flashraw_file_free(f);
    }
}
