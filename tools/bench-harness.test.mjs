import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  parseTelemetryContent,
  computeMetrics,
  compareCaptures,
  formatMarkdownScorecard,
  isSameFile,
} from './bench-harness.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const CLI_PATH = path.join(__dirname, 'bench-harness.mjs');

function makeTempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-bench-test-'));
}

function buildJsonlCapture(schema, frameList, extras = {}) {
  const lines = [
    JSON.stringify({
      schema,
      type: 'header',
      capture_id: extras.captureId ?? 'synthetic-001',
    }),
  ];
  for (let i = 0; i < frameList.length; i += 1) {
    const entry = frameList[i];
    if (typeof entry === 'number') {
      lines.push(
        JSON.stringify({
          frame_index: i,
          frametime_ms: entry,
          vram_mib: extras.vramMiB ?? 4096,
          commit_mib: extras.commitMiB ?? 5120,
          shader_queue_depth: extras.shaderQueueDepth ?? 2,
        })
      );
    } else {
      lines.push(JSON.stringify({ frame_index: i, ...entry }));
    }
  }
  return `${lines.join('\n')}\n`;
}

function runHarnessCli(args) {
  return spawnSync(process.execPath, [CLI_PATH, ...args], {
    encoding: 'utf8',
    windowsHide: true,
  });
}

test('1. Exact CapFrameX time-weighted integral 1% & 0.1% low on multi-stall synthetic capture', () => {
  // 995 x 16.67 ms + 50, 60, 70, 80, 90 ms
  // Total time = 16586.65 + 350 = 16936.65 ms
  // 0.1% target = 16.93665 ms -> 90 ms hits target -> 1000 / 90 = 11.111... FPS (11.1 FPS)
  // 1.0% target = 169.3665 ms -> 90 + 80 = 170 ms hits target -> 1000 / 80 = 12.5 FPS
  const frames = [];
  for (let i = 0; i < 995; i += 1) {
    frames.push({
      frametime_ms: 16.67,
      vram_mib: 3800 + (i % 50),
      commit_mib: 5400 + (i % 100),
      shader_queue_depth: i % 4,
    });
  }
  frames.push({ frametime_ms: 50, vram_mib: 4100, commit_mib: 6000, shader_queue_depth: 7 });
  frames.push({ frametime_ms: 60, vram_mib: 4250, commit_mib: 6200, shader_queue_depth: 12 });
  frames.push({ frametime_ms: 70, vram_mib: 4300, commit_mib: 6350, shader_queue_depth: 9 });
  frames.push({ frametime_ms: 80, vram_mib: 4400, commit_mib: 6400, shader_queue_depth: 15 });
  frames.push({ frametime_ms: 90, vram_mib: 4320, commit_mib: 6150, shader_queue_depth: 6 });

  const content = buildJsonlCapture('nohitch.telemetry.v1', frames);
  const parsed = parseTelemetryContent(content, 'multi-stall.jsonl');
  const metrics = computeMetrics(parsed);

  assert.equal(metrics.frameCount, 1000);
  assert.equal(metrics.low1Fps, 12.5);
  assert.equal(metrics.low1FrametimeMs, 80);
  assert.equal(Number(metrics.low01Fps.toFixed(1)), 11.1);
  assert.ok(Math.abs(metrics.low01Fps - 1000 / 90) < 0.002);
  assert.equal(metrics.low01FrametimeMs, 90);
  assert.equal(metrics.medianFrametimeMs, 16.67);
  // Stalls strictly > 50 ms: 60, 70, 80, 90 => 4
  assert.equal(metrics.stallCount, 4);
  assert.equal(metrics.peakVramMiB, 4400);
  assert.equal(metrics.peakCommitMiB, 6400);
  assert.equal(metrics.shaderQueueMaxDepth, 15);
  // Mean FPS = 1000 / (16936.65 / 1000) = 59.04355...
  assert.ok(Math.abs(metrics.meanFps - 1000000 / 16936.65) < 0.002);
});

