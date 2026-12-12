import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

import {
  stripAnsi,
  parseFpsLine,
  parseTimelineLine,
  parseHeapTimelineLine,
  parseLockfreeStatsLine,
  parseDlssFgLine,
  parsePresentIntervalsLine,
  parseReflexLine,
  parseFpsLog,
  summarizeFpsLog,
  compareFpsLogs,
  formatSummaryText,
  formatCompareText,
  formatCompareMarkdown,
} from './parse-fps-log.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SCRIPT_PATH = path.join(__dirname, 'parse-fps-log.mjs');

const REALISTIC_BASELINE_LOG = [
  '2026-12-12T10:00:00.100Z  INFO larp_gpu::host: 120.0 fps, 8.3 ms/frame (2.1 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 42 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:00:00.101Z  INFO larp_gpu::frametime: frame timeline (5s, 600 frames, 8.3 ms/frame): title_record 1.0 ms, translation 0.8 ms, descriptors 0.2 ms, barriers 0.1 ms, submission 0.2 ms, present_pacing 5.8 ms, fence_wait 0.0 ms, pipeline_wait 0.0 ms, unknown 0.2 ms | sum 8.3 ms (100.0%) | record_wall 2.1 ms, serial_wall 6.0 ms, overlap 0.0 ms, cpu_sum 2.3 ms | rec_threads(5) R0:0.4(t0.2/x0.1/d0.1/b0.0) ms',
  '2026-12-12T10:00:05.100Z  INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x0 (ok) presented_each=2 most_generated=1 base_fps=120.0 fg_generated_fps=120.0 shown_fps=240.0 over_100ms=0 vram_warn=false reflex_mode="on" reflex_low_latency=true hudless=true state_note=generating',
  '2026-12-12T10:00:10.100Z  INFO larp_gpu::host: 16.0 fps, 62.5 ms/frame (24.0 ms preparing: copies 0.2 ms 0.4 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8000 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:00:10.101Z  INFO larp_gpu::frametime: frame timeline (5s, 80 frames, 62.5 ms/frame): title_record 18.0 ms, translation 14.0 ms, descriptors 6.0 ms, barriers 2.0 ms, submission 3.0 ms, present_pacing 1.0 ms, fence_wait 0.5 ms, pipeline_wait 0.0 ms, unknown 18.0 ms | sum 62.5 ms (100.0%) | record_wall 40.0 ms, serial_wall 4.5 ms, overlap 1.0 ms, cpu_sum 95.0 ms | rec_threads(8) R0:12.0(t5.0/x4.0/d2.0/b1.0) ms',
  '2026-12-12T10:00:10.102Z  INFO larp_gpu::host: times between presents over 80 frames: shortest 54.0 ms, median 62.0, 95th percentile 68.5, 99th 74.2, longest 95.0; change from one to the next: median 2.4 ms, 95th percentile 8.1, largest 31.0',
  '2026-12-12T10:00:10.103Z DEBUG larp_gpu::reflex: Reflex since the last line: 80 sleeps before a game tick, 1.5 ms on average, the longest 4.2 ms; presents with a tick\'s frame number 80 and with one of their own 0; built frames the render thread did not begin 0 and posted ones the submit thread did not 0; calls refused 0',
  '2026-12-12T10:00:15.100Z  INFO larp_gpu::host: 17.4 fps, 57.6 ms/frame (23.3 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8134 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:00:15.101Z  INFO larp_gpu::frametime: frame timeline (5s, 87 frames, 57.6 ms/frame): title_record 16.0 ms, translation 12.0 ms, descriptors 5.0 ms, barriers 1.8 ms, submission 2.8 ms, present_pacing 0.8 ms, fence_wait 0.2 ms, pipeline_wait 0.0 ms, unknown 19.0 ms | sum 57.6 ms (100.0%) | record_wall 35.0 ms, serial_wall 3.8 ms, overlap 0.8 ms, cpu_sum 88.0 ms, clamped 0.2 ms | rec_threads(8) R0:11.0(t4.5/x3.5/d2.0/b1.0) ms',
  '2026-12-12T10:00:15.102Z  INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x0 (ok) presented_each=2 most_generated=1 base_fps=17.4 fg_generated_fps=17.4 shown_fps=34.8 over_100ms=0 vram_warn=false reflex_mode="on" reflex_low_latency=true hudless=true state_note=generating',
  '2026-12-12T10:00:20.100Z  INFO larp_gpu::host: 18.2 fps, 55.0 ms/frame (22.0 ms preparing: copies 0.1 ms 0.2 MB; 0.5 ms on the GPU; 0.1 ms copying back 0.0 MB), 8200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:00:20.101Z  INFO larp_gpu::frametime: frame timeline (5s, 91 frames, 55.0 ms/frame): title_record 15.0 ms, translation 11.0 ms, descriptors 4.5 ms, barriers 1.5 ms, submission 2.5 ms, present_pacing 0.7 ms, fence_wait 0.3 ms, pipeline_wait 0.0 ms, unknown 19.5 ms | sum 55.0 ms (100.0%) | record_wall 32.0 ms, serial_wall 3.5 ms, overlap 0.7 ms, cpu_sum 82.0 ms | rec_threads(8) R0:10.0(t4.0/x3.0/d2.0/b1.0) ms',
  '2026-12-12T10:00:20.102Z  INFO larp_gpu::host: times between presents over 91 frames: shortest 49.0 ms, median 55.0, 95th percentile 62.0, 99th 70.0, longest 118.4; change from one to the next: median 2.0 ms, 95th percentile 7.0, largest 52.0',
  '2026-12-12T10:00:20.103Z  INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x0 (ok) presented_each=2 most_generated=1 base_fps=18.2 fg_generated_fps=18.2 shown_fps=36.4 over_100ms=1 vram_warn=false reflex_mode="on" reflex_low_latency=true hudless=true state_note="frame_over_100ms (Streamline frame timer reset)"',
].join('\n');

