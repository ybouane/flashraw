//! Application of DNG opcode lists (parsing and kernels in
//! [`flashraw_codecs::dng_opcodes`]).
//!
//! Each list is applied in the domain the DNG specification defines for it:
//!
//! | list | applied to | outputs |
//! |---|---|---|
//! | OpcodeList1 | stored sample values, whole-buffer coordinates | normalized, RGB |
//! | OpcodeList2 | linear reference values (black 0, white 1), active-area coordinates | normalized, RGB |
//! | OpcodeList3 | demosaiced camera RGB, active-area coordinates | RGB |
//!
//! Sensor outputs hold the samples as the file stores them. An opcode the file marks as
//! required is applied or the decode fails; an optional one may be left out, and every one is
//! reported ([`OpcodeStatus`]). Warps are run by [`crate::lens`]: required ones always,
//! optional ones when lens correction asks for them.

use crate::process::{self, DevelopParams, Developed, RgbEncoding};
use crate::{CorruptionPolicy, Demosaic, OpcodeState, OpcodeStatus, OutputFormat, RawPixelData};
use flashraw_codecs::dng_opcodes::{self, Opcode, OpcodeEntry, PlaneImage};
use flashraw_core::{BlackLevel, Error, FrameInfo, PixelData, RawImage, Rect, Result, WhiteLevel, par};

const WARP_RECTILINEAR2: u32 = 14;

/// One opcode of a list.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub entry: OpcodeEntry,
    /// The decode may leave it out. For a `WarpRectilinear2` that stands in for a legacy
    /// warp, only when both are optional.
    pub optional: bool,
    /// A legacy warp that the `WarpRectilinear2` before it replaces.
    pub replaced: bool,
}

/// The entries of a list with the pairing rule of the DNG specification: an optional
/// `WarpRectilinear2` replaces a `WarpRectilinear` or `WarpFisheye` that directly follows
/// it. A `WarpRectilinear2` that cannot be read leaves its stand-in in place.
pub(crate) fn pair(entries: Vec<OpcodeEntry>) -> Vec<Entry> {
    let mut out: Vec<Entry> =
        entries.into_iter().map(|e| Entry { optional: e.optional, entry: e, replaced: false }).collect();
    for i in 1..out.len() {
        let (before, after) = out.split_at_mut(i);
        let (first, next) = (&mut before[i - 1], &mut after[0]);
        let readable = matches!(&first.entry.op, Opcode::WarpRectilinear2 { planes, .. } if !planes.is_empty());
        if first.entry.id == WARP_RECTILINEAR2
            && first.entry.optional
            && !first.replaced
            && readable
            && matches!(next.entry.id, 1 | 2)
        {
            next.replaced = true;
            first.optional &= next.optional;
        }
    }
    out
}

/// What a decode does with the opcode lists.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request<'a> {
    /// [`crate::DecodeOptions::apply_opcodes`].
    pub apply: bool,
    /// The output, or the host output with the same content as a GPU-resident one.
    pub output: OutputFormat,
    /// The result stays on the GPU, where no pixel opcode runs.
    pub resident: bool,
    pub half_size: bool,
    pub policy: CorruptionPolicy,
    /// Entries of list 3 that the lens correction runs, by position.
    pub lens: &'a [usize],
    /// The lens correction runs list 3 (so it decides about its gains).
    pub lens_runs: bool,
    pub lens_requested: bool,
    /// Only describe: a required opcode that cannot be applied is listed as pending instead
    /// of failing.
    pub describe: bool,
}

impl Request<'_> {
    /// How many of the three lists the output's stage includes.
    fn stages(&self) -> usize {
        match self.output {
            OutputFormat::RawU16 | OutputFormat::RawF32 => 0,
            OutputFormat::NormalizedF32 => 2,
            _ => 3,
        }
    }
}

/// The opcode lists of a frame: what a decode applies of them and what became of each entry.
#[derive(Default)]
pub(crate) struct Lists {
    entries: [Vec<Entry>; 3],
    /// Why a list could not be read.
    damaged: [Option<String>; 3],
    /// The pixel opcodes the decode applies in each list's own stage.
    ops: [Vec<Opcode>; 3],
    status: Vec<OpcodeStatus>,
    pub notes: Vec<String>,
}

/// Room above white for rebuilt highlight channels while gain opcodes run (a power of two, so
/// that scaling is exact).
const REBUILT_HEADROOM: f32 = 16.0;

