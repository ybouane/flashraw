#![no_main]
//! The X3F pieces on arbitrary bytes: the CAMF entry parser, the CAMF decompressors, the
//! native sensor decoder, and the split multi-lane difference decoder against a single reader.

use flashraw_codecs::x3f::{self, PrefixCode, TruePlane, TrueTable};
use flashraw_formats::sigma::{self, CamfDocument};
use libfuzzer_sys::fuzz_target;

fn rows(d: &x3f::PlaneDiffs) -> Vec<u16> {
    let mut out = vec![0; d.cols() * d.rows()];
    for (r, row) in out.chunks_exact_mut(d.cols()).enumerate() {
        d.row(r, row);
    }
    out
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else { return };
    match mode % 4 {
        0 => {
            for strict in [false, true] {
                if let Ok(doc) = CamfDocument::parse(rest.to_vec(), 2, 0, [0; 4], strict) {
                    for e in &doc.entries {
                        let _ = doc.value(e);
                    }
                }
            }
        }
        1 => {
            let mut section = b"SECc".to_vec();
            section.extend_from_slice(rest);
            // Declared sizes up to 1 MiB.
            if section.len() >= 16 && u32::from_le_bytes(section[12..16].try_into().unwrap()) <= 1 << 20 {
                let _ = x3f::decode_camf(&section);
            }
        }
        2 => {
            let mut file = b"FOVb".to_vec();
            file.extend_from_slice(rest);
            let limits = flashraw_core::Limits::default().with_max_samples(1 << 22);
            let _ = sigma::sensor(&file, &limits, true);
            let _ = sigma::camf_document(&file, false);
        }
        _ => {
            let Some((head, rest)) = rest.split_at_checked(4 + 26) else { return };
            let (cols, h) = (1 + head[0] as usize % 64, 1 + head[1] as usize % 64);
            // A prefix code from 13 (length, code) pairs, as the files store it.
            let codes: Vec<(u32, u32, u32)> = head[4..]
                .chunks_exact(2)
                .enumerate()
                .filter(|(_, e)| (1..=8).contains(&e[0]))
                .map(|(i, e)| ((e[1] >> (8 - e[0])) as u32, e[0] as u32, i as u32))
                .collect();
            let Ok(code) = PrefixCode::new(&codes) else { return };
            let table = TrueTable::new(code);
            let plane = TruePlane { data: rest, seed: head[2] as u16, cols, rows: h };
            let one = x3f::decode_true_planes_with(&table, &[plane], false, 1, usize::MAX).map(|d| rows(&d[0]));
            let fragment = 1 + head[3] as usize;
            let many = x3f::decode_true_planes_with(&table, &[plane], true, 8, fragment).map(|d| rows(&d[0]));
            match (one, many) {
                (Ok(a), Ok(b)) => assert_eq!(a, b),
                (Err(a), Err(b)) => assert_eq!(a.kind(), b.kind()),
                (a, b) => panic!("{a:?} vs {b:?}"),
            }
        }
    }
});
