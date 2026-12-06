#!/usr/bin/env node
// Headless browser test (Playwright): loads dist/ in a real browser, decodes DNG fixtures to
// raw-u16 (hash vs native) and RGBA8 (ImageData on a canvas), and checks binary selection:
//   - cross-origin isolated page (COOP/COEP)  -> multithreaded build, output == single-threaded
//   - same page without isolation             -> single-threaded SIMD build, with the reason
//   - ?simd=0                                 -> scalar fallback build agrees
//   - init({ gpu: true })                     -> WebGPU build: GPU decode/resident outputs when
//                                                an adapter exists, clean CPU fallback otherwise
// plus the worker pool, GPU fallback of the default build, and structured errors; with JPEG XL
// DNGs available (corpus, $FLASHRAW_REALWORLD) also the on-demand JPEG XL variants
// (auto/always/never, threaded and single-threaded, worker pool).
//
//   node tests/browser/run.mjs          (after `npx playwright install chromium`)
//
// Environment: FLASHRAW_BROWSERS=chromium,firefox,webkit picks the Playwright engines (default:
// chromium); FLASHRAW_CHROME=<path> runs an installed Chrome instead of Playwright's Chromium
// (e.g. for a hardware WebGPU adapter); FLASHRAW_CHROME_ARGS sets its command-line flags (space
// separated; default --enable-unsafe-webgpu, a SwiftShader adapter on GPU-less Linux hosts);
// FLASHRAW_WEBKIT / FLASHRAW_FIREFOX=<path> override the other engines' executables.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import * as playwright from 'playwright';
import { serve } from '../../scripts/serve.mjs';
import { corpusRoot, realworldRoot, fnv1a64U16 } from '../helpers.mjs';

const expected = JSON.parse(readFileSync(new URL('../fixtures/expected.json', import.meta.url), 'utf8'));
const FILES = ['canon-5d3-mlv.dng', 'bmpcc-tiles.dng', 'canon-a410-chdk.dng'];

// Hosts without Chromium's system libraries: see scripts/fetch-browser-libs.sh (no root needed).
const libs =
  process.env.FLASHRAW_BROWSER_LIBS ?? join(homedir(), '.cache/flashraw-browser-libs/root/usr/lib/x86_64-linux-gnu');
const env = existsSync(libs)
  ? { ...process.env, LD_LIBRARY_PATH: [libs, process.env.LD_LIBRARY_PATH].filter(Boolean).join(':') }
  : process.env;

// JPEG XL DNGs from the corpus / $FLASHRAW_REALWORLD (skipped when absent), served under
// /corpus/ and /realworld/; reference hashes from the Node build (checked against the native CLI
// by tests/jpegxl.test.mjs).
const extra = Object.fromEntries(
  [
    ['/corpus/', corpusRoot],
    ['/realworld/', realworldRoot],
  ].filter(([, dir]) => dir),
);
const JXL = [
  ['/corpus/', corpusRoot, 'samsung/SM-S901E/20250305_173647.dng'],
  ['/realworld/', realworldRoot, 'pixls/54754/my_jxl_test.dng'],
  ['/realworld/', realworldRoot, 'pixls/54775/30YELfBfqJWkhvrznqs7R8aKx0X.dng'],
]
  .filter(([, dir, rel]) => dir && existsSync(join(dir, rel)))
  .map(([prefix, dir, rel]) => ({ url: prefix + rel, file: join(dir, rel) }));
const jxlRef = {};
if (JXL.length) {
  const node = await import('../../dist/node.js');
  for (const s of JXL) jxlRef[s.url] = fnv1a64U16((await node.decodeRaw(s.file, { output: 'raw-u16' })).data);
}
const QUICK = JXL.find((s) => /my_jxl_test/.test(s.url)) ?? JXL[0];

const isolated = await serve({ isolated: true, extra });
const plain = await serve({ isolated: false, extra });
const url = (server) => `http://127.0.0.1:${server.address().port}`;
const ENGINES = (process.env.FLASHRAW_BROWSERS ?? 'chromium').split(',').filter(Boolean);
let browser;
let engine;
let failed = 0;

