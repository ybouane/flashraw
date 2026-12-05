//! The develop of an RGB output with lens correction: camera values, the correction, then
//! white balance, colour conversion, levels and encoding. A single warp (with gains around it)
//! streams ([`super::stream`]); anything else works on the whole camera image.

use super::engine::{self, Area, SamplingGrid};
use super::stream::{self, Stream, Window};
use super::{LensCrop, LensReport, Plan, PlanStep};
use crate::process::{self, DevelopParams, Developed, RgbEncoding};
use crate::{Demosaic, RawPixelData, opcodes};
use flashraw_core::{FrameInfo, Limits, RawImage, Rect, Result, par};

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
    limits: &Limits,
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
    // DNG gains clip to white; reconstructed channels lie above it and must stay.
    if params.recon.is_active() && plan.steps.iter().any(|s| matches!(s, PlanStep::Gain(_, true))) {
        for s in &mut plan.to_mut().steps {
            if let PlanStep::Gain(_, clip) = s {
                *clip = false;
            }
        }
    }
    let camera = DevelopParams { crop: window, ..params.camera_rgb() };
    let step = if params.demosaic == Demosaic::HalfSize { 2.0 } else { 1.0 };
    // The camera image the correction samples: the active area, possibly halved.
    let (width, height) = (window.width as usize / step as usize, window.height as usize / step as usize);
    let area = corrected_area(&plan, info, (window, x0, y0), params.crop, step, &mut report);
    // An expanded canvas can be larger than the image without correction.
    limits.check_output(area.width as u32, area.height as u32)?;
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
    // The develop lists before the demosaic (1 and 2) can run on any part of the frame when
    // their list 2 works row by row; others need the whole frame.
    let mut before = lists.as_ref().map(|l| l.without_list3());
    let streamable = before.as_ref().is_none_or(|b| b.streams_list2());
    let one_pass = engine::one_pass(&plan).filter(|_| streamable);
    let (w, h, c, data) = match one_pass {
        Some(pass) => {
            let grid = pass.warp.map(|warp| {
                let cell = engine::cell_for(warp, area, plan.distortion, plan.aberration);
                SamplingGrid::new(Some(warp), area, plan.distortion, plan.aberration, cell, parallel)
            });
            let stream = Stream::new(
                grid.as_ref(),
                area,
                &pass.source_gains,
                &pass.destination_gains,
                plan.options.resampling,
                plan.options.crop == LensCrop::ExpandCanvas,
            );
            let mut notes = None;
            let develop_params = params;
            // Camera RGB rows `a..z` of the image.
            let mut develop = |a: usize, z: usize, out: &mut [f32]| -> Result<()> {
                let rows = step as usize;
                let rect = Rect::new(window.x, window.y + (a * rows) as u32, window.width, ((z - a) * rows) as u32);
                let params = DevelopParams { crop: rect, ..camera.clone() };
                let developed = match before.as_mut() {
                    Some(lists) => {
                        let r = lists.develop(img, info, (0, 0), &params, RgbEncoding::LinearF32, parallel)?;
                        // The same notes for every band: keep the first.
                        let said = std::mem::take(&mut lists.notes);
                        notes.get_or_insert(said);
                        let RawPixelData::F32(rgb) = r.3 else { unreachable!("f32 develop") };
                        // As rows of planes.
                        let w = rgb.len() / 3 / (z - a);
                        for (row, px) in out.chunks_exact_mut(3 * w).zip(rgb.chunks_exact(3 * w)) {
                            for x in 0..w {
                                (row[x], row[w + x], row[2 * w + x]) = (px[3 * x], px[3 * x + 1], px[3 * x + 2]);
                            }
                        }
                        Ok(())
                    }
                    None => process::develop_planar_rows(img, info, (0, 0), &params, parallel, out),
                };
                // Highlight reconstruction works on the camera values the correction samples.
                if develop_params.recon.is_active() {
                    let w = out.len() / 3 / (z - a);
                    par::for_each_row_chunk(out, 3 * w, 16, parallel, |first, chunk| {
                        for (i, row) in chunk.chunks_exact_mut(3 * w).enumerate() {
                            let y = rect.y as usize + (first + i) * rows;
                            for x in 0..w {
                                let mut c = [row[x], row[w + x], row[2 * w + x]];
                                develop_params.recon.apply(rect.x as usize + x * rows, y, &mut c);
                                (row[x], row[w + x], row[2 * w + x]) = (c[0], c[1], c[2]);
                            }
                        }
                    });
                }
                developed
            };
            let mut camera_rows = Window::new(width, height, step);
            let mut out = process::Banded::new(area.width, area.height, enc, params.orientation)?;
            let mut band = Developed { width: area.width as u32, height: 0, rgb: Vec::new() };
            let rows = stream::band_rows();
            for j0 in (0..area.height).step_by(rows) {
                let j1 = (j0 + rows).min(area.height);
                let (lo, hi) = stream.source_rows(&camera_rows, j0, j1);
                camera_rows.cover(lo, hi, &mut develop)?;
                band.height = (j1 - j0) as u32;
                band.rgb.resize((j1 - j0) * area.width * 3, 0.0);
                report.invalid_pixels += stream.render(&camera_rows, j0, &mut band.rgb, parallel, &finish);
                if let Some(g) = params.gain.as_deref() {
                    par::for_each_row_chunk(&mut band.rgb, area.width * 3, 8, parallel, |first, chunk| {
                        for (i, line) in chunk.chunks_exact_mut(area.width * 3).enumerate() {
                            g.apply(j0 + first + i, 0, line);
                        }
                    });
                }
                out.put(j0, &mut band, &params.curve, params.tone.as_deref(), parallel);
                // A cancelled decode stops here rather than after the last band.
                flashraw_core::cancel::check()?;
            }
            if let (Some(lists), Some(said)) = (lists, notes) {
                lists.notes.extend(said);
                note_list3(&plan, lists);
            }
            out.finish()
        }
        None => {
            // Several passes (or pixel opcodes) over the whole camera image.
            let (_, _, _, pixels) = match lists {
                Some(lists) => {
                    let mut before = lists.without_list3();
                    let r = before.develop(img, info, (0, 0), &camera, RgbEncoding::LinearF32, parallel)?;
                    lists.notes.extend(before.into_notes());
                    note_list3(&plan, lists);
                    r
                }
                None => process::develop_encoded(img, info, (0, 0), &camera, RgbEncoding::LinearF32, parallel)?,
            };
            let RawPixelData::F32(mut rgb) = pixels else { unreachable!("f32 develop") };
            if params.recon.is_active() {
                let stride = step as usize;
                par::for_each_row_chunk(&mut rgb, 3 * width, 16, parallel, |first, chunk| {
                    for (i, row) in chunk.chunks_exact_mut(3 * width).enumerate() {
                        let y = window.y as usize + (first + i) * stride;
                        for (x, p) in row.chunks_exact_mut(3).enumerate() {
                            let mut c = [p[0], p[1], p[2]];
                            params.recon.apply(window.x as usize + x * stride, y, &mut c);
                            p.copy_from_slice(&c);
                        }
                    }
                });
            }
            let prepared = engine::prepare(&plan, rgb, width, height, step, parallel, &mut report.notes);
            let mut out = vec![0f32; area.width * area.height * 3];
            report.invalid_pixels =
                engine::finish_pass(&plan, &prepared, (width, height, step), area, &mut out, parallel, &finish);
            drop(prepared);
            let mut out = Developed { width: area.width as u32, height: area.height as u32, rgb: out };
            if let Some(g) = params.gain.as_deref() {
                g.apply_image(&mut out, parallel);
            }
            process::encode_image(out, enc, &params.curve, params.tone.as_deref(), params.orientation, parallel)
        }
    };
    Ok((w, h, c, data, report))
}

