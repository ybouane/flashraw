# Lens correction

FlashRaw corrects geometric distortion, lateral chromatic aberration and vignetting from the
calibration the camera embedded in the file. It uses no lens database and no profile files.
Nothing is corrected unless asked for.

```rust
use flashraw::lens::{LensCorrectionOptions, LensCrop};

let frame = raw.decode(DecodeOptions {
    lens_correction: Some(LensCorrectionOptions { crop: LensCrop::AutoCrop, ..Default::default() }),
    ..DecodeOptions::new(OutputFormat::Rgba8)
})?;
let report = frame.lens_correction.unwrap(); // what was applied, and why not otherwise
```

`FlashRaw::lens_corrections()` says what a file offers without decoding pixels.

## The camera's own settings

A file can record calibration while the camera's correction was switched off. The two are reported
apart: `CorrectionInfo::status` says whether there is calibration FlashRaw can apply, and
`CorrectionInfo::camera_setting` whether the camera corrected its own picture (`None` where the
file does not say). `LensCorrectionOptions::policy` decides what counts:

* `On` (default): everything asked for that there is calibration for. Asking for lens correction is
  itself the request.
* `Camera`: only what the camera corrected; a part recorded as off is left alone, with a note.
* `Off`: as without lens options.

| maker | where the setting is | "off" | calibration when off |
|---|---|---|---|
| Sony | 0x7036, 0x7034, 0x7031 | 0, 0, 256 | recorded |
| Nikon | distortion block, mode byte | 2 | recorded (mode 0: none at all) |
| Canon | maker note 0x4016, value 7 | 0 | recorded; not checked against a picture |
| Panasonic, Leica | `DistortionInfo` flags | low four bits 0 | **not recorded** (all zero): unavailable |
| Olympus, Fujifilm, DNG | not read | | |

For a DNG, the options and the policy govern the opcodes the file marks as optional: an optional
warp needs `lens_correction`, an optional `FixVignetteRadial` is part of the decode unless the
options switch vignetting off. What the file requires is applied whatever they say (below).

## Coverage

| source | distortion | aberration | vignetting |
|---|---|---|---|
| DNG (any maker): opcode list 3 | validated | validated | validated |
| Sony ARW | validated | validated | experimental |
| Panasonic RW2, Leica RWL | validated | validated | not recorded |
| Olympus / OM System ORF (E-series and OM-1, OM-1 II, OM-3, OM-5, OM-5 II, TG-7) | validated | validated | not read |
| Fujifilm RAF | validated | validated | validated |
| Nikon Z NEF (14 bodies checked, and the D780) | validated | validated | experimental |
| Canon CR3 (R5 Mark II, R6 Mark III, R50 V) | validated | not identified | experimental |
| Canon CR2 / CRW, other formats | none read | none read | none read |

*Validated* means the interpretation was checked on sample files as described below and is
applied on request. *Experimental* means it is readable but samples do not confirm it: it is
applied only with `allow_experimental` and reported as `unvalidated-model`. *Unresolved* means
the data is preserved (`metadata().lens_calibration`) and nothing is applied.

"Validated" is a statement about the bodies sampled, not about every camera of a maker. A file
whose blocks have another size or layout is reported as `unsupported-layout` and left alone.

Not covered: four-colour and staggered (SuperCCD) sensors; Pentax, Hasselblad (3FR/FFF), Sigma
(X3F), Samsung and Phase One proprietary records, none of which has been interpreted (their DNG
files are corrected from the opcodes like any DNG).

## How the interpretations were checked

Two independent references, both measured, on CC0 sample files:

1. **The camera's own JPEG.** Patches of the embedded JPEG are located in FlashRaw's
   development; after fitting only a scale and a shift (squeezed previews also get a separate
   horizontal scale), what remains is the geometry the camera corrected.
2. **Adobe's DNG conversion** of the same raw file, which writes warp opcodes derived from the
   maker's data for many cameras. FlashRaw's mapping is compared with that warp at positions
   across the frame. Only the behaviour is compared; no Adobe profile or data is used or
   distributed.

Residual between camera JPEG and FlashRaw's development, median over files of the median
offset, in pixels of the JPEG:

| maker | files | uncorrected | corrected |
|---|---|---|---|
| Fujifilm | 47 | 2.46 | 0.38 |
| Nikon Z | 3 | 10.53 | 0.03 |
| Olympus / OM | 17 | 2.62 | 0.14 |
| Panasonic / Leica | 69 | 1.25 | 0.13 |
| Sony (camera correction on) | 44 | 1.86 | 0.17 |
| Canon (CR3, camera correction on) | 11 | 3.05 | 0.36 |
| DNG against Lightroom's preview | 11 | 0.09 to 1.49 | 0.01 to 0.21 |

