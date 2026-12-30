# Nikon NEF / NRW

Module: `crates/flashraw-formats/src/nikon/` (container, makernote, decryption, shared
conventions in `conventions.rs`), codecs `flashraw_codecs::{nikon_huffman, nikon_packed, packed}`.

NEF and NRW are TIFF files with make `NIKON` / `NIKON CORPORATION`. The raw image is the
largest non-JPEG IFD (usually SubIFD 1). Coolpix models write NRW (and early E-series
Coolpix wrote NEF); Nikon Scan writes Coolscan NEFs (RGB scans).

## Payload variants

The payload is chosen from the raw IFD compression, its byte count and the makernote,
not from the compression tag alone, so files that are mislabelled by the camera firmware
still decode correctly.

| variant | detection | storage | codec |
|---|---|---|---|
| Huffman, lossy/lossless, 12/14-bit | compression 34713, no other rule matches | single sequential bit stream | `nikon_huffman` |
| 12-bit packed, MSB first | compression 1, 12 bps (D1..D4 era, multi-strip) | rows of `w*12/8` bytes | `packed` (SIMD) |
| 12-bit packed, LSB first | compression 34713 with `w*h*3/2` bytes and a `NIKON …` model (D4S, D810, D500, D850, Z 7 12-bit uncompressed) | | `packed` (SIMD) |
| 12-bit packed + pad byte every 10 samples | compression 34713 with `ceil(w/10)*16*h` bytes (D100 "compressed") | buffer widened to 3040 | `nikon_packed` |
| interlaced fields | Coolpix E-series NEF (even rows, then odd rows) | | `nikon_packed` (exact) |
| 12-bit packed in LE 32-bit words | Coolpix P (non-4032 wide) and B700 NRW | | `packed` Msb32 |
| 16-bit words | compression 1 with 14/16 bps, A1000, or `w*h*2` bytes (P7700/P7800/P330 NRW; P330 is shifted right by 4) | file byte order | `packed` |
| 14-bit LSB packed, rows padded to 16 bytes | Z-series / D6 14-bit uncompressed (`ceil(w*7/4/16)*16*h` bytes) | | `packed` (word kernel) |
| 12-bit LSB packed, rows padded to 16 bytes | Z-series / D6 12-bit uncompressed | | `packed` (SIMD) |
| small/medium NEF (sNEF) | `w*h*3` bytes | YCbCr 4:2:2, 12-bit, little-endian packed (Y0 Y1 Cb Cr per pixel pair) | YCbCr → RGB, 3 samples/pixel |
| Coolscan scans | software `Nikon Scan…` or model `COOLSCAN` | 8/16-bit RGB or grey | 16-bit RGB/grey |
| high efficiency (HE / HE*) | JPEG XS SOC+CAP markers (`FF10 FF50`) at the payload start, no size relation above holds | wavelet codestream (ISO/IEC 21122 family), 14-bit RGGB | `nikon_he` |

### Huffman

One of six trees (12/14-bit × lossy / lossy-after-split / lossless) selected from the
version bytes of makernote tag `0x0096` (`0x46` = lossless; `0x44 0x20`/`0x44 0x40` =
lossy with a split row read at offset 562, after which the "after split" tree with
`shl` low-order bits not transmitted takes over). The same tag holds the four initial
vertical predictors and the linearisation curve (`csize` anchors interpolated, or a
direct table). Sample values are `curve[clamp(pred as i16, 0, 0x3fff)]`.

A sample's first bit is only known once the one before it is read. The hot loop (shared
with Pentax and Samsung V1) keeps a 64-bit bit cache with branchless refills and resolves
code + difference with one 13-bit table lookup for most samples. Large files are decoded on
all threads by speculation ([architecture](../architecture.md)), four chunks to a thread:
while one chunk's next sample waits for its table lookup, the core works on the others.

The "after split" trees need no speculation. With `shl` bits gone, every sample takes the
same number of bits (8 for the 12-bit tree, 10 for the 14-bit one), code and difference
together, except the rare longer ones, whose first bits are all ones. Runs of that many ones
are looked for on all threads; between two exceptions a sample's place is a multiplication,
so the rows after the split decode independently. Rows close to the end of the data use an
exact slow path with defined end-of-file behaviour (zero-padded
reads, then frozen predictors), so truncated files decode deterministically.

Rows beyond the visible height (two rows on Nikon 1 bodies, three on the D40X/D60/D80/
D3000) are not decoded and stay zero.

### sNEF representation

FlashRaw converts sNEF YCbCr to RGB with a fixed matrix, horizontal chroma
interpolation and a tone curve (14-bit output, black 0, white 16383), and outputs
the result as a 3-sample `Linear` image (verified on the D4S and D810 samples).
The camera white-balances the image before its YCbCr conversion, so sNEF frames set
`white_balance_applied`: the as-shot multipliers are still reported (to change the
balance, divide them out and apply the new ones) and RGB outputs develop with unit
multipliers.

### RAW M/S on newer bodies

The D500, D6, D850 and Z bodies record RAW M/S as reduced-size Bayer data (12-bit
lossless Huffman), not sNEF. These buffers hold more photosites than the camera's M/S
JPEG has pixels (about 8/7 of the M size and 3/2 of the S size in each direction); the
maker note's CropArea (`0x0045`) is the area the camera scaled its JPEG from and becomes
the default crop (odd origins moved to even).

### High efficiency (HE and HE★)

