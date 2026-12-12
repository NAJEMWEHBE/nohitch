import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

import {
  parseCsvLine,
  normalizeProcessName,
  parseXperfTable,
  summarizeXperf,
  compareXperf,
  formatXperfText,
  formatXperfCompareText,
  formatXperfCompareMarkdown,
} from './parse-xperf.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SCRIPT_PATH = path.join(__dirname, 'parse-xperf.mjs');

const XPERF_DETAIL_WITH_SYMBOLS = [
  'BeginHeader',
  'SampledProfile',
  'EndHeader',
  'Process Name ( PID), Weight, Usage %, Module Name, Function',
  'Idle (    0), 500.00, 50.00, ntoskrnl.exe, KiIdleLoop',
  'nohitch-runtime.exe (12340), 180.00, 18.00, nohitch-runtime.exe, "larp_gpu::descriptor::stage::alloc<View, 64>"',
  'nohitch-runtime.exe (12340), 20.00, 2.00, nohitch-runtime.exe, "larp_gpu::descriptor::stage::alloc<View, 64>"',
  'nohitch-runtime.exe (12340), 120.00, 12.00, nohitch-runtime.exe, "larp_gpu::draw::emit_draw"',
  'larp.exe ( 4321), 80.00, 8.00, d3d12core.dll, CCommandList::DrawIndexedInstanced',
  'dwm.exe ( 1000), 100.00, 10.00, dwmcore.dll, CComposition::Present',
  'Total, 1000.00, 100.00, , ',
].join('\n');

const XPERF_CANDIDATE_WITH_SYMBOLS = [
  'Process Name ( PID), Weight, Usage %, Module Name, Function',
  'Idle (    0), 600.00, 60.00, ntoskrnl.exe, KiIdleLoop',
  'nohitch-runtime.exe (12340), 80.00, 8.00, nohitch-runtime.exe, "larp_gpu::descriptor::stage::alloc<View, 64>"',
  'nohitch-runtime.exe (12340), 120.00, 12.00, nohitch-runtime.exe, "larp_gpu::draw::emit_draw"',
  'larp.exe ( 4321), 100.00, 10.00, d3d12core.dll, CCommandList::DrawIndexedInstanced',
  'dwm.exe ( 1000), 100.00, 10.00, dwmcore.dll, CComposition::Present',
  'Total, 1000.00, 100.00, , ',
].join('\n');

const XPERF_MODULES_ONLY = [
  'Process Name ( PID), Weight, Usage %, Module Name',
  'nohitch-runtime.exe (8888), 300.0, 30.0, nohitch-runtime.exe',
  'nohitch-runtime.exe (8888), 200.0, 20.0, d3d12core.dll',
  'System (4), 500.0, 50.0, ntoskrnl.exe',
].join('\n');

const WPAEXPORTER_CSV = [
  'Process,Module,Function,Weight (in view),% Weight',
  '"nohitch-runtime.exe (5555)","nohitch-runtime.exe","larp_gpu::barriers::flush_batch<Direct, 4>","1,250.50",45.20',
  '"nohitch-runtime.exe (5555)","d3d12core.dll","D3D12::ResourceBarrier","749.50",27.10',
  '"explorer.exe (2222)","user32.dll","DispatchMessageW","500.00",18.08',
].join('\n');

test('parseCsvLine handles quoted commas, escaped quotes, and trims unquoted whitespace', () => {
  assert.deepEqual(
    parseCsvLine('nohitch-runtime.exe (12340), 180.00, 18.00, nohitch-runtime.exe, "larp_gpu::stage::alloc<A, B>"'),
    ['nohitch-runtime.exe (12340)', '180.00', '18.00', 'nohitch-runtime.exe', 'larp_gpu::stage::alloc<A, B>']
  );
  assert.deepEqual(parseCsvLine('"a""b", "1,234.5" , plain'), ['a"b', '1,234.5', 'plain']);
});

test('normalizeProcessName removes PID suffix cleanly', () => {
  assert.equal(normalizeProcessName('nohitch-runtime.exe (12340)'), 'nohitch-runtime.exe');
  assert.equal(normalizeProcessName('Idle (    0)'), 'Idle');
  assert.equal(normalizeProcessName('larp.exe'), 'larp.exe');
});

test('parseXperfTable and summarizeXperf parse detail tables, aggregate duplicates, filter processes, and ignore Total rows', () => {
  const rows = parseXperfTable(XPERF_DETAIL_WITH_SYMBOLS);
  assert.equal(rows.length, 6); // excludes Total row

  const summary = summarizeXperf(rows, { processes: ['nohitch-runtime', 'larp'], top: 20 });
  assert.equal(summary.totalWeight, 1000);
  assert.equal(summary.targetWeight, 400); // 180 + 20 + 120 + 80
  assert.ok(Math.abs(summary.targetPctOfTotal - 40.0) < 1e-6);
  assert.equal(summary.hotspots.length, 3);

  // Ranked descending: alloc (200) -> emit_draw (120) -> DrawIndexedInstanced (80)
  const [first, second, third] = summary.hotspots;
  assert.equal(first.key, 'nohitch-runtime.exe!larp_gpu::descriptor::stage::alloc<View, 64>');
  assert.equal(first.weight, 200);
  assert.ok(Math.abs(first.pctOfTarget - 50.0) < 1e-6);
  assert.ok(Math.abs(first.pctOfTotal - 20.0) < 1e-6);

  assert.equal(second.key, 'nohitch-runtime.exe!larp_gpu::draw::emit_draw');
  assert.equal(second.weight, 120);
  assert.ok(Math.abs(second.pctOfTarget - 30.0) < 1e-6);

  assert.equal(third.key, 'd3d12core.dll!CCommandList::DrawIndexedInstanced');
  assert.equal(third.weight, 80);

  // --all includes Idle and dwm too
  const allSummary = summarizeXperf(rows, { all: true, top: 20 });
  assert.equal(allSummary.targetWeight, 1000);
  assert.equal(allSummary.hotspots[0].key, 'ntoskrnl.exe!KiIdleLoop');
});