const REALISTIC_CANDIDATE_IMPROVED_LOG = [
  '2026-12-12T10:05:00.100Z  INFO larp_gpu::host: 120.0 fps, 8.3 ms/frame (2.1 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 40 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:05:10.100Z  INFO larp_gpu::host: 22.0 fps, 45.5 ms/frame (17.0 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8100 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:05:10.101Z  INFO larp_gpu::frametime: frame timeline (5s, 110 frames, 45.5 ms/frame): title_record 14.0 ms, translation 9.0 ms, descriptors 3.0 ms, barriers 1.2 ms, submission 2.0 ms, present_pacing 0.8 ms, fence_wait 0.2 ms, pipeline_wait 0.0 ms, unknown 15.3 ms | sum 45.5 ms (100.0%) | record_wall 27.2 ms, serial_wall 3.0 ms, overlap 0.7 ms, cpu_sum 68.0 ms | rec_threads(8) R0:9.0(t4.0/x2.5/d1.5/b1.0) ms',
  '2026-12-12T10:05:10.102Z  INFO larp_gpu::host: times between presents over 110 frames: shortest 40.0 ms, median 45.5, 95th percentile 50.0, 99th 55.0, longest 72.0; change from one to the next: median 1.5 ms, 95th percentile 4.0, largest 18.0',
  '2026-12-12T10:05:10.103Z  INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x0 (ok) presented_each=2 most_generated=1 base_fps=22.0 fg_generated_fps=22.0 shown_fps=44.0 over_100ms=0 vram_warn=false reflex_mode="on" reflex_low_latency=true hudless=true state_note=generating',
  '2026-12-12T10:05:15.100Z  INFO larp_gpu::host: 22.7 fps, 44.0 ms/frame (16.5 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8150 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:05:15.101Z  INFO larp_gpu::frametime: frame timeline (5s, 113 frames, 44.0 ms/frame): title_record 13.5 ms, translation 8.5 ms, descriptors 2.8 ms, barriers 1.1 ms, submission 1.9 ms, present_pacing 0.7 ms, fence_wait 0.2 ms, pipeline_wait 0.0 ms, unknown 15.3 ms | sum 44.0 ms (100.0%) | record_wall 25.9 ms, serial_wall 2.8 ms, overlap 0.6 ms, cpu_sum 65.0 ms | rec_threads(8) R0:8.5(t3.8/x2.3/d1.4/b1.0) ms',
  '2026-12-12T10:05:20.100Z  INFO larp_gpu::host: 23.8 fps, 42.0 ms/frame (16.0 ms preparing: copies 0.1 ms 0.3 MB; 0.2 ms on the GPU; 0.1 ms copying back 0.0 MB), 8200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
  '2026-12-12T10:05:20.101Z  INFO larp_gpu::frametime: frame timeline (5s, 119 frames, 42.0 ms/frame): title_record 13.0 ms, translation 8.0 ms, descriptors 2.5 ms, barriers 1.0 ms, submission 1.8 ms, present_pacing 0.7 ms, fence_wait 0.2 ms, pipeline_wait 0.0 ms, unknown 14.8 ms | sum 42.0 ms (100.0%) | record_wall 24.5 ms, serial_wall 2.7 ms, overlap 0.6 ms, cpu_sum 62.0 ms | rec_threads(8) R0:8.0(t3.5/x2.2/d1.3/b1.0) ms',
].join('\n');

test('stripAnsi removes ANSI color escape sequences cleanly', () => {
  const colored = '\u001b[2m2026-12-12T10:00:00Z\u001b[0m \u001b[32m INFO\u001b[0m 17.4 fps';
  assert.equal(stripAnsi(colored), '2026-12-12T10:00:00Z  INFO 17.4 fps');
});

