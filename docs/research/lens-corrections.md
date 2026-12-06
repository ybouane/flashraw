# Lens correction data in camera RAW files: research notes

What the cameras record about their lenses, as FlashRaw reads it: binary layouts, mathematics,
how each interpretation was checked, and where it is uncertain. The user-facing summary is
[docs/design/lens-correction.md](../design/lens-correction.md); the code is
`crates/flashraw-formats/src/lens.rs` (reading), `crates/flashraw/src/lens/makers.rs`
(interpretation) and `crates/flashraw-core/src/lens.rs` (the stored values).

Everything here was derived from published specifications (DNG), public descriptions of tag
numbers, and measurements on sample files. No code of another project was copied, and no lens
database or profile is used or distributed. Where a published description disagreed with the
samples, the samples decided; those cases are marked **differs**.

## Method

### The camera's JPEG

Cameras that correct a lens apply the correction to their own JPEG, and the raw file carries
that JPEG as a preview. So each file is a registered pair of an uncorrected and a corrected
picture.

1. Develop the raw (no lens correction) to 16-bit linear RGB and apply a display curve.
2. Take the embedded full-size JPEG.
3. High-pass both (subtract a Gaussian blur of radius 6) so that tone differences drop out.
4. On a grid over the JPEG (30 x 20 to 64 x 44 points), locate each patch in the development by
   normalised cross-correlation, coarse (1/4 scale) then fine, with a parabolic sub-pixel peak.
   Keep correlations of 0.7 and above.
5. A candidate model maps a corrected position to its captured position. Fit only a similarity
   between JPEG pixels and corrected coordinates (scale and shift; a separate horizontal scale
   for squeezed previews), robustly (weights `1 / (1 + (d / 2s)^4)`, `s` the median residual).
6. Report the median (and 90th percentile) residual `d` in JPEG pixels.

The residual of the identity model (no correction) says how much there is to correct.

### Adobe's DNG conversion

For many bodies Adobe's converter turns the maker's data into DNG warp opcodes. FlashRaw's
mapping is compared with that warp over a grid of positions (median and maximum distance after
removing a scale). Only the behaviour is compared; no Adobe data enters FlashRaw.

### Vignetting

A candidate radial gain is scored by how well a monotone tone curve explains the JPEG's patch
brightness from `linear raw * gain(r)^strength`, over strengths from -0.4 to 1.8. A strength
near 1 that clearly beats 0 supports the interpretation. The camera may apply only part of a
gain, so this check is weaker than the geometric ones.

### What "validated" means

A statement about the bodies and lenses sampled. A block of another size, version or layout is
reported as `unsupported-layout` and left alone. Experimental interpretations are applied only
with `allow_experimental`.

## The camera's settings

Recorded apart from the calibration, and reported apart (`camera_setting`):

| maker | setting | "off" | calibration when off |
|---|---|---|---|
| Sony | raw directory 0x7036 (distortion), 0x7034 (aberration), 0x7031 (shading); 255 / 511: no data | 0, 0, 256 | recorded (103 files with 0x7036 = 0) |
| Panasonic, Leica | `DistortionInfo` word 7, low four bits | 0 | omitted: every one of 83 files with it 0 has zero coefficients |
| Nikon | distortion mode byte | 2 | recorded |
| Canon | maker note 0x4016, value 7 | 0 | recorded; its application is not checked against a picture, since the JPEG is then uncorrected |

## Common conventions

* Positions are pixels of the active area, pixel centres at integers, before orientation.
* A warp maps **destination (corrected) to source (captured)**: `r_s = r_d * F(r_d)`.
* Models recorded from source to destination are inverted once, into a table of 4097 samples,
  followed up to 1.25 reference radii.
* Radii are divided by a per-maker reference radius; the centre is the centre of the default
  crop unless the maker records a shift.
* Aberration scales or shifts red and blue relative to green.
* Vignetting multiplies linear camera values at the captured position.
* A correction whose radius function is not increasing, or an aberration above 5 %, is rejected
  as damaged.

Below, `r_d` and `r_s` are destination and source radii divided by the reference radius.

## Sony ARW

**Layout.** Tags of the raw image directory (the SubIFD holding the sensor data), 16-bit signed:

| tag | contents | first word |
|---|---|---|
| 0x7037 | distortion `[N, v0 .. v(N-1)]` | knot count `N` |
| 0x7035 | aberration `[2N, red x N, blue x N]` | value count |
| 0x7032 | shading `[N, v0 .. v(N-1)]` | knot count |
| 0x7036, 0x7034, 0x7031 | the camera's distortion, aberration and shading settings | |

2 to 64 knots; a table of zeros, or a count of zero, means nothing to correct. A count that does
not fit the entry is rejected.

**Knot positions (differs).** Knot `i` sits at `r = i / (N - 1)`: the first at the centre, the
last at the reference radius. Some descriptions put the knots at `(i + 0.5) / (N - 1)`; against
Adobe's warps that is off by 1.2 pixels where `i / (N - 1)` is off by 0.17.

**Normalisation (differs).** The reference radius is half the diagonal of the **3:2 image**, also
when the camera was set to another aspect: with default crop `w x h`, `W = max(w, 1.5 h)`,
`H = max(h, w / 1.5)`, `R = sqrt(W^2 + H^2) / 2`.

**Mathematics.** Linear between knots, constant beyond.

* Distortion: `F(r_d) = 1 + v / 16384`.
* Aberration, evaluated at the green **source** radius: red `= green * (1 + red / 2^21)`, blue
  likewise.
* Shading (experimental): gain `2^(2^(v / 8192 - 1) - 0.5)`.

**SR2 fallback.** The encrypted SR2 directory (through `DNGPrivateData` 0xC634, tags 0x7200
offset, 0x7201 length, 0x7221 key; decrypted with the stream FlashRaw already uses for black levels)
holds the same tables as 0x7982 (distortion), 0x7980 (aberration) and 0x797D (shading). In 309
sample files with both, all three are identical; 42 older files (NEX, SLT, first RX1 and RX100,
Hasselblad Lunar) have them only there. FlashRaw uses the raw directory's and falls back to SR2
(`SonyLensData::from_sr2`).

