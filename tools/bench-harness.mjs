#!/usr/bin/env node
/**
 * NoHitch Automated Telemetry Benchmark & Regression Gate
 *
 * Clean-room, zero-dependency Node.js CLI and library for analyzing
 * `nohitch.telemetry.v1` (and legacy `kerosene.telemetry.v1`) JSON/JSONL
 * frame-pacing telemetry captures and enforcing performance regression gates.
 *
 * It reads the Runtime's own state-dir file, `telemetry.v1.json` (one
 * snapshot from crates/larp-core/src/telemetry.rs `TelemetrySnapshot::to_json`,
 * with the newest sample in `last`), and JSONL sequences of those snapshots:
 * one frame time per new `last` sample, `commit_avail_mib` as free commit
 * headroom (never as commit used), `pso_queue` / `pso_in_flight` as the
 * pipeline queue.
 */

import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

export const TOOL_NAME = 'nohitch-bench-harness';
export const TOOL_VERSION = '1.0.0';

export const SUPPORTED_SCHEMAS = Object.freeze(
  new Set(['nohitch.telemetry.v1', 'kerosene.telemetry.v1'])
);

export const LEGACY_SCHEMA = 'kerosene.telemetry.v1';

export const DEFAULT_THRESHOLDS = Object.freeze({
  maxLow1DropPct: 2,
  maxLow01DropPct: 3,
  maxCommitMb: null,
  maxNewStalls: 0,
  stallThresholdMs: 50,
});

const FLOAT_EPSILON = 1e-9;
/** Fewer frames than this make a 1% low one frame's time, not a percentile. */
const MIN_FRAMES_FOR_LOW1 = 100;
const BYTES_PER_MIB = 1024 * 1024;

function isFiniteNonNegative(value) {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0;
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function round(value, digits = 3) {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return null;
  }
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
}

function extractSchemaFromObject(obj) {
  if (!isPlainObject(obj)) return null;
  const candidates = [
    obj.schema,
    obj.schema_version,
    obj.schemaVersion,
    obj.format,
    isPlainObject(obj.meta) ? obj.meta.schema : undefined,
    isPlainObject(obj.meta) ? obj.meta.schema_version : undefined,
    isPlainObject(obj.header) ? obj.header.schema : undefined,
  ];
  for (const candidate of candidates) {
    if (typeof candidate === 'string' && candidate.trim().length > 0) {
      return candidate.trim();
    }
  }
  return null;
}

function isNonFrameEventType(record) {
  const kind = record.type ?? record.event ?? record.kind;
  if (typeof kind !== 'string') return false;
  const normalized = kind.toLowerCase();
  return (
    normalized === 'header' ||
    normalized === 'meta' ||
    normalized === 'metadata' ||
    normalized === 'session_start' ||
    normalized === 'session_end' ||
    normalized === 'summary' ||
    normalized === 'marker'
  );
}

/**
 * Extract frametime in milliseconds from a single telemetry record.
 * Returns:
 *   { status: 'absent' }              - record has no frametime field
 *   { status: 'valid', ms: number }   - valid positive finite frametime in ms
 *   { status: 'non_positive' }        - finite numeric frametime <= 0
 *   { status: 'malformed' }           - frametime field present but invalid
 */
function extractFrametime(record) {
  const msCandidates = [
    ['frametime_ms', record.frametime_ms],
    ['frame_time_ms', record.frame_time_ms],
    ['frametimeMs', record.frametimeMs],
    ['frameTimeMs', record.frameTimeMs],
    ['frame_ms', record.frame_ms],
    ['dt_ms', record.dt_ms],
    ['frame.frametime_ms', isPlainObject(record.frame) ? record.frame.frametime_ms : undefined],
    ['timing.frametime_ms', isPlainObject(record.timing) ? record.timing.frametime_ms : undefined],
  ];

  for (const [, raw] of msCandidates) {
    if (raw !== undefined) {
      if (typeof raw !== 'number' || !Number.isFinite(raw)) {
        return { status: 'malformed' };
      }
      if (raw <= 0) {
        return { status: 'non_positive' };
      }
      return { status: 'valid', ms: raw };
    }
  }

  const usCandidates = [
    record.frametime_us,
    record.frame_time_us,
    record.frametimeUs,
    record.frameTimeUs,
  ];
  for (const raw of usCandidates) {
    if (raw !== undefined) {
      if (typeof raw !== 'number' || !Number.isFinite(raw)) {
        return { status: 'malformed' };
      }
      if (raw <= 0) {
        return { status: 'non_positive' };
      }
      return { status: 'valid', ms: raw / 1000 };
    }
  }

  const nsCandidates = [
    record.frametime_ns,
    record.frame_time_ns,
    record.frametimeNs,
    record.frameTimeNs,
  ];
  for (const raw of nsCandidates) {
    if (raw !== undefined) {
      if (typeof raw !== 'number' || !Number.isFinite(raw)) {
        return { status: 'malformed' };
      }
      if (raw <= 0) {
        return { status: 'non_positive' };
      }
      return { status: 'valid', ms: raw / 1_000_000 };
    }
  }

  return { status: 'absent' };
}

function extractVramMiB(record) {
  const mibCandidates = [
    record.vram_mib,
    record.vramMiB,
    record.vram_mb,
    record.vramMb,
    record.vram_used_mib,
    record.vramUsedMiB,
    record.gpu_vram_mib,
    record.peak_vram_mib,
    isPlainObject(record.memory) ? record.memory.vram_mib : undefined,
    isPlainObject(record.memory) ? record.memory.vramMiB : undefined,
    isPlainObject(record.memory) ? record.memory.vram_mb : undefined,
    isPlainObject(record.gpu) ? record.gpu.vram_mib : undefined,
  ];
  for (const value of mibCandidates) {
    if (isFiniteNonNegative(value)) return value;
  }

  const byteCandidates = [
    record.vram_bytes,
    record.vramBytes,
    record.vram_used_bytes,
    isPlainObject(record.memory) ? record.memory.vram_bytes : undefined,
    isPlainObject(record.gpu) ? record.gpu.vram_bytes : undefined,
  ];
  for (const value of byteCandidates) {
    if (isFiniteNonNegative(value)) return value / BYTES_PER_MIB;
  }
  return null;
}