The Z 8, Z 9, Z f, Z6III, Z50II and Z5II "High Efficiency" and "High Efficiency★" files hold the
sensor data as a codestream of the JPEG XS family (ISO/IEC 21122) in a camera-specific
flavour. The two modes use the same syntax and differ in the quantiser the stream carries.
A file is recognised by compression 34713, none of the size relations above matching, and the
payload starting `FF 10 FF 50`; the decoder gets the file from the strip offset to its end and
finds the end of the stream itself (it ignores bytes after the end marker). `nikon_he` decodes
it as follows.

* **Planes.** The 14-bit RGGB mosaic is four quarter-resolution planes, one per position of the
  2x2 cell: component 0 is the first green, 1 red, 2 the green difference (the second green after
  the transform) and 3 blue. A lifting colour transform (five passes over the planes, each
  reading its neighbours) mixes them.
* **Wavelet.** Every plane has one vertical level (precinct line 0 low-pass, line 1 high-pass)
  and a per-component number of horizontal levels (5, 5, 0, 5 in all corpus files; at most 8 is
  accepted) of the integer 5/3 filter.
* **Slices and precincts.** A precinct is four sensor rows; a slice is `Hsl` precincts (16 in the
  files). Slices are independent: the prediction state resets at each slice, so they decode in
  parallel. The vertical filter reads the neighbouring precincts, so the later stages run on bands
  of rows after the slices are done.
* **Packets.** A precinct has eight packets (two lines times four planes), each with three
  sub-packets: the GCLI (bit-plane count) of every group of four coefficients, predicted from
  the line above (or, for the shared band, from the other line) and coded as a unary
  residual with optional significance flags that skip runs of groups at the truncation
  position; the bit planes, four bits per plane; and one sign bit per non-zero coefficient. A
  packet header carries the three sub-packet lengths, so an encoder may leave slack bytes
  that the decoder jumps over, and a `raw` flag for 4-bit GCLIs.
* **Quantiser.** The truncation position of a band is `Q - gain - (priority < R)` clamped to
  0..15, from the precinct's `Q` and `R` and the weights table; values are reconstructed as
  `m + (m >> s) + (m >> 2s) + ...` with `s = gcli - t + 1` and scaled by 16.
* **Output curve.** After the colour transform the companded plane values go through a
  65,536-entry curve (parameters in the stream's vendor bytes: black 1008, gain 84429,
  knee 16255 in all files) to 14-bit samples. The result is the whole sensor buffer
  (no optical-black border is removed): red at (0, 0).

Black level (1008), white level (16383), CFA (RGGB) and crop come from the container as for the
other Z files; the codestream's own black value is not used. Arithmetic in the transforms wraps
(`i32`), so a hostile stream produces garbage and never a panic. There is **no recovery mode**: any
error in the stream fails the decode with no partially filled image. Unsupported variants
(not 14-bit, other component layouts, more than 8 horizontal levels, other coding flags)
return `UnsupportedCompression`, so metadata and embedded previews stay usable and
`preview_fallback` applies; damaged data returns `CorruptFile`.

Entropy decoding is about 85 to 90 % of the time. The decoder reads bit planes through a 64-bit
window and allocates no memory per packet. The intermediate coefficients take 4 bytes per
sensor sample (the output buffer is separate), allocated per slice by the thread that
decodes it.

## Metadata

| item | source |
|---|---|
| makernote layout | type 2 (`Nikon\0\2` + embedded TIFF header, offsets relative to it), type 3 (D1: plain IFD), type 1 ignored |
| black level | `0x003D` (RGGB, 14-bit units; divided by 4 for 12-bit Huffman/packed data except Coolpix), Coolpix NRW block `0x0014`, camera-database colour table |
| white level | `(1 << bps) - 1`, camera-database colour-table maximum when present, 4095 for 12-bit Huffman/packed DSLR data, 65504 for P7700/P7800, 16383 for sNEF |
| white balance | `0x000C` WB_RBLevels; `0x0097` colour balance 0100 (D100), 0102 (D2H), 0103 (D70); versions 200–217 decrypted with the serial (`0x001D`) and shutter count (`0x00A7`) keystream; NRW `0x0014`; E-series `0x0014`. D1 multipliers are analog balance (reported as 1) |
| CFA | raw IFD CFA pattern (TIFF-EP); D200 and Coolpix P overrides; camera database for interlaced E-series (the file pattern describes field order) |
| default crop | `0x0045` CropArea when recorded (odd origins moved to even), else the camera's JPEG size (see the camera database's default crops) |
| visible area | per-model trims (D1X, D3/D3S/D700, D40X…, D3100, D5000/D90, D5100/D7000/Coolpix A, D3200/D600/D610/D800, D4/Df, D2H, D2X, D300, D200, Nikon 1), then odd origins moved to even |
| colour matrix | camera-database colour table (`find_matrix`), other camera-database entries otherwise |
| previews | TIFF thumbnails, JpgFromRaw SubIFD, makernote preview IFD `0x0011` |

## Verification

The CC0 corpus holds 289 NEF/NRW files. Every file with plain sensor data decodes and is
covered by regression hashes in `tests/regression/nikon.tsv` (12/14-bit lossy and
lossless Huffman across D1X…Z 9, all uncompressed variants, NRW, sNEF, Coolscan, and the 28
High Efficiency / High Efficiency★ files of the Z 8, Z 9, Z f, Z5II, Z6III and Z50II).
Codec tests (`crates/flashraw-codecs/tests/nikon_he_synthetic.rs`, `src/nikon_he_tests.rs`) cover
what no corpus file uses: raw packets, band modes 0 to 2, significance flags without
prediction, padding coefficients, slack inside sub-packets, other level layouts and damaged
streams.