async function load(query, server = isolated) {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(String(e)));
  await page.goto(`${url(server)}/tests/browser/page.html?${query}`);
  await page.waitForFunction(() => window.__result, null, { timeout: 180_000 });
  const r = await page.evaluate(() => window.__result);
  await page.close();
  if (r.error) throw new Error(r.error);
  assert.deepEqual(errors, []);
  return r;
}

async function check(name, fn) {
  name = `${engine}: ${name}`;
  try {
    await fn();
    console.log(`ok - ${name}`);
  } catch (e) {
    failed++;
    console.log(`not ok - ${name}\n  ${String(e.stack ?? e).split('\n').join('\n  ')}`);
  }
}

function checkFiles(r, label) {
  for (const name of FILES) {
    const f = r.files[name];
    const e = expected[name];
    assert.equal(f.supports, true);
    assert.equal(f.metadata.format, 'DNG');
    assert.equal(f.metadata.rawWidth, e.width);
    assert.equal(f.raw.width, e.width);
    assert.equal(f.raw.height, e.height);
    assert.equal(f.raw.hash, e.hash_full, `${name} raw-u16 hash vs native CLI (${label})`);
    assert.ok(f.raw.timings.totalMs > 0);
    assert.ok(f.rgba.isClamped);
    assert.equal(f.rgba.bytes, f.rgba.width * f.rgba.height * 4);
    assert.equal(f.rgba.center[3], 255);
    if (f.gpu) {
      assert.equal(f.gpu.kind, 'cpu');
      assert.match(f.gpu.fallbackReason, /gpu/i);
      assert.deepEqual(f.gpuError, { name: 'GpuUnavailableError', kind: 'GpuUnavailable' });
    }
    if (e.previews > 0) assert.ok(f.preview.bytes > 0);
    if (f.preview?.bitmap) assert.deepEqual(f.preview.bitmap, [f.preview.width, f.preview.height]);
  }
  assert.deepEqual(r.garbage, { name: 'UnsupportedFormatError', kind: 'UnsupportedFormat', isFlashRawError: true });
}