test('parseFpsLine parses periodic NoHitch FPS line including ANSI codes', () => {
  const line =
    '\u001b[32mINFO\u001b[0m larp_gpu::host: 17.4 fps, 57.6 ms/frame (23.3 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8134 draws/frame; dropped per frame: 2 without a host pipeline (1 being made), 0 indirect executions; heavy';
  const parsed = parseFpsLine(line);
  assert.ok(parsed);
  assert.equal(parsed.fps, 17.4);
  assert.equal(parsed.msPerFrame, 57.6);
  assert.equal(parsed.preparingMs, 23.3);
  assert.equal(parsed.copyMs, 0.1);
  assert.equal(parsed.copyMb, 0.3);
  assert.equal(parsed.gpuWaitMs, 0.0);
  assert.equal(parsed.copyBackMs, 0.1);
  assert.equal(parsed.copyBackMb, 0.0);
  assert.equal(parsed.drawsPerFrame, 8134);
  assert.ok(Math.abs(parsed.unattributedMs - 34.3) < 1e-6);
  assert.ok(Math.abs(parsed.usPerDraw - (57.6 * 1000) / 8134) < 1e-6);
  assert.equal(parseFpsLine('unrelated log line'), null);
});

test('parseTimelineLine parses LARP_FRAME_TIMELINE=1 lines with and without clamped note', () => {
  const line =
    '2026-12-12T10:00:15.101Z  INFO larp_gpu::frametime: frame timeline (5s, 87 frames, 57.6 ms/frame): title_record 16.0 ms, translation 12.0 ms, descriptors 5.0 ms, barriers 1.8 ms, submission 2.8 ms, present_pacing 0.8 ms, fence_wait 0.2 ms, pipeline_wait 0.0 ms, unknown 19.0 ms | sum 57.6 ms (100.0%) | record_wall 35.0 ms, serial_wall 3.8 ms, overlap 0.8 ms, cpu_sum 88.0 ms, clamped 0.2 ms | rec_threads(8) R0:11.0(t4.5/x3.5/d2.0/b1.0) ms';
  const t = parseTimelineLine(line);
  assert.ok(t);
  assert.equal(t.kind, '5s');
  assert.equal(t.frames, 87);
  assert.equal(t.frameMs, 57.6);
  assert.equal(t.title_record, 16.0);
  assert.equal(t.translation, 12.0);
  assert.equal(t.descriptors, 5.0);
  assert.equal(t.barriers, 1.8);
  assert.equal(t.submission, 2.8);
  assert.equal(t.present_pacing, 0.8);
  assert.equal(t.fence_wait, 0.2);
  assert.equal(t.pipeline_wait, 0.0);
  assert.equal(t.unknown, 19.0);
  assert.equal(t.sum, 57.6);
  assert.equal(t.sumPct, 100.0);
  assert.equal(t.record_wall, 35.0);
  assert.equal(t.serial_wall, 3.8);
  assert.equal(t.overlap, 0.8);
  assert.equal(t.cpu_sum, 88.0);
  assert.equal(t.clamped, 0.2);
  assert.equal(t.recThreadsCount, 8);
});

test('parseDlssFgLine parses DLSS frame generation running lines with quoted or unquoted state_note', () => {
  const unquoted =
    'INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x0 (ok) presented_each=2 most_generated=1 base_fps=16.4 fg_generated_fps=16.4 shown_fps=32.8 over_100ms=0 vram_warn=false state_note=generating';
  const a = parseDlssFgLine(unquoted);
  assert.ok(a);
  assert.equal(a.baseFps, 16.4);
  assert.equal(a.fgGeneratedFps, 16.4);
  assert.equal(a.shownFps, 32.8);
  assert.equal(a.stateNote, 'generating');

  const quoted =
    'INFO larp_gpu::dlssfg: DLSS frame generation: running base_fps=18.2 fg_generated_fps=18.2 shown_fps=36.4 over_100ms=1 state_note="frame_over_100ms (Streamline frame timer reset)"';
  const b = parseDlssFgLine(quoted);
  assert.ok(b);
  assert.equal(b.shownFps, 36.4);
  assert.equal(b.stateNote, 'frame_over_100ms (Streamline frame timer reset)');
});

test('parseDlssFgLine parses unquoted multi-word state_note to end of line', () => {
  const over100 =
    'INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x0 (ok) presented_each=2 most_generated=1 base_fps=18.2 fg_generated_fps=18.2 shown_fps=36.4 over_100ms=1 vram_warn=false reflex_mode="on" reflex_low_latency=true hudless=true state_note=frame_over_100ms (Streamline frame timer reset)   ';
  const parsedOver = parseDlssFgLine(over100);
  assert.ok(parsedOver);
  assert.equal(parsedOver.stateNote, 'frame_over_100ms (Streamline frame timer reset)');

  const statusReason =
    'INFO larp_gpu::dlssfg: DLSS frame generation: running status=0x5 (eErrorFeatureMissing) presented_each=1 most_generated=0 base_fps=18.2 fg_generated_fps=0.0 shown_fps=18.2 over_100ms=0 vram_warn=false state_note=status: eErrorFeatureMissing';
  const parsedStatus = parseDlssFgLine(statusReason);
  assert.ok(parsedStatus);
  assert.equal(parsedStatus.stateNote, 'status: eErrorFeatureMissing');
});