test('parseXperfTable parses module-only xperf tables and wpaexporter CSV exports', () => {
  const modRows = parseXperfTable(XPERF_MODULES_ONLY);
  const modSummary = summarizeXperf(modRows, { processes: ['nohitch-runtime'] });
  assert.equal(modSummary.targetWeight, 500);
  assert.equal(modSummary.hotspots[0].key, 'nohitch-runtime.exe');
  assert.ok(Math.abs(modSummary.hotspots[0].pctOfTarget - 60.0) < 1e-6);
  assert.ok(Math.abs(modSummary.hotspots[0].pctOfTotal - 30.0) < 1e-6);

  const wpaRows = parseXperfTable(WPAEXPORTER_CSV);
  const wpaSummary = summarizeXperf(wpaRows, { processes: ['nohitch-runtime'] });
  assert.equal(wpaSummary.totalWeight, 2500);
  assert.equal(wpaSummary.targetWeight, 2000);
  assert.equal(wpaSummary.hotspots[0].key, 'nohitch-runtime.exe!larp_gpu::barriers::flush_batch<Direct, 4>');
  assert.equal(wpaSummary.hotspots[0].weight, 1250.5);
  assert.ok(Math.abs(wpaSummary.hotspots[0].pctOfTarget - 62.525) < 1e-3);
});

test('summarizeXperf handles empty input and zero matching processes gracefully', () => {
  const empty = summarizeXperf(parseXperfTable(''));
  assert.equal(empty.totalWeight, 0);
  assert.equal(empty.targetWeight, 0);
  assert.deepEqual(empty.hotspots, []);

  const noMatch = summarizeXperf(parseXperfTable(XPERF_MODULES_ONLY), { processes: ['nonexistent'] });
  assert.equal(noMatch.totalWeight, 1000);
  assert.equal(noMatch.targetWeight, 0);
  assert.deepEqual(noMatch.hotspots, []);
});

test('compareXperf computes weight and percentage deltas and ranks biggest movers', () => {
  const base = summarizeXperf(parseXperfTable(XPERF_DETAIL_WITH_SYMBOLS), { processes: ['nohitch-runtime', 'larp'] });
  const cand = summarizeXperf(parseXperfTable(XPERF_CANDIDATE_WITH_SYMBOLS), { processes: ['nohitch-runtime', 'larp'] });

  const diff = compareXperf(base, cand, { top: 20 });
  assert.equal(diff.baselineTargetWeight, 400);
  assert.equal(diff.candidateTargetWeight, 300);
  assert.equal(diff.deltaTargetWeight, -100);

  const alloc = diff.changes.find((c) => c.key.includes('descriptor::stage::alloc'));
  assert.ok(alloc);
  assert.equal(alloc.baselineWeight, 200);
  assert.equal(alloc.candidateWeight, 80);
  assert.equal(alloc.deltaWeight, -120);
  assert.ok(alloc.deltaTotalPctPoints < -11.9);

  const text = formatXperfText(base);
  assert.match(text, /descriptor::stage::alloc/);
  const cmpText = formatXperfCompareText(diff);
  assert.match(cmpText, /-120/);
  const cmpMd = formatXperfCompareMarkdown(diff);
  assert.match(cmpMd, /\| Hotspot \|/);
});

test('CLI supports single-file JSON and --compare with --md-out', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-xperf-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const aPath = path.join(dir, 'a.txt');
  const bPath = path.join(dir, 'b.txt');
  const mdPath = path.join(dir, 'diff.md');
  fs.writeFileSync(aPath, XPERF_DETAIL_WITH_SYMBOLS, 'utf8');
  fs.writeFileSync(bPath, XPERF_CANDIDATE_WITH_SYMBOLS, 'utf8');

  const single = spawnSync(process.execPath, [SCRIPT_PATH, aPath, '--json'], { encoding: 'utf8' });
  assert.equal(single.status, 0, single.stderr);
  const parsed = JSON.parse(single.stdout);
  assert.equal(parsed.targetWeight, 400);
  assert.equal(parsed.hotspots.length, 3);

  const cmp = spawnSync(
    process.execPath,
    [SCRIPT_PATH, '--compare', aPath, bPath, '--json', '--md-out', mdPath],
    { encoding: 'utf8' }
  );
  assert.equal(cmp.status, 0, cmp.stderr);
  const cmpJson = JSON.parse(cmp.stdout);
  assert.equal(cmpJson.deltaTargetWeight, -100);
  assert.ok(fs.existsSync(mdPath));
  assert.match(fs.readFileSync(mdPath, 'utf8'), /descriptor::stage::alloc/);
});
