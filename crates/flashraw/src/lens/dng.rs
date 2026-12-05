//! The lens operations of DNG opcode list 3 (DNG specification, "Opcode List Processing").

use super::model::{ChannelWarp, GainFn, RadialFn, RadialGain, Warp};
use super::{CorrectionInfo, CorrectionStatus, LensCorrections, LensSource, Plan, PlanStep, info};
use crate::FlashRaw;
use flashraw_codecs::dng_opcodes::{self, Opcode, OpcodeEntry};

const WARP_RECTILINEAR2: u32 = 14;

/// The image the opcodes of list 3 work on.
#[derive(Debug, Clone, Copy)]
struct Image {
    width: f64,
    height: f64,
    /// Vertical distances are multiplied by this (DefaultScale of non-square pixels).
    aspect: f64,
}

/// The centre and the distance to the farthest corner of a rectangle of `(w, h)` pixel
/// units, for the relative centre `(cx, cy)`.
fn centre((cx, cy): (f64, f64), w: f64, h: f64, aspect: f64) -> ([f64; 2], f64) {
    let c = [cx * w, cy * h];
    let dx = c[0].abs().max((w - c[0]).abs());
    let dy = c[1].abs().max((h - c[1]).abs()) * aspect;
    (c, dx.hypot(dy))
}

/// A warp of `planes` (one for all channels, or one per channel).
fn warp(planes: Vec<ChannelWarp>, c: (f64, f64), image: Image) -> Option<Warp> {
    // The specification places the centre between the first and the last pixel.
    let (center, radius) = centre(c, image.width - 1.0, image.height - 1.0, image.aspect);
    let channels = match planes.len() {
        0 => return None,
        1 | 2 => std::array::from_fn(|_| planes[0].clone()),
        _ => std::array::from_fn(|i| planes[i].clone()),
    };
    let w = Warp { center, radius, pixel_aspect: image.aspect, channels };
    let sane = radius.is_finite()
        && radius > 1.0
        && w.channels.iter().all(|c| c.radial.eval(0.5).is_finite() && c.tangential.iter().all(|t| t.is_finite()));
    sane.then_some(w)
}

#[allow(clippy::large_enum_variant)]
enum Lens {
    Warp(Option<Warp>),
    Gain(RadialGain),
}

fn lens_op(op: &Opcode, image: Image) -> Option<Lens> {
    Some(match op {
        Opcode::WarpRectilinear { planes, cx, cy } => {
            let planes = planes
                .iter()
                .map(|(k, t)| ChannelWarp {
                    tangential: *t,
                    ..ChannelWarp::radial(RadialFn::Polynomial(vec![k[0], 0.0, k[1], 0.0, k[2], 0.0, k[3]]))
                })
                .collect();
            Lens::Warp(warp(planes, (*cx, *cy), image))
        }
        Opcode::WarpFisheye { planes, cx, cy } => {
            let planes = planes.iter().map(|k| ChannelWarp::radial(RadialFn::Fisheye(*k))).collect();
            Lens::Warp(warp(planes, (*cx, *cy), image))
        }
        Opcode::WarpRectilinear2 { planes, cx, cy, reciprocal } => {
            let planes: Vec<ChannelWarp> = planes
                .iter()
                .filter(|p| 0.0 <= p.valid_radius[0] && p.valid_radius[0] < p.valid_radius[1])
                .map(|p| {
                    let k = p.radial.to_vec();
                    let radial = if *reciprocal { RadialFn::Reciprocal(k) } else { RadialFn::Polynomial(k) };
                    ChannelWarp {
                        tangential: p.tangential,
                        valid_radius: Some(p.valid_radius),
                        ..ChannelWarp::radial(radial)
                    }
                })
                .collect();
            Lens::Warp(warp(planes, (*cx, *cy), image))
        }
        Opcode::FixVignetteRadial { k, cx, cy } => {
            // The same convention as the pixel kernel of the decode without lens correction.
            let (center, radius) = centre((*cx, *cy), image.width, image.height, 1.0);
            if !(radius.is_finite() && radius > 0.0) {
                return None;
            }
            let gain = GainFn::Polynomial(vec![1.0, 0.0, k[0], 0.0, k[1], 0.0, k[2], 0.0, k[3], 0.0, k[4]]);
            Lens::Gain(RadialGain { center, radius, pixel_aspect: 1.0, gain })
        }
        _ => return None,
    })
}