test('parsePresentIntervalsLine and parseReflexLine parse pacing and Reflex stats', () => {
  const gap = parsePresentIntervalsLine(
    'INFO larp_gpu::host: times between presents over 91 frames: shortest 49.0 ms, median 55.0, 95th percentile 62.0, 99th 70.0, longest 118.4; change from one to the next: median 2.0 ms, 95th percentile 7.0, largest 52.0'
  );
  assert.ok(gap);
  assert.equal(gap.frames, 91);
  assert.equal(gap.shortestMs, 49.0);
  assert.equal(gap.medianMs, 55.0);
  assert.equal(gap.p95Ms, 62.0);
  assert.equal(gap.p99Ms, 70.0);
  assert.equal(gap.longestMs, 118.4);

  const reflex = parseReflexLine(
    "DEBUG larp_gpu::reflex: Reflex since the last line: 80 sleeps before a game tick, 1.5 ms on average, the longest 4.2 ms; presents with a tick's frame number 80 and with one of their own 0; built frames the render thread did not begin 0 and posted ones the submit thread did not 0; calls refused 0"
  );
  assert.ok(reflex);
  assert.equal(reflex.sleeps, 80);
  assert.equal(reflex.avgMs, 1.5);
  assert.equal(reflex.longestMs, 4.2);
  assert.equal(reflex.refused, 0);
});

test('summarizeFpsLog filters menu samples, excludes menu timeline/DLSS-FG, and computes gameplay stats', () => {
  const summary = summarizeFpsLog(parseFpsLog(REALISTIC_BASELINE_LOG), { minDraws: 1000 });
  assert.equal(summary.count, 3);
  assert.equal(summary.menuCount, 1);
  assert.equal(summary.fps.median, 17.4);
  assert.equal(summary.msPerFrame.median, 57.6);
  assert.equal(summary.preparingMs.median, 23.3);
  assert.equal(summary.gpuWaitMs.median, 0.0);
  assert.ok(Math.abs(summary.unattributedMs.median - 34.3) < 1e-6);
  assert.equal(summary.drawsPerFrame.median, 8134);
  assert.ok(Math.abs(summary.usPerDraw.median - (57.6 * 1000) / 8134) < 1e-3);

  // Timeline should exclude the 120fps menu window (title_record 1.0 ms)
  assert.ok(summary.timeline);
  assert.equal(summary.timeline.count, 3);
  assert.equal(summary.timeline.title_record, 16.0);
  assert.equal(summary.timeline.translation, 12.0);
  assert.equal(summary.timeline.descriptors, 5.0);
  assert.equal(summary.timeline.unknown, 19.0);

  // DLSS-FG should exclude the 240fps menu line and keep gameplay lines (34.8, 36.4 -> median 35.6)
  assert.ok(summary.dlssFg);
  assert.equal(summary.dlssFg.count, 2);
  assert.ok(Math.abs(summary.dlssFg.shownFpsMedian - 35.6) < 1e-6);

  // Present gaps: longest of [95.0, 118.4] is 118.4
  assert.ok(summary.presentGaps);
  assert.equal(summary.presentGaps.longestGapMs, 118.4);
  assert.ok(Math.abs(summary.presentGaps.p99Ms - 72.1) < 1e-6);

  // Reflex
  assert.ok(summary.reflex);
  assert.equal(summary.reflex.totalSleeps, 80);
  assert.equal(summary.reflex.avgMsMedian, 1.5);
  assert.equal(summary.reflex.longestMsMax, 4.2);

  // Plain text formatting includes key metrics
  const text = formatSummaryText(summary);
  assert.match(text, /57\.6 ms/);
  assert.match(text, /17\.4 fps/);
  assert.match(text, /title_record/);
});

