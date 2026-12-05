//! The native Foveon sensor planes and the CAMF document of real X3F files, against the
//! developed frame. Runs on every X3F file under the corpus (`$FLASHRAW_CORPUS` or
//! `<repo>/corpus`); skipped without one.

#[path = "common/fixtures.rs"]
mod fixtures;

use fixtures::Fixtures;
use flashraw::x3f::{CamfMode, CamfValue, FoveonCoding, FoveonSamples};
use flashraw::{DecodeOptions, FlashRaw, OpenOptions, OutputFormat, RawFormat};
use std::path::PathBuf;

fn x3f_files() -> Vec<PathBuf> {
    let root = std::env::var_os("FLASHRAW_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
    let mut stack = vec![root];
    let mut out = Vec::new();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("x3f")) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn native_planes_are_what_the_frame_is_made_of() {
    let mut fx = Fixtures::new("foveon");
    let files = x3f_files();
    fx.scanned("X3F files", files.len());
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let raw = FlashRaw::open_path(&path).unwrap();
        assert_eq!(raw.format(), RawFormat::X3f);
        let sensor = raw.foveon_sensor().unwrap();
        let frame = raw.decode(DecodeOptions::new(OutputFormat::RawU16)).unwrap();
        let (w, h) = (sensor.frame_width as usize, sensor.frame_height as usize);
        assert_eq!((frame.width() as usize, frame.height() as usize), (w, h), "{name}");
        let data = frame.as_u16().unwrap();
        // Quattro frames repair autofocus sites; other bodies change nothing.
        let mut differ = 0usize;
        let mut compared = 0usize;
        match sensor.coding {
            FoveonCoding::Huffman | FoveonCoding::Packed => {
                let planes: Vec<&[i16]> = sensor
                    .planes
                    .iter()
                    .map(|p| match &p.samples {
                        FoveonSamples::I16(v) => &v[..],
                        _ => panic!("{name}: Huffman planes are signed"),
                    })
                    .collect();
                // The developed frame shifts the Huffman sums so that the lowest is 0 and
                // clamps; it swaps the x530's layers back.
                let low = planes.iter().flat_map(|p| p.iter()).copied().min().unwrap();
                let shift = if sensor.coding == FoveonCoding::Huffman { -low } else { 0 };
                for (i, px) in data.chunks_exact(3).enumerate() {
                    for (c, plane) in planes.iter().enumerate() {
                        let v = plane[i].wrapping_add(shift).max(0) as u16;
                        differ += usize::from(v != px[c]);
                        compared += 1;
                    }
                }
                assert_eq!(differ, 0, "{name}");
            }
            _ => {
                for (c, plane) in sensor.planes.iter().enumerate() {
                    let FoveonSamples::U16(v) = &plane.samples else { panic!("{name}: unsigned planes") };
                    let (pw, ph) = (plane.width as usize, plane.height as usize);
                    assert_eq!(v.len(), pw * ph, "{name}");
                    // Half-resolution planes sit on the even rows and columns.
                    let step = if ph * 2 <= h { 2 } else { 1 };
                    for y in 0..ph.min(h / step) {
                        for x in 0..pw.min(w / step) {
                            differ += usize::from(v[y * pw + x] != data[(y * step * w + x * step) * 3 + c]);
                            compared += 1;
                        }
                    }
                }
                let limit = if sensor.coding == FoveonCoding::Quattro { compared / 100 } else { 0 };
                assert!(differ <= limit, "{name}: {differ} of {compared} samples differ");
            }
        }
        eprintln!("{name}: {:?}, {differ} of {compared} differ", sensor.coding);

        // The CAMF block: strict, the whole bytes, and every entry typed.
        let full = OpenOptions::default().with_camf(CamfMode::Full).with_strict_camf(true);
        let raw = FlashRaw::open_with_options(std::fs::read(&path).unwrap(), full).unwrap();
        let again = raw.foveon_sensor().unwrap();
        assert_eq!(again, sensor, "{name}: with the CAMF decoded alongside");
        let camf = raw.camf().unwrap().unwrap_or_else(|| panic!("{name}: no CAMF"));
        assert!(camf.warnings.is_empty() && !camf.entries.is_empty(), "{name}: {:?}", camf.warnings);
        let end = camf.entries.last().unwrap().range.end;
        assert!(camf.data[end..].iter().all(|&b| b == 0), "{name}: unparsed bytes");
        let mut matrices = 0;
        for e in &camf.entries {
            let value = camf.value(e).unwrap_or_else(|| panic!("{name}: {} does not parse", e.name));
            matrices += usize::from(matches!(value, CamfValue::Matrix(_)));
        }
        assert!(matrices > 10, "{name}");
        // Without the CAMF nothing of it is read.
        let none = OpenOptions::default().with_camf(CamfMode::None);
        let raw = FlashRaw::open_with_options(std::fs::read(&path).unwrap(), none).unwrap();
        assert!(raw.camf().unwrap().is_none());
        assert_eq!(raw.foveon_sensor().unwrap(), sensor, "{name}");
    }
}