fn name(op: &OpcodeEntry) -> String {
    match &op.op {
        Opcode::Other { id, .. } => format!("Opcode{id}"),
        op => op.name().to_string(),
    }
}

impl Lists {
    /// Parse the lists of `info`; `None` when the frame carries none. Nothing is applied
    /// until [`Lists::resolve`].
    pub fn of(info: &FrameInfo) -> Option<Lists> {
        let raw = info.opcodes.as_ref()?;
        let mut lists = Lists::default();
        for (i, bytes) in raw.lists.iter().enumerate() {
            if bytes.len() <= 4 {
                continue;
            }
            match dng_opcodes::parse_entries(bytes) {
                Ok(entries) => lists.entries[i] = pair(entries),
                Err(e) => lists.damaged[i] = Some(e.to_string()),
            }
        }
        Some(lists)
    }

    /// Choose what this decode applies. Fails when it would have to leave out an opcode the
    /// file requires at a stage the output includes.
    pub fn resolve(&mut self, request: &Request<'_>) -> Result<()> {
        self.ops = Default::default();
        self.status.clear();
        self.notes.clear();
        let stages = request.stages();
        for i in 0..3 {
            if let Some(why) = &self.damaged[i] {
                if request.apply && i < stages && request.policy == CorruptionPolicy::Strict {
                    return Err(Error::corrupt(format!("DNG OpcodeList{} cannot be read: {why}", i + 1)));
                }
                self.notes.push(format!("OpcodeList{}: not applied ({why})", i + 1));
            }
            for (k, e) in self.entries[i].iter().enumerate() {
                let fate = match self.fate(i, k, e, request) {
                    Err(why) if request.describe => Ok((OpcodeState::Pending, why)),
                    fate => fate,
                };
                let (state, reason) = fate.map_err(|why| {
                    let message = format!(
                        "DNG OpcodeList{} requires {}, which {why}; `apply_opcodes = false` develops without \
                         the opcode lists",
                        i + 1,
                        name(&e.entry)
                    );
                    Error::NotAvailable(message)
                })?;
                if state == OpcodeState::Applied && e.entry.op.is_pixel_opcode() && !(i == 2 && request.lens_runs) {
                    self.ops[i].push(e.entry.op.clone());
                }
                self.status.push(OpcodeStatus {
                    list: i as u8 + 1,
                    index: k as u32,
                    id: e.entry.id,
                    name: name(&e.entry),
                    optional: e.optional,
                    preview_skippable: e.entry.preview_only,
                    state,
                    reason,
                });
            }
        }
        Ok(())
    }

