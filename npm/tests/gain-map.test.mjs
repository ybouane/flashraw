// DNG gain table maps: metadata, `gainTableMap()` and the `applyGainTableMap` decode option.
import { test, describe } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { FlashRaw, InvalidArgumentError } from 'flashraw';
import { fixture } from './helpers.mjs';

const plain = new Uint8Array(readFileSync(fixture('canon-5d3-mlv.dng')));

/** The (little-endian) fixture with `tags` (`[tag, type, count, bytes]`) added to its first IFD. */
function withTags(file, tags) {
  const view = new DataView(file.buffer, file.byteOffset, file.byteLength);
  assert.equal(view.getUint16(0, true), 0x4949);
  const ifd = view.getUint32(4, true);
  const count = view.getUint16(ifd, true);
  const entries = [];
  for (let i = 0; i < count; i++) entries.push(file.slice(ifd + 2 + 12 * i, ifd + 14 + 12 * i));
  const out = [...file];
  const u16 = (v) => [v & 255, (v >> 8) & 255];
  const u32 = (v) => [...u16(v & 65535), ...u16(v >>> 16)];
  for (const [tag, type, n, bytes] of tags) {
    while (out.length % 2) out.push(0);
    entries.push(new Uint8Array([...u16(tag), ...u16(type), ...u32(n), ...u32(out.length)]));
    out.push(...bytes);
  }
  entries.sort((a, b) => a[0] + 256 * a[1] - (b[0] + 256 * b[1]));
  while (out.length % 2) out.push(0);
  const at = out.length;
  out.push(...u16(entries.length));
  for (const e of entries) out.push(...e);
  out.push(...u32(0));
  const patched = new Uint8Array(out);
  patched.set(u32(at), 4);
  return patched;
}

const f32 = (values) => new Uint8Array(new Float32Array(values).buffer);
const f64 = (values) => new Uint8Array(new Float64Array(values).buffer);
const u32 = (v) => new Uint8Array(new Uint32Array([v]).buffer);

// One table of two entries, both 2: every pixel doubles.
const map = new Uint8Array([
  ...u32(1), ...u32(1), ...f64([1, 1, 0, 0]), ...u32(2), ...f32([0, 1, 0, 0, 0]), ...f32([2, 2]),
]);
const doubled = withTags(plain, [
  [0xcd2d, 7, map.length, map],
  [50940, 11, 4, f32([0, 0, 1, 1])],
]);

const linear = { output: 'linear-rgb', demosaic: 'half-size' };

describe('gain table maps', () => {
  test('metadata and gains', async () => {
    const raw = await FlashRaw.open(doubled);
    const { dng } = raw.metadata;
    assert.deepEqual(dng.gainTableMap, {
      pointsV: 1, pointsH: 1, pointsN: 2, spacingV: 1, spacingH: 1, originV: 0, originH: 0,
      inputWeights: [0, 1, 0, 0, 0], gamma: 1, version: 1,
    });
    assert.deepEqual(dng.profile.toneCurvePoints, [[0, 0], [1, 1]]);
    assert.deepEqual(await raw.gainTableMap(), new Float32Array([2, 2]));
    raw.close();
    const bare = await FlashRaw.open(plain);
    assert.equal(bare.metadata.dng.gainTableMap, null);
    assert.equal(bare.metadata.dng.profile.toneCurvePoints, null);
    assert.equal(await bare.gainTableMap(), null);
    bare.close();
  });

  test('applyGainTableMap on linear output', async () => {
    const raw = await FlashRaw.open(doubled);
    const without = await raw.decode(linear);
    const withMap = await raw.decode({ output: 'raw-u16', ...linear, applyGainTableMap: true });
    let worst = 0;
    without.data.forEach((v, i) => (worst = Math.max(worst, Math.abs(withMap.data[i] - 2 * v))));
    assert.ok(worst < 1e-3, `${worst}`);
    assert.ok(withMap.data.some((v, i) => v !== without.data[i]));
    await assert.rejects(raw.decode({ output: 'linear-rgb16', applyGainTableMap: true }), InvalidArgumentError);
    raw.close();
  });
});