test('2. CLI integration: known-bad 1% low regression exits 1 and names exact regressed metric', () => {
  const dir = makeTempDir();
  try {
    const baseFile = path.join(dir, 'baseline.jsonl');
    const candFile = path.join(dir, 'candidate.jsonl');

    // Baseline: 990 x 16.0 ms + 10 x 25.0 ms -> 1% low = 40.0 FPS, 0.1% low = 40.0 FPS
    const baseFrames = [...Array(990).fill(16.0), ...Array(10).fill(25.0)];
    // Candidate: 990 x 16.0 ms + 10 x 28.0 ms -> 1% low = 35.714 FPS (-10.71% drop!)
    const candFrames = [...Array(990).fill(16.0), ...Array(10).fill(28.0)];

    fs.writeFileSync(baseFile, buildJsonlCapture('nohitch.telemetry.v1', baseFrames));
    fs.writeFileSync(candFile, buildJsonlCapture('nohitch.telemetry.v1', candFrames));

    const res = runHarnessCli([
      '--baseline',
      baseFile,
      '--candidate',
      candFile,
      '--max-low1-drop-pct',
      '2',
    ]);

    assert.equal(res.status, 1, `Expected exit 1, got ${res.status}. stderr: ${res.stderr}`);
    const report = JSON.parse(res.stdout);
    assert.equal(report.verdict, 'FAIL');
    const failedIds = report.failures.map((f) => f.id);
    assert.ok(failedIds.includes('low1Fps'), `Expected low1Fps in failures: ${failedIds}`);
    const low1Failure = report.failures.find((f) => f.id === 'low1Fps');
    assert.match(low1Failure.detail, /1% Low FPS regressed/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('3. CLI integration: known-good improvement exits 0 with positive deltas and Markdown scorecard', () => {
  const dir = makeTempDir();
  try {
    const baseFile = path.join(dir, 'baseline.jsonl');
    const candFile = path.join(dir, 'candidate.jsonl');
    const mdOut = path.join(dir, 'reports', 'scorecard.md');

    const baseFrames = [...Array(990).fill(16.67), ...Array(10).fill(33.33)];
    const candFrames = [...Array(990).fill(12.5), ...Array(10).fill(20.0)];

    fs.writeFileSync(
      baseFile,
      buildJsonlCapture('nohitch.telemetry.v1', baseFrames, { commitMiB: 5800 })
    );
    fs.writeFileSync(
      candFile,
      buildJsonlCapture('nohitch.telemetry.v1', candFrames, { commitMiB: 5400 })
    );

    const res = runHarnessCli([
      '--baseline',
      baseFile,
      '--candidate',
      candFile,
      '--max-commit-mb',
      '6000',
      '--md-out',
      mdOut,
    ]);

    assert.equal(res.status, 0, `Expected exit 0, got ${res.status}. stderr: ${res.stderr}`);
    const report = JSON.parse(res.stdout);
    assert.equal(report.verdict, 'PASS');
    assert.equal(report.failures.length, 0);
    assert.ok(report.deltas.meanFps.delta > 0);
    assert.ok(report.deltas.low1Fps.delta > 0);
    assert.ok(report.deltas.low01Fps.delta > 0);
    assert.ok(report.deltas.peakCommitMiB.delta < 0);

    assert.ok(fs.existsSync(mdOut));
    const md = fs.readFileSync(mdOut, 'utf8');
    assert.match(md, /Scorecard — PASS/);
    assert.match(md, /1% Low FPS/);
    assert.match(md, /0\.1% Low FPS/);
    assert.match(md, /Peak Commit/);
    // Ensure output does not leak full temp directory path
    assert.equal(md.includes(dir), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('4. Malformed lines and zero/negative frametimes are cleanly filtered out', () => {
  const rawLines = [
    JSON.stringify({ schema: 'nohitch.telemetry.v1', type: 'header' }),
    '{"this is not valid json',
    JSON.stringify({ frametime_ms: 0, vram_mib: 3000, commit_mib: 4000 }),
    JSON.stringify({ frametime_ms: -5.5, vram_mib: 3000, commit_mib: 4000 }),
    JSON.stringify({ frametime_ms: 'corrupt', vram_mib: 3000, commit_mib: 4000 }),
    JSON.stringify({ frametime_ms: null, vram_mib: 3000, commit_mib: 4000 }),
    '42',
    ...Array.from({ length: 100 }, () =>
      JSON.stringify({
        frametime_ms: 10.0,
        vram_mib: 3200,
        commit_mib: 4500,
        shader_queue_depth: 1,
      })
    ),
  ].join('\n');

  const parsed = parseTelemetryContent(rawLines, 'dirty.jsonl');
  const metrics = computeMetrics(parsed);

  assert.equal(parsed.filtering.validFrames, 100);
  assert.equal(parsed.filtering.zeroOrNegativeFrames, 2);
  assert.equal(parsed.filtering.malformedFrames, 2);
  assert.equal(parsed.filtering.malformedLines, 2);
  assert.equal(parsed.filtering.totalFiltered, 6);
  assert.equal(metrics.frameCount, 100);
  assert.equal(metrics.meanFps, 100);
  assert.equal(metrics.low1Fps, 100);
  assert.equal(metrics.low01Fps, 100);
});

test('5. Both nohitch.telemetry.v1 and legacy kerosene.telemetry.v1 accepted; unknown schema rejected', () => {
  const frames = [...Array(95).fill(16.0), ...Array(5).fill(25.0)];

  const nohitchJsonl = buildJsonlCapture('nohitch.telemetry.v1', frames);
  const legacyJson = JSON.stringify({
    schema: 'kerosene.telemetry.v1',
    frames: frames.map((ft) => ({
      frametime_ms: ft,
      vram_mib: 4096,
      commit_mib: 5120,
      shader_queue_depth: 2,
    })),
  });

  const parsedNew = parseTelemetryContent(nohitchJsonl, 'new.jsonl');
  const parsedLegacy = parseTelemetryContent(legacyJson, 'legacy.json');

  assert.equal(parsedNew.schema, 'nohitch.telemetry.v1');
  assert.equal(parsedNew.legacySchema, false);
  assert.equal(parsedLegacy.schema, 'kerosene.telemetry.v1');
  assert.equal(parsedLegacy.legacySchema, true);
  assert.equal(parsedLegacy.format, 'json');

  const mNew = computeMetrics(parsedNew);
  const mLegacy = computeMetrics(parsedLegacy);
  assert.equal(mNew.meanFps, mLegacy.meanFps);
  assert.equal(mNew.low1Fps, mLegacy.low1Fps);
  assert.equal(mNew.low01Fps, mLegacy.low01Fps);
  assert.equal(mNew.medianFrametimeMs, mLegacy.medianFrametimeMs);

  const badSchema = buildJsonlCapture('unknown.telemetry.v9', [16.67]);
  assert.throws(
    () => parseTelemetryContent(badSchema, 'bad.jsonl'),
    /Unsupported telemetry schema "unknown\.telemetry\.v9"/
  );
});

test('6. Peak commit budget gate (--max-commit-mb) fails when exceeded and passes when within budget', () => {
  const dir = makeTempDir();
  try {
    const baseFile = path.join(dir, 'base.jsonl');
    const candFile = path.join(dir, 'cand.jsonl');

    const frames = Array(200).fill(16.0);
    fs.writeFileSync(
      baseFile,
      buildJsonlCapture('nohitch.telemetry.v1', frames, { commitMiB: 5000 })
    );
    fs.writeFileSync(
      candFile,
      buildJsonlCapture('nohitch.telemetry.v1', frames, { commitMiB: 6400.5 })
    );

    const failRes = runHarnessCli([
      '--baseline',
      baseFile,
      '--candidate',
      candFile,
      '--max-commit-mb',
      '6000',
    ]);
    assert.equal(failRes.status, 1);
    const failReport = JSON.parse(failRes.stdout);
    assert.equal(failReport.verdict, 'FAIL');
    assert.deepEqual(
      failReport.failures.map((f) => f.id),
      ['peakCommitMiB']
    );

    const passRes = runHarnessCli([
      '--baseline',
      baseFile,
      '--candidate',
      candFile,
      '--max-commit-mb',
      '6500',
    ]);
    assert.equal(passRes.status, 0);
    const passReport = JSON.parse(passRes.stdout);
    assert.equal(passReport.verdict, 'PASS');

    // Also verify missing commit telemetry cannot silently pass a commit budget gate
    const noCommitFile = path.join(dir, 'no-commit.jsonl');
    fs.writeFileSync(
      noCommitFile,
      [
        JSON.stringify({ schema: 'nohitch.telemetry.v1', type: 'header' }),
        ...frames.map((ft) => JSON.stringify({ frametime_ms: ft })),
      ].join('\n')
    );
    const missingRes = runHarnessCli([
      '--baseline',
      baseFile,
      '--candidate',
      noCommitFile,
      '--max-commit-mb',
      '6500',
    ]);
    assert.equal(missingRes.status, 1);
    const missingReport = JSON.parse(missingRes.stdout);
    assert.deepEqual(
      missingReport.failures.map((f) => f.id),
      ['peakCommitMiB']
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('7. Zero new stall spikes gate fails when candidate adds a >50 ms frame over baseline', () => {
  // Baseline: 999 x 16.0 ms + 1 x 80.0 ms (1 stall, 0.1% low = 12.5 FPS, 1% low = 62.5 FPS)
  // Wait: total = 15984 + 80 = 16064 ms -> 1% target = 160.64 ms -> 80 + 16*6 = 176 -> 1% low = 1000/16 = 62.5 FPS
  // Candidate: 998 x 16.0 ms + 1 x 80.0 ms + 1 x 55.0 ms (2 stalls! 0.1% low = 12.5 FPS, 1% low = 62.5 FPS)
  // Both 1% low and 0.1% low are IDENTICAL, only stallCount regresses by +1!
  const baseParsed = parseTelemetryContent(
    buildJsonlCapture('nohitch.telemetry.v1', [...Array(999).fill(16.0), 80.0]),
    'base.jsonl'
  );
  const candParsed = parseTelemetryContent(
    buildJsonlCapture('nohitch.telemetry.v1', [...Array(998).fill(16.0), 80.0, 55.0]),
    'cand.jsonl'
  );

  const comparison = compareCaptures(baseParsed, candParsed);
  assert.equal(comparison.verdict, 'FAIL');
  assert.equal(comparison.baseline.metrics.low1Fps, comparison.candidate.metrics.low1Fps);
  assert.equal(comparison.baseline.metrics.low01Fps, comparison.candidate.metrics.low01Fps);
  assert.deepEqual(
    comparison.failures.map((f) => f.id),
    ['stallCount']
  );
  assert.equal(comparison.deltas.stallCount.delta, 1);
});

test('8. 0.1% low regression gate (>3% drop) trips independently even when 1% low passes', () => {
  // Baseline: 990 x 16.0 ms + 9 x 25.0 ms + 1 x 40.0 ms
  // Total = 15840 + 225 + 40 = 16105 ms. 0.1% target = 16.105 ms -> 40 ms (25.0 FPS).
  // 1% target = 161.05 ms -> 40 + 25*5 = 165 -> 25 ms (40.0 FPS). 0 stalls.
  // Candidate: 990 x 16.0 ms + 9 x 25.0 ms + 1 x 45.0 ms
  // 0.1% low = 1000/45 = 22.222 FPS (-11.11% drop > 3% limit!), 1% low = 40.0 FPS (0% drop), 0 stalls.
  const baseParsed = parseTelemetryContent(
    buildJsonlCapture('nohitch.telemetry.v1', [
      ...Array(990).fill(16.0),
      ...Array(9).fill(25.0),
      40.0,
    ]),
    'base.jsonl'
  );
  const candParsed = parseTelemetryContent(
    buildJsonlCapture('nohitch.telemetry.v1', [
      ...Array(990).fill(16.0),
      ...Array(9).fill(25.0),
      45.0,
    ]),
    'cand.jsonl'
  );

  const comparison = compareCaptures(baseParsed, candParsed);
  assert.equal(comparison.verdict, 'FAIL');
  assert.deepEqual(
    comparison.failures.map((f) => f.id),
    ['low01Fps']
  );
  assert.match(comparison.failures[0].detail, /0\.1% Low FPS regressed/);
});

test('9. CLI single-capture mode (--capture) works end-to-end with legacy schema and --md-out', () => {
  const dir = makeTempDir();
  try {
    const capFile = path.join(dir, 'single-legacy.jsonl');
    const mdOut = path.join(dir, 'single.md');

    fs.writeFileSync(
      capFile,
      buildJsonlCapture('kerosene.telemetry.v1', Array(120).fill(16.6667), {
        vramMiB: 2048,
        commitMiB: 3072,
        shaderQueueDepth: 5,
      })
    );

    const res = runHarnessCli(['--capture', capFile, '--md-out', mdOut]);
    assert.equal(res.status, 0, `Expected exit 0, got ${res.status}. stderr: ${res.stderr}`);
    const report = JSON.parse(res.stdout);
    assert.equal(report.mode, 'single');
    assert.equal(report.verdict, 'PASS');
    assert.equal(report.capture.schema, 'kerosene.telemetry.v1');
    assert.equal(report.capture.legacySchema, true);
    assert.equal(report.capture.metrics.peakVramMiB, 2048);
    assert.equal(report.capture.metrics.peakCommitMiB, 3072);
    assert.equal(report.capture.metrics.shaderQueueMaxDepth, 5);

    const md = fs.readFileSync(mdOut, 'utf8');
    assert.match(md, /`kerosene\.telemetry\.v1` — legacy/);
    assert.match(md, /Shader Queue Max Depth \| 5/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('10. P95 pacing jitter preserves chronological order and normalizes byte/microsecond nested fields', () => {
  // Alternating 10 ms and 20 ms frametimes -> every consecutive delta is 10 ms -> P95 jitter = 10 ms.
  // Also tests frametime_us, nested memory byte fields, and nested shaders.queueDepth.
  const payload = {
    schema_version: 'nohitch.telemetry.v1',
    samples: Array.from({ length: 40 }, (_, i) => ({
      frametime_us: i % 2 === 0 ? 10_000 : 20_000,
      memory: {
        vram_bytes: (3000 + i * 10) * 1024 * 1024,
        commit_bytes: (4000 + i * 20) * 1024 * 1024,
      },
      shaders: {
        queueDepth: i === 25 ? 19 : 3,
      },
    })),
  };

  const parsed = parseTelemetryContent(JSON.stringify(payload), 'nested.json');
  const metrics = computeMetrics(parsed);

  assert.equal(metrics.frameCount, 40);
  assert.equal(metrics.p95PacingJitterMs, 10);
  assert.equal(metrics.medianFrametimeMs, 15);
  assert.equal(metrics.peakVramMiB, 3390);
  assert.equal(metrics.peakCommitMiB, 4780);
  assert.equal(metrics.shaderQueueMaxDepth, 19);

  // Markdown formatter sanity check on single capture
  const md = formatMarkdownScorecard({
    mode: 'single',
    verdict: 'PASS',
    capture: {
      file: parsed.file,
      schema: parsed.schema,
      legacySchema: parsed.legacySchema,
      metrics,
      filtering: parsed.filtering,
    },
    gates: [],
  });
  assert.match(md, /P95 Pacing Jitter \| 10 ms/);
});

// ---------------------------------------------------------------------------
// The Runtime's own file: crates/larp-core/src/telemetry.rs
// `TelemetrySnapshot::to_json` and `sample_json`, keys in the same order and
// the same types (integers as integers, floats with three decimals or null).
// ---------------------------------------------------------------------------

function rustF64(v) {
  return typeof v === 'number' && Number.isFinite(v) ? v.toFixed(3) : 'null';
}

function rustSampleJson(s) {
  return (
    '{' +
    `"frame":${s.frame},` +
    `"timestamp_us":${s.timestamp_us},` +
    `"frame_time_us":${s.frame_time_us},` +
    `"cpu_submit_us":${s.cpu_submit_us},` +
    `"gpu_busy_us":${s.gpu_busy_us},` +
    `"pso_queue":${s.pso_queue},` +
    `"pso_in_flight":${s.pso_in_flight},` +
    `"vram_used_mib":${s.vram_used_mib},` +
    `"vram_budget_mib":${s.vram_budget_mib},` +
    `"commit_avail_mib":${s.commit_avail_mib},` +
    `"warning_bits":${s.warning_bits},` +
    `"warnings":[${s.warnings.map((w) => JSON.stringify(w)).join(',')}],` +
    `"upscaler":${JSON.stringify(s.upscaler)},` +
    `"present":${JSON.stringify(s.present)},` +
    `"watchdog":${JSON.stringify(s.watchdog)},` +
    `"generated_frames":${s.generated_frames}` +
    '}'
  );
}

function rustSnapshotJson(snap) {
  return (
    '{' +
    `"schema":"nohitch.telemetry.v1",` +
    `"taken_us":${snap.taken_us},` +
    `"frames":${snap.frames},` +
    `"avg_fps":${rustF64(snap.avg_fps)},` +
    `"low_1pct_fps":${rustF64(snap.low_1pct_fps)},` +
    `"low_01pct_fps":${rustF64(snap.low_01pct_fps)},` +
    `"target_ms":${rustF64(snap.target_ms)},` +
    `"p95_jitter_ms":${rustF64(snap.p95_jitter_ms)},` +
    `"dropped_samples":${snap.dropped_samples},` +
    `"last":${snap.last ? rustSampleJson(snap.last) : 'null'}` +
    '}'
  );
}

// The newest sample of the Rust unit test that pins `to_json`.
function runtimeSample(overrides = {}) {
  return {
    frame: 99,
    timestamp_us: 1_650_033,
    frame_time_us: 50_000,
    cpu_submit_us: 2_100,
    gpu_busy_us: 14_000,
    pso_queue: 12,
    pso_in_flight: 6,
    vram_used_mib: 7_900,
    vram_budget_mib: 9_216,
    commit_avail_mib: 1_024,
    warning_bits: 0b101,
    warnings: ['commit_low', 'pso_backlog'],
    upscaler: 'dlss',
    present: 'allow_tearing',
    watchdog: 'fed',
    generated_frames: 1,
    ...overrides,
  };
}

function runtimeSnapshot(overrides = {}, lastOverrides = {}) {
  return {
    taken_us: 2_000_000,
    frames: 100,
    avg_fps: 58.5,
    low_1pct_fps: 20,
    low_01pct_fps: 20,
    target_ms: 16.667,
    p95_jitter_ms: 1.25,
    dropped_samples: 3,
    last: runtimeSample(lastOverrides),
    ...overrides,
  };
}

const EMPTY_SNAPSHOT = {
  frames: 0,
  avg_fps: null,
  low_1pct_fps: null,
  low_01pct_fps: null,
  p95_jitter_ms: null,
  last: null,
};

test('11. Runtime fixture matches the byte layout the Rust unit test pins', () => {
  const json = rustSnapshotJson(runtimeSnapshot());
  assert.ok(json.startsWith('{"schema":"nohitch.telemetry.v1","taken_us":2000000,"frames":100,'));
  assert.ok(json.includes('"low_1pct_fps":20.000'));
  assert.ok(json.includes('"target_ms":16.667'));
  assert.ok(json.includes('"dropped_samples":3'));
  assert.ok(json.includes('"warnings":["commit_low","pso_backlog"]'));
  assert.ok(json.includes('"upscaler":"dlss","present":"allow_tearing","watchdog":"fed"'));
  const empty = rustSnapshotJson(runtimeSnapshot(EMPTY_SNAPSHOT));
  assert.ok(empty.includes('"avg_fps":null') && empty.includes('"last":null'));
  assert.equal(typeof JSON.parse(json).frames, 'number');
});

test('12. A single Runtime telemetry.v1.json snapshot parses: frame time, VRAM, PSO queue, commit headroom', () => {
  const parsed = parseTelemetryContent(rustSnapshotJson(runtimeSnapshot()), 'telemetry.v1.json');
  assert.equal(parsed.schema, 'nohitch.telemetry.v1');
  assert.deepEqual(parsed.frametimesMs, [50]);
  assert.equal(parsed.peakVramMiB, 7900);
  assert.equal(parsed.shaderQueueMaxDepth, 12);
  assert.equal(parsed.psoInFlightMax, 6);
  // commit_avail_mib is free headroom, never commit used.
  assert.equal(parsed.peakCommitMiB, null);
  assert.equal(parsed.minCommitAvailMiB, 1024);
  assert.deepEqual(parsed.runtimeWarnings, ['commit_low', 'pso_backlog']);
  assert.deepEqual(parsed.runtimeSummary, {
    snapshots: 1,
    frames: 100,
    avgFps: 58.5,
    low1Fps: 20,
    low01Fps: 20,
    targetMs: 16.667,
    p95JitterMs: 1.25,
    droppedSamples: 3,
  });

  // A snapshot taken before any frame: a clear error, not a silent pass.
  assert.throws(
    () => parseTelemetryContent(rustSnapshotJson(runtimeSnapshot(EMPTY_SNAPSHOT)), 'telemetry.v1.json'),
    /zero valid positive frametime samples\. The Runtime snapshot holds no frame yet/
  );

  const metrics = computeMetrics(parsed);
  assert.equal(metrics.frameCount, 1);
  assert.equal(metrics.peakCommitMiB, null);
  assert.equal(metrics.minCommitAvailMiB, 1024);
  assert.equal(metrics.psoInFlightMax, 6);
});

test('13. A JSONL sequence of Runtime snapshots yields one frame time per new sample, in order', () => {
  const frameTimesUs = [16_600, 16_700, 33_400, 16_650, 16_640];
  const lines = frameTimesUs.map((ft, i) =>
    rustSnapshotJson(
      runtimeSnapshot(
        { taken_us: 1_000_000 * (i + 1), frames: 10 * (i + 1), dropped_samples: i },
        {
          frame: 10 * (i + 1) - 1,
          timestamp_us: 1_000_000 * (i + 1),
          frame_time_us: ft,
          pso_queue: i === 2 ? 40 : 1,
          pso_in_flight: i === 2 ? 8 : 0,
          vram_used_mib: 6000 + i * 100,
          commit_avail_mib: 9000 - i * 1000,
          warnings: i === 2 ? ['pso_backlog', 'compile_saturated'] : [],
          warning_bits: i === 2 ? 0b1100 : 0,
        }
      )
    )
  );
  // A reader that copied the file twice without a new frame in between.
  lines.splice(3, 0, lines[2]);
  // A snapshot taken before any frame came in.
  lines.unshift(rustSnapshotJson(runtimeSnapshot(EMPTY_SNAPSHOT)));

  const parsed = parseTelemetryContent(`${lines.join('\n')}\n`, 'telemetry.v1.jsonl');
  assert.equal(parsed.format, 'jsonl');
  assert.deepEqual(parsed.frametimesMs, [16.6, 16.7, 33.4, 16.65, 16.64]);
  assert.equal(parsed.filtering.duplicateSnapshots, 1);
  assert.equal(parsed.filtering.malformedFrames, 0);
  assert.equal(parsed.shaderQueueMaxDepth, 40);
  assert.equal(parsed.psoInFlightMax, 8);
  assert.equal(parsed.peakVramMiB, 6400);
  assert.equal(parsed.peakCommitMiB, null);
  assert.equal(parsed.minCommitAvailMiB, 5000);
  assert.deepEqual(parsed.runtimeWarnings, ['pso_backlog', 'compile_saturated']);
  assert.equal(parsed.runtimeSummary.snapshots, 7);
  assert.equal(parsed.runtimeSummary.frames, 50);
  assert.equal(parsed.runtimeSummary.droppedSamples, 4);
});

test('14. CLI --capture reads the Runtime state-dir file and a JSONL of snapshots (exit 0, not 2)', () => {
  const dir = makeTempDir();
  try {
    const single = path.join(dir, 'telemetry.v1.json');
    fs.writeFileSync(single, rustSnapshotJson(runtimeSnapshot()), 'utf8');
    const r1 = runHarnessCli(['--capture', single]);
    assert.equal(r1.status, 0, r1.stderr);
    const rep1 = JSON.parse(r1.stdout);
    assert.equal(rep1.capture.metrics.frameCount, 1);
    assert.equal(rep1.capture.metrics.minCommitAvailMiB, 1024);
    assert.equal(rep1.capture.metrics.peakCommitMiB, null);
    assert.equal(rep1.capture.runtimeSummary.low1Fps, 20);

    const seq = path.join(dir, 'telemetry.v1.jsonl');
    const lines = [16_000, 17_000, 18_000].map((ft, i) =>
      rustSnapshotJson(runtimeSnapshot({}, { frame: i, timestamp_us: (i + 1) * 1000, frame_time_us: ft }))
    );
    fs.writeFileSync(seq, `${lines.join('\n')}\n`, 'utf8');
    const md = path.join(dir, 'score.md');
    const r2 = runHarnessCli(['--capture', seq, '--md-out', md]);
    assert.equal(r2.status, 0, r2.stderr);
    const rep2 = JSON.parse(r2.stdout);
    assert.equal(rep2.capture.metrics.frameCount, 3);
    const text = fs.readFileSync(md, 'utf8');
    assert.match(text, /Min Free Commit \| 1024 MiB/);
    assert.match(text, /Runtime 1% Low FPS \| 20 FPS/);

    // --max-commit-mb never mistakes free headroom for commit used.
    const r3 = runHarnessCli(['--capture', single, '--max-commit-mb', '2048']);
    const rep3 = JSON.parse(r3.stdout);
    const gate = rep3.gates.find((g) => g.id === 'peakCommitMiB');
    assert.equal(gate.candidate, null);
    // No commit-used figure means the budget cannot be shown to hold: a failed gate.
    assert.equal(gate.passed, false);
    assert.equal(rep3.verdict, 'FAIL');
    assert.equal(r3.status, 1, r3.stderr);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('15. Comparing two Runtime snapshots gates on the Runtime\'s own 1% and 0.1% lows, not on one frame each', () => {
  const dir = makeTempDir();
  try {
    const base = path.join(dir, 'baseline-telemetry.v1.json');
    const worse = path.join(dir, 'candidate-telemetry.v1.json');
    const same = path.join(dir, 'same-telemetry.v1.json');
    fs.writeFileSync(base, rustSnapshotJson(runtimeSnapshot({ low_1pct_fps: 58, low_01pct_fps: 55 })), 'utf8');
    fs.writeFileSync(worse, rustSnapshotJson(runtimeSnapshot({ low_1pct_fps: 19, low_01pct_fps: 6 })), 'utf8');
    fs.writeFileSync(same, rustSnapshotJson(runtimeSnapshot({ low_1pct_fps: 58, low_01pct_fps: 55 })), 'utf8');

    const bad = runHarnessCli(['--baseline', base, '--candidate', worse]);
    assert.equal(bad.status, 1, bad.stderr);
    const badRep = JSON.parse(bad.stdout);
    const low1 = badRep.gates.find((g) => g.id === 'low1Fps');
    assert.equal(low1.passed, false);
    assert.equal(low1.baseline, 58);
    assert.equal(low1.candidate, 19);
    assert.match(low1.detail, /Runtime/);
    assert.equal(badRep.gates.find((g) => g.id === 'low01Fps').passed, false);

    // The scorecard shows the same lows the gate judged, next to the delta it computed.
    const md = formatMarkdownScorecard(badRep);
    const row1 = md.split('\n').find((l) => l.startsWith('| 1% Low FPS'));
    const row01 = md.split('\n').find((l) => l.startsWith('| 0.1% Low FPS'));
    assert.match(row1, /Runtime/);
    assert.match(row1, /\| 58(\.0+)? FPS \| 19(\.0+)? FPS \|/);
    assert.match(row01, /\| 55(\.0+)? FPS \| 6(\.0+)? FPS \|/);

    // A long capture against a Runtime snapshot: each column names its own source.
    const longBase = path.join(dir, 'long-baseline.jsonl');
    fs.writeFileSync(longBase, buildJsonlCapture('nohitch.telemetry.v1', Array(300).fill(16.67)), 'utf8');
    const mixed = runHarnessCli(['--baseline', longBase, '--candidate', worse]);
    const mixedRow = formatMarkdownScorecard(JSON.parse(mixed.stdout)).split('\n').find((l) => l.startsWith('| 1% Low FPS'));
    assert.doesNotMatch(mixedRow, /^\| 1% Low FPS \(the Runtime's own\)/);
    assert.match(mixedRow, /FPS \(CapFrameX integral\) \| 19(\.0+)? FPS \(the Runtime's own\) \|/);

    const ok = runHarnessCli(['--baseline', base, '--candidate', same]);
    assert.equal(ok.status, 0, ok.stderr);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// A JSONL of Runtime snapshots: `count` distinct samples of `ft` microseconds,
// with `stallAt` samples of 80 ms, all under one Runtime summary.
function snapshotSeries(count, { ft = 16_670, stallAt = [], low1 = 50, low01 = 40 } = {}) {
  const lines = [];
  for (let i = 0; i < count; i += 1) {
    const frameTime = stallAt.includes(i) ? 80_000 : ft;
    lines.push(
      rustSnapshotJson(
        runtimeSnapshot(
          { low_1pct_fps: low1, low_01pct_fps: low01, frames: 1000 + i },
          { frame: i, timestamp_us: (i + 1) * 20_000, frame_time_us: frameTime }
        )
      )
    );
  }
  return `${lines.join('\n')}\n`;
}

test('16. Both captures use one low estimator: 99 and 100 snapshot samples of one run do not flip the source', () => {
  const base = parseTelemetryContent(snapshotSeries(99), 'base.jsonl');
  const cand = parseTelemetryContent(snapshotSeries(100), 'cand.jsonl');
  const report = compareCaptures(base, cand);
  assert.equal(report.lows.baseline.source, report.lows.candidate.source);
  assert.equal(report.lows.baseline.source, 'runtime');
  assert.equal(report.gates.find((g) => g.id === 'low1Fps').passed, true);
  assert.equal(report.gates.find((g) => g.id === 'low01Fps').passed, true);
  assert.equal(report.verdict, 'PASS');
});

test('17. Stalls seen only in sampled Runtime snapshots are reported but never decide the verdict', () => {
  // Under and over the 100-frame line: one sampled 80 ms frame decides neither the stall
  // gate nor (through the sampled frame times) the low-FPS gates.
  for (const count of [99, 120]) {
    const base = parseTelemetryContent(snapshotSeries(count), 'base.jsonl');
    const cand = parseTelemetryContent(snapshotSeries(count, { stallAt: [40] }), 'cand.jsonl');
    const report = compareCaptures(base, cand);
    const stall = report.gates.find((g) => g.id === 'stallCount');
    assert.equal(stall.candidate, 1, String(count));
    assert.equal(stall.judged, false);
    assert.match(stall.detail, /not judged/i);
    assert.equal(report.lows.candidate.source, 'runtime');
    assert.equal(report.verdict, 'PASS', String(count));
    assert.match(formatMarkdownScorecard(report), /\| NOT JUDGED \|/);
  }

  // Complete frame captures still gate on stalls.
  const fullBase = parseTelemetryContent(buildJsonlCapture('nohitch.telemetry.v1', Array(200).fill(16.67)), 'b.jsonl');
  const fullCand = parseTelemetryContent(
    buildJsonlCapture('nohitch.telemetry.v1', [...Array(199).fill(16.67), 80]),
    'c.jsonl'
  );
  const full = compareCaptures(fullBase, fullCand);
  assert.equal(full.gates.find((g) => g.id === 'stallCount').passed, false);
  assert.equal(full.verdict, 'FAIL');
});

test('18. Single-capture mode rejects comparison-only gates instead of silently ignoring them', () => {
  const dir = makeTempDir();
  try {
    const cap = path.join(dir, 'run.jsonl');
    fs.writeFileSync(cap, buildJsonlCapture('nohitch.telemetry.v1', [...Array(150).fill(16.67), 75]), 'utf8');
    for (const flag of [['--max-new-stalls', '0'], ['--max-low1-drop-pct', '2'], ['--max-low01-drop-pct', '3']]) {
      const r = runHarnessCli(['--capture', cap, ...flag]);
      assert.equal(r.status, 2, flag[0]);
      assert.match(r.stderr, new RegExp(`${flag[0]} compares two captures`));
    }
    const ok = runHarnessCli(['--capture', cap, '--max-commit-mb', '99999']);
    assert.equal(ok.status, 0, ok.stderr);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('19. --md-out never overwrites an input capture, under any spelling of its path', () => {
  const dir = makeTempDir();
  try {
    const cap = path.join(dir, 'run.jsonl');
    const other = path.join(dir, 'other.jsonl');
    const text = buildJsonlCapture('nohitch.telemetry.v1', Array(150).fill(16.67));
    fs.writeFileSync(cap, text, 'utf8');
    fs.writeFileSync(other, text, 'utf8');
    const aliases = [cap, path.join(dir, '.', 'sub', '..', 'run.jsonl')];
    if (process.platform === 'win32') aliases.push(cap.toUpperCase());
    for (const out of aliases) {
      const r = runHarnessCli(['--capture', cap, '--md-out', out]);
      assert.equal(r.status, 2, out);
      assert.match(r.stderr, /--md-out .*input capture/);
      assert.equal(fs.readFileSync(cap, 'utf8'), text, 'capture untouched');
    }
    const r2 = runHarnessCli(['--baseline', cap, '--candidate', other, '--md-out', other]);
    assert.equal(r2.status, 2);
    assert.equal(fs.readFileSync(other, 'utf8'), text);
    // A hard link is another name for the same file (same device and inode).
    const link = path.join(dir, 'link-to-run.jsonl');
    fs.linkSync(cap, link);
    const r3 = runHarnessCli(['--capture', cap, '--md-out', link]);
    assert.equal(r3.status, 2, r3.stderr);
    assert.equal(fs.readFileSync(cap, 'utf8'), text, 'capture untouched through its hard link');
    // A separate report path still works.
    const md = path.join(dir, 'score.md');
    assert.equal(runHarnessCli(['--capture', cap, '--md-out', md]).status, 0);
    assert.ok(fs.existsSync(md));

    // A symlink/junction + ".." output path must be checked natively BEFORE lexical
    // path.resolve collapses "link/.." away.
    const subDir = path.join(dir, 'sub');
    const deepDir = path.join(subDir, 'deep');
    fs.mkdirSync(deepDir, { recursive: true });
    const nestedCap = path.join(subDir, 'nested.jsonl');
    fs.writeFileSync(nestedCap, text, 'utf8');
    const linkDir = path.join(dir, 'link');
    try {
      fs.symlinkSync(deepDir, linkDir, process.platform === 'win32' ? 'junction' : 'dir');
      // Direct symlink/junction alias (no "..") works on every OS.
      const subLink = path.join(dir, 'sub-link');
      fs.symlinkSync(subDir, subLink, process.platform === 'win32' ? 'junction' : 'dir');
      const viaSubLink = path.join(subLink, 'nested.jsonl');
      const rLink = runHarnessCli(['--capture', nestedCap, '--md-out', viaSubLink]);
      assert.equal(rLink.status, 2, rLink.stderr);
      assert.equal(fs.readFileSync(nestedCap, 'utf8'), text, 'capture untouched through dir link');

      // On POSIX, the OS resolves link/.. through the symlink to sub/nested.jsonl.
      if (process.platform !== 'win32') {
        const rawDotDot = `${dir}/link/../nested.jsonl`;
        const rDotDot = runHarnessCli(['--capture', nestedCap, '--md-out', rawDotDot]);
        assert.equal(rDotDot.status, 2, rDotDot.stderr);
        assert.equal(fs.readFileSync(nestedCap, 'utf8'), text, 'capture untouched through symlink + ..');
      }
    } catch (err) {
      if (err?.code !== 'EPERM' && err?.code !== 'EACCES') throw err;
    }

    // Verify isSameFile passes the raw un-normalized arguments to native realpathSync and statSync
    // before falling back to lexical path.resolve (covers POSIX symlink + ".." semantics on all OSes).
    const rawOut = `${dir}${path.sep}link${path.sep}..${path.sep}nested.jsonl`;
    const seenRealpath = [];
    const seenStat = [];
    const mockOps = {
      realpathSync: {
        native(p) {
          seenRealpath.push(p);
          if (p === rawOut) return nestedCap;
          if (p === nestedCap) return nestedCap;
          const e = new Error('ENOENT');
          e.code = 'ENOENT';
          throw e;
        },
      },
      statSync(p) {
        seenStat.push(p);
        const e = new Error('ENOENT');
        e.code = 'ENOENT';
        throw e;
      },
    };
    assert.equal(isSameFile(rawOut, nestedCap, mockOps), true);
    assert.equal(seenRealpath[0], rawOut, 'realpathSync.native must receive the raw symlink/.. path');

    // Same check when realpathSync differs (hard link behind symlink + "..") and statSync decides.
    const seenStat2 = [];
    const mockStatOps = {
      realpathSync: {
        native(p) {
          return p === rawOut ? `${dir}/other-name` : nestedCap;
        },
      },
      statSync(p) {
        seenStat2.push(p);
        if (p === rawOut || p === nestedCap) return { dev: 7n, ino: 42n };
        const e = new Error('ENOENT');
        e.code = 'ENOENT';
        throw e;
      },
    };
    assert.equal(isSameFile(rawOut, nestedCap, mockStatOps), true);
    assert.equal(seenStat2[0], rawOut, 'statSync must receive the raw symlink/.. path');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('20. The parser reads the bytes the Rust writer produced (app/tests/fixtures/runtime, pinned by runtime_fixtures.rs)', () => {
  const fixtures = path.join(__dirname, '..', 'app', 'tests', 'fixtures', 'runtime');
  const withFrame = fs.readFileSync(path.join(fixtures, 'telemetry-frame-with-warnings.json'), 'utf8');
  const parsed = parseTelemetryContent(withFrame, 'telemetry-frame-with-warnings.json');
  assert.deepEqual(parsed.frametimesMs, [8.4]);
  assert.equal(parsed.peakVramMiB, 6100);
  assert.equal(parsed.minCommitAvailMiB, 9000);
  assert.equal(parsed.shaderQueueMaxDepth, 3);
  assert.equal(parsed.psoInFlightMax, 2);
  assert.deepEqual(parsed.runtimeWarnings, ['commit_low', 'pso_backlog', 'frame_gen_stuck']);
  assert.equal(parsed.runtimeSummary.frames, 300);
  assert.equal(parsed.runtimeSummary.low1Fps, 50);
  assert.equal(parsed.runtimeSummary.low01Fps, 40);

  // The JavaScript stand-in used by the tests above writes the same fields in the
  // same order as the Rust writer, so a rename on either side fails here.
  const rust = JSON.parse(withFrame);
  const js = JSON.parse(rustSnapshotJson(runtimeSnapshot()));
  assert.deepEqual(Object.keys(js), Object.keys(rust));
  assert.deepEqual(Object.keys(js.last), Object.keys(rust.last));

  const empty = fs.readFileSync(path.join(fixtures, 'telemetry-no-frames-yet.json'), 'utf8');
  assert.throws(() => parseTelemetryContent(empty, 'telemetry-no-frames-yet.json'), /holds no frame yet/);
  assert.deepEqual(Object.keys(JSON.parse(rustSnapshotJson(runtimeSnapshot(EMPTY_SNAPSHOT)))), Object.keys(JSON.parse(empty)));
});