test('summarizeFpsLog skips exit (and session) timeline rollups so 5s medians stay unpolluted', () => {
  const logWithExit = [
    '2026-12-12T10:00:10.100Z  INFO larp_gpu::host: 16.7 fps, 60.0 ms/frame (24.0 ms preparing: copies 0.1 ms 0.2 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8000 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
    '2026-12-12T10:00:10.101Z  INFO larp_gpu::frametime: frame timeline (5s, 83 frames, 60.0 ms/frame): title_record 18.0 ms, translation 14.0 ms, descriptors 6.0 ms, barriers 2.0 ms, submission 3.0 ms, present_pacing 1.0 ms, fence_wait 0.5 ms, pipeline_wait 0.0 ms, unknown 15.5 ms | sum 60.0 ms (100.0%) | record_wall 40.0 ms, serial_wall 4.5 ms, overlap 1.0 ms, cpu_sum 92.0 ms | rec_threads(8) R0:12.0(t5.0/x4.0/d2.0/b1.0) ms',
    '2026-12-12T10:00:15.100Z  INFO larp_gpu::host: 17.9 fps, 56.0 ms/frame (22.0 ms preparing: copies 0.1 ms 0.2 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8100 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; none',
    '2026-12-12T10:00:15.101Z  INFO larp_gpu::frametime: frame timeline (5s, 89 frames, 56.0 ms/frame): title_record 14.0 ms, translation 10.0 ms, descriptors 4.0 ms, barriers 1.0 ms, submission 2.0 ms, present_pacing 0.6 ms, fence_wait 0.1 ms, pipeline_wait 0.0 ms, unknown 24.3 ms | sum 56.0 ms (100.0%) | record_wall 29.0 ms, serial_wall 2.7 ms, overlap 0.5 ms, cpu_sum 74.0 ms | rec_threads(8) R0:9.0(t4.0/x3.0/d1.5/b0.5) ms',
    '2026-12-12T10:00:20.000Z  INFO larp_gpu::frametime: frame timeline (exit, 850 frames, 12.0 ms/frame): title_record 2.0 ms, translation 1.5 ms, descriptors 0.5 ms, barriers 0.2 ms, submission 0.3 ms, present_pacing 6.0 ms, fence_wait 0.0 ms, pipeline_wait 0.0 ms, unknown 1.5 ms | sum 12.0 ms (100.0%) | record_wall 4.2 ms, serial_wall 6.3 ms, overlap 0.0 ms, cpu_sum 4.5 ms | rec_threads(8) R0:1.0(t0.5/x0.3/d0.1/b0.1) ms',
  ].join('\n');

  const summary = summarizeFpsLog(parseFpsLog(logWithExit), { minDraws: 1000 });
  assert.ok(summary.timeline);
  assert.equal(summary.timeline.count, 2);
  assert.equal(summary.timeline.frameMs, 58.0);
  assert.equal(summary.timeline.title_record, 16.0);
  assert.equal(summary.timeline.translation, 12.0);
  assert.equal(summary.timeline.descriptors, 5.0);
  assert.equal(summary.timeline.unknown, 19.9);

  // When only an exit summary exists, still report it as a fallback
  const exitOnly = [
    '2026-12-12T10:00:10.100Z  INFO larp_gpu::host: 16.7 fps, 60.0 ms/frame (24.0 ms preparing: copies 0.1 ms 0.2 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8000 draws/frame; dropped per frame: 0',
    '2026-12-12T10:00:20.000Z  INFO larp_gpu::frametime: frame timeline (exit, 850 frames, 12.0 ms/frame): title_record 2.0 ms, translation 1.5 ms, descriptors 0.5 ms, barriers 0.2 ms, submission 0.3 ms, present_pacing 6.0 ms, fence_wait 0.0 ms, pipeline_wait 0.0 ms, unknown 1.5 ms | sum 12.0 ms (100.0%) | record_wall 4.2 ms, serial_wall 6.3 ms, overlap 0.0 ms, cpu_sum 4.5 ms | rec_threads(8) R0:1.0(t0.5/x0.3/d0.1/b0.1) ms',
  ].join('\n');
  const fallbackSummary = summarizeFpsLog(parseFpsLog(exitOnly), { minDraws: 1000 });
  assert.ok(fallbackSummary.timeline);
  assert.equal(fallbackSummary.timeline.count, 1);
  assert.equal(fallbackSummary.timeline.frameMs, 12.0);
});

test('summarizeFpsLog handles empty logs and menu-only logs without crashing', () => {
  const empty = summarizeFpsLog(parseFpsLog(''));
  assert.equal(empty.count, 0);
  assert.equal(empty.menuCount, 0);
  assert.equal(empty.fps, null);
  assert.equal(empty.msPerFrame, null);
  assert.equal(empty.timeline, null);

  const menuOnly = summarizeFpsLog(
    parseFpsLog(
      '120.0 fps, 8.3 ms/frame (2.0 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 50 draws/frame; dropped per frame: 0'
    ),
    { minDraws: 1000 }
  );
  assert.equal(menuOnly.count, 0);
  assert.equal(menuOnly.menuCount, 1);
  assert.equal(menuOnly.msPerFrame, null);
});

