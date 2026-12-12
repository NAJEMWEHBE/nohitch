#!/usr/bin/env node
/**
 * parse-fps-log.mjs: parses NoHitch Runtime stderr logs for FPS, frame timeline,
 * heap-pass unwatched copies, lock-free view hit/miss stats, DLSS frame generation,
 * present interval gaps, and Reflex sleep telemetry.
 *
 * Usage:
 *   node tools/parse-fps-log.mjs <log-file> [--min-draws 1000] [--json] [--md-out <path>]
 *   node tools/parse-fps-log.mjs --compare <baseline.log> <candidate.log> [--min-draws 1000] [--threshold 3] [--json] [--md-out <path>]
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ANSI_RE = /\u001b\[[0-9;]*[A-Za-z]/g;

const FPS_LINE_RE =
  /(\d+(?:\.\d+)?)\s+fps,\s+(\d+(?:\.\d+)?)\s+ms\/frame\s+\((\d+(?:\.\d+)?)\s+ms\s+preparing:\s+copies\s+(\d+(?:\.\d+)?)\s+ms\s+(\d+(?:\.\d+)?)\s+MB;\s+(\d+(?:\.\d+)?)\s+ms\s+on\s+the\s+GPU;\s+(\d+(?:\.\d+)?)\s+ms\s+copying\s+back\s+(\d+(?:\.\d+)?)\s+MB\),\s+(\d+(?:\.\d+)?)\s+draws\/frame/;

const TIMELINE_HEAD_RE =
  /frame timeline \(([^,]+),\s*(\d+)\s+frames,\s*(\d+(?:\.\d+)?)\s+ms\/frame\):\s*(.+)$/;

const TIMELINE_FIELDS = [
  'title_record',
  'translation',
  'descriptors',
  'barriers',
  'submission',
  'present_pacing',
  'fence_wait',
  'pipeline_wait',
  'unknown',
  'record_wall',
  'serial_wall',
  'overlap',
  'cpu_sum',
];

const PRESENT_INTERVALS_RE =
  /times between presents over (\d+) frames:\s+shortest (\d+(?:\.\d+)?) ms,\s+median (\d+(?:\.\d+)?),\s+95th percentile (\d+(?:\.\d+)?),\s+99th (\d+(?:\.\d+)?),\s+longest (\d+(?:\.\d+)?)/;

const PRESENT_STEP_RE =
  /change from one to the next:\s+median (\d+(?:\.\d+)?) ms,\s+95th percentile (\d+(?:\.\d+)?),\s+largest (\d+(?:\.\d+)?)/;

const REFLEX_LINE_RE =
  /Reflex since the last line:\s+(\d+)\s+sleeps before a game tick,\s+(\d+(?:\.\d+)?)\s+ms on average,\s+the longest\s+(\d+(?:\.\d+)?)\s+ms/;

const HEAP_TIMELINE_RE =
  /frame timeline:\s+heap pass\s+(\d+(?:\.\d+)?)\s+passes\/frame,\s+walk\s+(\d+(?:\.\d+)?)\s+ms\/frame,\s+(\d+(?:\.\d+)?)\s+views,\s+(\d+(?:\.\d+)?)\s+copies;\s+unwatched whole copies at submit\s+(\d+(?:\.\d+)?)\s+ms\/frame\s+(\d+(?:\.\d+)?)\s+MB\/frame\s+\((\d+(?:\.\d+)?)\s+copies\),\s+heap-pass share\s+(\d+(?:\.\d+)?)\s+ms\/frame\s+(\d+(?:\.\d+)?)\s+MB\/frame\s+\(asked\s+(\d+(?:\.\d+)?)\s+MB over\s+(\d+(?:\.\d+)?)\s+copies,\s+(\d+(?:\.\d+)?)\s+skipped by the 1\/frame gate\)/;

const LOCKFREE_STATS_RE =
  /frame timeline:\s+lockfree views per frame:\s+made fast\s+(\d+(?:\.\d+)?)\s+hits\s*\/\s*(\d+(?:\.\d+)?)\s+misses\s+\((\d+(?:\.\d+)?)%\s+hit\);\s+VIEWS cache\s+(\d+(?:\.\d+)?)\s+hits\s*\/\s*(\d+(?:\.\d+)?)\s+misses\s+\((\d+(?:\.\d+)?)%\s+hit\)/;

const HEAP_TIMELINE_FIELDS = [
  'passesPerFrame',
  'walkMs',
  'views',
  'copies',
  'unwatchedMs',
  'unwatchedMb',
  'unwatchedCopies',
  'heapShareMs',
  'heapShareMb',
  'askedMb',
  'askedCopies',
  'skippedByGate',
];

const LOCKFREE_STATS_FIELDS = [
  'madeHits',
  'madeMisses',
  'madeHitPct',
  'viewsHits',
  'viewsMisses',
  'viewsHitPct',
];

export function stripAnsi(text) {
  return String(text).replace(ANSI_RE, '');
}

function round(value, digits = 3) {
  if (value === null || value === undefined || Number.isNaN(value)) return null;
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
}

export function percentile(values, p) {
  if (!values || values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  if (sorted.length === 1) return sorted[0];
  const idx = (sorted.length - 1) * p;
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo);
}

function mean(values) {
  if (!values || values.length === 0) return null;
  let total = 0;
  for (const v of values) total += v;
  return total / values.length;
}

function distStats(values, full = false) {
  if (!values || values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const base = {
    median: round(percentile(sorted, 0.5)),
    mean: round(mean(sorted)),
  };
  if (!full) return base;
  return {
    ...base,
    p10: round(percentile(sorted, 0.1)),
    p90: round(percentile(sorted, 0.9)),
    min: round(sorted[0]),
    max: round(sorted[sorted.length - 1]),
  };
}

export function parseFpsLine(rawLine) {
  const line = stripAnsi(rawLine);
  const m = FPS_LINE_RE.exec(line);
  if (!m) return null;
  const fps = Number(m[1]);
  const msPerFrame = Number(m[2]);
  const preparingMs = Number(m[3]);
  const copyMs = Number(m[4]);
  const copyMb = Number(m[5]);
  const gpuWaitMs = Number(m[6]);
  const copyBackMs = Number(m[7]);
  const copyBackMb = Number(m[8]);
  const drawsPerFrame = Number(m[9]);
  const unattributedMs = round(msPerFrame - preparingMs - gpuWaitMs, 6);
  const usPerDraw = drawsPerFrame > 0 ? round((msPerFrame * 1000) / drawsPerFrame, 6) : null;
  return {
    fps,
    msPerFrame,
    preparingMs,
    copyMs,
    copyMb,
    gpuWaitMs,
    copyBackMs,
    copyBackMb,
    drawsPerFrame,
    unattributedMs,
    usPerDraw,
  };
}

export function parseTimelineLine(rawLine) {
  const line = stripAnsi(rawLine);
  const head = TIMELINE_HEAD_RE.exec(line);
  if (!head) return null;

  const kind = head[1].trim();
  const frames = Number(head[2]);
  const frameMs = Number(head[3]);
  const rest = head[4];

  const record = { kind, frames, frameMs };
  for (const field of TIMELINE_FIELDS) {
    const fm = new RegExp(`\\b${field}\\s+(-?\\d+(?:\\.\\d+)?)\\s+ms\\b`).exec(rest);
    if (!fm) return null;
    record[field] = Number(fm[1]);
  }

  const sumMatch = /\bsum\s+(-?\d+(?:\.\d+)?)\s+ms(?:\s*\((-?\d+(?:\.\d+)?)%\))?/.exec(rest);
  record.sum = sumMatch ? Number(sumMatch[1]) : null;
  record.sumPct = sumMatch && sumMatch[2] !== undefined ? Number(sumMatch[2]) : null;

  const clampedMatch = /\bclamped\s+(-?\d+(?:\.\d+)?)\s+ms\b/.exec(rest);
  record.clamped = clampedMatch ? Number(clampedMatch[1]) : 0;

  const recMatch = /\brec_threads\((\d+)\)/.exec(rest);
  record.recThreadsCount = recMatch ? Number(recMatch[1]) : null;

  return record;
}

export function parseDlssFgLine(rawLine) {
  const line = stripAnsi(rawLine);
  if (!/DLSS frame generation:\s*running\b/.test(line)) return null;

  const numField = (name) => {
    const m = new RegExp(`\\b${name}=(-?\\d+(?:\\.\\d+)?)\\b`).exec(line);
    return m ? Number(m[1]) : null;
  };

  const baseFps = numField('base_fps');
  const fgGeneratedFps = numField('fg_generated_fps');
  const shownFps = numField('shown_fps');
  if (baseFps === null && fgGeneratedFps === null && shownFps === null) return null;

  const presentedEach = numField('presented_each');
  const over100ms = numField('over_100ms');
  const vramWarnMatch = /\bvram_warn=(true|false)\b/.exec(line);
  const vramWarn = vramWarnMatch ? vramWarnMatch[1] === 'true' : null;

  let stateNote = null;
  const quotedNote = /\bstate_note="([^"]*)"/.exec(line);
  if (quotedNote) {
    stateNote = quotedNote[1];
  } else {
    const unquotedNote = /\bstate_note=(.+)$/.exec(line);
    if (unquotedNote) {
      const trimmed = unquotedNote[1].trim();
      if (trimmed) stateNote = trimmed;
    }
  }

  return {
    baseFps,
    fgGeneratedFps,
    shownFps,
    presentedEach,
    over100ms,
    vramWarn,
    stateNote,
  };
}

export function parsePresentIntervalsLine(rawLine) {
  const line = stripAnsi(rawLine);
  const m = PRESENT_INTERVALS_RE.exec(line);
  if (!m) return null;
  const step = PRESENT_STEP_RE.exec(line);
  return {
    frames: Number(m[1]),
    shortestMs: Number(m[2]),
    medianMs: Number(m[3]),
    p95Ms: Number(m[4]),
    p99Ms: Number(m[5]),
    longestMs: Number(m[6]),
    stepMedianMs: step ? Number(step[1]) : null,
    stepP95Ms: step ? Number(step[2]) : null,
    stepLargestMs: step ? Number(step[3]) : null,
  };
}

export function parseReflexLine(rawLine) {
  const line = stripAnsi(rawLine);
  const m = REFLEX_LINE_RE.exec(line);
  if (!m) return null;
  const refusedMatch = /\bcalls refused\s+(\d+)\b/.exec(line);
  return {
    sleeps: Number(m[1]),
    avgMs: Number(m[2]),
    longestMs: Number(m[3]),
    refused: refusedMatch ? Number(refusedMatch[1]) : 0,
  };
}

export function parseHeapTimelineLine(rawLine) {
  const line = stripAnsi(rawLine);
  const m = HEAP_TIMELINE_RE.exec(line);
  if (!m) return null;
  return {
    passesPerFrame: Number(m[1]),
    walkMs: Number(m[2]),
    views: Number(m[3]),
    copies: Number(m[4]),
    unwatchedMs: Number(m[5]),
    unwatchedMb: Number(m[6]),
    unwatchedCopies: Number(m[7]),
    heapShareMs: Number(m[8]),
    heapShareMb: Number(m[9]),
    askedMb: Number(m[10]),
    askedCopies: Number(m[11]),
    skippedByGate: Number(m[12]),
  };
}

export function parseLockfreeStatsLine(rawLine) {
  const line = stripAnsi(rawLine);
  const m = LOCKFREE_STATS_RE.exec(line);
  if (!m) return null;
  return {
    madeHits: Number(m[1]),
    madeMisses: Number(m[2]),
    madeHitPct: Number(m[3]),
    viewsHits: Number(m[4]),
    viewsMisses: Number(m[5]),
    viewsHitPct: Number(m[6]),
  };
}

export function parseFpsLog(text) {
  const lines = String(text || '').split(/\r?\n/);
  const fpsSamples = [];
  const timelineSamples = [];
  const heapTimelineSamples = [];
  const lockfreeStatsSamples = [];
  const dlssFgSamples = [];
  const presentIntervals = [];
  const reflexSamples = [];

  let lastDraws = null;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (!line) continue;

    const fps = parseFpsLine(line);
    if (fps) {
      lastDraws = fps.drawsPerFrame;
      fpsSamples.push({ ...fps, lineNumber: i + 1 });
      continue;
    }

    const timeline = parseTimelineLine(line);
    if (timeline) {
      timelineSamples.push({ ...timeline, contextDraws: lastDraws, lineNumber: i + 1 });
      continue;
    }

    const heapTimeline = parseHeapTimelineLine(line);
    if (heapTimeline) {
      heapTimelineSamples.push({ ...heapTimeline, contextDraws: lastDraws, lineNumber: i + 1 });
      continue;
    }

    const lockfreeStats = parseLockfreeStatsLine(line);
    if (lockfreeStats) {
      lockfreeStatsSamples.push({ ...lockfreeStats, contextDraws: lastDraws, lineNumber: i + 1 });
      continue;
    }

    const dlss = parseDlssFgLine(line);
    if (dlss) {
      dlssFgSamples.push({ ...dlss, contextDraws: lastDraws, lineNumber: i + 1 });
      continue;
    }

    const gap = parsePresentIntervalsLine(line);
    if (gap) {
      presentIntervals.push({ ...gap, contextDraws: lastDraws, lineNumber: i + 1 });
      continue;
    }

    const reflex = parseReflexLine(line);
    if (reflex) {
      reflexSamples.push({ ...reflex, contextDraws: lastDraws, lineNumber: i + 1 });
    }
  }

  return {
    totalLines: lines.length,
    fpsSamples,
    timelineSamples,
    heapTimelineSamples,
    lockfreeStatsSamples,
    dlssFgSamples,
    presentIntervals,
    reflexSamples,
  };
}

export function summarizeFpsLog(parsed, options = {}) {
  const minDraws = Number.isFinite(options.minDraws) ? options.minDraws : 1000;
  const hasFpsLines = parsed.fpsSamples.length > 0;
  const gameplay = parsed.fpsSamples.filter((s) => s.drawsPerFrame >= minDraws);
  const menuCount = parsed.fpsSamples.length - gameplay.length;

  const filterSecondary = (items) => {
    if (!hasFpsLines) return items;
    return items.filter((item) => item.contextDraws !== null && item.contextDraws >= minDraws);
  };

  // Timeline: prefer 5s windows (exclude exit/session rollups from 5s medians unless only rollups exist)
  const scopedTimelines = filterSecondary(parsed.timelineSamples);
  const fiveSecTimelines = scopedTimelines.filter((t) => t.kind !== 'exit' && t.kind !== 'session');
  const activeTimelines = fiveSecTimelines.length > 0 ? fiveSecTimelines : scopedTimelines;

  let timeline = null;
  if (activeTimelines.length > 0) {
    timeline = {
      count: activeTimelines.length,
      frameMs: round(percentile(activeTimelines.map((t) => t.frameMs), 0.5)),
    };
    for (const field of TIMELINE_FIELDS) {
      timeline[field] = round(percentile(activeTimelines.map((t) => t[field]), 0.5));
    }
    const sums = activeTimelines.map((t) => t.sum).filter((v) => v !== null);
    timeline.sum = sums.length > 0 ? round(percentile(sums, 0.5)) : null;
  }

  const activeDlss = filterSecondary(parsed.dlssFgSamples);
  let dlssFg = null;
  if (activeDlss.length > 0) {
    const baseVals = activeDlss.map((d) => d.baseFps).filter((v) => v !== null);
    const genVals = activeDlss.map((d) => d.fgGeneratedFps).filter((v) => v !== null);
    const shownVals = activeDlss.map((d) => d.shownFps).filter((v) => v !== null);
    const noteCounts = {};
    for (const d of activeDlss) {
      if (d.stateNote) noteCounts[d.stateNote] = (noteCounts[d.stateNote] || 0) + 1;
    }
    dlssFg = {
      count: activeDlss.length,
      baseFpsMedian: round(percentile(baseVals, 0.5)),
      fgGeneratedFpsMedian: round(percentile(genVals, 0.5)),
      shownFpsMedian: round(percentile(shownVals, 0.5)),
      stateNotes: noteCounts,
    };
  }

  const activeGaps = filterSecondary(parsed.presentIntervals);
  let presentGaps = null;
  if (activeGaps.length > 0) {
    presentGaps = {
      count: activeGaps.length,
      medianMs: round(percentile(activeGaps.map((g) => g.medianMs), 0.5)),
      p95Ms: round(percentile(activeGaps.map((g) => g.p95Ms), 0.5)),
      p99Ms: round(percentile(activeGaps.map((g) => g.p99Ms), 0.5)),
      longestGapMs: round(Math.max(...activeGaps.map((g) => g.longestMs))),
    };
  }

  const activeReflex = filterSecondary(parsed.reflexSamples);
  let reflex = null;
  if (activeReflex.length > 0) {
    reflex = {
      count: activeReflex.length,
      totalSleeps: activeReflex.reduce((acc, r) => acc + r.sleeps, 0),
      avgMsMedian: round(percentile(activeReflex.map((r) => r.avgMs), 0.5)),
      longestMsMax: round(Math.max(...activeReflex.map((r) => r.longestMs))),
      refusedTotal: activeReflex.reduce((acc, r) => acc + r.refused, 0),
    };
  }

  const activeHeapTimeline = filterSecondary(parsed.heapTimelineSamples || []);
  let heapTimeline = null;
  if (activeHeapTimeline.length > 0) {
    heapTimeline = { count: activeHeapTimeline.length };
    for (const field of HEAP_TIMELINE_FIELDS) {
      heapTimeline[field] = round(percentile(activeHeapTimeline.map((h) => h[field]), 0.5));
    }
  }

  const activeLockfree = filterSecondary(parsed.lockfreeStatsSamples || []);
  let lockfreeViews = null;
  if (activeLockfree.length > 0) {
    lockfreeViews = { count: activeLockfree.length };
    for (const field of LOCKFREE_STATS_FIELDS) {
      lockfreeViews[field] = round(percentile(activeLockfree.map((l) => l[field]), 0.5));
    }
  }

  const usPerDrawValues = gameplay.map((s) => s.usPerDraw).filter((v) => v !== null);

  return {
    minDraws,
    count: gameplay.length,
    menuCount,
    totalFpsSamples: parsed.fpsSamples.length,
    fps: distStats(gameplay.map((s) => s.fps), true),
    msPerFrame: distStats(gameplay.map((s) => s.msPerFrame), true),
    preparingMs: distStats(gameplay.map((s) => s.preparingMs), false),
    gpuWaitMs: distStats(gameplay.map((s) => s.gpuWaitMs), false),
    unattributedMs: distStats(gameplay.map((s) => s.unattributedMs), false),
    drawsPerFrame: distStats(gameplay.map((s) => s.drawsPerFrame), false),
    usPerDraw: distStats(usPerDrawValues, false),
    timeline,
    heapTimeline,
    lockfreeViews,
    dlssFg,
    presentGaps,
    reflex,
  };
}

function metricDelta(baseVal, candVal) {
  if (baseVal === null || baseVal === undefined || candVal === null || candVal === undefined) {
    return null;
  }
  const delta = round(candVal - baseVal);
  const deltaPct = baseVal !== 0 ? round(((candVal - baseVal) / baseVal) * 100, 2) : null;
  return { baseline: baseVal, candidate: candVal, delta, deltaPct };
}

function optionalMetricDelta(baseVal, candVal) {
  const hasBase = baseVal !== null && baseVal !== undefined;
  const hasCand = candVal !== null && candVal !== undefined;
  if (!hasBase && !hasCand) return null;
  if (hasBase && hasCand) return metricDelta(baseVal, candVal);
  return {
    baseline: hasBase ? baseVal : null,
    candidate: hasCand ? candVal : null,
    delta: null,
    deltaPct: null,
  };
}

export function compareFpsLogs(baseline, candidate, options = {}) {
  const thresholdPct = Number.isFinite(options.thresholdPct) ? options.thresholdPct : 3;

  if (!baseline.msPerFrame || !candidate.msPerFrame || baseline.count === 0 || candidate.count === 0) {
    return {
      verdict: 'NO_DATA',
      thresholdPct,
      deltaMs: null,
      deltaPct: null,
      fpsDelta: null,
      fpsDeltaPct: null,
      baseline,
      candidate,
      metrics: {},
      timelineDeltas: null,
      heapTimelineDeltas: null,
      lockfreeViewsDeltas: null,
    };
  }

  const baseMs = baseline.msPerFrame.median;
  const candMs = candidate.msPerFrame.median;
  const deltaMs = round(candMs - baseMs);
  const deltaPct = baseMs !== 0 ? round(((candMs - baseMs) / baseMs) * 100, 2) : 0;

  const baseFps = baseline.fps.median;
  const candFps = candidate.fps.median;
  const fpsDelta = round(candFps - baseFps);
  const fpsDeltaPct = baseFps !== 0 ? round(((candFps - baseFps) / baseFps) * 100, 2) : 0;

  let verdict = 'WITHIN_NOISE';
  if (deltaPct <= -thresholdPct) verdict = 'IMPROVED';
  else if (deltaPct >= thresholdPct) verdict = 'REGRESSED';

  let timelineDeltas = null;
  if (baseline.timeline && candidate.timeline) {
    timelineDeltas = {};
    for (const field of TIMELINE_FIELDS) {
      const b = baseline.timeline[field];
      const c = candidate.timeline[field];
      if (b !== null && c !== null) {
        timelineDeltas[field] = {
          baseline: b,
          candidate: c,
          deltaMs: round(c - b),
          deltaPct: b !== 0 ? round(((c - b) / b) * 100, 2) : null,
        };
      }
    }
  }

  let heapTimelineDeltas = null;
  if (baseline.heapTimeline || candidate.heapTimeline) {
    heapTimelineDeltas = {};
    for (const field of HEAP_TIMELINE_FIELDS) {
      heapTimelineDeltas[field] = optionalMetricDelta(
        baseline.heapTimeline?.[field],
        candidate.heapTimeline?.[field]
      );
    }
  }

  let lockfreeViewsDeltas = null;
  if (baseline.lockfreeViews || candidate.lockfreeViews) {
    lockfreeViewsDeltas = {};
    for (const field of LOCKFREE_STATS_FIELDS) {
      lockfreeViewsDeltas[field] = optionalMetricDelta(
        baseline.lockfreeViews?.[field],
        candidate.lockfreeViews?.[field]
      );
    }
  }

  const metrics = {
    msPerFrame: metricDelta(baseMs, candMs),
    fps: metricDelta(baseFps, candFps),
    preparingMs: metricDelta(baseline.preparingMs?.median, candidate.preparingMs?.median),
    gpuWaitMs: metricDelta(baseline.gpuWaitMs?.median, candidate.gpuWaitMs?.median),
    unattributedMs: metricDelta(baseline.unattributedMs?.median, candidate.unattributedMs?.median),
    drawsPerFrame: metricDelta(baseline.drawsPerFrame?.median, candidate.drawsPerFrame?.median),
    usPerDraw: metricDelta(baseline.usPerDraw?.median, candidate.usPerDraw?.median),
    shownFps: metricDelta(baseline.dlssFg?.shownFpsMedian, candidate.dlssFg?.shownFpsMedian),
    longestGapMs: metricDelta(baseline.presentGaps?.longestGapMs, candidate.presentGaps?.longestGapMs),
  };

  return {
    verdict,
    thresholdPct,
    deltaMs,
    deltaPct,
    fpsDelta,
    fpsDeltaPct,
    baseline,
    candidate,
    metrics,
    timelineDeltas,
    heapTimelineDeltas,
    lockfreeViewsDeltas,
  };
}

function fmt(val, digits = 1) {
  if (val === null || val === undefined) return 'n/a';
  return Number(val).toFixed(digits);
}

function fmtSigned(val, digits = 1, unit = '') {
  if (val === null || val === undefined) return 'n/a';
  const sign = val > 0 ? '+' : '';
  return `${sign}${Number(val).toFixed(digits)}${unit}`;
}

export function formatSummaryText(summary, label = '') {
  const lines = [];
  const title = label ? `FPS Log Summary (${label})` : 'FPS Log Summary';
  lines.push(title);
  lines.push(`  Gameplay samples: ${summary.count} (filtered out ${summary.menuCount} menu samples < ${summary.minDraws} draws)`);
  if (summary.count > 0 && summary.msPerFrame && summary.fps) {
    lines.push(
      `  Frame time: ${fmt(summary.msPerFrame.median)} ms median (mean ${fmt(summary.msPerFrame.mean)}, p10 ${fmt(summary.msPerFrame.p10)}, p90 ${fmt(summary.msPerFrame.p90)})`
    );
    lines.push(
      `  FPS:        ${fmt(summary.fps.median)} fps median (mean ${fmt(summary.fps.mean)}, p10 ${fmt(summary.fps.p10)}, p90 ${fmt(summary.fps.p90)})`
    );
    lines.push(
      `  Split:      preparing ${fmt(summary.preparingMs?.median)} ms | GPU wait ${fmt(summary.gpuWaitMs?.median)} ms | unattributed ${fmt(summary.unattributedMs?.median)} ms`
    );
    lines.push(
      `  Draws:      ${fmt(summary.drawsPerFrame?.median, 0)} draws/frame | ${fmt(summary.usPerDraw?.median, 2)} us/draw`
    );
  }
  if (summary.timeline) {
    const t = summary.timeline;
    lines.push(`  Timeline medians (${t.count} windows):`);
    lines.push(
      `    title_record ${fmt(t.title_record)} ms | translation ${fmt(t.translation)} ms | descriptors ${fmt(t.descriptors)} ms | barriers ${fmt(t.barriers)} ms | submission ${fmt(t.submission)} ms`
    );
    lines.push(
      `    present_pacing ${fmt(t.present_pacing)} ms | fence_wait ${fmt(t.fence_wait)} ms | pipeline_wait ${fmt(t.pipeline_wait)} ms | unknown ${fmt(t.unknown)} ms`
    );
    lines.push(
      `    record_wall ${fmt(t.record_wall)} ms | serial_wall ${fmt(t.serial_wall)} ms | overlap ${fmt(t.overlap)} ms | cpu_sum ${fmt(t.cpu_sum)} ms`
    );
  }
  if (summary.heapTimeline) {
    const h = summary.heapTimeline;
    lines.push(
      `  Heap pass:  walk ${fmt(h.walkMs, 2)} ms (${fmt(h.passesPerFrame, 2)} passes/f, ${fmt(h.views, 0)} views) | unwatched ${fmt(h.unwatchedMs, 2)} ms ${fmt(h.unwatchedMb, 1)} MB | heap-pass share ${fmt(h.heapShareMs, 2)} ms ${fmt(h.heapShareMb, 1)} MB (${fmt(h.skippedByGate, 0)} skipped)`
    );
  }
  if (summary.lockfreeViews) {
    const l = summary.lockfreeViews;
    lines.push(
      `  Lock-free:  made fast ${fmt(l.madeHits, 0)}/${fmt(l.madeMisses, 0)} (${fmt(l.madeHitPct, 1)}% hit) | VIEWS cache ${fmt(l.viewsHits, 0)}/${fmt(l.viewsMisses, 0)} (${fmt(l.viewsHitPct, 1)}% hit)`
    );
  }
  if (summary.dlssFg) {
    lines.push(
      `  DLSS-FG:    shown ${fmt(summary.dlssFg.shownFpsMedian)} fps (base ${fmt(summary.dlssFg.baseFpsMedian)}, generated ${fmt(summary.dlssFg.fgGeneratedFpsMedian)}; ${summary.dlssFg.count} samples)`
    );
  }
  if (summary.presentGaps) {
    lines.push(
      `  Presents:   median ${fmt(summary.presentGaps.medianMs)} ms | p99 ${fmt(summary.presentGaps.p99Ms)} ms | longest gap ${fmt(summary.presentGaps.longestGapMs)} ms`
    );
  }
  if (summary.reflex) {
    lines.push(
      `  Reflex:     ${summary.reflex.totalSleeps} sleeps | avg ${fmt(summary.reflex.avgMsMedian)} ms | max ${fmt(summary.reflex.longestMsMax)} ms | refused ${summary.reflex.refusedTotal}`
    );
  }
  return lines.join('\n');
}

export function formatCompareText(cmp, labels = {}) {
  const baseLabel = labels.baseline || 'baseline';
  const candLabel = labels.candidate || 'candidate';
  const lines = [
    `FPS A/B Comparison: ${baseLabel} -> ${candLabel}`,
    `  Verdict: ${cmp.verdict} (threshold +/-${cmp.thresholdPct}%)`,
  ];
  if (cmp.verdict === 'NO_DATA') {
    lines.push(`  Insufficient gameplay samples (baseline=${cmp.baseline.count}, candidate=${cmp.candidate.count}).`);
    return lines.join('\n');
  }
  lines.push(
    `  Frame time:   ${fmt(cmp.metrics.msPerFrame.baseline)} ms -> ${fmt(cmp.metrics.msPerFrame.candidate)} ms (${fmtSigned(cmp.deltaMs, 2, ' ms')}, ${fmtSigned(cmp.deltaPct, 2, '%')})`
  );
  lines.push(
    `  FPS:          ${fmt(cmp.metrics.fps.baseline)} -> ${fmt(cmp.metrics.fps.candidate)} (${fmtSigned(cmp.fpsDelta, 2, ' fps')}, ${fmtSigned(cmp.fpsDeltaPct, 2, '%')})`
  );
  lines.push(
    `  Preparing:    ${fmt(cmp.metrics.preparingMs?.baseline)} ms -> ${fmt(cmp.metrics.preparingMs?.candidate)} ms (${fmtSigned(cmp.metrics.preparingMs?.delta, 2, ' ms')})`
  );
  lines.push(
    `  GPU wait:     ${fmt(cmp.metrics.gpuWaitMs?.baseline)} ms -> ${fmt(cmp.metrics.gpuWaitMs?.candidate)} ms (${fmtSigned(cmp.metrics.gpuWaitMs?.delta, 2, ' ms')})`
  );
  lines.push(
    `  Unattributed: ${fmt(cmp.metrics.unattributedMs?.baseline)} ms -> ${fmt(cmp.metrics.unattributedMs?.candidate)} ms (${fmtSigned(cmp.metrics.unattributedMs?.delta, 2, ' ms')})`
  );
  lines.push(
    `  Draws/frame:  ${fmt(cmp.metrics.drawsPerFrame?.baseline, 0)} -> ${fmt(cmp.metrics.drawsPerFrame?.candidate, 0)} (${fmt(cmp.metrics.usPerDraw?.baseline, 2)} -> ${fmt(cmp.metrics.usPerDraw?.candidate, 2)} us/draw)`
  );
  if (cmp.metrics.shownFps) {
    lines.push(
      `  DLSS-FG shown:${fmt(cmp.metrics.shownFps.baseline)} -> ${fmt(cmp.metrics.shownFps.candidate)} fps (${fmtSigned(cmp.metrics.shownFps.delta, 2, ' fps')})`
    );
  }
  if (cmp.metrics.longestGapMs) {
    lines.push(
      `  Longest gap:  ${fmt(cmp.metrics.longestGapMs.baseline)} ms -> ${fmt(cmp.metrics.longestGapMs.candidate)} ms (${fmtSigned(cmp.metrics.longestGapMs.delta, 2, ' ms')})`
    );
  }
  if (cmp.heapTimelineDeltas) {
    const h = cmp.heapTimelineDeltas;
    const fmtVal = (v, d, u) => (v === null || v === undefined ? 'n/a' : `${fmt(v, d)}${u}`);
    lines.push(
      `  Heap pass:    walk ${fmtVal(h.walkMs?.baseline, 2, ' ms')} -> ${fmtVal(h.walkMs?.candidate, 2, ' ms')} | unwatched ${fmtVal(h.unwatchedMs?.baseline, 2, ' ms')} -> ${fmtVal(h.unwatchedMs?.candidate, 2, ' ms')} (${fmtVal(h.unwatchedMb?.baseline, 1, ' MB')} -> ${fmtVal(h.unwatchedMb?.candidate, 1, ' MB')})`
    );
  }
  if (cmp.lockfreeViewsDeltas) {
    const l = cmp.lockfreeViewsDeltas;
    const fmtVal = (v, d, u) => (v === null || v === undefined ? 'n/a' : `${fmt(v, d)}${u}`);
    lines.push(
      `  Lock-free:    made fast ${fmtVal(l.madeHitPct?.baseline, 1, '%')} -> ${fmtVal(l.madeHitPct?.candidate, 1, '%')} | VIEWS cache ${fmtVal(l.viewsHitPct?.baseline, 1, '%')} -> ${fmtVal(l.viewsHitPct?.candidate, 1, '%')}`
    );
  }
  if (cmp.timelineDeltas) {
    lines.push('  Timeline bucket deltas (median ms):');
    for (const [k, d] of Object.entries(cmp.timelineDeltas)) {
      lines.push(`    ${k.padEnd(16)} ${fmt(d.baseline)} -> ${fmt(d.candidate)} (${fmtSigned(d.deltaMs, 2, ' ms')})`);
    }
  }
  return lines.join('\n');
}

export function formatCompareMarkdown(cmp, labels = {}) {
  const baseLabel = labels.baseline || 'Baseline';
  const candLabel = labels.candidate || 'Candidate';
  const lines = [
    `## FPS A/B Comparison (${baseLabel} vs ${candLabel})`,
    '',
    `**Verdict:** \`${cmp.verdict}\` (noise threshold: +/-${cmp.thresholdPct}%)`,
    '',
  ];
  if (cmp.verdict === 'NO_DATA') {
    lines.push(`Insufficient gameplay samples (baseline: ${cmp.baseline.count}, candidate: ${cmp.candidate.count}).`);
    return lines.join('\n') + '\n';
  }
  lines.push('| Metric | Baseline | Candidate | Delta |');
  lines.push('| --- | ---: | ---: | ---: |');
  const fmtVal = (val, digits, unit) =>
    val === null || val === undefined ? 'n/a' : `${fmt(val, digits)}${unit}`;
  const addRow = (name, metric, digits = 1, unit = '') => {
    if (!metric) return;
    const deltaStr =
      metric.delta !== null && metric.delta !== undefined
        ? `${fmtSigned(metric.delta, digits, unit)}${metric.deltaPct !== null ? ` (${fmtSigned(metric.deltaPct, 2, '%')})` : ''}`
        : 'n/a';
    lines.push(
      `| ${name} | ${fmtVal(metric.baseline, digits, unit)} | ${fmtVal(metric.candidate, digits, unit)} | ${deltaStr} |`
    );
  };
  addRow('Median ms/frame', cmp.metrics.msPerFrame, 1, ' ms');
  addRow('Median FPS', cmp.metrics.fps, 1, ' fps');
  addRow('Median preparing', cmp.metrics.preparingMs, 1, ' ms');
  addRow('Median GPU wait', cmp.metrics.gpuWaitMs, 1, ' ms');
  addRow('Median unattributed', cmp.metrics.unattributedMs, 1, ' ms');
  addRow('Median draws/frame', cmp.metrics.drawsPerFrame, 0, '');
  addRow('Median us/draw', cmp.metrics.usPerDraw, 2, ' us');
  addRow('DLSS-FG shown FPS', cmp.metrics.shownFps, 1, ' fps');
  addRow('Longest present gap', cmp.metrics.longestGapMs, 1, ' ms');
  if (cmp.heapTimelineDeltas) {
    addRow('Heap pass walk', cmp.heapTimelineDeltas.walkMs, 2, ' ms');
    addRow('Unwatched submit copies', cmp.heapTimelineDeltas.unwatchedMs, 2, ' ms');
    addRow('Unwatched submit volume', cmp.heapTimelineDeltas.unwatchedMb, 1, ' MB');
    addRow('Heap-pass share', cmp.heapTimelineDeltas.heapShareMs, 2, ' ms');
    addRow('Heap-pass skipped (1/frame gate)', cmp.heapTimelineDeltas.skippedByGate, 0, '');
  }
  if (cmp.lockfreeViewsDeltas) {
    addRow('Lock-free made fast hit rate', cmp.lockfreeViewsDeltas.madeHitPct, 1, '%');
    addRow('Lock-free VIEWS cache hit rate', cmp.lockfreeViewsDeltas.viewsHitPct, 1, '%');
  }

  if (cmp.heapTimelineDeltas) {
    const h = cmp.heapTimelineDeltas;
    const fmtVal = (v, d, u) => (v === null || v === undefined ? 'n/a' : `${fmt(v, d)}${u}`);
    lines.push(
      `  Heap pass:    walk ${fmtVal(h.walkMs?.baseline, 2, ' ms')} -> ${fmtVal(h.walkMs?.candidate, 2, ' ms')} | unwatched ${fmtVal(h.unwatchedMs?.baseline, 2, ' ms')} -> ${fmtVal(h.unwatchedMs?.candidate, 2, ' ms')} (${fmtVal(h.unwatchedMb?.baseline, 1, ' MB')} -> ${fmtVal(h.unwatchedMb?.candidate, 1, ' MB')})`
    );
  }
  if (cmp.lockfreeViewsDeltas) {
    const l = cmp.lockfreeViewsDeltas;
    const fmtVal = (v, d, u) => (v === null || v === undefined ? 'n/a' : `${fmt(v, d)}${u}`);
    lines.push(
      `  Lock-free:    made fast ${fmtVal(l.madeHitPct?.baseline, 1, '%')} -> ${fmtVal(l.madeHitPct?.candidate, 1, '%')} | VIEWS cache ${fmtVal(l.viewsHitPct?.baseline, 1, '%')} -> ${fmtVal(l.viewsHitPct?.candidate, 1, '%')}`
    );
  }
  if (cmp.timelineDeltas) {
    lines.push('');
    lines.push('### Frame Timeline Bucket Medians');
    lines.push('');
    lines.push('| Bucket | Baseline (ms) | Candidate (ms) | Delta (ms) |');
    lines.push('| --- | ---: | ---: | ---: |');
    for (const [bucket, d] of Object.entries(cmp.timelineDeltas)) {
      lines.push(`| \`${bucket}\` | ${fmt(d.baseline)} | ${fmt(d.candidate)} | ${fmtSigned(d.deltaMs, 2)} |`);
    }
  }
  return lines.join('\n') + '\n';
}

export function parseCliArgs(argv) {
  const opts = {
    mode: 'single',
    files: [],
    minDraws: 1000,
    thresholdPct: 3,
    json: false,
    mdOut: null,
    help: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--compare') {
      opts.mode = 'compare';
    } else if (arg === '--min-draws') {
      const next = argv[++i];
      const n = Number(next);
      if (!Number.isFinite(n) || n < 0) throw new Error(`Invalid --min-draws value: ${next}`);
      opts.minDraws = n;
    } else if (arg === '--threshold') {
      const next = argv[++i];
      const n = Number(next);
      if (!Number.isFinite(n) || n < 0) throw new Error(`Invalid --threshold value: ${next}`);
      opts.thresholdPct = n;
    } else if (arg === '--md-out') {
      const next = argv[++i];
      if (!next) throw new Error('Missing value for --md-out');
      opts.mdOut = next;
    } else if (arg.startsWith('--')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      opts.files.push(arg);
    }
  }
  return opts;
}

function runCli(argv) {
  const opts = parseCliArgs(argv);
  if (opts.help) {
    console.log(
      [
        'Usage:',
        '  node tools/parse-fps-log.mjs <log> [--min-draws 1000] [--json]',
        '  node tools/parse-fps-log.mjs --compare <baseline.log> <candidate.log> [--min-draws 1000] [--threshold 3] [--json] [--md-out <path>]',
      ].join('\n')
    );
    return;
  }

  if (opts.mode === 'compare') {
    if (opts.files.length !== 2) {
      throw new Error('--compare requires exactly 2 log files: <baseline.log> <candidate.log>');
    }
    const [baseFile, candFile] = opts.files;
    const baseSummary = summarizeFpsLog(parseFpsLog(fs.readFileSync(baseFile, 'utf8')), { minDraws: opts.minDraws });
    const candSummary = summarizeFpsLog(parseFpsLog(fs.readFileSync(candFile, 'utf8')), { minDraws: opts.minDraws });
    const cmp = compareFpsLogs(baseSummary, candSummary, { thresholdPct: opts.thresholdPct });
    const labels = { baseline: path.basename(baseFile), candidate: path.basename(candFile) };
    if (opts.mdOut) {
      fs.mkdirSync(path.dirname(path.resolve(opts.mdOut)), { recursive: true });
      fs.writeFileSync(opts.mdOut, formatCompareMarkdown(cmp, labels), 'utf8');
    }
    if (opts.json) {
      console.log(JSON.stringify(cmp, null, 2));
    } else {
      console.log(formatCompareText(cmp, labels));
    }
    return;
  }

  if (opts.files.length !== 1) {
    throw new Error('Provide exactly 1 log file (or use --compare <baseline.log> <candidate.log>).');
  }
  const file = opts.files[0];
  const summary = summarizeFpsLog(parseFpsLog(fs.readFileSync(file, 'utf8')), { minDraws: opts.minDraws });
  if (opts.json) {
    console.log(JSON.stringify(summary, null, 2));
  } else {
    console.log(formatSummaryText(summary, path.basename(file)));
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    runCli(process.argv.slice(2));
  } catch (err) {
    console.error(`parse-fps-log: ${err.message}`);
    process.exit(1);
  }
}
