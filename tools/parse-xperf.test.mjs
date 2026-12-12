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
  extractProcessPid,
  readTextAutoEncoding,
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

const XPERF_REAL_4COL_COMBINED = [
  'BeginHeader',
  'SampledProfile',
  'EndHeader',
  '   Process Name ( PID),     Weight,    Usage %,          Module Name!Function Name',
  '         System (   4),      23360,       0.00,            "Unknown"!"Unknown"',
  '  nohitch-runtime.exe (12164), 11345000,   0.92,  nohitch-runtime.exe!larp_gpu::draw::State::stage_lists',
  '  nohitch-runtime.exe (12164),  5200000,   0.42,  nohitch-runtime.exe!alloc::vec::from_iter<tuple$<u32,enum2$<core::option::Option<u32>, u64>>, alloc::alloc::Global>',
  '  nohitch-runtime.exe (12164),  1800000,   0.15,  nohitch-runtime.exe!alloc::vec::from_iter<tuple$<u32,enum2$<core::option::Option<u32>, u64>>, alloc::alloc::Global>',
  '  nohitch-runtime.exe (99999),  4000000,   0.32,  nohitch-runtime.exe!larp_gpu::draw::State::flush_other',
  '          Total,        22368360,     1.81, ',
].join('\r\n');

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

test('extractProcessPid extracts numeric PID and returns null when absent', () => {
  assert.equal(extractProcessPid('nohitch-runtime.exe (12164)'), 12164);
  assert.equal(extractProcessPid('System (   4)'), 4);
  assert.equal(extractProcessPid('Idle (    0)'), 0);
  assert.equal(extractProcessPid('larp.exe'), null);
});

test('parseXperfTable parses real 4-column Module Name!Function Name with unquoted Rust generics and quoted Unknown', () => {
  const rows = parseXperfTable(XPERF_REAL_4COL_COMBINED);
  assert.equal(rows.length, 5); // excludes Total row

  const sysRow = rows[0];
  assert.equal(sysRow.process, 'System');
  assert.equal(sysRow.pid, 4);
  assert.equal(sysRow.weight, 23360);
  assert.equal(sysRow.module, 'Unknown');
  assert.equal(sysRow.symbol, 'Unknown');

  const stageRow = rows[1];
  assert.equal(stageRow.process, 'nohitch-runtime.exe');
  assert.equal(stageRow.pid, 12164);
  assert.equal(stageRow.weight, 11345000);
  assert.equal(stageRow.usagePct, 0.92);
  assert.equal(stageRow.module, 'nohitch-runtime.exe');
  assert.equal(stageRow.symbol, 'larp_gpu::draw::State::stage_lists');

  const genericRow = rows[2];
  assert.equal(genericRow.module, 'nohitch-runtime.exe');
  assert.equal(
    genericRow.symbol,
    'alloc::vec::from_iter<tuple$<u32,enum2$<core::option::Option<u32>, u64>>, alloc::alloc::Global>'
  );

  const summary = summarizeXperf(rows, { processes: ['nohitch-runtime'], top: 20 });
  assert.equal(summary.totalWeight, 22368360);
  assert.equal(summary.targetWeight, 22345000);
  assert.equal(summary.hotspots.length, 3);
  assert.equal(summary.hotspots[0].key, 'nohitch-runtime.exe!larp_gpu::draw::State::stage_lists');
  assert.equal(summary.hotspots[0].weight, 11345000);
  assert.equal(
    summary.hotspots[1].key,
    'nohitch-runtime.exe!alloc::vec::from_iter<tuple$<u32,enum2$<core::option::Option<u32>, u64>>, alloc::alloc::Global>'
  );
  assert.equal(summary.hotspots[1].weight, 7000000); // 5200000 + 1800000 aggregated

  const allSummary = summarizeXperf(rows, { all: true, top: 20 });
  const unknownHotspot = allSummary.hotspots.find((h) => h.key === 'Unknown!Unknown');
  assert.ok(unknownHotspot);
  assert.equal(unknownHotspot.weight, 23360);
});

test('readTextAutoEncoding and CLI handle UTF-16LE BOM, UTF-8 BOM, and plain UTF-8 files', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-xperf-enc-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const utf16Path = path.join(dir, 'profile-utf16le.txt');
  const utf8BomPath = path.join(dir, 'profile-utf8bom.txt');
  const utf8Path = path.join(dir, 'profile-utf8.txt');

  const utf16Buf = Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(XPERF_REAL_4COL_COMBINED, 'utf16le')]);
  const utf8BomBuf = Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(XPERF_REAL_4COL_COMBINED, 'utf8')]);
  fs.writeFileSync(utf16Path, utf16Buf);
  fs.writeFileSync(utf8BomPath, utf8BomBuf);
  fs.writeFileSync(utf8Path, XPERF_REAL_4COL_COMBINED, 'utf8');

  assert.equal(readTextAutoEncoding(utf16Path), XPERF_REAL_4COL_COMBINED);
  assert.equal(readTextAutoEncoding(utf8BomPath), XPERF_REAL_4COL_COMBINED);
  assert.equal(readTextAutoEncoding(utf8Path), XPERF_REAL_4COL_COMBINED);

  const cli = spawnSync(process.execPath, [SCRIPT_PATH, utf16Path, '--json'], { encoding: 'utf8' });
  assert.equal(cli.status, 0, cli.stderr);
  const parsed = JSON.parse(cli.stdout);
  assert.equal(parsed.rowCount, 5);
  assert.equal(parsed.targetWeight, 22345000);
  assert.equal(parsed.hotspots.length, 3);
  assert.equal(
    parsed.hotspots[1].key,
    'nohitch-runtime.exe!alloc::vec::from_iter<tuple$<u32,enum2$<core::option::Option<u32>, u64>>, alloc::alloc::Global>'
  );
});