test('compareFpsLogs classifies IMPROVED, REGRESSED, WITHIN_NOISE, and NO_DATA correctly', () => {
  const base = summarizeFpsLog(parseFpsLog(REALISTIC_BASELINE_LOG));
  const improved = summarizeFpsLog(parseFpsLog(REALISTIC_CANDIDATE_IMPROVED_LOG));

  const cmpImproved = compareFpsLogs(base, improved, { thresholdPct: 3 });
  assert.equal(cmpImproved.verdict, 'IMPROVED');
  assert.ok(cmpImproved.deltaMs < -13);
  assert.ok(cmpImproved.deltaPct < -20);
  assert.ok(cmpImproved.timelineDeltas);
  assert.ok(cmpImproved.timelineDeltas.descriptors.deltaMs < 0);

  const cmpRegressed = compareFpsLogs(improved, base, { thresholdPct: 3 });
  assert.equal(cmpRegressed.verdict, 'REGRESSED');
  assert.ok(cmpRegressed.deltaMs > 13);
  assert.ok(cmpRegressed.deltaPct > 25);

  const cmpNoise = compareFpsLogs(base, base, { thresholdPct: 3 });
  assert.equal(cmpNoise.verdict, 'WITHIN_NOISE');
  assert.equal(cmpNoise.deltaMs, 0);

  const cmpNoData = compareFpsLogs(base, summarizeFpsLog(parseFpsLog('')));
  assert.equal(cmpNoData.verdict, 'NO_DATA');

  const text = formatCompareText(cmpImproved);
  assert.match(text, /IMPROVED/);
  const md = formatCompareMarkdown(cmpImproved);
  assert.match(md, /\| Metric \| Baseline \| Candidate \| Delta \|/);
  assert.match(md, /IMPROVED/);
});

test('CLI runs single-log JSON mode and --compare with --md-out end to end', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-fps-log-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const basePath = path.join(dir, 'base.log');
  const candPath = path.join(dir, 'cand.log');
  const mdPath = path.join(dir, 'report.md');
  fs.writeFileSync(basePath, REALISTIC_BASELINE_LOG, 'utf8');
  fs.writeFileSync(candPath, REALISTIC_CANDIDATE_IMPROVED_LOG, 'utf8');

  const single = spawnSync(process.execPath, [SCRIPT_PATH, basePath, '--json'], { encoding: 'utf8' });
  assert.equal(single.status, 0, single.stderr);
  const singleJson = JSON.parse(single.stdout);
  assert.equal(singleJson.count, 3);
  assert.equal(singleJson.msPerFrame.median, 57.6);

  const cmp = spawnSync(
    process.execPath,
    [SCRIPT_PATH, '--compare', basePath, candPath, '--json', '--md-out', mdPath],
    { encoding: 'utf8' }
  );
  assert.equal(cmp.status, 0, cmp.stderr);
  const cmpJson = JSON.parse(cmp.stdout);
  assert.equal(cmpJson.verdict, 'IMPROVED');
  assert.ok(fs.existsSync(mdPath));
  const mdContent = fs.readFileSync(mdPath, 'utf8');
  assert.match(mdContent, /IMPROVED/);
  assert.match(mdContent, /57\.6/);
  assert.match(mdContent, /44\.0/);
  // Existing logs without heap-timeline or lockfree-views lines stay clean (no extra rows)
  assert.doesNotMatch(mdContent, /Heap pass/i);
  assert.doesNotMatch(mdContent, /Unwatched submit/i);
  assert.doesNotMatch(mdContent, /Lock-free/i);
});

test('parseHeapTimelineLine parses PR #78 5-second heap timeline lines including ANSI codes', () => {
  const line =
    '\u001b[2m2026-12-12T10:00:15.102Z\u001b[0m \u001b[32m INFO\u001b[0m larp_gpu::host: frame timeline: heap pass 1.00 passes/frame, walk 0.75 ms/frame, 120 views, 14 copies; unwatched whole copies at submit 2.50 ms/frame 5.0 MB/frame (3 copies), heap-pass share 1.50 ms/frame 3.0 MB/frame (asked 4.0 MB over 2 copies, 1 skipped by the 1/frame gate)';
  const parsed = parseHeapTimelineLine(line);
  assert.ok(parsed);
  assert.equal(parsed.passesPerFrame, 1.0);
  assert.equal(parsed.walkMs, 0.75);
  assert.equal(parsed.views, 120);
  assert.equal(parsed.copies, 14);
  assert.equal(parsed.unwatchedMs, 2.5);
  assert.equal(parsed.unwatchedMb, 5.0);
  assert.equal(parsed.unwatchedCopies, 3);
  assert.equal(parsed.heapShareMs, 1.5);
  assert.equal(parsed.heapShareMb, 3.0);
  assert.equal(parsed.askedMb, 4.0);
  assert.equal(parsed.askedCopies, 2);
  assert.equal(parsed.skippedByGate, 1);
  // Appended walk phases breakdown stays backwards-compatible with parseHeapTimelineLine.
  const withPhases = `${line}; walk phases: events 0.12 ms, slots 0.34 ms, spans 0.05 ms, asks 0.24 ms`;
  assert.deepEqual(parseHeapTimelineLine(withPhases), parsed);
  assert.equal(parseHeapTimelineLine('unrelated info line'), null);
});

