//! Finished pictures in a TIFF container. An editor's export keeps the camera's make and model, so
//! those say nothing about whether the file holds sensor data: the main image and what the
//! directories and readers can find in the file do.

use crate::common::unreadable_ifd;
use flashraw_core::tiff::{Tiff, tags};

const CFA: u32 = 32803;
const LINEAR_RAW: u32 = 34892;
const ICC_PROFILE: u16 = 0x8773;

/// What the main image of `tiff` is (for the error message) when it is an ordinary picture and no
/// directory holds sensor data; `None` when the file may be a RAW file.
pub(crate) fn picture(tiff: &Tiff) -> Option<&'static str> {
    let main = tiff.ifds.first()?;
    // Cameras that start with a thumbnail mark it as a reduced-resolution copy.
    if main.is_reduced_resolution() || !(main.has(tags::STRIP_OFFSETS) || main.has(tags::TILE_OFFSETS)) {
        return None;
    }
    // Uncompressed, LZW, JPEG, deflate or PackBits: what image editors write.
    if !matches!(main.compression(), 1 | 5 | 7 | 8 | 32773 | 32946) {
        return None;
    }
    let samples = main.u32(tags::SAMPLES_PER_PIXEL).unwrap_or(1);
    let kind = match main.u32(tags::PHOTOMETRIC)? {
        2 if samples >= 3 => "an RGB",
        5 if samples >= 4 => "a CMYK",
        6 if samples >= 3 && main.bps() <= 8 => "a YCbCr",
        // Some cameras label sensor data grey; an editor's grey picture carries a colour profile.
        0 | 1 if main.has(ICC_PROFILE) => "a greyscale",
        _ => return None,
    };
    // A film scanner's RAW file is such a picture.
    let text = |tag| main.string(tag).unwrap_or_default();
    if crate::nikon::is_film_scan(&text(tags::SOFTWARE), &text(tags::MODEL)) {
        return None;
    }
    let sensor = tiff.all_ifds().iter().any(|i| matches!(i.u32(tags::PHOTOMETRIC), Some(CFA | LINEAR_RAW)));
    // A truncated file may have lost the directory of its sensor data: its reader says so.
    if sensor || unreadable_ifd(tiff).is_some() {
        return None;
    }
    // The EOS-1D and 1Ds start with an unmarked thumbnail and have no directory for the sensor data.
    let canon = flashraw_camera_db::canonical_make(&text(tags::MAKE)) == "Canon";
    (!(canon && crate::canon::cr2::has_raw_stream(tiff))).then_some(kind)
}

#[cfg(test)]
mod tests {
    use crate::testkit::{Tag, TiffWriter, ascii, bytes, corpus, long, short};
    use crate::{OpenOptions, detect, open};
    use flashraw_core::tiff::tags;

    const MAKES: [&str; 17] = [
        "Canon",
        "NIKON CORPORATION",
        "SONY",
        "PENTAX",
        "RICOH",
        "SAMSUNG",
        "Hasselblad",
        "KODAK",
        "Leaf",
        "Phase One",
        "EPSON",
        "OLYMPUS CORPORATION",
        "Panasonic",
        "LEICA CAMERA AG",
        "FUJIFILM",
        "SIGMA",
        "Apple",
    ];

    /// The tags of a `64 x 48` picture whose pixels start at offset 8.
    fn picture(make: &str, photometric: u16, samples: u16, bits: u16) -> Vec<Tag> {
        let len = 64 * 48 * u32::from(samples) * u32::from(bits / 8);
        vec![
            long(tags::IMAGE_WIDTH, &[64]),
            long(tags::IMAGE_LENGTH, &[48]),
            short(tags::BITS_PER_SAMPLE, &vec![bits; usize::from(samples)]),
            short(tags::COMPRESSION, &[1]),
            short(tags::PHOTOMETRIC, &[photometric]),
            ascii(tags::MAKE, make),
            long(tags::STRIP_OFFSETS, &[8]),
            short(tags::SAMPLES_PER_PIXEL, &[samples]),
            long(tags::STRIP_BYTE_COUNTS, &[len]),
        ]
    }