**Settings of older bodies.** Where the raw directory has no setting, maker note tags 0x2013
(distortion), 0x2012 (aberration) and 0x2011 (shading) give it: 0 off, 2 automatic, 0xFFFFFFFF not
applicable. On the 33 SR2-only files with tables, 0x2013 matched the camera JPEG every time: 19 with
0 had uncorrected JPEGs, 9 with 2 corrected ones, and 5 RX100 files with 0xFFFFFFFF corrected ones.
Where the camera corrected, the tables bring the median residual from 2.57 to 0.15 pixels.

**Limitations.** The settings tags describe what the camera did to its JPEG, not to the raw;
FlashRaw applies the tables on request whatever they say. The camera JPEGs do not show the
shading gain (best strength near 0), so shading is experimental. One body's JPEG was not
corrected at all, and a 16:9 file of the ZV-1M2 stays at 1.3 pixels.

## Panasonic RW2 and Leica RWL

**Layout.** Two tags of the first directory, stored as untyped bytes that hold little-endian
16-bit signed words.

`DistortionInfo`, tag 0x0119, 16 words `w`:

| word | meaning | scaling |
|---|---|---|
| 12 | reference radius `R` | pixels |
| 8 | `a` | / 32768 |
| 4 | `b` | / 32768 |
| 11 | `c` | / 32768 |
| 5 | scale term `q` | / 32768 |
| 7 | flags: apply when `w7 & 15 != 0` | |

**Scaling formula (differs).** The recorded polynomial runs from source to destination, and the
scale multiplies **the whole polynomial, the linear term included**:

    s = 1 / (1 + w5 / 32768)
    r_d = s * (r_s + a r_s^3 + b r_s^5 + c r_s^7)

**Aberration (found in this work).** Tag 0x011b, at least 30 words:

| | knot 0 | knot 1 | knot 2 | knot 3 |
|---|---|---|---|---|
| radius, pixels | word 17 | word 16 | word 4 | word 11 |
| red shift | word 12 | word 23 | word 8 | word 26 |
| blue shift | word 27 | word 10 | word 20 | word 29 |

Shifts are in thousandths of a pixel, positive towards the centre: the radial offset of a
channel from green is `-v / 1000` pixels, outwards positive. Linear from `(0, 0)` through the
four knots, evaluated at the green source radius. Radii must increase. The table applies
whatever the distortion flag says.

**Limitations.** No vignetting data is known. Adobe skips the correction on some newer bodies;
those were checked on camera JPEGs only. A few small compacts stay near 1 pixel.

## Olympus and OM System ORF

**Layout.** The maker note's `ImageProcessing` directory (0x2040), 32-bit floats:

| tag | contents |
|---|---|
| 0x150a | `[k2, k4, k6, s]` |
| 0x150c | `[r0, r2, r4, b0, b2, b4]` |
| 0x0614, 0x0615 | width and height of the camera's full image |

Reference radius: half the diagonal of that image size (of the default crop when it is absent
or implausibly small).

    t = r_d * s
    r_s = t * (1 + k2 t^2 + k4 t^4 + k6 t^6)
    red  = green * (1 + r0 + r2 r^2 + r4 r^4),   r the green source radius
    blue = green * (1 + b0 + b2 r^2 + b4 r^4)

**Limitations.** Shading data is not read.

## Fujifilm RAF

**Layout.** The sensor section holds a TIFF structure whose directory 0xF000 has rational
(numerator, denominator) tables; the maker note of the embedded JPEG has `CropMode`, tag 0x104d.

| tag | contents |
|---|---|
| 0xF00B | distortion `[head, radius x n, value x n]`, n = 9 or 11 |
| 0xF00F | aberration, 29 values (n = 9) or 31 (n = 11) |
| 0xF010 | illumination, laid out as distortion |

Aberration, 29 values: red `[10 .. 19)`, blue `[19 .. 28)`. 31 values: red `0` then `[11 .. 21)`,
blue `0` then `[21 .. 31)`. Its radii are those of the distortion table.

Reference radius: half the diagonal of the default crop, **times 1.25 in crop modes 2 and 4**.
A knot of the identity is put at the centre when the table starts elsewhere; linear between
knots.

* Distortion `d`, percent, by **source** radius: `r_d = r_s / (1 + d(r_s) / 100)`.
* Aberration at the source radius: red `= green * (1 + cr(r_s))`, blue likewise.
* Illumination `v`, percent: gain `100 / v(r_s)`. The camera JPEGs show exactly this gain
  (best strength 1.0 on about 35 files).

**Limitations.** On the XQ1 an ambiguity of 8 pixels against Adobe remains (the camera JPEG fits
both).

## Nikon Z NEF

**Layout.** Tag 0xC7D5 (`NikonNEFInfo`) holds `"Nikon\0"`, a version, and at byte 10 a TIFF
structure with its own byte order. Its entries are byte blocks that start with an ASCII version
`"0100"`; numbers inside are signed rationals (two 32-bit words, the denominator unsigned), at
these byte offsets:

| entry | block | fields |
|---|---|---|
| 0x0005 | distortion | mode byte at 4 (0 off); `k1` at 20, `k2` at 28, `k3` at 36, `q` at 64 |
| 0x0006 | vignetting | order word at 16 (8); `a` at 20, `b` at 36, `c` at 52, `d` at 68 |
| 0x0007 | aberration | order words at 16 and 52 (3); red at 20, 28, 36, 44; blue at 56, 64, 72, 80 |
| 0x0008 | optical centre | displacement in pixels: x at 4, y at 12 |

Reference radius: half the diagonal of the default crop. The centre is the crop's centre moved
by the displacement (the sensor stabiliser moves it).

**Radius powers and ordering (differs).** The powers are **2, 3 and 4**, not 2, 4 and 6, and the
coefficient of `r^2` is the **third** recorded one:

    r_s = r_d * (1 + k3 r_d^2 + k2 r_d^3 + k1 r_d^4) / (1 + q)

**Aberration (found in this work).** Per channel the block records the factors of
`r^3, r^2, r`, then the constant (`a, b, c, k0`):

    red = green * (1 + k0 + c r + b r^2 + a r^3),   r the green source radius

`c` was zero in every sample.

**Vignetting (experimental).** `gain = 1 + d r^2 + c r^4 + b r^6 + a r^8`. The camera JPEGs
show 40 to 80 % of it.

**Mode byte** (byte 4 of the distortion block). Over 150 sample files: 91 have mode 3, 41 mode 1,
10 mode 0 and 8 mode 2. Against camera JPEGs, all 48 mode 1 and 3 files with distortion to correct
improved, and the 4 mode 2 files compared had uncorrected JPEGs:

| mode | coefficients | camera JPEG |
|---|---|---|
| 0 | none (all zero) | |
| 1, 3 | recorded | corrected |
| 2 | recorded | **not** corrected (the camera's distortion control was off) |

Mode 2 is reported as camera setting off; the coefficients are applied under the `on` policy.

**Limitations.** Only version `0100` is read. The record also appears on some F-mount DSLRs (D780:
one file checked, 0.38 to 0.03 pixels; D6: only a mode-2 file, which its JPEG cannot check).

## Canon CR3

**Layout.** The timed metadata (`CTMD`) track holds records of `(size u32, type u16, 6 bytes,
payload)`. Record **type 14** (newer bodies) has a 328-byte payload of 16-bit little-endian
words:

| first word | contents | unity |
|---|---|---|
| 0, 1, 2 | point counts: illumination, colour, distortion curves | |
| 3 | relative illumination | 8191 |
| 26 | its positions | |
| 49 | colour curve 1 | 16384 |
| 72 | colour curve 2 | 16384 |
| 95 | colour curve positions | |
| 118 | distortion | 16384 |
| 141 | distortion positions | |

Seven slots of 23 words from word 3; 12 to 23 points in the samples; positions ascend from 0.
The three counts can differ (RF20mm F1.4: 12, 12, 14). A count of 0 means no data (PowerShot
V1). Tag numbers and the use of words 3, 27, 49, 72 and 118 are described publicly
([ExifTool's tag list](https://exiftool.org/TagNames/Canon.html#LensCorrectionInfo)); the
meaning of the values below was established here.

Also read: EXIF `FocalPlaneXResolution` (0xA20E) and `FocalPlaneResolutionUnit` (0xA210) for the
pixel pitch, and value 7 (counting from 0) of the 32-bit array in maker note tag 0x4016, which
is 1 when the camera's distortion correction was on.

**Positions.** One position unit is a pixel of a 36 x 24 mm sensor 6300 pixels wide,
36 mm / 6300 = 5.714 um, from the optical centre, on full frame and APS-C alike. So a position
`p` is `p * 5.714 / pitch` pixels. The position arrays of several lenses are multiples of 378.6
units; the full-frame half diagonal is 3786 units.

**Distortion.** With `c = value / 16384`, linear between positions, evaluated at the **source**
radius:

    r_d = r_s / c(r_s)

No further scale. For pincushion lenses the camera then shrinks only as far as needed to stay
inside the frame.

**How it was found.** The three record curves were tried against camera JPEGs as radius
functions in four mappings (`r_s = r_d c`, with `c` at destination or source radius, and the
reciprocals), with the position unit and a strength free. Only the third curve fitted all
lenses; its best strength was close to 1 and its best unit 5.66 to 5.96 um on each file. A unit
and strength chosen on two lenses predicted the third nearly as well as its own best fit. With
unit 36 mm / 6300, strength 1 and **no free parameter** the median residual then matched or beat
a free three-term polynomial on every file, seven of which had not been used.

| files | lens (body) | uncorrected | corrected |
|---|---|---|---|
| 2 | RF24-70mm F2.8 L at 70 mm (R5 Mark II) | 6.71, 2.97 | 0.89, 1.36 |
| 5 | RF45mm F1.2 STM (R6 Mark III) | 0.99 to 4.11 | 0.23 to 0.36 |
| 1 | RF28mm F2.8 STM (R50 V) | 2.74 | 0.18 |
| 3 | RF20mm F1.4 L VCM (R6 Mark III) | 2.79 to 8.27 | 0.75 to 2.00 |

(FlashRaw's corrected development against the camera JPEG, median residual in pixels.) The
RF24-70 files are a close-up of a colour chart and a dark high-ISO scene, which match poorly.

**Illumination (experimental).** `gain = 8191 / value`, same positions. The camera JPEGs show
45 to 90 % of it.

**Colour curves and aberration.** Curves 1 and 2 are not interpreted. Read as magnifications
they would be tens of pixels, while the aberration measured in these raws is below one pixel,
so they are not lateral aberration tables. Canon aberration is not corrected.

**Other records.** The maker note arrays 0x4015 (a longer copy of the curves, with sensor
geometry), 0x402e, 0x4033, 0x4035 and 0x4045 were examined; none was needed for distortion and
none was identified as aberration data.

**Limitations.**

* Up to about 2000 units (11 mm from the centre) the camera follows the curve within 0.0002 to
  0.001 in radius ratio. Farther out, on the RF20mm it corrects up to 0.7 % more (about 25
  pixels at the extreme corners, mostly left and right; uncorrected about 90). The cause is
  not known. Not the interpolation: the knots are 348 units apart and linear segments differ
  from a smooth curve through them by at most 0.003 %. Not extrapolation: they reach 4530 units,
  past the corner (3777). Dividing the curve by either colour curve narrows the corner residual
  (16-19 to 5-7 pixels beyond 2800 units on three files) but worsens the rest of the field
  (median 0.7-2.0 to 1.4-2.6 pixels) and an RF28mm file (0.19 to 1.0-1.3), so it is not done.
* With the camera setting off the curve is applied (policy `on`) but cannot be checked: the JPEG is
  uncorrected.
* Not covered: records of older bodies (CR2, CR3 without type 14); the PowerShot V1 writes the
  record empty.
* No comparison with Canon's own software was made (Digital Photo Professional was not
  available).

## DNG

DNG specification 1.6, chapter 7: `WarpRectilinear`, `WarpFisheye`, `WarpRectilinear2` (with its
fallback rule), `FixVignetteRadial`; reference radius the distance from the optical centre to the
farthest corner. See the design document.

## Validated cameras and lenses

Run on the current code over the maker files of the sample set (one file per camera for most;
raw.pixls.us originals). Each corrected development, with the default correction (experimental
parts off), is compared with the camera's JPEG. Residuals are medians over files of each file's
median, in JPEG pixels.

| source | files | uncorrected | corrected | files above 1 px | files worse than uncorrected |
|---|---|---|---|---|---|
| Fujifilm | 47 | 2.46 | 0.38 | 2 (X-S1 1.51, X-S10 1.24) | 0 |
| Nikon Z | 3 | 10.53 | 0.03 | 0 | 0 |
| Olympus / OM | 17 | 2.62 | 0.14 | 0 | 0 |
| Panasonic / Leica | 69 | 1.25 | 0.13 | 0 | 0 |
| Sony | 44 | 1.86 | 0.17 | 2 (ILCE-6300 2.49, ILCE-6700 1.55; few matches) | 0 |
| Canon | 11 | 3.05 | 0.36 | see above | 0 |

Left out of the Sony row: 15 files whose camera had distortion correction switched off (tag
0x7036 is 0). Their JPEGs are uncorrected, so they cannot judge the tables, which FlashRaw
applies on request whatever the setting. Also not counted: 33 files without correction data and
one file whose preview is oriented differently from its raw.

Against Adobe's DNG warps (an earlier run), median distances over the frame: Sony five compacts
0.08 to 0.55 pixels (ZV-1M2 at 16:9 1.3), aberration 0.02; Panasonic 78 files mostly below 0.1
(strong compacts near 1), aberration mean 0.012; Olympus 35 files 0.000 to 0.02; Fujifilm 0.03
to 0.5 (XQ1 8 pixels, which its JPEG cannot decide), aberration 0.01 to 0.05; Nikon five files
0.007 to 0.17, aberration below 0.01. DNG opcodes against Lightroom's previews: 11 files from
0.09 to 1.49 uncorrected to 0.01 to 0.21.

### Cameras and lenses

| source | camera | lenses | files | uncorrected | corrected |
|---|---|---|---|---|---|
| Fujifilm | Fujifilm FinePix F770EXR | not recorded (4.6 mm) | 1 | 3.70 | 0.22 |
| Fujifilm | Fujifilm FinePix F900EXR | not recorded (4.6 mm) | 1 | 4.49 | 0.94 |
| Fujifilm | Fujifilm FinePix HS30EXR | not recorded (6.8 mm) | 1 | 3.87 | 0.48 |
| Fujifilm | Fujifilm FinePix HS33EXR | not recorded (7.3 mm) | 1 | 6.12 | 0.75 |
| Fujifilm | Fujifilm FinePix HS50EXR | not recorded (4.4 mm) | 1 | 2.34 | 0.78 |
| Fujifilm | Fujifilm FinePix S1 | not recorded (4.3 mm) | 1 | 0.94 | 0.49 |
| Fujifilm | Fujifilm FinePix SL1000 | not recorded (4.3 mm) | 1 | 1.40 | 0.93 |
| Fujifilm | Fujifilm FinePix X10 | not recorded (8.6 mm) | 1 | 3.50 | 0.34 |
| Fujifilm | Fujifilm GFX 100 | GF32-64mmF4 R LM WR (64 mm) | 1 | 2.44 | 0.14 |
| Fujifilm | Fujifilm GFX 50R | GF45mmF2.8 R WR (45 mm) | 1 | 4.45 | 0.27 |
| Fujifilm | Fujifilm GFX 50S | GF63mmF2.8 R WR (63 mm) | 1 | 7.66 | 0.49 |
| Fujifilm | Fujifilm GFX100 II | GF63mmF2.8 R WR (63 mm) | 1 | 1.82 | 0.35 |
| Fujifilm | Fujifilm GFX100RF | not recorded (35 mm) | 1 | 9.48 | 0.71 |
| Fujifilm | Fujifilm GFX100S | GF45mmF2.8 R WR (45 mm) | 1 | 4.18 | 0.22 |
| Fujifilm | Fujifilm GFX100S II | GF55mmF1.7 R WR (55 mm) | 1 | 3.02 | 0.20 |
| Fujifilm | Fujifilm GFX50S II | GF110mmF2 R LM WR (110 mm) | 1 | 0.24 | 0.07 |
| Fujifilm | Fujifilm X-A1 | XC16-50mmF3.5-5.6 OIS (16 mm) | 1 | 4.25 | 0.77 |
| Fujifilm | Fujifilm X-A10 | XC16-50mmF3.5-5.6 OIS II (16 mm) | 1 | 1.19 | 0.09 |
| Fujifilm | Fujifilm X-A2 | XC16-50mmF3.5-5.6 OIS II (18.2 mm) | 1 | 2.09 | 0.38 |
| Fujifilm | Fujifilm X-A5 | XC15-45mmF3.5-5.6 OIS PZ (15 mm) | 1 | 0.92 | 0.08 |
| Fujifilm | Fujifilm X-A7 | XC15-45mmF3.5-5.6 OIS PZ (45 mm) | 1 | 2.09 | 0.37 |
| Fujifilm | Fujifilm X-E1 | XF18-55mmF2.8-4 R LM OIS (18 mm) | 1 | 4.78 | 0.48 |
| Fujifilm | Fujifilm X-E2S | XF18-55mmF2.8-4 R LM OIS (31.5 mm) | 1 | 0.73 | 0.18 |
| Fujifilm | Fujifilm X-E3 | XF50mmF2 R WR (50 mm) | 1 | 0.49 | 0.14 |
| Fujifilm | Fujifilm X-E4 | XF27mmF2.8 R WR (27 mm) | 1 | 4.10 | 0.16 |
| Fujifilm | Fujifilm X-E5 | XF23mmF2.8 R WR (23 mm) | 1 | 2.92 | 0.27 |
| Fujifilm | Fujifilm X-H2S | XF16-80mmF4 R OIS WR (27.5 mm) | 1 | 4.55 | 0.52 |
| Fujifilm | Fujifilm X-M1 | XF18-135mmF3.5-5.6R LM OIS WR (25.4 mm) | 1 | 0.85 | 0.09 |
| Fujifilm | Fujifilm X-Pro1 | XF10-24mmF4 R OIS (24 mm) | 1 | 1.31 | 0.25 |
| Fujifilm | Fujifilm X-Pro2 | XF50mmF2 R WR (50 mm) | 1 | 0.54 | 0.11 |
| Fujifilm | Fujifilm X-Pro3 | XF35mmF2 R WR (35 mm) | 1 | 1.95 | 0.40 |
| Fujifilm | Fujifilm X-S1 | not recorded (36.2 mm) | 1 | 9.04 | 1.51 |
| Fujifilm | Fujifilm X-S10 | XF16-80mmF4 R OIS WR (69.8 mm) | 1 | 11.45 | 1.24 |
| Fujifilm | Fujifilm X-S20 | XF16-80mmF4 R OIS WR (16 mm) | 1 | 7.88 | 0.75 |
| Fujifilm | Fujifilm X-T10 | XF18-55mmF2.8-4 R LM OIS (26.5 mm) | 1 | 0.11 | 0.11 |
| Fujifilm | Fujifilm X-T100 | XC15-45mmF3.5-5.6 OIS PZ (15 mm) | 1 | 0.56 | 0.08 |
| Fujifilm | Fujifilm X-T20 | XF18-55mmF2.8-4 R LM OIS (50.5 mm) | 1 | 2.46 | 0.69 |
| Fujifilm | Fujifilm X-T200 | XC15-45mmF3.5-5.6 OIS PZ (26.4 mm) | 1 | 0.21 | 0.11 |
| Fujifilm | Fujifilm X-T3 | XF35mmF2 R WR (35 mm) | 1 | 3.77 | 0.67 |
| Fujifilm | Fujifilm X-T30 | XF35mmF2 R WR (35 mm) | 1 | 4.59 | 0.51 |
| Fujifilm | Fujifilm X-T30 II | XF18-55mmF2.8-4 R LM OIS (55 mm) | 1 | 3.81 | 0.55 |
| Fujifilm | Fujifilm X-T4 | XF16-55mmF2.8 R LM WR (16 mm) | 1 | 11.82 | 0.77 |
| Fujifilm | Fujifilm X-T5 | XF70-300mmF4-5.6 R LM OIS WR (222.5 mm) | 1 | 1.37 | 0.49 |
| Fujifilm | Fujifilm X20 | not recorded (28.4 mm) | 1 | 0.84 | 0.17 |
| Fujifilm | Fujifilm XF1 | not recorded (6.4 mm) | 1 | 2.04 | 0.40 |
| Fujifilm | Fujifilm XQ1 | not recorded (6.4 mm) | 1 | 4.51 | 0.90 |
| Fujifilm | Fujifilm XQ2 | not recorded (13.2 mm) | 1 | 1.58 | 0.12 |
| Nikon Z | Nikon Z 6_2 | NIKKOR Z 24-200mm f/4-6.3 VR (70 mm) | 1 | 10.53 | 0.03 |
| Nikon Z | Nikon Z 7 | NIKKOR Z 24-70mm f/4 S (56 mm) | 1 | 4.37 | 0.12 |
| Nikon Z | Nikon Z 7_2 | NIKKOR Z 24-70mm f/2.8 S (70 mm) | 1 | 15.16 | 0.03 |
| Olympus / OM | Olympus E-M1 | OLYMPUS M.12mm F2.0 (12 mm) | 1 | 6.14 | 0.07 |
| Olympus / OM | Olympus E-M10 | OLYMPUS M.40-150mm F4.0-5.6 R (58 mm) | 1 | 0.17 | 0.07 |
| Olympus / OM | Olympus E-M10 Mark III | OLYMPUS M.17mm F1.8 (17 mm) | 1 | 1.91 | 0.12 |
| Olympus / OM | Olympus E-M1MarkII | OLYMPUS M.12-40mm F2.8 (28 mm) | 1 | 0.32 | 0.11 |
| Olympus / OM | Olympus E-M1X | OLYMPUS M.12-40mm F2.8 (12 mm) | 1 | 4.00 | 0.09 |
| Olympus / OM | Olympus E-M5 | OLYMPUS M.12-50mm F3.5-6.3 (38 mm) | 1 | 0.98 | 0.34 |
| Olympus / OM | Olympus E-P1 | not recorded (31 mm) | 1 | 0.24 | 0.12 |
| Olympus / OM | Olympus E-P2 | not recorded (29 mm) | 1 | 3.22 | 0.15 |
| Olympus / OM | Olympus E-P7 | OLYMPUS M.12mm F2.0 (12 mm) | 1 | 7.15 | 0.21 |
| Olympus / OM | Olympus E-PL1 | not recorded (27 mm) | 1 | 0.95 | 0.24 |
| Olympus / OM | Olympus E-PL2 | not recorded (14 mm) | 1 | 8.06 | 0.17 |
| Olympus / OM | Olympus E-PL3 | not recorded (14 mm) | 1 | 7.21 | 0.14 |
| Olympus / OM | Olympus E-PL5 | LUMIX G 20/F1.7 (20 mm) | 1 | 3.55 | 0.13 |
| Olympus / OM | Olympus E-PL8 | OLYMPUS M.14-42mm F3.5-5.6 EZ (42 mm) | 1 | 2.15 | 0.20 |
| Olympus / OM | Olympus E-PL9 | OLYMPUS M.14-42mm F3.5-5.6 EZ (15 mm) | 1 | 5.52 | 0.13 |
| Olympus / OM | Olympus E-PM1 | not recorded (36 mm) | 1 | 0.61 | 0.33 |
| Olympus / OM | Olympus E-PM2 | LEICA DG SUMMILUX 25/F1.4 (25 mm) | 1 | 2.62 | 0.17 |
| Panasonic / Leica | Leica D-LUX 5 | not recorded (5.5 mm) | 1 | 2.82 | 0.14 |
| Panasonic / Leica | Leica V-LUX (Typ 114) | not recorded (9.1 mm) | 1 | 3.65 | 0.10 |
| Panasonic / Leica | Panasonic DC-FZ10002 | not recorded (9.1 mm) | 1 | 2.46 | 0.35 |
| Panasonic / Leica | Panasonic DC-FZ80 | not recorded (9 mm) | 1 | 0.39 | 0.29 |
| Panasonic / Leica | Panasonic DC-FZ82 | not recorded (9.9 mm) | 1 | 0.48 | 0.30 |
| Panasonic / Leica | Panasonic DC-G100D | LUMIX G VARIO 12-32/F3.5-5.6 (12 mm) | 1 | 1.00 | 0.10 |
| Panasonic / Leica | Panasonic DC-G110 | not recorded (32 mm) | 1 | 0.70 | 0.12 |
| Panasonic / Leica | Panasonic DC-G9 | not recorded (28 mm) | 1 | 0.18 | 0.13 |
| Panasonic / Leica | Panasonic DC-G91 | not recorded (25 mm) | 1 | 1.35 | 0.11 |
| Panasonic / Leica | Panasonic DC-G95 | not recorded (18 mm) | 1 | 1.44 | 0.18 |
| Panasonic / Leica | Panasonic DC-G95D | not recorded (18 mm) | 1 | 1.25 | 0.12 |
| Panasonic / Leica | Panasonic DC-G97 | OLYMPUS M.12-200mm F3.5-6.3 (12 mm) | 1 | 3.12 | 0.13 |
| Panasonic / Leica | Panasonic DC-G9M2 | not recorded (26 mm) | 1 | 0.16 | 0.13 |
| Panasonic / Leica | Panasonic DC-GF10 | not recorded (32 mm) | 1 | 0.86 | 0.18 |
| Panasonic / Leica | Panasonic DC-GH5 | not recorded (27 mm) | 1 | 0.23 | 0.04 |
| Panasonic / Leica | Panasonic DC-GH5M2 | not recorded (27 mm) | 1 | 0.22 | 0.10 |
| Panasonic / Leica | Panasonic DC-GH5S | not recorded (14 mm) | 1 | 1.51 | 0.11 |
| Panasonic / Leica | Panasonic DC-GH6 | not recorded (20 mm) | 1 | 1.50 | 0.04 |
| Panasonic / Leica | Panasonic DC-GX7MK3 | not recorded (20 mm) | 1 | 3.02 | 0.17 |
| Panasonic / Leica | Panasonic DC-GX800 | not recorded (25 mm) | 1 | 0.44 | 0.13 |
| Panasonic / Leica | Panasonic DC-GX850 | not recorded (26 mm) | 1 | 0.37 | 0.13 |
| Panasonic / Leica | Panasonic DC-GX880 | not recorded (14 mm) | 1 | 2.67 | 0.13 |
| Panasonic / Leica | Panasonic DC-GX9 | not recorded (25 mm) | 1 | 0.42 | 0.22 |
| Panasonic / Leica | Panasonic DC-S5M2 | SAMYANG 35-150mm F2-2.8 (35 mm) | 1 | 0.22 | 0.03 |
| Panasonic / Leica | Panasonic DC-S5M2X | not recorded (386 mm) | 1 | 1.76 | 0.02 |
| Panasonic / Leica | Panasonic DC-TZ200D | not recorded (8.8 mm) | 1 | 1.06 | 0.16 |
| Panasonic / Leica | Panasonic DC-TZ202 | not recorded (8.8 mm) | 2 | 3.40 | 0.30 |
| Panasonic / Leica | Panasonic DC-TZ90 | not recorded (8.4 mm) | 1 | 0.21 | 0.15 |
| Panasonic / Leica | Panasonic DC-TZ91 | not recorded (129 mm) | 1 | 0.79 | 0.32 |
| Panasonic / Leica | Panasonic DC-TZ95 | not recorded (129 mm) | 1 | 0.62 | 0.31 |
| Panasonic / Leica | Panasonic DC-TZ95D | not recorded (7.2 mm) | 1 | 1.14 | 0.18 |
| Panasonic / Leica | Panasonic DC-TZ96 | not recorded (4.3 mm) | 1 | 1.00 | 0.16 |
| Panasonic / Leica | Panasonic DC-ZS200D | not recorded (8.8 mm) | 1 | 0.55 | 0.13 |
| Panasonic / Leica | Panasonic DMC-CM1 | not recorded (10.2 mm) | 1 | 1.46 | 0.09 |
| Panasonic / Leica | Panasonic DMC-FZ150 | not recorded (4.5 mm) | 1 | 2.11 | 0.10 |
| Panasonic / Leica | Panasonic DMC-FZ200 | not recorded (16.4 mm) | 1 | 0.99 | 0.08 |
| Panasonic / Leica | Panasonic DMC-FZ2000 | not recorded (14.1 mm) | 1 | 1.09 | 0.23 |
| Panasonic / Leica | Panasonic DMC-FZ2500 | not recorded (8.8 mm) | 1 | 2.03 | 0.24 |
| Panasonic / Leica | Panasonic DMC-FZ300 | not recorded (5.8 mm) | 1 | 1.46 | 0.13 |
| Panasonic / Leica | Panasonic DMC-FZ330 | not recorded (4.5 mm) | 1 | 1.00 | 0.09 |
| Panasonic / Leica | Panasonic DMC-FZ35 | not recorded (4.8 mm) | 1 | 2.85 | 0.17 |
| Panasonic / Leica | Panasonic DMC-FZ45 | not recorded (7 mm) | 1 | 0.39 | 0.05 |
| Panasonic / Leica | Panasonic DMC-G2 | not recorded (14 mm) | 1 | 1.41 | 0.08 |
| Panasonic / Leica | Panasonic DMC-G7 | not recorded (14 mm) | 1 | 1.44 | 0.10 |
| Panasonic / Leica | Panasonic DMC-G81 | not recorded (17 mm) | 1 | 1.33 | 0.84 |
| Panasonic / Leica | Panasonic DMC-G85 | not recorded (53 mm) | 1 | 0.76 | 0.12 |
| Panasonic / Leica | Panasonic DMC-GF2 | not recorded (14 mm) | 1 | 1.87 | 0.06 |
| Panasonic / Leica | Panasonic DMC-GF6 | not recorded (29 mm) | 1 | 0.30 | 0.13 |
| Panasonic / Leica | Panasonic DMC-GF7 | not recorded (14 mm) | 1 | 2.04 | 0.03 |
| Panasonic / Leica | Panasonic DMC-GF8 | not recorded (24 mm) | 1 | 0.57 | 0.05 |
| Panasonic / Leica | Panasonic DMC-GH4 | not recorded (35 mm) | 1 | 1.44 | 0.26 |
| Panasonic / Leica | Panasonic DMC-GM1 | not recorded (32 mm) | 1 | 0.63 | 0.05 |
| Panasonic / Leica | Panasonic DMC-GM1S | not recorded (12 mm) | 1 | 2.40 | 0.03 |
| Panasonic / Leica | Panasonic DMC-GM5 | not recorded (35 mm) | 1 | 0.13 | 0.06 |
| Panasonic / Leica | Panasonic DMC-GX7MK2 | not recorded (32 mm) | 1 | 0.62 | 0.08 |
| Panasonic / Leica | Panasonic DMC-GX8 | not recorded (75 mm) | 1 | 1.09 | 0.16 |
| Panasonic / Leica | Panasonic DMC-GX80 | not recorded (14 mm) | 1 | 1.79 | 0.08 |
| Panasonic / Leica | Panasonic DMC-GX85 | not recorded (25 mm) | 1 | 0.17 | 0.09 |
| Panasonic / Leica | Panasonic DMC-LX10 | not recorded (8.8 mm) | 1 | 4.26 | 0.18 |
| Panasonic / Leica | Panasonic DMC-LX100 | not recorded (10.9 mm) | 1 | 1.26 | 0.16 |
| Panasonic / Leica | Panasonic DMC-LX15 | not recorded (8.8 mm) | 1 | 0.95 | 0.14 |
| Panasonic / Leica | Panasonic DMC-TX1 | not recorded (9.1 mm) | 1 | 1.27 | 0.20 |
| Panasonic / Leica | Panasonic DMC-TZ100 | not recorded (11.7 mm) | 1 | 3.09 | 0.20 |
| Panasonic / Leica | Panasonic DMC-TZ110 | not recorded (13.4 mm) | 1 | 1.69 | 0.16 |
| Panasonic / Leica | Panasonic DMC-TZ70 | not recorded (4.3 mm) | 1 | 1.54 | 0.15 |
| Panasonic / Leica | Panasonic DMC-TZ71 | not recorded (4.3 mm) | 1 | 2.08 | 0.16 |
| Panasonic / Leica | Panasonic DMC-TZ80 | not recorded (4.3 mm) | 1 | 1.97 | 0.21 |
| Panasonic / Leica | Panasonic DMC-ZS100 | not recorded (9.1 mm) | 1 | 1.12 | 0.19 |
| Sony | Sony DSC-HX95 | not recorded (4.2 mm) | 1 | 2.09 | 0.54 |
| Sony | Sony DSC-HX99 | not recorded (8.6 mm) | 1 | 4.65 | 0.29 |
| Sony | Sony DSC-RX0 | not recorded (7.7 mm) | 1 | 0.83 | 0.15 |
| Sony | Sony DSC-RX0M2 | not recorded (7.9 mm) | 1 | 0.38 | 0.13 |
| Sony | Sony DSC-RX10 | not recorded (73.3 mm) | 1 | 4.95 | 0.09 |
| Sony | Sony DSC-RX100M2 | not recorded (10.4 mm) | 1 | 3.71 | 0.14 |
| Sony | Sony DSC-RX100M3 | not recorded (8.8 mm) | 1 | 5.22 | 0.12 |
| Sony | Sony DSC-RX100M4 | not recorded (8.8 mm) | 1 | 3.72 | 0.09 |
| Sony | Sony DSC-RX100M5 | not recorded (8.8 mm) | 1 | 3.88 | 0.26 |
| Sony | Sony DSC-RX100M5A | not recorded (19.3 mm) | 1 | 1.28 | 0.06 |
| Sony | Sony DSC-RX100M7 | not recorded (17.5 mm) | 1 | 1.08 | 0.06 |
| Sony | Sony DSC-RX100M7A | not recorded (28.5 mm) | 1 | 0.92 | 0.07 |
| Sony | Sony DSC-RX10M2 | not recorded (24.8 mm) | 1 | 3.88 | 0.05 |
| Sony | Sony DSC-RX10M3 | not recorded (12.3 mm) | 1 | 1.35 | 0.06 |
| Sony | Sony DSC-RX10M4 | not recorded (22.2 mm) | 1 | 1.48 | 0.06 |
| Sony | Sony DSC-RX1RM3 | not recorded (35 mm) | 1 | 3.28 | 0.16 |
| Sony | Sony ILCE-3000 | E 18-55mm F3.5-5.6 OSS (18 mm) | 1 | 2.35 | 0.17 |
| Sony | Sony ILCE-5100 | E PZ 16-50mm F3.5-5.6 OSS (18 mm) | 1 | 2.48 | 0.74 |
| Sony | Sony ILCE-6001 | E PZ 16-50mm F3.5-5.6 OSS (31 mm) | 1 | 0.88 | 0.21 |
| Sony | Sony ILCE-6100 | E PZ 16-50mm F3.5-5.6 OSS (16 mm) | 1 | 3.29 | 0.55 |
| Sony | Sony ILCE-6300 | E PZ 18-105mm F4 G OSS (97 mm) | 1 | 5.83 | 2.49 |
| Sony | Sony ILCE-6400A | E PZ 16-50mm F3.5-5.6 OSS II (29 mm) | 1 | 1.26 | 0.15 |
| Sony | Sony ILCE-6500 | E 20mm F2.8 (20 mm) | 1 | 1.68 | 0.17 |
| Sony | Sony ILCE-6600 | E PZ 18-105mm F4 G OSS (18 mm) | 1 | 1.01 | 0.28 |
| Sony | Sony ILCE-6700 | E 16-55mm F2.8 G (16 mm) | 1 | 8.82 | 1.55 |
| Sony | Sony ILCE-7 | FE 28-70mm F3.5-5.6 OSS (70 mm) | 1 | 2.24 | 0.68 |
| Sony | Sony ILCE-7C | FE 24-105mm F4 G OSS (105 mm) | 1 | 0.54 | 0.27 |
| Sony | Sony ILCE-7CM2 | FE 24-70mm F4 ZA OSS (24 mm) | 1 | 3.84 | 0.17 |
| Sony | Sony ILCE-7M4 | FE 50mm F2.5 G (50 mm) | 1 | 0.37 | 0.07 |
| Sony | Sony ILCE-7R | FE 28-70mm F3.5-5.6 OSS (40 mm) | 1 | 0.78 | 0.21 |
| Sony | Sony ILCE-7RM2 | FE 24-70mm F2.8 GM (51 mm) | 1 | 1.34 | 0.59 |
| Sony | Sony ILCE-7RM3A | FE 50mm F1.8 (50 mm) | 1 | 0.10 | 0.06 |
| Sony | Sony ILCE-7RM4 | FE 24-70mm F4 ZA OSS (25 mm) | 1 | 2.03 | 0.21 |
| Sony | Sony ILCE-7RM4A | FE 24-105mm F4 G OSS (24 mm) | 1 | 1.41 | 0.24 |
| Sony | Sony ILCE-7SM3 | FE 24-105mm F4 G OSS (53 mm) | 1 | 4.86 | 0.88 |
| Sony | Sony ILCE-9 | FE 55mm F1.8 ZA (55 mm) | 1 | 0.83 | 0.24 |
| Sony | Sony ILCE-9M3 | FE 55mm F1.8 ZA (55 mm) | 1 | 1.01 | 0.11 |
| Sony | Sony ILCE-QX1 | E PZ 16-50mm F3.5-5.6 OSS (16 mm) | 1 | 3.48 | 0.70 |
| Sony | Sony ILME-FX2 | FE 28-70mm F2 GM (70 mm) | 1 | 2.53 | 0.30 |
| Sony | Sony ILME-FX3 | E 28-75mm F2.8 A063 (28 mm) | 1 | 0.96 | 0.17 |
| Sony | Sony NEX-5T | E PZ 16-50mm F3.5-5.6 OSS (36 mm) | 1 | 0.92 | 0.10 |
| Sony | Sony SLT-A99V | 85mm F1.4 ZA (85 mm) | 1 | 0.11 | 0.09 |
| Sony | Sony ZV-1 | not recorded (9.4 mm) | 1 | 3.84 | 0.09 |
| Sony | Sony ZV-1M2 | not recorded (6.9 mm) | 1 | 2.99 | 0.09 |

Canon: the table in the Canon section above.

### OM System and further Nikon bodies

A second run over files of every sample folder (one per camera, lens and focal length), same
method, files whose camera had the correction on. 64 files, median 2.75 pixels uncorrected and 0.07
corrected, none above 1 pixel. The four files with Nikon mode 2 are left out: their JPEGs are
uncorrected, so they cannot judge the coefficients.

| camera | lenses | files | uncorrected | corrected |
|---|---|---|---|---|
| Nikon D780 | 60mm f/2.8D | 1 | 0.38 | 0.03 |
| Nikon Z 30 | NIKKOR Z 40mm f/2; NIKKOR Z DX 16-50mm f/3.5-6.3 VR | 4 | 2.51 | 0.10 |
| Nikon Z 5 | NIKKOR Z 24-120mm f/4 S; NIKKOR Z 24-50mm f/4-6.3; NIKKOR Z 50mm f/1.8 S | 4 | 5.98 | 0.09 |
| Nikon Z 50 | NIKKOR Z DX 16-50mm f/3.5-6.3 VR; NIKKOR Z DX 50-250mm f/4.5-6.3 VR | 3 | 5.18 | 0.03 |
| Nikon Z 6 | NIKKOR Z 24-70mm f/4 S | 5 | 2.65 | 0.07 |
| Nikon Z 6_2 | NIKKOR Z 14-24mm f/2.8 S; NIKKOR Z 24-200mm f/4-6.3 VR; NIKKOR Z 28mm f/2.8 | 4 | 7.00 | 0.04 |
| Nikon Z 7 | NIKKOR Z 24-70mm f/4 S; NIKKOR Z 35mm f/1.8 S; NIKKOR Z 40mm f/2 | 4 | 0.89 | 0.09 |
| Nikon Z 7_2 | NIKKOR Z 14-30mm f/4 S; NIKKOR Z 20mm f/1.8 S; NIKKOR Z 24-70mm f/2.8 S; TAMRON 28-75mm F/2.8 Di III VXD G2 A063Z | 4 | 6.21 | 0.06 |
| Nikon Z 8 | NIKKOR Z 14-24mm f/2.8 S; NIKKOR Z 24-70mm f/2.8 S | 2 | 2.97 | 0.17 |
| Nikon Z 9 | NIKKOR Z 100-400mm f/4.5-5.6 VR S; NIKKOR Z 14-30mm f/4 S; NIKKOR Z 24-120mm f/4 S; NIKKOR Z 24-70mm f/2.8 S | 4 | 3.54 | 0.05 |
| Nikon Z f | TAMRON 35-150mm F/2-2.8 Di III VXD A058Z | 2 | 6.37 | 0.04 |
| Nikon Z fc | 18-70mm f/3.5-4.5G; NIKKOR Z 28mm f/2.8; NIKKOR Z DX 16-50mm f/3.5-6.3 VR; NIKKOR Z DX MC 35mm f/1.7 | 5 | 2.40 | 0.06 |
| Nikon Z50_2 | NIKKOR Z DX 16-50mm f/3.5-6.3 VR; TAMRON 50-400mm F4.5-6.3 A067 Z | 2 | 1.91 | 0.04 |
| Nikon Z5_2 | NIKKOR Z 24-70mm f/4 S; NIKKOR Z 50mm f/1.8 S | 2 | 2.16 | 0.03 |
| Nikon Z6_3 | NIKKOR Z 24-200mm f/4-6.3 VR; NIKKOR Z 24-70mm f/2.8 S; NIKKOR Z 40mm f/2 | 3 | 6.97 | 0.05 |
| OM System OM-1 | OLYMPUS M.7-14mm F2.8; OM 12-100mm F4.0; OM 12-40mm F2.8 II | 4 | 0.87 | 0.18 |
| OM System OM-1 Mark II | OLYMPUS M.12-40mm F2.8; OM 12-40mm F2.8 II | 2 | 2.73 | 0.06 |
| OM System OM-3 | OLYMPUS M.17mm F1.2; YUNEEC 14-42mm/F3.5-5.6 | 2 | 4.33 | 0.07 |
| OM System OM-5 | OLYMPUS M.12-45mm F4.0; OLYMPUS M.14-150mm F4.0-5.6 II; OM 12-45mm F4.0; SIGMA 56mm F1.4 DC DN (C 018) | 4 | 2.37 | 0.11 |
| OM System OM-5 Mark II | OM 12-45mm F4.0 | 1 | 5.40 | 0.08 |
| OM System TG-7 | not recorded | 2 | 2.04 | 0.18 |

## Regression tests

| discovery | test (`crates/flashraw/src/lens/makers.rs` unless noted) |
|---|---|
| Sony knots at `i / (N - 1)`, 3:2 reference radius | `sony_tables` |
| Panasonic scaled polynomial and inversion | `panasonic_blocks` |
| Panasonic aberration word positions | `panasonic_aberration_word_positions` |
| Nikon powers 2, 3, 4 and centre shift | `nikon_blocks` |
| Nikon aberration offsets | `nikon_aberration_offsets` |
| Olympus aberration order | `olympus_records`, `olympus_aberration_order` |
| Fujifilm table layouts and crop modes | `fuji_tables_of_both_layouts` |
| Canon record, position unit, source radius, settings | `canon_curves_are_read_at_the_captured_radius`, `canon_applies_nothing_it_cannot_read` |
| damaged blocks of every maker | `damaged_blocks_never_panic` |
| real files of each maker (corpus) | `maker_calibrations_of_real_files` (`tests/lens.rs`) |
| real Canon files (corpus) | `canon_distortion_of_a_real_file`, `canon_correction_switched_off` (`tests/lens.rs`) |