for (engine of ENGINES) {
  const type = playwright[engine];
  if (!type) throw new Error(`unknown browser engine ${engine} (chromium, firefox, webkit)`);
  const exe = { chromium: process.env.FLASHRAW_CHROME, firefox: process.env.FLASHRAW_FIREFOX, webkit: process.env.FLASHRAW_WEBKIT }[engine];
  browser = await type.launch({
    // Firefox ships its own NSS: the extracted Chromium libraries would shadow it.
    env: engine === 'firefox' ? process.env : env,
    executablePath: exe || undefined,
    args: engine === 'chromium' ? (process.env.FLASHRAW_CHROME_ARGS ?? '--enable-unsafe-webgpu').split(' ').filter(Boolean) : [],
  });
  console.log(`# ${engine} ${browser.version()}`);
  const results = {};
  await check('cross-origin isolated page: multithreaded build, raw-u16 + RGBA8 + worker pool', async () => {
    const r = await load(`files=${FILES.join(',')}&worker=1`);
    results.threads = r;
    assert.equal(r.caps.threads.crossOriginIsolated, true);
    assert.equal(r.info.binary, 'threads', r.caps.threads.reason);
    assert.equal(r.info.variant, 'simd');
    assert.equal(r.caps.simd.level, 'WASM SIMD128');
    assert.equal(r.caps.platform, 'browser');
    assert.equal(r.caps.threads.wasmThreads, true);
    assert.ok(r.caps.threads.count >= 1);
    checkFiles(r, 'threads');
    for (const name of FILES) {
      assert.match(r.files[name].raw.backend.decode, /WASM SIMD128 x\d+ thread/);
      assert.equal(r.files[name].raw.backend.threads, r.caps.threads.count);
    }
    const h = expected[FILES[0]].hash_full;
    assert.deepEqual([r.worker.a, r.worker.b, r.worker.after], [h, h, h], 'worker pool output');
    assert.equal(r.worker.aborted, 'AbortError');
    assert.equal(r.worker.abortedHandle, 'AbortError');
    assert.equal(r.worker.isolated, true);
    assert.equal(r.worker.handleClosed, false, 'an aborted decode keeps its worker and the open file');
    assert.equal(r.worker.caps.platform, 'worker');
    assert.equal(r.worker.caps.wasm.binary, 'simd', 'pool workers default to the single-threaded build');
  });

  await check('single-threaded SIMD build (threads: false) agrees with the threaded build', async () => {
    const r = await load(`files=${FILES.join(',')}&threads=0`);
    results.simd = r;
    assert.equal(r.info.binary, 'simd');
    assert.equal(r.caps.threads.count, 0);
    assert.equal(r.caps.threads.reason, 'disabled by option');
    checkFiles(r, 'simd');
    for (const name of FILES) {
      assert.match(r.files[name].raw.backend.decode, /WASM SIMD128 x1 thread$/);
      if (results.threads) assert.deepEqual(r.files[name].rgba.center, results.threads.files[name].rgba.center);
    }
  });

  await check('page without cross-origin isolation falls back to the single-threaded build', async () => {
    const r = await load(`files=${FILES[0]}`, plain);
    assert.equal(r.caps.threads.crossOriginIsolated, false);
    assert.equal(r.info.binary, 'simd');
    assert.equal(r.caps.threads.wasmThreads, false);
    assert.equal(r.caps.threads.count, 0);
    assert.match(r.caps.threads.reason, /cross-origin isolated/);
    assert.equal(r.files[FILES[0]].raw.hash, expected[FILES[0]].hash_full);
  });

  await check('fallback (non-SIMD) build agrees', async () => {
    const r = await load(`files=${FILES.join(',')}&simd=0`);
    assert.equal(r.info.variant, 'fallback');
    assert.equal(r.info.binary, 'fallback');
    assert.equal(r.caps.simd.active, false);
    assert.match(r.caps.threads.reason, /requires WebAssembly SIMD/);
    for (const name of FILES) {
      assert.equal(r.files[name].raw.hash, expected[name].hash_full);
      assert.match(r.files[name].raw.backend.decode, /scalar/);
      if (results.simd) assert.deepEqual(r.files[name].rgba.center, results.simd.files[name].rgba.center);
    }
    results.fallback = r;
  });

  // The WebGPU build twice: as the browser offers it (Chromium is started with
  // --enable-unsafe-webgpu, which gives a software SwiftShader adapter on GPU-less hosts), and with
  // `navigator.gpu` removed, as in browsers without WebGPU.
  for (const hide of [false, true]) {
    const label = hide ? 'WebGPU build with navigator.gpu removed: CPU fallback with reason' : 'WebGPU build: GPU decode when an adapter exists, CPU fallback otherwise';
    await check(label, async () => {
      // canon-a410-chdk.dng is bit-packed: the GPU path unpacks it straight from the file bytes.
      const r = await load(`files=canon-a410-chdk.dng&gpu=1${hide ? '&nogpu=1' : ''}`);
      if (!hide) results.gpu = r;
      assert.equal(r.info.binary, 'gpu');
      assert.equal(r.caps.gpu.compiled, true);
      assert.equal(r.files['canon-a410-chdk.dng'].raw.hash, expected['canon-a410-chdk.dng'].hash_full);
      const g = r.gpu;
      if (hide) {
        assert.equal(r.caps.gpu.webgpu, false);
        assert.match(r.caps.gpu.reason, /navigator\.gpu is undefined/);
      }
      if (!r.caps.gpu.available) {
        console.log(`# WebGPU unavailable (${r.caps.gpu.reason}); checked the CPU fallback`);
        assert.equal(g.device, false);
        assert.equal(g.opcodes, 'cpu');
        assert.equal(g.rgba.kind, 'cpu');
        assert.ok(g.rgba.fallbackReason);
        assert.equal(g.rgba.diff.count, 0);
        assert.deepEqual(g.resident, { gpu: false, kind: 'cpu', output: 'rgba8', fallbackReason: g.rgba.fallbackReason });
        assert.deepEqual(g.error, { name: 'GpuUnavailableError', kind: 'GpuUnavailable' });
        return;
      }
      console.log(`# WebGPU adapter: ${JSON.stringify(r.caps.gpu.adapter?.description)}`);
      assert.equal(g.device, true);
      assert.equal(g.opcodes, 'cpu', 'outputs changed by DNG opcodes are decoded on the CPU');
      assert.equal(g.rgba.kind, 'gpu');
      assert.equal(g.rgba.fallbackReason, null);
      // GPU develop matches the CPU reference up to float rounding (see docs/gpu.md).
      assert.ok(g.rgba.diff.max <= 2 && g.rgba.diff.fraction < 0.01, JSON.stringify(g.rgba.diff));
      assert.equal(g.recon.kind, 'gpu');
      assert.ok(g.recon.diff.max <= 2 && g.recon.diff.fraction < 0.01, JSON.stringify(g.recon.diff));
      assert.equal(g.resident.gpu, true);
      assert.equal(g.resident.output, 'gpu-rgba8');
      assert.equal(g.resident.format, 'rgba8');
      assert.equal(g.resident.sameDevice, true);
      assert.equal(g.resident.byteLength, g.rgba.size[0] * g.rgba.size[1] * 4);
      assert.ok(g.resident.bufferSize >= g.resident.byteLength);
      assert.deepEqual(g.resident.texture, [...g.rgba.size, 'rgba8unorm']);
      assert.equal(g.resident.downloaded, 'rgba8');
      assert.ok(g.resident.diff.max <= 2 && g.resident.diff.fraction < 0.01, JSON.stringify(g.resident.diff));
      assert.equal(g.resident.detached, true);
      assert.equal(g.error, null);
      if (r.caps.gpu.adapter?.class === 'software') {
        assert.equal(g.refused.kind, 'cpu', 'a software adapter is refused by default');
        assert.match(g.refused.fallbackReason, /software/);
      }
      console.log(`# lens on the GPU: ${JSON.stringify(g.lens)}`);
      assert.equal(g.lens.kind, 'gpu', g.lens.fallbackReason);
      assert.deepEqual(g.lens.corrected, [true, true]);
      assert.ok(g.lens.diff.max <= 2 && g.lens.diff.fraction < 0.01, JSON.stringify(g.lens.diff));
      const loss = g.loss;
      console.log(`# device loss: ${JSON.stringify(loss)}`);
      assert.equal(loss.timeout.kind, 'cpu');
      assert.match(loss.timeout.fallbackReason, /did not finish|lost/);
      assert.equal(loss.timeout.diff.count, 0, 'the CPU retry gives the CPU pixels');
      assert.equal(loss.newDevice, true);
      assert.equal(loss.after.kind, 'gpu');
      // The decode may have finished before the device went; either way it settled.
      assert.ok(['cpu', 'gpu'].includes(loss.during.kind), JSON.stringify(loss.during));
      assert.deepEqual(loss.strict, { name: 'GpuDeviceLostError', kind: 'GpuDeviceLost' });
    });
  }

  if (JXL.length) {
    const plainHash = expected[FILES[0]].hash_full;
    await check('JPEG XL, isolated, auto: threads-jxl fetched once, only for JPEG XL files; worker pool', async () => {
      const r = await load(`plain=${FILES[0]}&jxl=${JXL.map((s) => s.url).join(',')}&worker=1`);
      assert.equal(r.info.binary, 'threads', r.caps.threads.reason);
      assert.deepEqual(r.jxlAtInit, []);
      assert.deepEqual(r.jxl.plain, { hash: plainHash, binary: 'threads', jpegxl: false, fetched: [] });
      JXL.forEach((s, i) => {
        const f = r.jxl.files[s.url];
        assert.equal(f.openError, undefined, f.openError);
        assert.equal(f.error, undefined, f.error?.message);
        assert.equal(f.compression, 'jpeg-xl');
        assert.equal(f.openedIn, 'threads');
        if (i === 0) assert.deepEqual(f.fetchedBeforeDecode, [], 'opening does not fetch it');
        assert.deepEqual(f.backend.binary, 'threads-jxl');
        assert.ok(f.backend.threads > 1);
        assert.equal(f.hash, jxlRef[s.url], s.url);
        assert.deepEqual(f.fetched, ['flashraw_simd_threads_jxl.wasm'], 'fetched exactly once');
      });
      assert.deepEqual([r.jxl.caps.loaded, r.jxl.caps.binary], [true, 'threads-jxl']);
      assert.deepEqual([r.jxl.worker.binary, r.jxl.worker.hash], ['simd-jxl', jxlRef[JXL[0].url]]);
      assert.equal(r.jxl.worker.caps.loaded, true);
    });

    await check('JPEG XL, not isolated, auto: simd-jxl on demand', async () => {
      const r = await load(`plain=${FILES[0]}&jxl=${QUICK.url}`, plain);
      assert.equal(r.info.binary, 'simd');
      assert.deepEqual(r.jxl.plain.fetched, []);
      const f = r.jxl.files[QUICK.url];
      assert.deepEqual([f.openedIn, f.backend.binary, f.hash], ['simd', 'simd-jxl', jxlRef[QUICK.url]]);
      assert.deepEqual(f.fetched, ['flashraw_simd_jxl.wasm']);
    });

    await check('JPEG XL, never: UnsupportedCompressionError, nothing fetched', async () => {
      const r = await load(`jpegxl=never&jxl=${QUICK.url}`);
      const f = r.jxl.files[QUICK.url];
      assert.equal(f.format, 'DNG');
      assert.equal(f.error.name, 'UnsupportedCompressionError');
      assert.match(f.error.message, /jpegxl: "never"/);
      assert.deepEqual(f.fetched, []);
      assert.equal(r.jxl.caps.available, false);
    });

    await check('JPEG XL, always: threads-jxl is the only binary', async () => {
      const r = await load(`jpegxl=always&plain=${FILES[0]}&jxl=${QUICK.url}`);
      assert.equal(r.info.binary, 'threads-jxl');
      assert.deepEqual(r.jxlAtInit, ['flashraw_simd_threads_jxl.wasm']);
      assert.deepEqual([r.jxl.plain.binary, r.jxl.plain.hash], ['threads-jxl', plainHash]);
      const f = r.jxl.files[QUICK.url];
      assert.deepEqual([f.openedIn, f.backend.binary, f.hash], ['threads-jxl', 'threads-jxl', jxlRef[QUICK.url]]);
      assert.deepEqual(f.fetched, ['flashraw_simd_threads_jxl.wasm']);
    });
  }

  await browser.close();

  const row =(r, n) => `${r.files[n].raw.timings.totalMs.toFixed(1)} ms raw-u16, ${r.files[n].rgba.timings.totalMs.toFixed(1)} ms rgba8`;
  for (const [k, r] of Object.entries(results)) {
    if (r.initMs !== undefined) console.log(`# ${engine} init ${k}: ${r.initMs.toFixed(1)} ms`);
  }
  for (const n of FILES) {
    const parts = ['threads', 'simd', 'fallback'].filter((k) => results[k]?.files[n]).map((k) => `${k} ${row(results[k], n)}`);
    console.log(`# ${engine} ${n}: ${parts.join(' | ')}`);
  }
}
isolated.close();
plain.close();

if (failed) {
  console.log(`${failed} browser check(s) failed`);
  process.exit(1);
}
console.log('all browser checks passed');