    /// A file of `main`, preceded by enough bytes for any picture above.
    fn file(main: Vec<Tag>) -> Vec<u8> {
        let mut w = TiffWriter::new();
        w.buf.resize(8 + 64 * 48 * 8, 0x40);
        let ifd = w.ifd(main);
        w.finish(ifd)
    }

    fn assert_picture(data: &[u8], what: &str) {
        assert_eq!(detect(data), None, "{what}");
        let e = open(data, &OpenOptions::default()).err().unwrap_or_else(|| panic!("{what}: opened"));
        assert_eq!(e.kind(), "UnsupportedFormat", "{what}: {e}");
        assert!(e.to_string().contains("TIFF picture without sensor data"), "{what}: {e}");
    }

    #[test]
    fn exported_pictures_are_not_raw_files() {
        for make in MAKES {
            for bits in [8, 16] {
                assert_picture(&file(picture(make, 2, 3, bits)), &format!("{make} RGB {bits}-bit"));
                assert_picture(&file(picture(make, 2, 4, bits)), &format!("{make} RGBA {bits}-bit"));
                let mut grey = picture(make, 1, 1, bits);
                grey.push(bytes(super::ICC_PROFILE, &[0; 128]));
                assert_picture(&file(grey), &format!("{make} grey {bits}-bit"));
            }
            assert_picture(&file(picture(make, 5, 4, 8)), &format!("{make} CMYK"));
            assert_picture(&file(picture(make, 6, 3, 8)), &format!("{make} YCbCr"));
        }
    }

    #[test]
    fn sensor_data_keeps_a_file_raw() {
        // An RGB main image next to a directory of sensor data.
        let mut w = TiffWriter::new();
        w.buf.resize(8 + 64 * 48 * 6, 0x40);
        let sensor = w.ifd(picture("NIKON CORPORATION", 32803, 1, 16));
        let mut main = picture("NIKON CORPORATION", 2, 3, 16);
        main.push(long(tags::SUB_IFDS, &[sensor]));
        let main = w.ifd(main);
        assert!(detect(&w.finish(main)).is_some());
        // Sensor data labelled grey, with no colour profile.
        assert!(detect(&file(picture("KODAK", 1, 1, 8))).is_some());
        // A reduced-resolution main image is a camera's thumbnail.
        let mut thumbnail = picture("SONY", 2, 3, 8);
        thumbnail.push(long(tags::NEW_SUBFILE_TYPE, &[1]));
        assert!(detect(&file(thumbnail)).is_some());
    }

    #[test]
    fn a_truncated_file_is_left_to_its_reader() {
        let mut main = picture("Mamiya", 2, 3, 8);
        main.push(long(tags::SUB_IFDS, &[0x0100_0000]));
        assert!(detect(&file(main)).is_some());
    }

    /// Files whose main image is an unmarked RGB thumbnail (needs the corpus).
    #[test]
    fn eos_1d_files_stay_raw() {
        for rel in ["Canon/EOS-1D/B53A0011-20171118-ss200-ap2.8-fl50-iso200.TIF", "Canon/EOS-1Ds/IMG-27780.TIF"] {
            let Some(data) = corpus(rel) else { continue };
            assert!(detect(&data).is_some(), "{rel}");
            open(&data, &OpenOptions::default()).unwrap_or_else(|e| panic!("{rel}: {e}"));
        }
    }

    #[test]
    fn film_scans_stay_raw() {
        let mut scan = picture("Nikon", 2, 3, 16);
        scan.push(ascii(tags::SOFTWARE, "Nikon Scan 4.0"));
        let data = file(scan);
        assert!(detect(&data).is_some());
        open(&data, &OpenOptions::default()).expect("a Coolscan file opens");
    }

    #[test]
    fn bigtiff_is_refused() {
        for header in [&b"II+\0\x08\0\0\0"[..], b"MM\0+\0\x08\0\0"] {
            let mut data = header.to_vec();
            data.resize(256, 0);
            assert_eq!(detect(&data), None);
            let e = open(&data, &OpenOptions::default()).err().expect("BigTIFF opened");
            assert_eq!(e.kind(), "UnsupportedFormat", "{e}");
            assert!(e.to_string().contains("BigTIFF"), "{e}");
        }
    }
}
