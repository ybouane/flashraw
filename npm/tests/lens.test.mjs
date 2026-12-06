// Lens correction through the JavaScript API, on a tiny synthetic DNG with a warp opcode.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { FlashRaw } from 'flashraw';

/** A CFA DNG holding a horizontal ramp, optionally with a WarpRectilinear of one plane. */
function dng(k0, { required = false, width = 96, height = 64 } = {}) {
  const bytes = (n, f) => {
    const b = new DataView(new ArrayBuffer(n));
    f(b);
    return new Uint8Array(b.buffer);
  };
  const u16 = (...v) => bytes(v.length * 2, (b) => v.forEach((x, i) => b.setUint16(i * 2, x, true)));
  const u32 = (...v) => bytes(v.length * 4, (b) => v.forEach((x, i) => b.setUint32(i * 4, x, true)));
  const entries = [
    [0x00fe, 4, 1, u32(0)],
    [0x0100, 4, 1, u32(width)],
    [0x0101, 4, 1, u32(height)],
    [0x0102, 3, 1, u16(16)],
    [0x0103, 3, 1, u16(1)],
    [0x0106, 3, 1, u16(32803)],
    [0x010f, 2, 5, new TextEncoder().encode('Test\0')],
    [0x0110, 2, 6, new TextEncoder().encode('Model\0')],
    [0x0111, 4, 1, null],
    [0x0115, 3, 1, u16(1)],
    [0x0116, 4, 1, u32(height)],
    [0x0117, 4, 1, u32(width * height * 2)],
    [0x828d, 3, 2, u16(2, 2)],
    [0x828e, 1, 4, Uint8Array.of(0, 1, 1, 2)],
    [0xc612, 1, 4, Uint8Array.of(1, 4, 0, 0)],
    [0xc61d, 4, 1, u32(65535)],
  ];
  if (k0 !== undefined) {
    // One opcode: id 1, one plane [k0, 0, 0, 0, 0, 0], centre (0.5, 0.5), big-endian.
    const ops = bytes(4 + 16 + 4 + 64, (b) => {
      [1, 1, 0x01030000, required ? 0 : 1, 68, 1].forEach((v, i) => b.setUint32(i * 4, v));
      [k0, 0, 0, 0, 0, 0, 0.5, 0.5].forEach((v, i) => b.setFloat64(24 + i * 8, v));
    });
    entries.push([0xc74e, 7, ops.length, ops]);
  }
  entries.sort((a, b) => a[0] - b[0]);
  const end = 8 + 2 + entries.length * 12 + 4;
  const extra = entries.reduce((n, [, , , v]) => n + (v && v.length > 4 ? v.length + (v.length & 1) : 0), 0);
  const out = new Uint8Array(end + extra + width * height * 2);
  const view = new DataView(out.buffer);
  out.set([73, 73, 42, 0, 8, 0, 0, 0]);
  view.setUint16(8, entries.length, true);
  let tail = end;
  entries.forEach(([tag, type, count, value], i) => {
    const at = 10 + i * 12;
    view.setUint16(at, tag, true);
    view.setUint16(at + 2, type, true);
    view.setUint32(at + 4, count, true);
    const v = value ?? u32(end + extra);
    if (v.length <= 4) out.set(v, at + 8);
    else {
      view.setUint32(at + 8, tail, true);
      out.set(v, tail);
      tail += v.length + (v.length & 1);
    }
  });
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) view.setUint16(end + extra + (y * width + x) * 2, 4000 + x * 300, true);
  }
  return out;
}

test('lens corrections are described and applied', async () => {
  const raw = await FlashRaw.open(dng(0.9));
  const found = await raw.lensCorrections();
  assert.equal(found.source, 'dng');
  assert.equal(found.distortion.status, 'available');
  assert.equal(found.chromaticAberration.status, 'not-present');
  const options = { output: 'linear-rgb', demosaic: 'bilinear' };
  const flat = await raw.decode(options);
  assert.equal(flat.lensCorrection, null);
  const out = await raw.decode({ ...options, lensCorrection: true });
  assert.equal(out.lensCorrection.distortion, true);
  assert.equal(out.lensCorrection.invalidPixels, 0);
  assert.deepEqual(out.lensCorrection.area, [0, 0, 96, 64]);
  // The ramp is stretched about the centre.
  const green = (f, x) => f.data[(32 * 96 + x) * 3 + 1];
  assert.ok(green(out, 8) > green(flat, 8) && green(out, 88) < green(flat, 88));
  const wide = await raw.decode({ output: 'rgba8', lensCorrection: { crop: 'expand', resampling: 'lanczos3' } });
  assert.ok(wide.width > 96);
  raw.close();
});

test('a required warp needs no lens options', async () => {
  const options = { output: 'linear-rgb', demosaic: 'bilinear' };
  const optional = await FlashRaw.open(dng(0.9));
  const asked = await optional.decode({ ...options, lensCorrection: true });
  optional.close();
  const raw = await FlashRaw.open(dng(0.9, { required: true }));
  const out = await raw.decode(options);
  assert.equal(out.lensCorrection.distortion, true);
  assert.deepEqual(out.opcodeStatus.map((o) => o.state), ['applied']);
  // The same pixels as asking for it.
  assert.equal(out.data.length, asked.data.length);
  assert.ok(out.data.every((v, i) => Math.abs(v - asked.data[i]) < 2e-4));
  const bypass = await raw.decode({ ...options, applyOpcodes: false });
  assert.equal(bypass.lensCorrection, null);
  assert.deepEqual(bypass.opcodeStatus.map((o) => o.state), ['pending']);
  raw.close();
});

test('lens settings are checked', async () => {
  const raw = await FlashRaw.open(dng(0.9));
  for (const bad of [
    { output: 'raw-u16', lensCorrection: true },
    { output: 'rgba8', lensCorrection: 'yes' },
    { output: 'rgba8', lensCorrection: { crop: 'square' } },
    { output: 'rgba8', lensCorrection: { vignettingStrength: 5 } },
    { output: 'rgba8', lensCorrection: { sharpness: 1 } },
  ]) {
    await assert.rejects(raw.decode(bad), { kind: 'InvalidArgument' });
  }
  raw.close();
});