/// The entries of list 3 after the skip rule: an optional WarpRectilinear2 replaces a
/// WarpRectilinear or WarpFisheye that directly follows it.
fn entries(list: &[u8]) -> Option<Vec<OpcodeEntry>> {
    let all = dng_opcodes::parse_entries(list).ok()?;
    let mut skip = false;
    Some(
        all.into_iter()
            .filter(|e| {
                let skipped = skip && matches!(e.id, 1 | 2);
                skip = !skipped && e.id == WARP_RECTILINEAR2 && e.optional;
                !skipped
            })
            .collect(),
    )
}

/// The plan of a DNG with lens opcodes; `None` for other files.
pub(super) fn plan(raw: &FlashRaw<'_>, (distortion, aberration, vignetting): (f64, f64, f64)) -> Option<Plan> {
    let frame = raw.frame_info();
    let list = &frame.opcodes.as_ref()?.lists[2];
    if list.len() <= 4 {
        return None;
    }
    let entries = entries(list)?;
    if !entries.iter().any(|e| matches!(e.id, 1 | 2 | 3 | WARP_RECTILINEAR2)) {
        return None;
    }
    let scale = raw.metadata().dng.as_ref().and_then(|d| d.default_scale);
    let aspect = scale.map(|(h, v)| v / h).filter(|a| a.is_finite() && (0.25..=4.0).contains(a)).unwrap_or(1.0);
    let image =
        Image { width: f64::from(frame.active_area.width), height: f64::from(frame.active_area.height), aspect };
    let absent = || info(CorrectionStatus::NotPresent, "no such opcode");
    let mut found = LensCorrections {
        source: Some(LensSource::DngOpcodes),
        distortion: absent(),
        chromatic_aberration: absent(),
        vignetting: absent(),
        ..LensCorrections::default()
    };
    let available = || CorrectionInfo { camera_setting: None, status: CorrectionStatus::Available, note: None };
    let damaged = || info(CorrectionStatus::InvalidMetadata, "a warp opcode is damaged");
    let mut plan = Plan::default();
    let mut ops: Vec<Opcode> = Vec::new();
    for e in &entries {
        match lens_op(&e.op, image) {
            Some(Lens::Warp(Some(w))) => {
                let (moves, splits) = (w.distorts(), w.has_aberration());
                if moves {
                    found.distortion = available();
                }
                if splits {
                    found.chromatic_aberration = available();
                }
                let d = if moves { distortion } else { 0.0 };
                let a = if splits { aberration } else { 0.0 };
                if d > 0.0 || a > 0.0 {
                    flush(&mut ops, &mut plan.steps);
                    plan.distortion = plan.distortion.max(d);
                    plan.aberration = plan.aberration.max(a);
                    plan.steps.push(PlanStep::Warp(w));
                }
            }
            // A damaged warp does not hide a good one.
            Some(Lens::Warp(None)) if found.distortion.status == CorrectionStatus::Available => {}
            Some(Lens::Warp(None)) => found.distortion = damaged(),
            Some(Lens::Gain(g)) => {
                if g.is_plausible(1.0) {
                    found.vignetting = available();
                    if vignetting > 0.0 {
                        flush(&mut ops, &mut plan.steps);
                        plan.vignetting = vignetting;
                        plan.steps.push(PlanStep::Gain(g, true));
                    }
                } else {
                    found.vignetting = info(CorrectionStatus::InvalidMetadata, "implausible gains");
                }
            }
            None if e.op.is_pixel_opcode() => ops.push(e.op.clone()),
            None => {}
        }
    }
    flush(&mut ops, &mut plan.steps);
    plan.found = found;
    Some(plan)
}