test('parseLockfreeStatsLine parses PR #79 5-second lockfree views stats lines including ANSI codes', () => {
  const line =
    '\u001b[2m2026-12-12T10:00:15.103Z\u001b[0m \u001b[32m INFO\u001b[0m larp_gpu::host: frame timeline: lockfree views per frame: made fast 2400 hits / 12 misses (99.5% hit); VIEWS cache 8100 hits / 40 misses (99.5% hit)';
  const parsed = parseLockfreeStatsLine(line);
  assert.ok(parsed);
  assert.equal(parsed.madeHits, 2400);
  assert.equal(parsed.madeMisses, 12);
  assert.equal(parsed.madeHitPct, 99.5);
  assert.equal(parsed.viewsHits, 8100);
  assert.equal(parsed.viewsMisses, 40);
  assert.equal(parsed.viewsHitPct, 99.5);
  assert.equal(parseLockfreeStatsLine('unrelated info line'), null);
});

test('summarizeFpsLog and compareFpsLogs aggregate PR #78/#79 gameplay medians and render Markdown rows only when present in either log', () => {
  const baseWithHeap = [
    // Menu window (filtered out by --min-draws 1000)
    '2026-12-12T10:00:00.100Z  INFO larp_gpu::host: 120.0 fps, 8.3 ms/frame (2.1 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 42 draws/frame; dropped per frame: 0',
    '2026-12-12T10:00:00.102Z  INFO larp_gpu::host: frame timeline: heap pass 0.00 passes/frame, walk 0.01 ms/frame, 2 views, 0 copies; unwatched whole copies at submit 0.00 ms/frame 0.0 MB/frame (0 copies), heap-pass share 0.00 ms/frame 0.0 MB/frame (asked 0.0 MB over 0 copies, 0 skipped by the 1/frame gate)',
    // Gameplay windows
    '2026-12-12T10:00:10.100Z  INFO larp_gpu::host: 16.0 fps, 62.5 ms/frame (24.0 ms preparing: copies 0.2 ms 0.4 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8000 draws/frame; dropped per frame: 0',
    '2026-12-12T10:00:10.102Z  INFO larp_gpu::host: frame timeline: heap pass 1.00 passes/frame, walk 2.20 ms/frame, 180 views, 18 copies; unwatched whole copies at submit 3.00 ms/frame 6.0 MB/frame (4 copies), heap-pass share 1.80 ms/frame 3.6 MB/frame (asked 5.0 MB over 3 copies, 2 skipped by the 1/frame gate)',
    '2026-12-12T10:00:15.100Z  INFO larp_gpu::host: 17.4 fps, 57.6 ms/frame (23.3 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8134 draws/frame; dropped per frame: 0',
    '2026-12-12T10:00:15.102Z  INFO larp_gpu::host: frame timeline: heap pass 1.00 passes/frame, walk 2.00 ms/frame, 160 views, 16 copies; unwatched whole copies at submit 2.40 ms/frame 4.8 MB/frame (3 copies), heap-pass share 1.40 ms/frame 2.8 MB/frame (asked 4.0 MB over 2 copies, 1 skipped by the 1/frame gate)',
  ].join('\n');

  const candWithHeapAndLockfree = [
    // Menu window (filtered out)
    '2026-12-12T10:05:00.100Z  INFO larp_gpu::host: 120.0 fps, 8.3 ms/frame (2.1 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 40 draws/frame; dropped per frame: 0',
    '2026-12-12T10:05:00.103Z  INFO larp_gpu::host: frame timeline: lockfree views per frame: made fast 5 hits / 5 misses (50.0% hit); VIEWS cache 10 hits / 10 misses (50.0% hit)',
    // Gameplay windows
    '2026-12-12T10:05:10.100Z  INFO larp_gpu::host: 22.0 fps, 45.5 ms/frame (17.0 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8100 draws/frame; dropped per frame: 0',
    '2026-12-12T10:05:10.102Z  INFO larp_gpu::host: frame timeline: heap pass 1.00 passes/frame, walk 1.50 ms/frame, 140 views, 12 copies; unwatched whole copies at submit 1.80 ms/frame 3.6 MB/frame (2 copies), heap-pass share 1.00 ms/frame 2.0 MB/frame (asked 3.0 MB over 2 copies, 1 skipped by the 1/frame gate)',
    '2026-12-12T10:05:10.103Z  INFO larp_gpu::host: frame timeline: lockfree views per frame: made fast 2500 hits / 25 misses (99.0% hit); VIEWS cache 8200 hits / 82 misses (99.0% hit)',
    '2026-12-12T10:05:15.100Z  INFO larp_gpu::host: 22.7 fps, 44.0 ms/frame (16.5 ms preparing: copies 0.1 ms 0.3 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), 8150 draws/frame; dropped per frame: 0',
    '2026-12-12T10:05:15.102Z  INFO larp_gpu::host: frame timeline: heap pass 1.00 passes/frame, walk 1.30 ms/frame, 120 views, 10 copies; unwatched whole copies at submit 1.40 ms/frame 2.8 MB/frame (2 copies), heap-pass share 0.80 ms/frame 1.6 MB/frame (asked 2.4 MB over 1 copies, 1 skipped by the 1/frame gate)',
    '2026-12-12T10:05:15.103Z  INFO larp_gpu::host: frame timeline: lockfree views per frame: made fast 2700 hits / 13 misses (99.5% hit); VIEWS cache 8400 hits / 20 misses (99.8% hit)',
  ].join('\n');

  const base = summarizeFpsLog(parseFpsLog(baseWithHeap), { minDraws: 1000 });
  const cand = summarizeFpsLog(parseFpsLog(candWithHeapAndLockfree), { minDraws: 1000 });

  assert.ok(base.heapTimeline);
  assert.equal(base.heapTimeline.count, 2);
  assert.equal(base.heapTimeline.walkMs, 2.1);
  assert.equal(base.heapTimeline.unwatchedMs, 2.7);
  assert.equal(base.heapTimeline.unwatchedMb, 5.4);
  assert.equal(base.heapTimeline.heapShareMs, 1.6);
  assert.equal(base.heapTimeline.skippedByGate, 1.5);
  assert.equal(base.lockfreeViews, null);

  assert.ok(cand.heapTimeline);
  assert.equal(cand.heapTimeline.count, 2);
  assert.equal(cand.heapTimeline.walkMs, 1.4);
  assert.equal(cand.heapTimeline.unwatchedMs, 1.6);

  assert.ok(cand.lockfreeViews);
  assert.equal(cand.lockfreeViews.count, 2);
  assert.equal(cand.lockfreeViews.madeHits, 2600);
  assert.equal(cand.lockfreeViews.madeHitPct, 99.25);
  assert.equal(cand.lockfreeViews.viewsHits, 8300);
  assert.equal(cand.lockfreeViews.viewsHitPct, 99.4);

  const summaryText = formatSummaryText(cand);
  assert.match(summaryText, /Heap pass:/i);
  assert.match(summaryText, /Lock-free:/i);

  const cmp = compareFpsLogs(base, cand);
  assert.ok(cmp.heapTimelineDeltas);
  assert.equal(cmp.heapTimelineDeltas.walkMs.baseline, 2.1);
  assert.equal(cmp.heapTimelineDeltas.walkMs.candidate, 1.4);
  assert.ok(cmp.heapTimelineDeltas.walkMs.delta < 0);

  // Present in candidate only -> still included in JSON & Markdown table
  assert.ok(cmp.lockfreeViewsDeltas);
  assert.equal(cmp.lockfreeViewsDeltas.madeHitPct.baseline, null);
  assert.equal(cmp.lockfreeViewsDeltas.madeHitPct.candidate, 99.25);
  assert.equal(cmp.lockfreeViewsDeltas.viewsHitPct.baseline, null);
  assert.equal(cmp.lockfreeViewsDeltas.viewsHitPct.candidate, 99.4);

  const md = formatCompareMarkdown(cmp);
  assert.match(md, /Heap pass walk/);
  assert.match(md, /Unwatched submit copies/);
  assert.match(md, /Lock-free made fast hit rate/);
  assert.match(md, /Lock-free VIEWS cache hit rate/);
  assert.match(md, /99\.3%/);
  assert.match(md, /99\.4%/);

  // Every row inside the Markdown comparison table must be a valid pipe-delimited row
  // (no stray plain-text summary lines leaking into GFM tables).
  const mdLines = md.trimEnd().split('\n');
  const tableStart = mdLines.indexOf('| Metric | Baseline | Candidate | Delta |');
  assert.ok(tableStart >= 0, 'expected Markdown comparison table header');
  for (let i = tableStart; i < mdLines.length; i += 1) {
    const line = mdLines[i];
    if (line === '') break;
    assert.ok(
      line.startsWith('| ') && line.endsWith(' |'),
      `unexpected non-table row inside Markdown table: ${JSON.stringify(line)}`
    );
  }

  const cmpText = formatCompareText(cmp);
  assert.match(cmpText, /Heap pass/i);
  assert.match(cmpText, /Lock-free/i);

  // When absent in both logs, extra rows are omitted cleanly
  const cleanBase = summarizeFpsLog(parseFpsLog(REALISTIC_BASELINE_LOG));
  const cleanCand = summarizeFpsLog(parseFpsLog(REALISTIC_CANDIDATE_IMPROVED_LOG));
  assert.equal(cleanBase.heapTimeline, null);
  assert.equal(cleanBase.lockfreeViews, null);
  const cleanCmp = compareFpsLogs(cleanBase, cleanCand);
  assert.equal(cleanCmp.heapTimelineDeltas, null);
  assert.equal(cleanCmp.lockfreeViewsDeltas, null);
  const cleanMd = formatCompareMarkdown(cleanCmp);
  assert.doesNotMatch(cleanMd, /Heap pass/i);
  assert.doesNotMatch(cleanMd, /Unwatched submit/i);
  assert.doesNotMatch(cleanMd, /Lock-free/i);
});