Four of these files stay above a pixel (two Fujifilm, two Sony, with strong distortion or few
matches); none is worse than uncorrected. Layouts, per-camera results and the method:
[research notes](../research/lens-corrections.md).

## Conventions

* Positions are pixels of the **active area**, pixel centres at integers, before orientation.
* Warps map **destination to source**. Maker models given from source to destination
  (Panasonic, Fujifilm) are inverted once into a table.
* Radii are normalised by a reference radius that differs by maker (below).
* Aberration moves red and blue relative to the green source position.
* Vignetting gains apply to linear camera values at the source position. The highlight modes
  still judge the values as measured, without the gain.
* The geometric correction resamples demosaiced camera RGB, before the colour matrix, in one
  pass with the aberration (never the mosaic).
* Order: sensor calibration (opcode lists 1 and 2), demosaic, vignetting, geometry, white
  balance, colour, tone.

`x` below is the radius divided by the reference radius, `r_d` destination, `r_s` source.

### DNG

As in the DNG specification 1.6, chapter 7: `WarpRectilinear` (radial terms to r^6 and two
tangential terms, per plane), `WarpFisheye`, `WarpRectilinear2` (powers 0 to 14, direct or
reciprocal, valid radius range), including the rule that an optional `WarpRectilinear2`
replaces a directly following older warp (and takes over its being required), and
`FixVignetteRadial`. The reference radius is the distance from the optical centre to the farthest
corner. List 3 pixel opcodes keep their place between the warps: those listed after a warp work on
the corrected image.

An opcode without the "optional" flag is part of the developed image:

* **Required warps** are applied to every RGB output, at full strength, whatever the lens options
  and policy say, on a canvas of the sensor's size (the default crop is chosen to fit it).
  `frame.lens_correction` reports them. A required opcode that cannot be applied (unknown, damaged,
  or not possible for the sensor layout) fails the decode.
* **Optional warps** are applied only with `lens_correction`; optional pixel opcodes of every list
  are applied by default.
* Opcodes marked "skippable for previews" are left out of half-size decodes.
* `apply_opcodes = false` applies no opcode; the lens options then govern the lens operations
  as they do optional ones. Applications that develop themselves can read the lists
  (`FrameInfo::opcodes`, `metadata.opcodes`), take the warps from `lens_corrections().model` and
  see what each decode did (`frame.opcodes`).
* Sensor outputs hold the samples as stored; `normalized` applies lists 1 and 2.

Checked against the cameras' own JPEG previews (residual of matched points after an affine fit,
90th percentile, preview pixels): DJI Phantom 4 Pro 3.54 uncorrected, 0.34 with its required warp;
Hasselblad L1D-20c 4.25 and 0.44. The Leica SL2 and Sigma fp L files require identity warps. One
DJI file with a mild required warp (FC4382) matches its preview slightly better uncorrected (0.19
against 0.44): the specification asks for the warp, so it is applied.

### Sony

Tags 0x7037 (distortion), 0x7035 (aberration), 0x7032 (shading) of the raw directory. Knot
`i` of `N` sits at `x = i / (N - 1)`, linear in between; the reference radius is the half
diagonal of the 3:2 image, whatever aspect was set.

* Distortion: `r_s = r_d (1 + d(x_d) / 16384)`.
* Aberration, at the green source radius: red `1 + red / 2^21`, blue likewise.
* Shading (experimental): `2^(2^(v / 8192 - 1) - 0.5)`. The camera JPEGs do not show it.

Some published descriptions put the knots at `(i + 0.5) / (N - 1)`. On our samples that is
several times worse (1.2 against 0.17 pixels versus Adobe).

### Panasonic and Leica

`DistortionInfo` (tag 0x0119), words `v`: reference radius `v[12]` pixels,
`a, b, c = v[8], v[4], v[11]` over 32768, `s = 1 / (1 + v[5] / 32768)`, applied when
`v[7] & 15` is not 0:

    x_d = s (x_s + a x_s^3 + b x_s^5 + c x_s^7)