    /// What happens to entry `k` of list `i`; an error says why a required one cannot be
    /// applied.
    fn fate(
        &self,
        i: usize,
        k: usize,
        e: &Entry,
        r: &Request<'_>,
    ) -> Result<(OpcodeState, &'static str), &'static str> {
        use OpcodeState::{Applied, Pending, Skipped};
        let op = &e.entry.op;
        let skip = |why: &'static str| Ok((Skipped, why));
        // Leaving it out is only allowed for an optional opcode.
        let miss = |why: &'static str| if e.optional { Ok((Skipped, why)) } else { Err(why) };
        if e.replaced {
            return skip("replaced by the WarpRectilinear2 before it");
        }
        if i == 2 && r.lens.contains(&k) {
            return Ok((Applied, ""));
        }
        if !r.apply {
            return Ok((Pending, "opcode lists are switched off"));
        }
        if i >= r.stages() {
            return Ok((
                Pending,
                if r.stages() == 0 { "the sensor data is as stored" } else { "applies after demosaicing" },
            ));
        }
        if e.entry.preview_only && r.half_size {
            return skip("may be skipped for previews");
        }
        if op.is_pixel_opcode() {
            if i == 2 && r.lens_runs && matches!(op, Opcode::FixVignetteRadial { .. }) {
                // The lens correction runs every other pixel opcode of list 3 it is given.
                return skip("vignetting correction is off");
            }
            if r.resident {
                return if e.optional {
                    Ok((Pending, "not run on a GPU-resident output"))
                } else {
                    Err("does not run on a GPU-resident output")
                };
            }
            if i == 2 && r.half_size && !binnable(op) {
                return miss("does not run on half-size output");
            }
            return Ok((Applied, ""));
        }
        if i == 2 && op.is_warp() {
            if !e.optional {
                return Err("cannot be applied to this file (damaged, or an unsupported sensor layout)");
            }
            return skip(if r.lens_requested { "left out by the lens options" } else { "applied by lens correction" });
        }
        miss("FlashRaw does not implement here")
    }

    /// The statuses of the last [`Lists::resolve`].
    pub fn into_status(self) -> Vec<OpcodeStatus> {
        self.status
    }

    /// Lists 1 and 2 alone, for a develop whose list 3 is run by the lens correction.
    pub(crate) fn without_list3(&self) -> Lists {
        Lists { ops: [self.ops[0].clone(), self.ops[1].clone(), Vec::new()], ..Lists::default() }
    }

    /// These lists with `ops` as their list 3: the opcodes of list 3 that the lens correction
    /// runs ahead of its warp, as the develop of the camera image applies them.
    pub(crate) fn with_list3(mut self, ops: Vec<Opcode>) -> Lists {
        self.ops[2] = ops;
        self
    }

    /// Lists applying `ops` as they are.
    #[cfg(test)]
    pub(crate) fn from_ops(ops: [Vec<Opcode>; 3]) -> Lists {
        Lists { ops, ..Lists::default() }
    }

    /// Whether list 2 works row by row, so that the develop can run on any part of the frame
    /// without a normalised copy of all of it.
    pub(crate) fn streams_list2(&self) -> bool {
        self.ops[1].iter().all(|o| o.is_row_local())
    }

    /// Whether list `i` (0-based) changes pixels in this decode.
    pub fn has_pixel_ops(&self, i: usize) -> bool {
        !self.ops[i].is_empty()
    }

    /// Whether the decode applies any pixel opcode (outside the lens correction).
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub fn any_pixel_ops(&self) -> bool {
        (0..3).any(|i| self.has_pixel_ops(i))
    }

    /// OpcodeList1 on the decoded sensor buffer (stored values). `origin` is the
    /// buffer's position in the full sensor buffer (region decodes).
    pub fn apply_list1(&mut self, img: &mut RawImage, info: &FrameInfo, origin: (u32, u32), parallel: bool) {
        if self.ops[0].is_empty() {
            return;
        }
        let (w, h, cpp) = (img.width as usize, img.height as usize, img.cpp as usize);
        let period = cfa_period(info);
        let ops = &self.ops[0];
        let window = |data: &mut [f32], scale: f32| {
            let mut pi = PlaneImage {
                data,
                width: w,
                height: h,
                planes: cpp,
                stride: w,
                x0: origin.0 as usize,
                y0: origin.1 as usize,
                full_width: info.width as usize,
                full_height: info.height as usize,
            };
            dng_opcodes::apply(ops, &mut pi, period, scale, parallel)
        };
        match &mut img.data {
            PixelData::U16(v) if dng_opcodes::u16_exact(ops) => {
                // Tables and bad-pixel repairs work on the stored integers directly.
                let mut pi = PlaneImage {
                    data: &mut v[..],
                    width: w,
                    height: h,
                    planes: cpp,
                    stride: w,
                    x0: origin.0 as usize,
                    y0: origin.1 as usize,
                    full_width: info.width as usize,
                    full_height: info.height as usize,
                };
                dng_opcodes::apply_u16(ops, &mut pi, period, parallel);
            }
            PixelData::U16(v) => {
                let mut f = vec![0f32; v.len()];
                par::for_each_row_chunk(&mut f, w * cpp, 64, parallel, |y0, rows| {
                    let src = &v[y0 * w * cpp..y0 * w * cpp + rows.len()];
                    for (d, &s) in rows.iter_mut().zip(src) {
                        *d = s as f32;
                    }
                });
                window(&mut f, 1.0);
                par::for_each_row_chunk(v, w * cpp, 64, parallel, |y0, rows| {
                    let src = &f[y0 * w * cpp..y0 * w * cpp + rows.len()];
                    for (d, &s) in rows.iter_mut().zip(src) {
                        *d = s.round().clamp(0.0, 65535.0) as u16;
                    }
                });
            }
            // Float samples: tables and constants address the 16-bit range of [0, white].
            PixelData::F32(v) => {
                window(v, 65535.0 / info.white_level.max().max(1) as f32);
            }
        };
        // The samples changed: a maximum measured during decoding no longer holds.
        img.float_max = None;
    }

    /// OpcodeList2 on normalised samples (`data`: the frame buffer, `width` pixels of
    /// `cpp` samples per row, at `origin` in the sensor buffer).
    pub fn apply_list2(
        &mut self,
        data: &mut [f32],
        width: u32,
        cpp: u32,
        info: &FrameInfo,
        origin: (u32, u32),
        parallel: bool,
    ) {
        if self.ops[1].is_empty() {
            return;
        }
        let height = (data.len() / (width as usize * cpp as usize).max(1)) as u32;
        if let Some((local, x0, y0)) = active_window(info, origin, width, height) {
            let start = (local.y as usize * width as usize + local.x as usize) * cpp as usize;
            let mut pi = PlaneImage {
                data: &mut data[start..],
                width: local.width as usize,
                height: local.height as usize,
                planes: cpp as usize,
                stride: width as usize,
                x0,
                y0,
                full_width: info.active_area.width as usize,
                full_height: info.active_area.height as usize,
            };
            dng_opcodes::apply(&self.ops[1], &mut pi, cfa_period(info), 65535.0, parallel);
        }
    }

    /// OpcodeList3 on demosaiced camera RGB covering the active-area window returned by
    /// [`active_window`] (`rgb`: `width x height` pixels of 3 samples).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_list3(
        &mut self,
        rgb: &mut [f32],
        width: u32,
        height: u32,
        info: &FrameInfo,
        x0: usize,
        y0: usize,
        parallel: bool,
    ) {
        let mut pi = PlaneImage {
            data: rgb,
            width: width as usize,
            height: height as usize,
            planes: 3,
            stride: width as usize,
            x0,
            y0,
            full_width: info.active_area.width as usize,
            full_height: info.active_area.height as usize,
        };
        dng_opcodes::apply(&self.ops[2], &mut pi, 1, 65535.0, parallel);
    }
}