function extractCommitMiB(record) {
  const mibCandidates = [
    record.commit_mib,
    record.commitMiB,
    record.commit_mb,
    record.commitMb,
    record.commit_used_mib,
    record.commitUsedMiB,
    record.mem_commit_mib,
    record.private_commit_mib,
    record.peak_commit_mib,
    isPlainObject(record.memory) ? record.memory.commit_mib : undefined,
    isPlainObject(record.memory) ? record.memory.commitMiB : undefined,
    isPlainObject(record.memory) ? record.memory.commit_mb : undefined,
    isPlainObject(record.process) ? record.process.commit_mib : undefined,
  ];
  for (const value of mibCandidates) {
    if (isFiniteNonNegative(value)) return value;
  }

  const byteCandidates = [
    record.commit_bytes,
    record.commitBytes,
    record.commit_used_bytes,
    isPlainObject(record.memory) ? record.memory.commit_bytes : undefined,
    isPlainObject(record.process) ? record.process.commit_bytes : undefined,
  ];
  for (const value of byteCandidates) {
    if (isFiniteNonNegative(value)) return value / BYTES_PER_MIB;
  }
  return null;
}

// Free commit headroom (the Runtime's `commit_avail_mib`): what is left, the
// opposite of commit used, so it never feeds peakCommitMiB.
function extractCommitAvailMiB(record) {
  const candidates = [record.commit_avail_mib, record.commitAvailMiB];
  for (const value of candidates) {
    if (isFiniteNonNegative(value)) return value;
  }
  return null;
}

function extractPsoInFlight(record) {
  const candidates = [record.pso_in_flight, record.psoInFlight];
  for (const value of candidates) {
    if (isFiniteNonNegative(value)) return value;
  }
  return null;
}

/**
 * A `nohitch.telemetry.v1` snapshot as the Runtime writes it
 * (crates/larp-core/src/telemetry.rs `TelemetrySnapshot::to_json`): a summary
 * with an integer `frames` count and the newest sample in `last` (or null).
 */
export function isRuntimeSnapshot(record) {
  return (
    isPlainObject(record) &&
    extractSchemaFromObject(record) === 'nohitch.telemetry.v1' &&
    typeof record.frames === 'number' &&
    Object.prototype.hasOwnProperty.call(record, 'last') &&
    (record.last === null || isPlainObject(record.last))
  );
}