fn flush(ops: &mut Vec<Opcode>, steps: &mut Vec<PlanStep>) {
    if !ops.is_empty() {
        steps.push(PlanStep::Opcodes(std::mem::take(ops)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(ops: &[(u32, u32, Vec<f64>, Option<u32>)]) -> Vec<u8> {
        let mut out = (ops.len() as u32).to_be_bytes().to_vec();
        for (id, flags, values, trailer) in ops {
            let mut body = Vec::new();
            if *id != 3 {
                body.extend(1u32.to_be_bytes());
            }
            body.extend(values.iter().flat_map(|v| v.to_bits().to_be_bytes()));
            body.extend(trailer.iter().flat_map(|v| v.to_be_bytes()));
            for v in [*id, 0x0106_0000, *flags, body.len() as u32] {
                out.extend(v.to_be_bytes());
            }
            out.extend(body);
        }
        out
    }

    const IMAGE: Image = Image { width: 101.0, height: 81.0, aspect: 1.0 };

    fn first_warp(bytes: &[u8]) -> Warp {
        let e = entries(bytes).unwrap();
        match lens_op(&e[0].op, IMAGE) {
            Some(Lens::Warp(Some(w))) => w,
            _ => panic!("not a warp"),
        }
    }

    #[test]
    fn rectilinear_follows_the_specification() {
        // kr0..kr3, kt0, kt1, cx, cy.
        let values = vec![0.98, 0.05, -0.01, 0.002, 0.003, -0.004, 0.45, 0.55];
        let w = first_warp(&list(&[(1, 0, values, None)]));
        assert_eq!(w.center, [45.0, 44.0]);
        assert!((w.radius - 55.0f64.hypot(44.0)).abs() < 1e-12);
        let (x, y) = (80.0, 10.0);
        let (dx, dy) = ((x - 45.0) / w.radius, (y - 44.0) / w.radius);
        let r2: f64 = dx * dx + dy * dy;
        let f = 0.98 + 0.05 * r2 - 0.01 * r2 * r2 + 0.002 * r2 * r2 * r2;
        let sx = 45.0 + w.radius * (f * dx + 0.003 * 2.0 * dx * dy - 0.004 * (r2 + 2.0 * dx * dx));
        let sy = 44.0 + w.radius * (f * dy - 0.004 * 2.0 * dx * dy + 0.003 * (r2 + 2.0 * dy * dy));
        let s = w.source(1, [x, y]);
        assert!((s[0] - sx).abs() < 1e-9 && (s[1] - sy).abs() < 1e-9);
    }

    #[test]
    fn extended_warp_clamps_and_divides() {
        let mut values = vec![0.0; 15];
        values[0] = 1.0;
        values[1] = 0.1; // an odd power
        values.extend([0.0, 0.0, 0.0, 0.5]); // tangential, valid radius
        values.extend([0.5, 0.5]);
        for reciprocal in [0u32, 1] {
            let w = first_warp(&list(&[(14, 0, values.clone(), Some(reciprocal))]));
            // Beyond the valid radius the polynomial keeps its value at the limit.
            let p = [w.center[0] + w.radius, w.center[1]];
            let f = 1.0 + 0.1 * 0.5;
            let want = if reciprocal == 0 { f } else { 1.0 / f };
            assert!((w.source(1, p)[0] - (w.center[0] + w.radius * want)).abs() < 1e-9, "{reciprocal}");
        }
    }

    #[test]
    fn optional_extended_warp_replaces_only_its_neighbour() {
        let rect = vec![1.0, 0.01, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
        let mut two = vec![1.0];
        two.extend([0.0; 16]);
        two.extend([0.0, 1.0, 0.5, 0.5]);
        let vignette = vec![0.1, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5];
        let ids = |bytes: Vec<u8>| entries(&bytes).unwrap().iter().map(|e| e.id).collect::<Vec<_>>();
        let wr2 = |optional| (14, optional, two.clone(), Some(0));
        assert_eq!(ids(list(&[wr2(1), (1, 0, rect.clone(), None)])), [14]);
        assert_eq!(ids(list(&[wr2(0), (1, 0, rect.clone(), None)])), [14, 1]);
        assert_eq!(ids(list(&[wr2(1), (3, 0, vignette.clone(), None), (1, 0, rect.clone(), None)])), [14, 3, 1]);
        // Only one opcode is skipped.
        assert_eq!(ids(list(&[wr2(1), (1, 0, rect.clone(), None), (1, 0, rect, None)])), [14, 1]);
    }

    #[test]
    fn damaged_warps_are_reported_not_applied() {
        let bytes = list(&[(1, 0, vec![1.0, 0.0], None)]);
        assert!(matches!(lens_op(&entries(&bytes).unwrap()[0].op, IMAGE), Some(Lens::Warp(None))));
        let nan = list(&[(2, 0, vec![f64::NAN, 0.0, 0.0, 0.0, 0.5, 0.5], None)]);
        assert!(matches!(lens_op(&entries(&nan).unwrap()[0].op, IMAGE), Some(Lens::Warp(None))));
        for cut in 0..bytes.len() {
            entries(&bytes[..cut]);
        }
    }
}