Aberration (tag 0x011b, FlashRaw's own derivation): radii in pixels at words 17, 16, 4, 11; red
shifts at 12, 23, 8, 26 and blue at 27, 10, 20, 29, in thousandths of a pixel, outwards being
negative; linear from the centre and between radii. It applies whatever the distortion flag
says.

### Olympus and OM System

Maker note, `ImageProcessing`: 0x150a `[k2, k4, k6, s]`, 0x150c
`[r0, r2, r4, b0, b2, b4]`. Reference radius: half the diagonal of the image size the same
directory records.

* `t = x_d s`, `x_s = t (1 + k2 t^2 + k4 t^4 + k6 t^6)`.
* Red at the green **source** radius: `1 + r0 + r2 x^2 + r4 x^4`; blue likewise.

### Fujifilm

Raw directory tags 0xF00B, 0xF00F, 0xF010: rational tables of 9 or 11 radii. Reference radius:
half the diagonal of the default crop, times 1.25 in crop modes 2 and 4.

* Distortion `d` in percent by source radius: `x_d = x_s / (1 + d(x_s) / 100)`.
* Aberration at the source radius: red `1 + cr(x_s)`, blue `1 + cb(x_s)`.
* Vignetting: gain `100 / v(x_s)`, `v` the relative illumination in percent. The camera JPEGs
  show exactly this gain.

### Nikon Z

`NikonNEFInfo` (tag 0xC7D5), signed rationals. Reference radius: half the diagonal of the
default crop. The optical centre is shifted by entry 8, in pixels (the sensor stabiliser moves
it).

* Distortion (entry 5, `k1, k2, k3, q`):
  `r_s = r_d (1 + k3 x^2 + k2 x^3 + k1 x^4) / (1 + q)`. Note the powers 2, 3, 4.
* Aberration (entry 7, FlashRaw's own derivation), per channel `a, b, c, k0`:
  `1 + k0 + b x^2 + a x^3 + c x` at the green source radius (`c` was zero in all samples).
* Vignetting (entry 6, experimental): `1 + d x^2 + c x^4 + b x^6 + a x^8`; the camera JPEGs
  apply 40 to 80 % of it.

### Canon

Newer CR3 files carry a record of type 14 in the timed metadata. After its 12-byte header it
holds 16-bit words: three point counts (illumination, colour, distortion) at words 0 to 2, then
seven slots of 23 words from word 3:

| first word | contents |
|---|---|
| 3 | relative illumination, 8191 at the centre |
| 26 | its positions, 0 first |
| 49, 72 | two colour curves (16384 is unity), not interpreted |
| 95 | their positions |
| 118 | distortion, 16384 is unity |
| 141 | its positions |

A position counts pixels of a 36 x 24 mm sensor 6300 pixels wide (36 mm / 6300 = 5.714 um) from
the optical centre, on every body; the file's pixel pitch comes from EXIF
`FocalPlaneXResolution`.

* Distortion: the value over 16384 at a **captured** radius is `r_s / r_d` there:
  `r_d = r_s / c(r_s)`. No further scale: the camera keeps this one, and shrinks a pincushion
  correction only as far as needed to stay inside the frame (`auto` does the same). Value 7
  of maker note tag 0x4016 is the camera's distortion correction setting (0 off); the curve is
  recorded either way.
* Illumination (experimental): gain `8191 / v`. The camera JPEGs show 45 to 90 % of it.
* Aberration: none identified. The two colour curves, read as magnifications, would be tens of
  pixels; the aberration measured in the raws is under one pixel.

Checked on 11 files from the R5 Mark II, R6 Mark III and R50 V with five RF lenses (20, 28, 45,
and 24-70 at 70 mm), 7 of them not used to derive the model. Against the camera JPEG, up to about
2000 position units (11 mm from the centre) the radius ratio agrees within 0.0002 to 0.001.
Farther out, on the 20 mm lens the camera corrects up to 0.7 % more than the curve, about 25
pixels at the extreme corners (uncorrected they are about 90 pixels off); the other lenses stay
within 0.1 %, with a few pixels at the corners. With the camera's setting off the curve
is recorded all the same and applied under the `on` policy; the camera's JPEG is then uncorrected,
so those curves are not checked against a picture. No record of this kind was found in CR2 files or
older CR3 files, and the PowerShot V1 writes it empty.

## Output area

The correction can move content outside the frame or leave part of the frame without data.

* `preserve` (default): the same size as without correction; pixels the sensor did not record
  repeat the edge and are counted in `invalid_pixels`.
* `auto`: the largest centred rectangle of the same shape that is fully recorded.
* `expand`: a canvas holding the whole corrected field of view, black outside.

Maker calibrations often imply a small zoom (the centre multiplier is not 1); FlashRaw applies
the calibration as recorded and adds no zoom of its own.

## Resampling and performance

Source positions are computed on a grid and interpolated: every 16 output pixels, or every 8 or 4
where a curve is strong enough that interpolating would be more than 0.02 pixels off. Gains are
tables over the squared radius, sized the same way (relative error below 2·10⁻⁵). Samples are
taken bilinearly, with Catmull-Rom (default) or with Lanczos-3. Where the mapping shrinks by more
than a quarter, four positions are averaged.

**Streaming.** A correction that is one warp with gains around it, and row-wise DNG opcodes after
it (every maker's, and DNG warps with vignetting and gain maps), runs in bands of output rows: each band demosaics only the camera rows it
samples (rows it shares with the previous band are kept), resamples them from planar rows, and
encodes straight into the output. No full-resolution camera or linear image exists; what a
correction adds to the plain develop's memory is the bands (about 60 MB on one thread of a 33 MP
file, 180 MB on 16, whose bands are taller). Distortion and aberration are one resampling; without
aberration the three channels share positions and weights. Row-wise pixel opcodes before the
warp (a lens-shading gain map, say) run with the develop of each band, unless a vignetting gain
is listed ahead of them. Repairs before the warp, opcodes that need neighbours, and a list 2
that needs the whole frame use the whole-image form. The two give the same pixels to
floating-point rounding (tested; a gain map before the warp clamps at white one step later, a
difference of at most half an 8-bit code on a real file).

The sums of the bicubic filter are NEON, SSE2 or WebAssembly SIMD code with a scalar form that
gives the same bits (same order of operations, no fused multiply-add; tested). The other filters
and the weights are fixed-size lanes the compiler vectorises, and the row loop is also compiled
for AVX2 on x86-64 (about 10 % faster).

**GPU.** `Backend::Gpu` and `Auto` (when it picks the GPU) correct single-pass plans with a
compute kernel (`shaders/lens.wgsl`, native and WebGPU): the demosaic writes the camera image on
the device, and the kernel samples it from the same position grid and gain tables, with all three
filters, the four-position sampling where the mapping shrinks, and the develop kernels' colour,
tone and orientation. No full-resolution coordinate map is built, and nothing is read back but the
result and a four-byte count of uncovered pixels. It matches the CPU to rounding (tests on
synthetic warps; 1 code of 65535 on a 33 MP Sony file). Regions, noise reduction, gain table maps
and DNGs with pixel opcodes among the lens operations use the CPU. `flashraw::gpu::lens_correct_linear`
corrects an application's own linear image on its device. On an Apple M1 Ultra the 33 MP file
develops corrected in about 110 ms on the GPU and 250 ms on its CPU (31 and 77 ms uncorrected),
measured while the machine was otherwise busy.

A corrected decode takes about twice a plain develop or more: demosaicing to camera RGB,
resampling and encoding run as separate passes over each band, where a plain develop fuses them.
On an M1 Ultra (20 threads, 33 MP, distortion and aberration, `rgb16`) the passes take about 80,
80 and 23 ms against 90 ms for the whole plain decode.
Measured on a Ryzen 7 9700X (8 cores, 16 threads), `flashraw benchmark` (decode only), `rgba8`,
default options (distortion and aberration, bicubic), median of 7:

| file | threads | plain | corrected | peak memory, plain / corrected |
|---|---|---|---|---|
| 33 MP Sony ARW | 16 | 87 ms | 244 ms | 291 / 470 MB |
| 33 MP Sony ARW | 1 | 0.50 s | 1.31 s | 233 / 286 MB |
| 47 MP Panasonic RW2 | 16 | 120 ms | 340 ms | 411 / 629 MB |
| 47 MP Panasonic RW2 | 1 | 0.69 s | 1.82 s | 347 / 409 MB |

A program that then writes the whole image (the CLI writing PPM or TIFF) holds the output again
and peaks higher, there with or without correction alike: 475 MB on the 33 MP file. (Measured
that way, the first implementation, with two full-resolution float images, took 963 MB.)

`FlashRaw::lens_sampling_grid` returns the grid for use in a shader, and
`flashraw::lens::correct_image` applies the correction to a linear image you developed yourself.

## Limitations

* The vignetting of DNG `GainMap` opcodes is part of `apply_opcodes`, not of the lens options:
  a gain map can describe sensor shading or other things.
* Half-size decodes leave out optional bad-pixel repairs and pitched areas of list 3, and fail
  for required ones.
* Where list-3 pixel opcodes follow a warp, an expanded canvas has them only inside the sensor's
  area. The GPU kernel takes no opcodes after a warp; such decodes use the CPU.
* No perspective correction.