function finiteOrNull(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function extractShaderQueueDepth(record) {
  const candidates = [
    record.pso_queue,
    record.shader_queue_depth,
    record.shaderQueueDepth,
    record.shader_queue,
    record.shaderQueue,
    record.shader_pending,
    record.shaderPending,
    record.pso_queue_depth,
    record.psoQueueDepth,
    record.max_shader_queue_depth,
    isPlainObject(record.shader) ? record.shader.queue_depth : undefined,
    isPlainObject(record.shaders) ? record.shaders.queue_depth : undefined,
    isPlainObject(record.shaders) ? record.shaders.queueDepth : undefined,
    isPlainObject(record.pipeline) ? record.pipeline.shader_queue_depth : undefined,
  ];
  for (const value of candidates) {
    if (isFiniteNonNegative(value)) return value;
  }
  return null;
}

/**
 * Parse raw JSON or JSONL telemetry content into normalized frames and counters.
 */
export function parseTelemetryContent(text, sourceName = '<memory>') {
  if (typeof text !== 'string' || text.trim().length === 0) {
    throw new Error(`Telemetry capture "${sourceName}" is empty.`);
  }

  const trimmed = text.replace(/^\uFEFF/, '').trim();
  const schemasFound = new Set();
  const records = [];
  let malformedLines = 0;
  let format = 'jsonl';

  // Try parsing as a single JSON document first (object or array).
  let parsedSingle = null;
  let singleJsonOk = false;
  if (trimmed.startsWith('{') || trimmed.startsWith('[')) {
    try {
      parsedSingle = JSON.parse(trimmed);
      singleJsonOk = true;
    } catch {
      singleJsonOk = false;
    }
  }

  if (singleJsonOk) {
    format = 'json';
    if (Array.isArray(parsedSingle)) {
      for (const item of parsedSingle) {
        if (isPlainObject(item)) {
          const s = extractSchemaFromObject(item);
          if (s) schemasFound.add(s);
          records.push(item);
        } else {
          malformedLines += 1;
        }
      }
    } else if (isPlainObject(parsedSingle)) {
      const topSchema = extractSchemaFromObject(parsedSingle);
      if (topSchema) schemasFound.add(topSchema);

      const arrayField = isRuntimeSnapshot(parsedSingle)
        ? null
        : parsedSingle.frames ??
          parsedSingle.samples ??
          parsedSingle.records ??
          parsedSingle.events;

      if (Array.isArray(arrayField)) {
        // Also collect any top-level summary/telemetry fields without treating as a frame
        records.push({
          type: 'header',
          vram_mib: extractVramMiB(parsedSingle) ?? undefined,
          commit_mib: extractCommitMiB(parsedSingle) ?? undefined,
          shader_queue_depth: extractShaderQueueDepth(parsedSingle) ?? undefined,
        });
        for (const item of arrayField) {
          if (isPlainObject(item)) {
            const s = extractSchemaFromObject(item);
            if (s) schemasFound.add(s);
            records.push(item);
          } else {
            malformedLines += 1;
          }
        }
      } else {
        // Single JSON object line representing one telemetry record
        records.push(parsedSingle);
      }
    } else {
      throw new Error(`Telemetry capture "${sourceName}" must be a JSON object, array, or JSONL stream.`);
    }
  } else {
    // Parse as JSONL (newline-delimited JSON)
    const lines = trimmed.split(/\r?\n/);
    for (const rawLine of lines) {
      const line = rawLine.trim();
      if (line.length === 0) continue;
      try {
        const parsed = JSON.parse(line);
        if (!isPlainObject(parsed)) {
          malformedLines += 1;
          continue;
        }
        const s = extractSchemaFromObject(parsed);
        if (s) schemasFound.add(s);
        records.push(parsed);
      } catch {
        malformedLines += 1;
      }
    }
  }

  // Validate schema
  if (schemasFound.size === 0) {
    throw new Error(
      `Telemetry capture "${sourceName}" is missing a recognized schema header (expected one of: ${[
        ...SUPPORTED_SCHEMAS,
      ].join(', ')}).`
    );
  }

  for (const s of schemasFound) {
    if (!SUPPORTED_SCHEMAS.has(s)) {
      throw new Error(
        `Unsupported telemetry schema "${s}" in "${sourceName}" (supported: ${[
          ...SUPPORTED_SCHEMAS,
        ].join(', ')}).`
      );
    }
  }

  const schema = schemasFound.has('nohitch.telemetry.v1')
    ? 'nohitch.telemetry.v1'
    : [...schemasFound][0];

  const frametimesMs = [];
  let peakVramMiB = null;
  let peakCommitMiB = null;
  let minCommitAvailMiB = null;
  let shaderQueueMaxDepth = null;
  let psoInFlightMax = null;
  let zeroOrNegativeFrames = 0;
  let malformedFrames = 0;
  let nonFrameRecords = 0;
  let duplicateSnapshots = 0;
  let runtimeSummary = null;
  const runtimeWarnings = [];
  let previousLast = null;

  for (const rawRecord of records) {
    // A Runtime snapshot carries one sample, its newest, in `last`; its
    // summary figures are kept as they are (the newest snapshot's win).
    let record = rawRecord;
    if (isRuntimeSnapshot(rawRecord)) {
      runtimeSummary = {
        snapshots: (runtimeSummary?.snapshots ?? 0) + 1,
        frames: rawRecord.frames,
        avgFps: finiteOrNull(rawRecord.avg_fps),
        low1Fps: finiteOrNull(rawRecord.low_1pct_fps),
        low01Fps: finiteOrNull(rawRecord.low_01pct_fps),
        targetMs: finiteOrNull(rawRecord.target_ms),
        p95JitterMs: finiteOrNull(rawRecord.p95_jitter_ms),
        droppedSamples: finiteOrNull(rawRecord.dropped_samples),
      };
      const last = rawRecord.last;
      if (last === null) {
        nonFrameRecords += 1; // taken before any frame came in
        continue;
      }
      if (
        previousLast !== null &&
        last.frame === previousLast.frame &&
        last.timestamp_us === previousLast.timestamp_us
      ) {
        duplicateSnapshots += 1; // the same sample read twice
        continue;
      }
      previousLast = last;
      if (Array.isArray(last.warnings)) {
        for (const w of last.warnings) {
          if (typeof w === 'string' && !runtimeWarnings.includes(w)) runtimeWarnings.push(w);
        }
      }
      record = last;
    }

    const commitAvail = extractCommitAvailMiB(record);
    if (commitAvail !== null && (minCommitAvailMiB === null || commitAvail < minCommitAvailMiB)) {
      minCommitAvailMiB = commitAvail;
    }

    const inFlight = extractPsoInFlight(record);
    if (inFlight !== null && (psoInFlightMax === null || inFlight > psoInFlightMax)) {
      psoInFlightMax = inFlight;
    }

    const vram = extractVramMiB(record);
    if (vram !== null && (peakVramMiB === null || vram > peakVramMiB)) {
      peakVramMiB = vram;
    }

    const commit = extractCommitMiB(record);
    if (commit !== null && (peakCommitMiB === null || commit > peakCommitMiB)) {
      peakCommitMiB = commit;
    }

    const shaderDepth = extractShaderQueueDepth(record);
    if (
      shaderDepth !== null &&
      (shaderQueueMaxDepth === null || shaderDepth > shaderQueueMaxDepth)
    ) {
      shaderQueueMaxDepth = shaderDepth;
    }

    const ft = extractFrametime(record);
    if (ft.status === 'valid') {
      frametimesMs.push(ft.ms);
    } else if (ft.status === 'non_positive') {
      zeroOrNegativeFrames += 1;
    } else if (ft.status === 'malformed') {
      malformedFrames += 1;
    } else if (isNonFrameEventType(record)) {
      nonFrameRecords += 1;
    } else if (
      vram !== null ||
      commit !== null ||
      shaderDepth !== null ||
      commitAvail !== null ||
      inFlight !== null
    ) {
      // Telemetry side-channel sample (e.g. memory/shader sample without frametime)
      nonFrameRecords += 1;
    } else if (extractSchemaFromObject(record) !== null) {
      nonFrameRecords += 1;
    } else {
      malformedFrames += 1;
    }
  }

  if (frametimesMs.length === 0) {
    const hint = runtimeSummary
      ? ' The Runtime snapshot holds no frame yet ("last": null); capture again after frames ran.'
      : '';
    throw new Error(
      `Telemetry capture "${sourceName}" contains zero valid positive frametime samples.${hint}`
    );
  }

  return {
    file: path.basename(sourceName),
    format,
    schema,
    legacySchema: schema === LEGACY_SCHEMA,
    frametimesMs,
    peakVramMiB,
    peakCommitMiB,
    minCommitAvailMiB,
    shaderQueueMaxDepth,
    psoInFlightMax,
    runtimeSummary,
    runtimeWarnings,
    filtering: {
      validFrames: frametimesMs.length,
      zeroOrNegativeFrames,
      malformedFrames,
      malformedLines,
      nonFrameRecords,
      duplicateSnapshots,
      totalFiltered: zeroOrNegativeFrames + malformedFrames + malformedLines,
    },
  };
}

export function loadTelemetryFile(filePath) {
  const raw = fs.readFileSync(filePath, 'utf8');
  return parseTelemetryContent(raw, path.basename(filePath));
}

/**
 * CapFrameX time-weighted integral low FPS.
 * Sort frametimes descending; find the first single frame where cumulative
 * frametime reaches `pct`% of total capture time, then return `1000 / frame_ms`.
 */
export function computeCapFrameXIntegralLow(sortedDesc, totalTimeMs, pct) {
  if (!Array.isArray(sortedDesc) || sortedDesc.length === 0 || totalTimeMs <= 0) {
    return { frametimeMs: 0, fps: 0 };
  }
  const targetMs = totalTimeMs * (pct / 100);
  let cumulativeMs = 0;
  for (let i = 0; i < sortedDesc.length; i += 1) {
    const ft = sortedDesc[i];
    cumulativeMs += ft;
    if (cumulativeMs + FLOAT_EPSILON >= targetMs) {
      return {
        frametimeMs: ft,
        fps: 1000 / ft,
      };
    }
  }
  const last = sortedDesc[sortedDesc.length - 1];
  return {
    frametimeMs: last,
    fps: 1000 / last,
  };
}

/**
 * Compute all NoHitch benchmark metrics from a parsed capture.
 */
export function computeMetrics(parsedCapture, options = {}) {
  const stallThresholdMs =
    options.stallThresholdMs ?? DEFAULT_THRESHOLDS.stallThresholdMs;
  const frames = parsedCapture.frametimesMs;
  const n = frames.length;

  let totalTimeMs = 0;
  let stallCount = 0;
  for (let i = 0; i < n; i += 1) {
    const ft = frames[i];
    totalTimeMs += ft;
    if (ft > stallThresholdMs) {
      stallCount += 1;
    }
  }

  const meanFrametimeMs = totalTimeMs / n;
  const meanFps = 1000 / meanFrametimeMs;

  const sortedAsc = Float64Array.from(frames).sort();
  const medianFrametimeMs =
    n % 2 === 1
      ? sortedAsc[(n - 1) / 2]
      : (sortedAsc[n / 2 - 1] + sortedAsc[n / 2]) / 2;

  const sortedDesc = Array.from(sortedAsc).reverse();
  const low1 = computeCapFrameXIntegralLow(sortedDesc, totalTimeMs, 1);
  const low01 = computeCapFrameXIntegralLow(sortedDesc, totalTimeMs, 0.1);

  // Consecutive frame-to-frame absolute pacing delta P95 (chronological order)
  let p95PacingJitterMs = 0;
  if (n >= 2) {
    const deltas = new Float64Array(n - 1);
    for (let i = 1; i < n; i += 1) {
      deltas[i - 1] = Math.abs(frames[i] - frames[i - 1]);
    }
    deltas.sort();
    const p95Index = Math.min(
      deltas.length - 1,
      Math.max(0, Math.ceil(0.95 * deltas.length) - 1)
    );
    p95PacingJitterMs = deltas[p95Index];
  }

  return {
    frameCount: n,
    totalTimeMs: round(totalTimeMs, 4),
    meanFps: round(meanFps, 3),
    meanFrametimeMs: round(meanFrametimeMs, 4),
    medianFrametimeMs: round(medianFrametimeMs, 4),
    low1Fps: round(low1.fps, 3),
    low1FrametimeMs: round(low1.frametimeMs, 4),
    low01Fps: round(low01.fps, 3),
    low01FrametimeMs: round(low01.frametimeMs, 4),
    p95PacingJitterMs: round(p95PacingJitterMs, 4),
    maxFrametimeMs: round(sortedDesc[0], 4),
    stallThresholdMs,
    stallCount,
    peakVramMiB:
      parsedCapture.peakVramMiB === null ? null : round(parsedCapture.peakVramMiB, 2),
    peakCommitMiB:
      parsedCapture.peakCommitMiB === null ? null : round(parsedCapture.peakCommitMiB, 2),
    minCommitAvailMiB:
      parsedCapture.minCommitAvailMiB == null ? null : round(parsedCapture.minCommitAvailMiB, 2),
    shaderQueueMaxDepth:
      parsedCapture.shaderQueueMaxDepth === null
        ? null
        : Math.round(parsedCapture.shaderQueueMaxDepth),
    psoInFlightMax:
      parsedCapture.psoInFlightMax == null ? null : Math.round(parsedCapture.psoInFlightMax),
    _exact: {
      meanFps,
      low1Fps: low1.fps,
      low01Fps: low01.fps,
      peakCommitMiB: parsedCapture.peakCommitMiB,
    },
  };
}

function stripExact(metrics) {
  const { _exact, ...publicMetrics } = metrics;
  return publicMetrics;
}

// A capture's own fields for a report; the Runtime's summary only when it
// came from Runtime snapshots.
function captureReport(parsed, metrics) {
  const out = {
    file: parsed.file,
    format: parsed.format,
    schema: parsed.schema,
    legacySchema: parsed.legacySchema,
    metrics: stripExact(metrics),
    filtering: parsed.filtering,
  };
  if (parsed.runtimeSummary) {
    out.runtimeSummary = parsed.runtimeSummary;
    out.runtimeWarnings = parsed.runtimeWarnings ?? [];
  }
  return out;
}

function missingCommitDetail(parsed, budget, where) {
  const base = `Peak Commit MiB telemetry missing${where}; cannot verify budget <= ${budget} MiB.`;
  return parsed.minCommitAvailMiB == null
    ? base
    : `${base} This capture reports free commit headroom (commit_avail_mib, lowest ${round(
        parsed.minCommitAvailMiB,
        2
      )} MiB), not commit used.`;
}

function computeDelta(baseVal, candVal) {
  if (baseVal === null || candVal === null) {
    return { delta: null, deltaPct: null };
  }
  const delta = candVal - baseVal;
  const deltaPct = baseVal !== 0 ? (delta / baseVal) * 100 : null;
  return {
    delta: round(delta, 4),
    deltaPct: deltaPct === null ? null : round(deltaPct, 3),
  };
}

/**
 * Evaluate a single telemetry capture (enforces --max-commit-mb if provided).
 */
export function evaluateSingleCapture(parsedCapture, thresholds = {}) {
  const merged = { ...DEFAULT_THRESHOLDS, ...thresholds };
  const metrics = computeMetrics(parsedCapture, {
    stallThresholdMs: merged.stallThresholdMs,
  });

  const gates = [];
  if (merged.maxCommitMb !== null && merged.maxCommitMb !== undefined) {
    const commit = metrics._exact.peakCommitMiB;
    if (commit === null) {
      gates.push({
        id: 'peakCommitMiB',
        metric: 'Peak Commit MiB',
        passed: false,
        candidate: null,
        limit: `<= ${merged.maxCommitMb} MiB`,
        detail: missingCommitDetail(parsedCapture, merged.maxCommitMb, ''),
      });
    } else {
      const passed = commit <= merged.maxCommitMb + FLOAT_EPSILON;
      gates.push({
        id: 'peakCommitMiB',
        metric: 'Peak Commit MiB',
        passed,
        candidate: round(commit, 2),
        limit: `<= ${merged.maxCommitMb} MiB`,
        detail: passed
          ? `Peak Commit ${round(commit, 2)} MiB is within budget (<= ${merged.maxCommitMb} MiB).`
          : `Peak Commit ${round(commit, 2)} MiB exceeded budget (${merged.maxCommitMb} MiB) by ${round(
              commit - merged.maxCommitMb,
              2
            )} MiB.`,
      });
    }
  }

  const failures = gates.filter((g) => !g.passed);

  return {
    tool: TOOL_NAME,
    version: TOOL_VERSION,
    mode: 'single',
    verdict: failures.length === 0 ? 'PASS' : 'FAIL',
    thresholds: merged,
    capture: captureReport(parsedCapture, metrics),
    gates,
    failures,
  };
}

/**
 * Compare baseline vs candidate captures and evaluate all regression gates.
 */
export function compareCaptures(baselineParsed, candidateParsed, thresholds = {}) {
  const merged = { ...DEFAULT_THRESHOLDS, ...thresholds };
  const baseMetrics = computeMetrics(baselineParsed, {
    stallThresholdMs: merged.stallThresholdMs,
  });
  const candMetrics = computeMetrics(candidateParsed, {
    stallThresholdMs: merged.stallThresholdMs,
  });

  // A 1% low needs at least 100 frames. A Runtime snapshot carries only its newest frame,
  // but also the Runtime's own lows over its whole window: those are judged instead.
  // When both captures carry the Runtime's lows, both use them at any sample count: snapshot
  // frame times are samples, not every frame, and 99 and 100 samples of one run must never
  // be judged by two estimators.
  const hasRuntimeLows = (parsed) => {
    const rs = parsed.runtimeSummary;
    return Boolean(rs && rs.low1Fps !== null && rs.low01Fps !== null);
  };
  const bothRuntime = hasRuntimeLows(baselineParsed) && hasRuntimeLows(candidateParsed);
  const lowsOf = (parsed, metrics) => {
    const rs = parsed.runtimeSummary;
    if (hasRuntimeLows(parsed) && (bothRuntime || metrics.frameCount < MIN_FRAMES_FOR_LOW1)) {
      return { low1: rs.low1Fps, low01: rs.low01Fps, shown1: rs.low1Fps, shown01: rs.low01Fps, runtime: true };
    }
    return {
      low1: metrics._exact.low1Fps,
      low01: metrics._exact.low01Fps,
      shown1: metrics.low1Fps,
      shown01: metrics.low01Fps,
      runtime: false,
    };
  };
  const baseLows = lowsOf(baselineParsed, baseMetrics);
  const candLows = lowsOf(candidateParsed, candMetrics);
  const lowsNote =
    baseLows.runtime || candLows.runtime
      ? ` (the Runtime's own figures: a capture with under ${MIN_FRAMES_FOR_LOW1} frames is too short for a 1% low)`
      : '';

  const baseLow1 = baseLows.low1;
  const candLow1 = candLows.low1;
  const low1DropPct = baseLow1 > 0 ? ((baseLow1 - candLow1) / baseLow1) * 100 : 0;
  const low1Passed = low1DropPct <= merged.maxLow1DropPct + FLOAT_EPSILON;

  const baseLow01 = baseLows.low01;
  const candLow01 = candLows.low01;
  const low01DropPct = baseLow01 > 0 ? ((baseLow01 - candLow01) / baseLow01) * 100 : 0;
  const low01Passed = low01DropPct <= merged.maxLow01DropPct + FLOAT_EPSILON;

  const newStalls = candMetrics.stallCount - baseMetrics.stallCount;
  // Runtime snapshots are samples of the newest frame, not every frame: a stall between two
  // samples is never seen, so a sampled count cannot decide the verdict either way.
  const stallsJudged = !baselineParsed.runtimeSummary && !candidateParsed.runtimeSummary;
  const stallsPassed = !stallsJudged || newStalls <= merged.maxNewStalls;

  const gates = [
    {
      id: 'low1Fps',
      metric: '1% Low FPS',
      passed: low1Passed,
      baseline: baseLows.shown1,
      candidate: candLows.shown1,
      deltaPct: round(-low1DropPct, 3),
      limit: `drop <= ${merged.maxLow1DropPct}%`,
      detail:
        (low1Passed
          ? `1% Low FPS ${candLows.shown1} vs baseline ${baseLows.shown1} (${
              low1DropPct <= 0
                ? `+${round(-low1DropPct, 2)}%`
                : `-${round(low1DropPct, 2)}%`
            }, limit -${merged.maxLow1DropPct}%).`
          : `1% Low FPS regressed by ${round(low1DropPct, 2)}% (${baseLows.shown1} -> ${
              candLows.shown1
            } FPS), exceeding max allowed drop of ${merged.maxLow1DropPct}%.`) + lowsNote,
    },
    {
      id: 'low01Fps',
      metric: '0.1% Low FPS',
      passed: low01Passed,
      baseline: baseLows.shown01,
      candidate: candLows.shown01,
      deltaPct: round(-low01DropPct, 3),
      limit: `drop <= ${merged.maxLow01DropPct}%`,
      detail:
        (low01Passed
          ? `0.1% Low FPS ${candLows.shown01} vs baseline ${baseLows.shown01} (${
              low01DropPct <= 0
                ? `+${round(-low01DropPct, 2)}%`
                : `-${round(low01DropPct, 2)}%`
            }, limit -${merged.maxLow01DropPct}%).`
          : `0.1% Low FPS regressed by ${round(low01DropPct, 2)}% (${baseLows.shown01} -> ${
              candLows.shown01
            } FPS), exceeding max allowed drop of ${merged.maxLow01DropPct}%.`) + lowsNote,
    },
    {
      id: 'stallCount',
      metric: `Stall Count (>${merged.stallThresholdMs} ms)`,
      passed: stallsPassed,
      judged: stallsJudged,
      baseline: baseMetrics.stallCount,
      candidate: candMetrics.stallCount,
      delta: newStalls,
      limit: `new stalls <= ${merged.maxNewStalls}`,
      detail: !stallsJudged
        ? `Not judged: a Runtime snapshot capture samples one frame per snapshot, so stalls between samples are missed (sampled counts ${baseMetrics.stallCount} -> ${candMetrics.stallCount}).`
        : stallsPassed
        ? `Stall count ${candMetrics.stallCount} vs baseline ${baseMetrics.stallCount} (delta ${
            newStalls >= 0 ? `+${newStalls}` : newStalls
          }, limit <= +${merged.maxNewStalls}).`
        : `Stall count (>${merged.stallThresholdMs} ms) increased by +${newStalls} (${baseMetrics.stallCount} -> ${candMetrics.stallCount}), exceeding limit of +${merged.maxNewStalls}.`,
    },
  ];

  if (merged.maxCommitMb !== null && merged.maxCommitMb !== undefined) {
    const candCommit = candMetrics._exact.peakCommitMiB;
    if (candCommit === null) {
      gates.push({
        id: 'peakCommitMiB',
        metric: 'Peak Commit MiB',
        passed: false,
        baseline: baseMetrics.peakCommitMiB,
        candidate: null,
        limit: `<= ${merged.maxCommitMb} MiB`,
        detail: missingCommitDetail(candidateParsed, merged.maxCommitMb, ' in candidate'),
      });
    } else {
      const commitPassed = candCommit <= merged.maxCommitMb + FLOAT_EPSILON;
      gates.push({
        id: 'peakCommitMiB',
        metric: 'Peak Commit MiB',
        passed: commitPassed,
        baseline: baseMetrics.peakCommitMiB,
        candidate: candMetrics.peakCommitMiB,
        limit: `<= ${merged.maxCommitMb} MiB`,
        detail: commitPassed
          ? `Peak Commit ${candMetrics.peakCommitMiB} MiB is within budget (<= ${merged.maxCommitMb} MiB).`
          : `Peak Commit ${candMetrics.peakCommitMiB} MiB exceeded budget (${merged.maxCommitMb} MiB) by ${round(
              candCommit - merged.maxCommitMb,
              2
            )} MiB.`,
      });
    }
  }

  const failures = gates.filter((g) => !g.passed);

  const deltas = {
    meanFps: computeDelta(baseMetrics._exact.meanFps, candMetrics._exact.meanFps),
    low1Fps: computeDelta(baseLow1, candLow1),
    low01Fps: computeDelta(baseLow01, candLow01),
    medianFrametimeMs: computeDelta(
      baseMetrics.medianFrametimeMs,
      candMetrics.medianFrametimeMs
    ),
    p95PacingJitterMs: computeDelta(
      baseMetrics.p95PacingJitterMs,
      candMetrics.p95PacingJitterMs
    ),
    stallCount: { delta: newStalls },
    peakVramMiB: computeDelta(baseMetrics.peakVramMiB, candMetrics.peakVramMiB),
    peakCommitMiB: computeDelta(baseMetrics.peakCommitMiB, candMetrics.peakCommitMiB),
    minCommitAvailMiB: computeDelta(baseMetrics.minCommitAvailMiB, candMetrics.minCommitAvailMiB),
    shaderQueueMaxDepth: computeDelta(
      baseMetrics.shaderQueueMaxDepth,
      candMetrics.shaderQueueMaxDepth
    ),
    psoInFlightMax: computeDelta(baseMetrics.psoInFlightMax, candMetrics.psoInFlightMax),
  };

  return {
    tool: TOOL_NAME,
    version: TOOL_VERSION,
    mode: 'compare',
    verdict: failures.length === 0 ? 'PASS' : 'FAIL',
    thresholds: merged,
    baseline: captureReport(baselineParsed, baseMetrics),
    candidate: captureReport(candidateParsed, candMetrics),
    deltas,
    // The lows the gates judged: the Runtime's own figures when a capture was too short.
    lows: {
      baseline: { source: baseLows.runtime ? 'runtime' : 'capframex', low1Fps: baseLows.shown1, low01Fps: baseLows.shown01 },
      candidate: { source: candLows.runtime ? 'runtime' : 'capframex', low1Fps: candLows.shown1, low01Fps: candLows.shown01 },
    },
    gates,
    failures,
  };
}

function fmtVal(value, unit = '') {
  if (value === null || value === undefined) return 'N/A';
  return unit ? `${value} ${unit}` : `${value}`;
}

function fmtDelta(deltaObj, unit = '') {
  if (!deltaObj || deltaObj.delta === null || deltaObj.delta === undefined) {
    return 'N/A';
  }
  const sign = deltaObj.delta > 0 ? '+' : '';
  const suffix = unit ? ` ${unit}` : '';
  if (deltaObj.deltaPct !== null && deltaObj.deltaPct !== undefined) {
    const pctSign = deltaObj.deltaPct > 0 ? '+' : '';
    return `${sign}${deltaObj.delta}${suffix} (${pctSign}${deltaObj.deltaPct}%)`;
  }
  return `${sign}${deltaObj.delta}${suffix}`;
}

/**
 * Format a comparison or single-capture report as a Markdown scorecard.
 */
export function formatMarkdownScorecard(report) {
  const lines = [];
  lines.push(`# NoHitch Telemetry Benchmark Scorecard — ${report.verdict}`);
  lines.push('');

  if (report.mode === 'single') {
    const c = report.capture;
    const m = c.metrics;
    lines.push(`- **Mode:** Single capture`);
    lines.push(`- **Capture:** \`${c.file}\` (\`${c.schema}\`${c.legacySchema ? ' — legacy' : ''})`);
    lines.push(`- **Valid Frames:** ${m.frameCount} (filtered: ${c.filtering.totalFiltered})`);
    lines.push('');
    lines.push('| Metric | Value |');
    lines.push('| --- | ---: |');
    lines.push(`| Mean FPS | ${fmtVal(m.meanFps, 'FPS')} |`);
    lines.push(`| 1% Low FPS (CapFrameX integral) | ${fmtVal(m.low1Fps, 'FPS')} |`);
    lines.push(`| 0.1% Low FPS (CapFrameX integral) | ${fmtVal(m.low01Fps, 'FPS')} |`);
    lines.push(`| Median Frametime | ${fmtVal(m.medianFrametimeMs, 'ms')} |`);
    lines.push(`| P95 Pacing Jitter | ${fmtVal(m.p95PacingJitterMs, 'ms')} |`);
    lines.push(`| Stall Count (>${m.stallThresholdMs} ms) | ${fmtVal(m.stallCount)} |`);
    lines.push(`| Peak VRAM | ${fmtVal(m.peakVramMiB, 'MiB')} |`);
    lines.push(`| Peak Commit | ${fmtVal(m.peakCommitMiB, 'MiB')} |`);
    lines.push(`| Min Free Commit | ${fmtVal(m.minCommitAvailMiB, 'MiB')} |`);
    lines.push(`| Shader Queue Max Depth | ${fmtVal(m.shaderQueueMaxDepth)} |`);
    lines.push(`| PSO In Flight Max | ${fmtVal(m.psoInFlightMax)} |`);
    const rs = c.runtimeSummary;
    if (rs) {
      lines.push(`| Runtime Frames | ${fmtVal(rs.frames)} |`);
      lines.push(`| Runtime Avg FPS | ${fmtVal(rs.avgFps, 'FPS')} |`);
      lines.push(`| Runtime 1% Low FPS | ${fmtVal(rs.low1Fps, 'FPS')} |`);
      lines.push(`| Runtime 0.1% Low FPS | ${fmtVal(rs.low01Fps, 'FPS')} |`);
      lines.push(`| Runtime P95 Jitter | ${fmtVal(rs.p95JitterMs, 'ms')} |`);
      lines.push(`| Runtime Dropped Samples | ${fmtVal(rs.droppedSamples)} |`);
      lines.push(
        `| Runtime Warnings | ${c.runtimeWarnings && c.runtimeWarnings.length ? c.runtimeWarnings.join(', ') : 'none'} |`
      );
    }
  } else {
    const b = report.baseline;
    const c = report.candidate;
    const bm = b.metrics;
    const cm = c.metrics;
    const d = report.deltas;
    lines.push(`- **Mode:** Baseline vs Candidate comparison`);
    lines.push(`- **Baseline:** \`${b.file}\` (\`${b.schema}\`${b.legacySchema ? ' — legacy' : ''}, ${bm.frameCount} frames)`);
    lines.push(`- **Candidate:** \`${c.file}\` (\`${c.schema}\`${c.legacySchema ? ' — legacy' : ''}, ${cm.frameCount} frames)`);
    lines.push('');
    lines.push('| Metric | Baseline | Candidate | Delta |');
    lines.push('| --- | ---: | ---: | ---: |');
    lines.push(`| Mean FPS | ${fmtVal(bm.meanFps, 'FPS')} | ${fmtVal(cm.meanFps, 'FPS')} | ${fmtDelta(d.meanFps, 'FPS')} |`);
    // Show the lows the gates judged, so each row's values match its delta.
    const lows = report.lows ?? {
      baseline: { source: 'capframex', low1Fps: bm.low1Fps, low01Fps: bm.low01Fps },
      candidate: { source: 'capframex', low1Fps: cm.low1Fps, low01Fps: cm.low01Fps },
    };
    const sourceWords = (s) => (s === 'runtime' ? "the Runtime's own" : 'CapFrameX integral');
    // One source: named once in the metric. Mixed: each value names its own.
    const mixed = lows.baseline.source !== lows.candidate.source;
    const lowsLabel = mixed ? '' : ` (${sourceWords(lows.baseline.source)})`;
    const cell = (side, key) =>
      fmtVal(side[key], 'FPS') + (mixed ? ` (${sourceWords(side.source)})` : '');
    lines.push(`| 1% Low FPS${lowsLabel} | ${cell(lows.baseline, 'low1Fps')} | ${cell(lows.candidate, 'low1Fps')} | ${fmtDelta(d.low1Fps, 'FPS')} |`);
    lines.push(`| 0.1% Low FPS${lowsLabel} | ${cell(lows.baseline, 'low01Fps')} | ${cell(lows.candidate, 'low01Fps')} | ${fmtDelta(d.low01Fps, 'FPS')} |`);
    lines.push(`| Median Frametime | ${fmtVal(bm.medianFrametimeMs, 'ms')} | ${fmtVal(cm.medianFrametimeMs, 'ms')} | ${fmtDelta(d.medianFrametimeMs, 'ms')} |`);
    lines.push(`| P95 Pacing Jitter | ${fmtVal(bm.p95PacingJitterMs, 'ms')} | ${fmtVal(cm.p95PacingJitterMs, 'ms')} | ${fmtDelta(d.p95PacingJitterMs, 'ms')} |`);
    lines.push(`| Stall Count (>${bm.stallThresholdMs} ms) | ${fmtVal(bm.stallCount)} | ${fmtVal(cm.stallCount)} | ${fmtDelta(d.stallCount)} |`);
    lines.push(`| Peak VRAM | ${fmtVal(bm.peakVramMiB, 'MiB')} | ${fmtVal(cm.peakVramMiB, 'MiB')} | ${fmtDelta(d.peakVramMiB, 'MiB')} |`);
    lines.push(`| Peak Commit | ${fmtVal(bm.peakCommitMiB, 'MiB')} | ${fmtVal(cm.peakCommitMiB, 'MiB')} | ${fmtDelta(d.peakCommitMiB, 'MiB')} |`);
    lines.push(`| Min Free Commit | ${fmtVal(bm.minCommitAvailMiB, 'MiB')} | ${fmtVal(cm.minCommitAvailMiB, 'MiB')} | ${fmtDelta(d.minCommitAvailMiB, 'MiB')} |`);
    lines.push(`| Shader Queue Max Depth | ${fmtVal(bm.shaderQueueMaxDepth)} | ${fmtVal(cm.shaderQueueMaxDepth)} | ${fmtDelta(d.shaderQueueMaxDepth)} |`);
    lines.push(`| PSO In Flight Max | ${fmtVal(bm.psoInFlightMax)} | ${fmtVal(cm.psoInFlightMax)} | ${fmtDelta(d.psoInFlightMax)} |`);
  }

  if (report.gates.length > 0) {
    lines.push('');
    lines.push('## Regression Gates');
    lines.push('');
    lines.push('| Gate | Status | Limit | Details |');
    lines.push('| --- | :---: | --- | --- |');
    for (const gate of report.gates) {
      lines.push(
        `| ${gate.metric} (\`${gate.id}\`) | ${
          gate.judged === false ? 'NOT JUDGED' : gate.passed ? 'PASS' : 'FAIL'
        } | ${gate.limit} | ${gate.detail} |`
      );
    }
  }

  lines.push('');
  return lines.join('\n');
}

function parseFiniteNumberArg(flag, raw) {
  if (raw === undefined || raw === null || raw === '') {
    throw new Error(`Missing numeric value for ${flag}.`);
  }
  const num = Number(raw);
  if (!Number.isFinite(num) || num < 0) {
    throw new Error(`Invalid non-negative number for ${flag}: "${raw}".`);
  }
  return num;
}

export function parseCliArgs(argv) {
  const args = {
    capture: null,
    baseline: null,
    candidate: null,
    mdOut: null,
    help: false,
    thresholds: { ...DEFAULT_THRESHOLDS },
    // Gates that only exist when two captures are compared, in the order given.
    compareOnlyFlags: [],
  };

  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    const nextValue = () => {
      if (i + 1 >= argv.length) {
        throw new Error(`Missing value for option ${token}.`);
      }
      i += 1;
      return argv[i];
    };

    switch (token) {
      case '-h':
      case '--help':
        args.help = true;
        break;
      case '--capture':
        args.capture = nextValue();
        break;
      case '--baseline':
        args.baseline = nextValue();
        break;
      case '--candidate':
        args.candidate = nextValue();
        break;
      case '--md-out':
        args.mdOut = nextValue();
        break;
      case '--max-low1-drop-pct':
        args.thresholds.maxLow1DropPct = parseFiniteNumberArg(token, nextValue());
        args.compareOnlyFlags.push(token);
        break;
      case '--max-low01-drop-pct':
        args.thresholds.maxLow01DropPct = parseFiniteNumberArg(token, nextValue());
        args.compareOnlyFlags.push(token);
        break;
      case '--max-commit-mb':
      case '--max-commit-mib':
        args.thresholds.maxCommitMb = parseFiniteNumberArg(token, nextValue());
        break;
      case '--max-new-stalls':
        args.thresholds.maxNewStalls = Math.floor(
          parseFiniteNumberArg(token, nextValue())
        );
        args.compareOnlyFlags.push(token);
        break;
      case '--stall-threshold-ms':
        args.thresholds.stallThresholdMs = parseFiniteNumberArg(token, nextValue());
        break;
      default:
        throw new Error(`Unknown CLI argument: "${token}". Use --help for usage.`);
    }
  }

  return args;
}

