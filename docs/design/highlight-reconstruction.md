# Highlight reconstruction

`Highlights::Reconstruct` (`--highlights reconstruct`). Opt-in and CPU only. The default is still
plain clipping. Code: `crates/flashraw/src/highlights.rs`; the rolloff is in `process.rs`.

## Method

1. **Find clipping on the sensor data**, per channel, before white balance and the colour matrix. A
   channel's saturation level is the highest value it reaches when that is near white. Some sensors
   saturate over a spread of levels below white (one phone's green near 0.945 of white): where the cell
   maxima pile up from 0.93 on, that level counts instead. A sample at or above 99 % of the level is
   clipped.
2. **Collect colour ratios** (`log R/G`, `log B/G`, `log R/B`) over blocks of about eight sensor
   pixels, from unclipped cells, weighted towards bright ones. Blocks with little or no weight are
   filled from coarser averages (a push-pull pyramid).
3. **Demosaic without clipping**, then predict each clipped channel from each unclipped channel of the
   same pixel and the ratio around it. A prediction only raises a channel, to at most twice its
   clipped value.
4. **Weigh the prediction.** It is trusted less when it falls below the level the sensor saturated at,
   or when the two unclipped channels have another ratio than their surroundings (another surface).
   Where distrust would leave a coloured speckle, the pixel takes plain clipping. Where no channel is
   left, it turns neutral.
5. **Bring it into range.** A pixel above white is scaled down as a whole, which keeps its colour,
   and moves slightly towards white (a quarter of the share above white).

The demosaics do not clip the balanced mosaic in this mode. Lens correction samples the rebuilt
camera values, and DNG opcode lists made only of gains keep headroom for them.

## Measurements

Simulated clipping: a real frame is made to saturate at a fraction of its 99.5th-percentile level, the
methods rebuild it, and the result is compared with the unclipped original over the cells that were
clipped by the simulation only (half-resolution camera values, white balanced, mean absolute
difference of cube roots). Frames are Bayer files from the local real-world set.

| Saturation at | Frames | Plain clipping | Old frame-wide model | This method |
|---|---|---|---|---|
| 35 % | 60 | 0.0489 | 0.0384 | 0.0243 |
| 50 % | 58 | 0.0324 | 0.0207 | 0.0142 |
| 75 % | 57 | 0.0171 | 0.0094 | 0.0072 |

Per frame, it is no worse than plain clipping on any frame at 35 % and 50 %; at 75 % it is better on 54,
worse on 2 (at most by 0.0067) and equal on 1. The numbers score the rebuilt camera values, not the
finished picture (the rolloff and tone curve are not part of them), and simulated clipping is only a
stand-in for a sensor's.

Two real files are regression tests (`crates/flashraw/tests/highlights.rs`): a lit billboard in Times
Square, where the white lettering comes back and the sign is orange rather than yellow, and a tower lit
in saturated blue, which must stay blue without turning the lamps around it pink.

Cost on a Ryzen 7 9700X (16 threads, `flashraw benchmark`, `rgba8`), `clip` against `reconstruct`:
34 against 72 ms on a 12 MP file, 86 against 179 ms on 33 MP, 155 against 336 ms on 60 MP and 98
against 137 ms on a 26 MP X-Trans file. Every stage of the field is parallel. A frame with no value
above 92.5 % of white builds no field (it still develops through the staged path, which finishes each
pixel without SIMD: 27 ms on 24 MP).

## Limits

- A colour or detail that no unclipped sample records cannot be recovered. Large clipped areas take
  the ratios of their edges.
- Very bright rebuilt areas can look flatter or paler than a raw editor with local tone mapping makes
  them: the output is still display-referred, with no highlight compression below white.
- Four-colour, camera-balanced and Foveon data are not rebuilt.
- `Neutral` and `Reconstruct` are not the default.

## GPU parity

Not implemented: the GPU backend decodes on the CPU for this mode. It is feasible. The field is small
next to the image (a byte per cell and three ratios per block, under 4 MB at 12 MP) and could be built on
the CPU and uploaded. The per-pixel step is a lookup and a few logarithms. It also needs the demosaic
kernels not to clip the balanced mosaic in this mode, the same rolloff in the finishing code, and parity
tests. Building the field on the CPU would remain a cost on both backends.
