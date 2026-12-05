//! The develop of an RGB output with lens correction: camera values of the whole active
//! area, the correction, then white balance, colour conversion, levels and encoding.

use super::engine::{self, Area};
use super::{LensReport, Plan, PlanStep};
use crate::process::{self, DevelopParams, Developed, RgbEncoding};
use crate::{Demosaic, RawPixelData, opcodes};
use flashraw_core::{FrameInfo, RawImage, Rect, Result};

/// `img` is the whole sensor buffer and `params.crop` the output area without correction.
/// Returns `(width, height, channels, pixels, report)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn develop(
    plan: &Plan,
    lists: Option<&mut opcodes::Lists>,
    img: &RawImage,
    info: &FrameInfo,
    params: &DevelopParams,
    enc: RgbEncoding,
    parallel: bool,
) -> Result<(u32, u32, u32, RawPixelData, LensReport)> {
    let mut report = plan.report();
    let mut plan = std::borrow::Cow::Borrowed(plan);
    let Some((window, x0, y0)) = opcodes::active_window(info, (0, 0), img.width, img.height) else {
        return Err(flashraw_core::Error::corrupt("the active area lies outside the sensor"));
    };
    // The other opcodes of list 3 follow `apply_opcodes`, the lens operations the lens
    // options.
    if lists.is_none() && plan.steps.iter().any(|s| matches!(s, PlanStep::Opcodes(_))) {
        plan.to_mut().steps.retain(|s| !matches!(s, PlanStep::Opcodes(_)));
    }
    let camera = DevelopParams { crop: window, ..params.camera_rgb() };
    let (width, height, _, pixels) = match lists {
        Some(lists) => {
            let mut before = lists.without_list3();
            let r = before.develop(img, info, (0, 0), &camera, RgbEncoding::LinearF32, parallel)?;
            lists.notes.extend(before.into_notes());
            if plan.found.source == Some(super::LensSource::DngOpcodes) {
                lists.notes.push("OpcodeList3: run by the lens correction".to_string());
            }
            r
        }
        None => process::develop_encoded(img, info, (0, 0), &camera, RgbEncoding::LinearF32, parallel)?,
    };
    let RawPixelData::F32(rgb) = pixels else { unreachable!("f32 develop") };
    let (width, height) = (width as usize, height as usize);
    let step = if params.demosaic == Demosaic::HalfSize { 2.0 } else { 1.0 };
    let size = [f64::from(info.active_area.width), f64::from(info.active_area.height)];
    // The requested area in active-area coordinates.
    let crop: Rect = params.crop.intersect(&window).unwrap_or(window);
    let base = [
        f64::from(crop.x - window.x) + x0 as f64,
        f64::from(crop.y - window.y) + y0 as f64,
        f64::from(crop.width),
        f64::from(crop.height),
    ];
    let area = engine::output_area(
        plan.final_warp(),
        base,
        size,
        plan.options.crop,
        plan.distortion,
        plan.aberration,
        &mut report.notes,
    );
    report.area = area.map(|v| v as i64);
    let area = Area {
        x: area[0],
        y: area[1],
        width: ((area[2] / step) as usize).max(1),
        height: ((area[3] / step) as usize).max(1),
        step,
    };
    let prepared = engine::prepare(&plan, rgb, width, height, step, parallel, &mut report.notes);
    let finish = |corrected: [f32; 3], measured: [f32; 3]| {
        process::finish_pixel(
            [corrected[0] * params.wb[0], corrected[1] * params.wb[1], corrected[2] * params.wb[2]],
            measured,
            &params.cam_to_rgb,
            params.levels,
            params.highlights,
            &params.recon,
        )
    };
    let mut out = vec![0f32; area.width * area.height * 3];
    report.invalid_pixels =
        engine::finish_pass(&plan, &prepared, (width, height, step), area, &mut out, parallel, &finish);
    drop(prepared);
    let mut out = Developed { width: area.width as u32, height: area.height as u32, rgb: out };
    if let Some(g) = params.gain.as_deref() {
        g.apply_image(&mut out, parallel);
    }
    let (w, h, c, data) =
        process::encode_image(out, enc, &params.curve, params.tone.as_deref(), params.orientation, parallel);
    Ok((w, h, c, data, report))
}