export function getUsageText() {
  return [
    `Usage:`,
    `  node bench-harness.mjs --capture <file> [--max-commit-mb <MiB>] [--md-out <file>]`,
    `  node bench-harness.mjs --baseline <file> --candidate <file> [options]`,
    ``,
    `Options:`,
    `  --capture <file>            Analyze a single telemetry JSON/JSONL file`,
    `  --baseline <file>           Baseline telemetry JSON/JSONL file`,
    `  --candidate <file>          Candidate telemetry JSON/JSONL file`,
    `  --max-low1-drop-pct <num>   Max 1% low FPS drop percentage (default: 2)`,
    `  --max-low01-drop-pct <num>  Max 0.1% low FPS drop percentage (default: 3)`,
    `  --max-commit-mb <num>       Max allowed Peak Commit memory in MiB`,
    `  --max-new-stalls <int>      Max new stall spikes over baseline (default: 0)`,
    `  --stall-threshold-ms <num>  Stall threshold in ms (default: 50)`,
    `  --md-out <file>             Write Markdown scorecard to path`,
    `  -h, --help                  Show this help text`,
    ``,
    `Exit codes: 0 = PASS, 1 = Regression FAIL, 2 = CLI/Input error`,
  ].join('\n');
}

// True when two paths name one file: when both exist, the same OS-resolved real path or
// the same device and inode (checked on the raw paths BEFORE lexical path.resolve collapses
// symlink + ".." segments), falling back to lexical resolution (case-insensitive on Windows).
export function isSameFile(a, b, ops = fs) {
  const fold = (p) => (process.platform === 'win32' ? p.toLowerCase() : p);
  try {
    if (fold(ops.realpathSync.native(a)) === fold(ops.realpathSync.native(b))) return true;
  } catch {
    // Fall through to stat / lexical check.
  }
  try {
    const sa = ops.statSync(a, { bigint: true });
    const sb = ops.statSync(b, { bigint: true });
    if (sa.ino !== 0n && sa.dev === sb.dev && sa.ino === sb.ino) return true;
  } catch {
    // Fall through to lexical check.
  }
  return fold(path.resolve(a)) === fold(path.resolve(b));
}