impl Lists {
    /// RGB development with lists 2 and 3 applied in their stages (instead of the fused
    /// single pass): normalise, list 2, demosaic to camera RGB over the active area,
    /// list 3, then white balance, colour conversion, levels, crop and encoding.
    ///
    /// The stages stream: rows are normalised (and list 2 applied) as the demosaic reads
    /// them, and list 3 runs on each task's band of camera RGB, so no full-frame
    /// intermediate is needed. A list holding bad-pixel repairs (which read neighbours)
    /// runs on a whole-frame buffer instead. Both forms give identical results. Returns
    /// `(width, height, channels, pixels)`.
    pub fn develop(
        &mut self,
        img: &RawImage,
        info: &FrameInfo,
        origin: (u32, u32),
        params: &DevelopParams,
        enc: RgbEncoding,
        parallel: bool,
    ) -> Result<(u32, u32, u32, RawPixelData)> {
        let (w, cpp) = (img.width as usize, img.cpp as usize);
        // After list 2 the develop sees linear reference values scaled to 16 bits (black 0,
        // white 65535) and normalises them again: `(v - 0) * (1 / 65535)`.
        let mut linfo = info.clone();
        linfo.black_level = BlackLevel::uniform(0.0);
        linfo.black_from_masked = false;
        linfo.white_level = WhiteLevel::uniform(65535);
        let lin_scale = 1.0f32 / (65535.0f32 - 0.0);
        let window = active_window(info, origin, img.width, img.height);
        // ---- Stage 1: normalised samples with OpcodeList2 ----
        let streamed2 = self.ops[1].iter().all(|o| o.is_row_local());
        let full: Option<Vec<f32>> = if streamed2 {
            None
        } else {
            let mut norm = process::normalize(img, info, origin, parallel);
            self.apply_list2(&mut norm, img.width, img.cpp, info, origin, parallel);
            par::for_each_row_chunk(&mut norm, w * cpp, 64, parallel, |_, rows| {
                for v in rows {
                    *v *= 65535.0;
                }
            });
            Some(norm)
        };
        let normalizer = process::normalizer(img, info, origin);
        let (full_w, full_h) = (info.active_area.width as usize, info.active_area.height as usize);
        // List 2, prepared once for the rows of the active-area window.
        let ops2 = self.ops[1].clone();
        let list2 = match (window, full.is_none()) {
            (Some((l, x0, y0)), true) => {
                dng_opcodes::RowOps::new(&ops2, l.width as usize, cpp, x0, full_w, full_h, 65535.0)
                    .filter(|r| !r.is_empty())
                    .map(|r| (l, y0, r))
            }
            _ => None,
        };
        let rows = |y: usize, out: &mut [f32]| {
            if let Some(n) = &full {
                for (o, &v) in out.iter_mut().zip(&n[y * w * cpp..(y + 1) * w * cpp]) {
                    *o = v * lin_scale;
                }
                return;
            }
            normalizer.normalize_row(y, out);
            for v in out.iter_mut() {
                *v = v.max(0.0);
            }
            if let Some((local, y0, ops)) =
                list2.as_ref().filter(|(l, _, _)| y >= l.y as usize && y < l.bottom() as usize)
            {
                let s = local.x as usize * cpp;
                ops.apply(y0 + (y - local.y as usize), &mut out[s..s + local.width as usize * cpp]);
            }
            for v in out.iter_mut() {
                *v = (*v * 65535.0) * lin_scale;
            }
        };
        let mut lparams = params.clone();
        if !self.has_pixel_ops(2) || window.is_none() {
            return process::develop_staged(img, &linfo, origin, &lparams, enc, parallel, Some(&rows), None);
        }
        // ---- Stage 2: OpcodeList3 on camera RGB of the active-area window ----
        let (win, x0, y0) = window.unwrap_or_default();
        // The output is the requested crop inside the window.
        let c = params.crop.intersect(&win).unwrap_or(win);
        lparams.crop = c;
        let binning = if params.demosaic == Demosaic::HalfSize { 2 } else { 1 };
        let ops3: Vec<Opcode> = self.ops[2].iter().filter(|o| binning == 1 || binnable(o)).cloned().collect();
        let (bx, by) = (x0 + (c.x - win.x) as usize, y0 + (c.y - win.y) as usize);
        let cw = c.width as usize / binning;
        if let Some(ops) =
            dng_opcodes::RowOps::binned(&ops3, cw, 3, bx, full_w, full_h, 65535.0, binning).filter(|_| cw > 0)
        {
            // Opcodes clip their results at white, which would cut rebuilt channels back.
            // Gains are multiplications, so with only those they run on values scaled down
            // (and back up), with room above white.
            let gains_only = ops3.iter().filter(|o| o.is_pixel_opcode()).all(|o| {
                use dng_opcodes::Opcode as O;
                matches!(
                    o,
                    O::FixVignetteRadial { .. } | O::GainMap { .. } | O::ScalePerRow { .. } | O::ScalePerColumn { .. }
                )
            });
            let headroom = if lparams.recon.is_active() && gains_only { REBUILT_HEADROOM } else { 1.0 };
            let list3 = |first: usize, band: &mut [[f32; 3]]| {
                for (j, row) in band.chunks_exact_mut(cw).enumerate() {
                    let row = row.as_flattened_mut();
                    if headroom != 1.0 {
                        row.iter_mut().for_each(|v| *v *= 1.0 / headroom);
                    }
                    ops.apply(by + (first + j) * binning, row);
                    if headroom != 1.0 {
                        row.iter_mut().for_each(|v| *v *= headroom);
                    }
                }
            };
            return process::develop_staged(img, &linfo, origin, &lparams, enc, parallel, Some(&rows), Some(&list3));
        }
        if binning > 1 {
            // `resolve` leaves repairs and pitched areas out of half-size decodes.
            return process::develop_staged(img, &linfo, origin, &lparams, enc, parallel, Some(&rows), None);
        }
        // Bad-pixel repairs in list 3: camera RGB of the whole window, list 3, then the rest.
        let cam = DevelopParams { crop: win, ..lparams.camera_rgb() };
        let (dw, dh, _, px) =
            process::develop_staged(img, &linfo, origin, &cam, RgbEncoding::LinearF32, parallel, Some(&rows), None)?;
        let RawPixelData::F32(mut dev) = px else { unreachable!("f32 develop") };
        // Reconstruction before list 3, in the sensor's units (as `develop_staged` orders it).
        if lparams.recon.is_active() {
            par::for_each_row_chunk(&mut dev, dw as usize * 3, 16, parallel, |first, out| {
                for (i, row) in out.chunks_exact_mut(dw as usize * 3).enumerate() {
                    for (x, p) in row.chunks_exact_mut(3).enumerate() {
                        let mut camera = [p[0], p[1], p[2]];
                        lparams.recon.apply(win.x as usize + x, win.y as usize + first + i, &mut camera);
                        p.copy_from_slice(&camera);
                    }
                }
            });
        }
        self.apply_list3(&mut dev, dw, dh, info, x0, y0, parallel);
        let (cx, cy) = ((c.x - win.x) as usize, (c.y - win.y) as usize);
        let (cw, ch) = (c.width as usize, c.height as usize);
        let mut rgb = vec![0f32; cw * ch * 3];
        par::for_each_row_chunk(&mut rgb, cw * 3, 16, parallel, |first, out| {
            for (i, row) in out.chunks_exact_mut(cw * 3).enumerate() {
                let src = &dev[((cy + first + i) * dw as usize + cx) * 3..][..cw * 3];
                for (o, p) in row.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
                    let v = process::finish_rgb(
                        [p[0], p[1], p[2]],
                        &lparams.wb,
                        &lparams.cam_to_rgb,
                        lparams.levels,
                        lparams.highlights,
                        &lparams.recon,
                    );
                    o.copy_from_slice(&v);
                }
            }
        });
        drop(dev);
        let mut out = Developed { width: c.width, height: c.height, rgb };
        if let Some(g) = lparams.gain.as_deref() {
            g.apply_image(&mut out, parallel);
        }
        Ok(process::encode_image(out, enc, &params.curve, params.tone.as_deref(), params.orientation, parallel))
    }

    /// The statuses as sentences, one per list and outcome, after the other notes.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = self.notes.clone();
        for list in 1..=3u8 {
            let of = |state_applied: bool| {
                self.status.iter().filter(move |s| s.list == list && (s.state == OpcodeState::Applied) == state_applied)
            };
            let applied: Vec<&str> = of(true).map(|s| s.name.as_str()).collect();
            if !applied.is_empty() {
                notes.push(format!("OpcodeList{list}: applied {}", summarize(&applied)));
            }
            let mut reasons: Vec<&str> = of(false).map(|s| s.reason).collect();
            reasons.sort_unstable();
            reasons.dedup();
            for why in reasons {
                let names: Vec<&str> = of(false).filter(|s| s.reason == why).map(|s| s.name.as_str()).collect();
                notes.push(format!("OpcodeList{list}: not applied {} ({why})", summarize(&names)));
            }
        }
        notes
    }
}