test('--pid filters by exact PID alone and alongside --process', (t) => {
  const rows = parseXperfTable(XPERF_REAL_4COL_COMBINED);

  const pid12164 = summarizeXperf(rows, { pid: 12164 });
  assert.equal(pid12164.targetWeight, 18345000); // 11345000 + 5200000 + 1800000 (excludes PID 99999 and 4)
  assert.equal(pid12164.hotspots.length, 2);

  const pid4 = summarizeXperf(rows, { pid: 4 });
  assert.equal(pid4.targetWeight, 23360);
  assert.equal(pid4.hotspots.length, 1);
  assert.equal(pid4.hotspots[0].key, 'Unknown!Unknown');

  const mismatched = summarizeXperf(rows, { processes: ['System'], pid: 12164 });
  assert.equal(mismatched.targetWeight, 0);
  assert.deepEqual(mismatched.hotspots, []);

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-xperf-pid-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const tracePath = path.join(dir, 'trace.txt');
  fs.writeFileSync(
    tracePath,
    Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(XPERF_REAL_4COL_COMBINED, 'utf16le')])
  );

  const cliPid = spawnSync(process.execPath, [SCRIPT_PATH, tracePath, '--pid', '12164', '--json'], {
    encoding: 'utf8',
  });
  assert.equal(cliPid.status, 0, cliPid.stderr);
  const pidJson = JSON.parse(cliPid.stdout);
  assert.equal(pidJson.targetWeight, 18345000);
  assert.equal(pidJson.hotspots.length, 2);

  const cliProcAndPid = spawnSync(
    process.execPath,
    [SCRIPT_PATH, tracePath, '--process', 'nohitch-runtime', '--pid', '99999', '--json'],
    { encoding: 'utf8' }
  );
  assert.equal(cliProcAndPid.status, 0, cliProcAndPid.stderr);
  const procPidJson = JSON.parse(cliProcAndPid.stdout);
  assert.equal(procPidJson.targetWeight, 4000000);
  assert.equal(procPidJson.hotspots.length, 1);
  assert.equal(procPidJson.hotspots[0].key, 'nohitch-runtime.exe!larp_gpu::draw::State::flush_other');

  const cliBadPid = spawnSync(process.execPath, [SCRIPT_PATH, tracePath, '--pid', 'notanumber'], {
    encoding: 'utf8',
  });
  assert.notEqual(cliBadPid.status, 0);

  const cliBarePid = spawnSync(process.execPath, [SCRIPT_PATH, tracePath, '--pid'], {
    encoding: 'utf8',
  });
  assert.notEqual(cliBarePid.status, 0);
  assert.match(cliBarePid.stderr, /Missing value for --pid/);
});

test('--compare rejects --pid, API rejects empty/non-integer pid, and PID-less input warns clearly', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-xperf-pid-edge-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const aPath = path.join(dir, 'a.txt');
  const bPath = path.join(dir, 'b.txt');
  const noPidPath = path.join(dir, 'nopid.csv');
  fs.writeFileSync(aPath, XPERF_DETAIL_WITH_SYMBOLS, 'utf8');
  fs.writeFileSync(bPath, XPERF_CANDIDATE_WITH_SYMBOLS, 'utf8');
  fs.writeFileSync(
    noPidPath,
    [
      'Process,Module,Function,Weight (in view),% Weight',
      '"nohitch-runtime.exe","nohitch-runtime.exe","larp_gpu::draw::emit_draw","500.0",50.0',
    ].join('\n'),
    'utf8'
  );

  // 1. CLI --compare + --pid must fail clearly instead of returning a bogus 0-weight diff
  const cmpPid = spawnSync(process.execPath, [SCRIPT_PATH, '--compare', aPath, bPath, '--pid', '12340'], {
    encoding: 'utf8',
  });
  assert.notEqual(cmpPid.status, 0);
  assert.match(cmpPid.stderr, /--pid cannot be used with --compare/);

  // 2. --help should not advertise --pid on --compare
  const help = spawnSync(process.execPath, [SCRIPT_PATH, '--help'], { encoding: 'utf8' });
  assert.equal(help.status, 0, help.stderr);
  const compareLine = help.stdout.split(/\r?\n/).find((l) => l.includes('--compare')) || '';
  assert.doesNotMatch(compareLine, /--pid/);

  // 3. API rejects empty string, whitespace, booleans, floats, and negatives
  const rows = parseXperfTable(XPERF_DETAIL_WITH_SYMBOLS);
  for (const bad of ['', '   ', false, true, -1, 1.5, 'abc']) {
    assert.throws(() => summarizeXperf(rows, { pid: bad }), /Invalid pid filter/);
  }

  // 4. Input with no PID values emits a clear warning when --pid is passed
  const noPidRows = parseXperfTable(fs.readFileSync(noPidPath, 'utf8'));
  const noPidSummary = summarizeXperf(noPidRows, { pid: 1234 });
  assert.equal(noPidSummary.targetWeight, 0);
  assert.match(noPidSummary.warning || '', /no PID values/i);
  assert.match(formatXperfText(noPidSummary), /Warning:.*no PID values/i);

  const cliNoPid = spawnSync(process.execPath, [SCRIPT_PATH, noPidPath, '--pid', '1234'], { encoding: 'utf8' });
  assert.equal(cliNoPid.status, 0, cliNoPid.stderr);
  assert.match(cliNoPid.stdout, /Warning:.*no PID values/i);
  assert.match(cliNoPid.stderr, /warning:.*no PID values/i);
});