export function runCli(argv, io = { stdout: process.stdout, stderr: process.stderr }) {
  try {
    const parsed = parseCliArgs(argv);
    if (parsed.help) {
      io.stdout.write(`${getUsageText()}\n`);
      return 0;
    }

    const hasSingle = Boolean(parsed.capture);
    const hasPair = Boolean(parsed.baseline || parsed.candidate);

    if (hasSingle && hasPair) {
      throw new Error('Specify either --capture OR --baseline/--candidate, not both.');
    }
    if (!hasSingle && (!parsed.baseline || !parsed.candidate)) {
      throw new Error(
        'Provide either --capture <file> or both --baseline <file> and --candidate <file>.'
      );
    }
    if (hasSingle && parsed.compareOnlyFlags.length > 0) {
      const flag = parsed.compareOnlyFlags[0];
      throw new Error(
        `${flag} compares two captures; it has no effect with --capture. Use --baseline and --candidate.`
      );
    }
    if (parsed.mdOut) {
      const inputs = hasSingle ? [parsed.capture] : [parsed.baseline, parsed.candidate];
      for (const input of inputs) {
        if (isSameFile(parsed.mdOut, input)) {
          throw new Error(`--md-out "${parsed.mdOut}" is an input capture; choose another file for the scorecard.`);
        }
      }
    }

    let report;
    if (hasSingle) {
      const cap = loadTelemetryFile(parsed.capture);
      report = evaluateSingleCapture(cap, parsed.thresholds);
    } else {
      const base = loadTelemetryFile(parsed.baseline);
      const cand = loadTelemetryFile(parsed.candidate);
      report = compareCaptures(base, cand, parsed.thresholds);
    }

    if (parsed.mdOut) {
      const md = formatMarkdownScorecard(report);
      const parentDir = path.dirname(path.resolve(parsed.mdOut));
      fs.mkdirSync(parentDir, { recursive: true });
      fs.writeFileSync(parsed.mdOut, md, 'utf8');
    }

    io.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
    return report.verdict === 'PASS' ? 0 : 1;
  } catch (err) {
    io.stderr.write(`Error: ${err instanceof Error ? err.message : String(err)}\n`);
    return 2;
  }
}

const isMainModule =
  process.argv[1] !== undefined &&
  import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isMainModule) {
  process.exitCode = runCli(process.argv.slice(2));
}