/// The part of the active area inside a frame at `origin` of `width x height`: the
/// rectangle in frame coordinates and its offset inside the active area.
pub(crate) fn active_window(
    info: &FrameInfo,
    origin: (u32, u32),
    width: u32,
    height: u32,
) -> Option<(Rect, usize, usize)> {
    let frame = Rect::new(origin.0, origin.1, width, height);
    let a = info.active_area;
    let i = a.intersect(&frame)?;
    Some((Rect::new(i.x - origin.0, i.y - origin.1, i.width, i.height), (i.x - a.x) as usize, (i.y - a.y) as usize))
}

/// Whether a list-3 opcode can work on the binned pixels of a half-size develop.
pub(crate) fn binnable(op: &Opcode) -> bool {
    op.is_row_local() && op.region().is_none_or(|r| r.row_pitch <= 1 && r.col_pitch <= 1)
}

fn cfa_period(info: &FrameInfo) -> usize {
    info.cfa.map(|c| c.width().max(c.height())).unwrap_or(1)
}

/// `["GainMap", "GainMap", "MapTable"]` -> `"GainMap x2, MapTable"`.
fn summarize(names: &[&str]) -> String {
    let mut out: Vec<(String, usize)> = Vec::new();
    for n in names {
        match out.iter_mut().find(|(m, _)| m == n) {
            Some((_, c)) => *c += 1,
            None => out.push((n.to_string(), 1)),
        }
    }
    out.iter().map(|(n, c)| if *c > 1 { format!("{n} x{c}") } else { n.clone() }).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flashraw_codecs::dng_opcodes::Region;
    use flashraw_core::{CfaPattern, ColorMatrices, ColorMatrix, Illuminant, Limits, Orientation, WhiteBalance};

    fn region(top: u32, left: u32, bottom: u32, right: u32, planes: u32) -> Region {
        Region { top, left, bottom, right, plane: 0, planes, row_pitch: 1, col_pitch: 1 }
    }

    fn gain_map(r: Region, map_planes: u32) -> Opcode {
        let (pv, ph) = (3u32, 4u32);
        let gains = (0..pv * ph * map_planes).map(|i| 0.8 + (i * 37 % 11) as f32 * 0.05).collect();
        Opcode::GainMap {
            region: r,
            points_v: pv,
            points_h: ph,
            spacing_v: 0.5,
            spacing_h: 1.0 / 3.0,
            origin_v: 0.0,
            origin_h: 0.0,
            map_planes,
            gains,
        }
    }

    /// The staged develop computed stage by stage on whole-frame buffers (the
    /// definition the streamed form must reproduce bit for bit).
    fn reference(
        ops: &[Vec<Opcode>; 3],
        img: &RawImage,
        info: &FrameInfo,
        origin: (u32, u32),
        params: &DevelopParams,
        enc: RgbEncoding,
    ) -> (u32, u32, u32, RawPixelData) {
        let mut l = Lists::from_ops(ops.clone());
        let mut norm = process::normalize(img, info, origin, false);
        l.apply_list2(&mut norm, img.width, img.cpp, info, origin, false);
        norm.iter_mut().for_each(|v| *v *= 65535.0);
        let lin = RawImage {
            width: img.width,
            height: img.height,
            cpp: img.cpp,
            data: PixelData::F32(norm),
            float_max: None,
        };
        let mut linfo = info.clone();
        linfo.black_level = BlackLevel::uniform(0.0);
        linfo.white_level = WhiteLevel::uniform(65535);
        let window = active_window(info, origin, img.width, img.height);
        let half = params.demosaic == Demosaic::HalfSize;
        if !l.has_pixel_ops(2) || window.is_none() {
            let d = process::develop(&lin, &linfo, origin, params, false).unwrap();
            return process::encode_image(d, enc, &params.curve, params.tone.as_deref(), params.orientation, false);
        }
        let (win, x0, y0) = window.unwrap();
        if half {
            // The binned camera RGB of the output area, the row-local opcodes at the full
            // resolution positions, then colour.
            let c = params.crop.intersect(&win).unwrap_or(win);
            let cam = DevelopParams { crop: c, ..params.camera_rgb() };
            let mut dev = process::develop(&lin, &linfo, origin, &cam, false).unwrap();
            let ops3: Vec<Opcode> = ops[2].iter().filter(|o| o.is_row_local()).cloned().collect();
            let (full_w, full_h) = (info.active_area.width as usize, info.active_area.height as usize);
            let bx = x0 + (c.x - win.x) as usize;
            let rows =
                dng_opcodes::RowOps::binned(&ops3, dev.width as usize, 3, bx, full_w, full_h, 65535.0, 2).unwrap();
            for (j, row) in dev.rgb.chunks_exact_mut(dev.width as usize * 3).enumerate() {
                rows.apply(y0 + (c.y - win.y) as usize + 2 * j, row);
            }
            let finish = |p: &[f32]| {
                let p = [p[0], p[1], p[2]];
                process::finish_rgb(p, &params.wb, &params.cam_to_rgb, params.levels, params.highlights, &params.recon)
            };
            dev.rgb = dev.rgb.chunks_exact(3).flat_map(finish).collect();
            return process::encode_image(dev, enc, &params.curve, params.tone.as_deref(), params.orientation, false);
        }
        let cam = DevelopParams { crop: win, ..params.camera_rgb() };
        let mut dev = process::develop(&lin, &linfo, origin, &cam, false).unwrap();
        l.apply_list3(&mut dev.rgb, dev.width, dev.height, info, x0, y0, false);
        let c = params.crop.intersect(&win).unwrap_or(win);
        let mut rgb = Vec::new();
        for y in c.y - win.y..c.bottom() - win.y {
            for x in c.x - win.x..c.right() - win.x {
                let p = &dev.rgb[(y * dev.width + x) as usize * 3..][..3];
                rgb.extend(process::finish_rgb(
                    [p[0], p[1], p[2]],
                    &params.wb,
                    &params.cam_to_rgb,
                    params.levels,
                    params.highlights,
                    &params.recon,
                ));
            }
        }
        process::encode_image(
            Developed { width: c.width, height: c.height, rgb },
            enc,
            &params.curve,
            params.tone.as_deref(),
            params.orientation,
            false,
        )
    }

    #[test]
    fn streamed_stages_match_whole_frame_stages() {
        let (w, h) = (61u32, 45u32);
        let mut img = RawImage::new_u16(w, h, 1, &Limits::default()).unwrap();
        for (i, v) in img.u16_mut().iter_mut().enumerate() {
            *v = ((i * 7919) % 4000 + 40) as u16;
        }
        let mut info = FrameInfo::new(w, h, 12);
        info.cfa = Some(CfaPattern::RGGB);
        info.black_level = BlackLevel::pattern2x2([60.0, 64.0, 62.0, 66.0]);
        info.white_level = WhiteLevel::uniform(4095);
        info.white_balance = WhiteBalance::from_multipliers(2.0, 1.0, 1.5, 1.0);
        info.color_matrices = ColorMatrices {
            color: vec![
                ColorMatrix::new(Illuminant::D65, 3, vec![0.6, -0.1, -0.05, -0.4, 1.2, 0.2, -0.1, 0.25, 0.6]).unwrap(),
            ],
            ..Default::default()
        };
        info.active_area = Rect::new(2, 3, 55, 40);
        let (aw, ah) = (55, 40);
        let list2 = vec![
            gain_map(region(0, 0, ah, aw, 1), 1),
            Opcode::ScalePerRow {
                region: region(4, 0, 30, aw, 1),
                scales: (0..26).map(|i| 1.0 + i as f32 * 0.01).collect(),
            },
            Opcode::MapPolynomial { region: region(0, 0, ah, aw, 1), coeffs: vec![0.001, 0.98, 0.02] },
        ];
        let list3 = vec![
            gain_map(region(0, 0, ah, aw, 3), 3),
            Opcode::FixVignetteRadial { k: [0.2, -0.05, 0.01, 0.0, 0.0], cx: 0.45, cy: 0.55 },
            Opcode::DeltaPerColumn {
                region: region(0, 5, ah, 40, 3),
                deltas: (0..35).map(|i| i as f32 * 1e-4).collect(),
            },
            Opcode::WarpRectilinear { planes: vec![([1.0, 0.0, 0.0, 0.0], [0.0, 0.0])], cx: 0.5, cy: 0.5 },
        ];
        let bad = Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(7, 9), (20, 30)], rects: vec![] };
        let bad3 = Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(5, 6)], rects: vec![] };
        let variants: Vec<[Vec<Opcode>; 3]> = vec![
            // Streamed list 2 and list 3.
            [vec![], list2.clone(), list3.clone()],
            // List 2 only (also: list 3 without pixel opcodes).
            [vec![], list2.clone(), vec![]],
            // List 3 only.
            [vec![], vec![], list3.clone()],
            // Bad-pixel repairs: whole-frame list 2, whole-window list 3.
            [vec![], [list2.clone(), vec![bad]].concat(), [list3.clone(), vec![bad3]].concat()],
        ];
        let levels = process::Levels::new(0.7, 0.02, 0.9).unwrap();
        for ops in &variants {
            for origin in [(0, 0), (1, 2)] {
                for (o, demosaic, crop, lv) in [
                    (1, Demosaic::Bilinear, Rect::new(4, 5, 49, 33), None),
                    (6, Demosaic::Bilinear, Rect::new(4, 5, 49, 33), levels),
                    (3, Demosaic::Bilinear, Rect::new(0, 0, w, h), None),
                    (8, Demosaic::HalfSize, Rect::new(4, 5, 49, 33), levels),
                ] {
                    let mut info = info.clone();
                    info.orientation = Orientation::from_exif(o);
                    let mut params = DevelopParams::new(&info, demosaic, crop);
                    params.levels = lv;
                    for enc in [
                        RgbEncoding::Rgba8,
                        RgbEncoding::LinearF32,
                        RgbEncoding::Srgb16,
                        RgbEncoding::Linear16,
                        RgbEncoding::LinearF16,
                    ] {
                        let want = reference(ops, &img, &info, origin, &params, enc);
                        for parallel in [false, true] {
                            let mut l = Lists::from_ops(ops.clone());
                            let got = l.develop(&img, &info, origin, &params, enc, parallel).unwrap();
                            assert_eq!(got, want, "{enc:?} orientation {o} {demosaic:?} origin {origin:?}");
                        }
                    }
                }
            }
        }
    }
}