/// The area a correction returns, noted in `report`: `window` is the active area of the frame
/// (at `(x0, y0)` of the active area), `crop` the requested output area in frame coordinates.
fn corrected_area(
    plan: &Plan,
    info: &FrameInfo,
    (window, x0, y0): (Rect, usize, usize),
    crop: Rect,
    step: f64,
    report: &mut LensReport,
) -> Area {
    let size = [f64::from(info.active_area.width), f64::from(info.active_area.height)];
    // The requested area in active-area coordinates.
    let crop: Rect = crop.intersect(&window).unwrap_or(window);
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
    Area {
        x: area[0],
        y: area[1],
        width: ((area[2] / step) as usize).max(1),
        height: ((area[3] / step) as usize).max(1),
        step,
    }
}

/// A one-pass correction ready for the GPU kernel: what the CPU path samples.
#[cfg(feature = "gpu")]
pub(crate) struct OnGpu {
    pub area: Area,
    pub grid: SamplingGrid,
    pub source_gains: Vec<engine::GainTable>,
    pub destination_gains: Vec<engine::GainTable>,
    pub resampling: super::Resampling,
    pub black_outside: bool,
    pub report: LensReport,
}

/// `plan` for the GPU kernel, `None` for a plan that takes several passes. `window` and `crop`
/// as in [`corrected_area`].
#[cfg(feature = "gpu")]
pub(crate) fn on_gpu(
    plan: &Plan,
    info: &FrameInfo,
    window: (Rect, usize, usize),
    crop: Rect,
    step: f64,
) -> Option<OnGpu> {
    let pass = engine::one_pass(plan)?;
    let mut report = plan.report();
    let area = corrected_area(plan, info, window, crop, step, &mut report);
    let cell = pass.warp.map_or(engine::CELL, |w| engine::cell_for(w, area, plan.distortion, plan.aberration));
    // Without a warp the grid is the identity (the area may still be shifted).
    let grid = SamplingGrid::new(pass.warp, area, plan.distortion, plan.aberration, cell, true);
    Some(OnGpu {
        area,
        grid,
        source_gains: pass.source_gains.iter().map(engine::GainTable::new).collect(),
        destination_gains: pass.destination_gains.iter().map(engine::GainTable::new).collect(),
        resampling: plan.options.resampling,
        black_outside: plan.options.crop == LensCrop::ExpandCanvas,
        report,
    })
}

fn note_list3(plan: &Plan, lists: &mut opcodes::Lists) {
    if plan.found.source == Some(super::LensSource::DngOpcodes) {
        lists.notes.push("OpcodeList3: run by the lens correction".to_string());
    }
}
