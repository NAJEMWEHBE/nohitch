import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SCRIPT_PATH = path.join(__dirname, 'fps-ab-launch.ps1');
const IS_WINDOWS = process.platform === 'win32';
const PS_EXE = 'powershell.exe';

const SINGLE_VAR_VARIANTS = {
  'card-times': { key: 'LARP_CARD_TIMES', baseline: '0', value: '1' },
  'async-submit': { key: 'LARP_ASYNC_SUBMIT', baseline: '0', value: '1' },
  'bind-cache': { key: 'LARP_BIND_CACHE', baseline: '0', value: '1' },
  'heap-inline': { key: 'LARP_HEAP_COPY_QUEUE', baseline: '1', value: '0' },
  'subrender-5': { key: 'LARP_SUBRENDER_WORKERS', baseline: '8', value: '5' },
  'cores-shared': { key: 'LARP_CORES', baseline: 'fast', value: 'fast-shared' },
  'lockfree-views': { key: 'LARP_LOCKFREE_VIEWS', baseline: '0', value: '1' },
};

function runDryRun(extraArgs = []) {
  const args = [
    '-NoProfile',
    '-NonInteractive',
    '-ExecutionPolicy',
    'Bypass',
    '-File',
    SCRIPT_PATH,
    '-RuntimeExe',
    'C:\\stub\\nohitch-runtime.exe',
    '-TitleExe',
    'C:\\stub\\title.exe',
    '-LogDir',
    'C:\\stub\\logs',
    '-DryRun',
    ...extraArgs,
  ];
  const res = spawnSync(PS_EXE, args, { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir() });
  if (res.error) throw res.error;
  return { status: res.status, stdout: res.stdout || '', stderr: res.stderr || '' };
}

test('fps-ab-launch.ps1 follows Windows PowerShell 5.1 discipline and contains no hardcoded personal paths', () => {
  const text = fs.readFileSync(SCRIPT_PATH, 'utf8');

  // No script-module cmdlets that break under PS 5.1 launched from PS 7
  for (const cmd of [
    'Get-FileHash',
    'New-TemporaryFile',
    'New-Guid',
    'Format-Hex',
    'Import-PowerShellDataFile',
    'Compress-Archive',
    'Expand-Archive',
  ]) {
    assert.ok(!new RegExp(`\\b${cmd}\\b`, 'i').test(text), `fps-ab-launch.ps1 calls ${cmd}`);
  }

  // No PowerShell 7-only operators (??, ??, &&, ||) outside comments/strings
  assert.ok(!/\?\?=|\?\?/.test(text), 'fps-ab-launch.ps1 uses PS 7 null-coalescing operator');
  assert.ok(!/&&|\|\|/.test(text), 'fps-ab-launch.ps1 uses PS 7 pipeline chain operator');

  // All expected variants are defined in the script
  for (const v of ['baseline', ...Object.keys(SINGLE_VAR_VARIANTS), 'custom']) {
    assert.match(text, new RegExp(`'${v}'`), `variant '${v}' missing from fps-ab-launch.ps1`);
  }

  // Strictly no hardcoded user profile paths or private IPs
  assert.doesNotMatch(text, /[A-Z]:\\Users\\/i);
});

test('DryRun baseline sets LARP_FRAME_TIMELINE=1, resets every FPS toggle, and produces empty envDiff', { skip: !IS_WINDOWS }, () => {
  const res = runDryRun(['-Variant', 'baseline']);
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const plan = JSON.parse(res.stdout);

  assert.equal(plan.dryRun, true);
  assert.equal(plan.variant, 'baseline');
  assert.deepEqual(plan.arguments, ['run', 'C:\\stub\\title.exe', '--execute']);
  assert.equal(plan.env.LARP_FRAME_TIMELINE, '1');
  assert.equal(plan.env.LARP_CARD_TIMES, '0');
  assert.equal(plan.env.LARP_ASYNC_SUBMIT, '0');
  assert.equal(plan.env.LARP_BIND_CACHE, '0');
  assert.equal(plan.env.LARP_HEAP_COPY_QUEUE, '1');
  assert.equal(plan.env.LARP_SUBRENDER_WORKERS, '8');
  assert.equal(plan.env.LARP_ASYNC_COMPUTE, '0');
  assert.equal(plan.env.LARP_CORES, 'fast');
  assert.equal(plan.env.LARP_LOCKFREE_VIEWS, '0');
  assert.deepEqual(plan.envDiff, {});
});

test('every named A/B variant changes EXACTLY ONE env variable from baseline and keeps LARP_FRAME_TIMELINE=1', { skip: !IS_WINDOWS }, () => {
  const baseRes = runDryRun(['-Variant', 'baseline']);
  assert.equal(baseRes.status, 0, baseRes.stderr);
  const basePlan = JSON.parse(baseRes.stdout);

  for (const [variant, expected] of Object.entries(SINGLE_VAR_VARIANTS)) {
    const res = runDryRun(['-Variant', variant]);
    assert.equal(res.status, 0, `variant ${variant} failed: ${res.stderr || res.stdout}`);
    const plan = JSON.parse(res.stdout);

    assert.equal(plan.variant, variant);
    assert.equal(plan.env.LARP_FRAME_TIMELINE, '1', `${variant} must keep LARP_FRAME_TIMELINE=1`);

    const diffKeys = Object.keys(plan.envDiff);
    assert.deepEqual(diffKeys, [expected.key], `${variant} must change exactly one key (${expected.key}), got: ${diffKeys.join(', ')}`);
    assert.equal(plan.envDiff[expected.key].baseline, expected.baseline);
    assert.equal(plan.envDiff[expected.key].value, expected.value);

    // Cross-check full env maps directly against baseline
    const actualDiffs = Object.keys(plan.env).filter((k) => plan.env[k] !== basePlan.env[k]);
    assert.deepEqual(actualDiffs, [expected.key], `${variant} full env diff mismatch`);
  }
});

test('DryRun supports optional -Resolution, -FrameRate, -EtwSeconds, and -Variant custom', { skip: !IS_WINDOWS }, () => {
  const res = runDryRun([
    '-Variant',
    'custom',
    '-Resolution',
    '2560x1440',
    '-FrameRate',
    '120',
    '-EtwSeconds',
    '30',
  ]);
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const plan = JSON.parse(res.stdout);

  assert.equal(plan.variant, 'custom');
  assert.equal(plan.env.LARP_FRAME_TIMELINE, '1');
  assert.equal(plan.env.LARP_RESOLUTION, '2560x1440');
  assert.equal(plan.env.LARP_FRAME_RATE, '120');
  assert.equal(plan.etwSeconds, 30);
  assert.ok(plan.etwTraceFile && plan.etwTraceFile.endsWith('.etl'));
  assert.ok(Array.isArray(plan.etwCommands) && plan.etwCommands.length >= 2);
});

test('DryRun resets dirty inherited FPS env vars back to explicit baseline values', { skip: !IS_WINDOWS }, () => {
  const res = spawnSync(
    PS_EXE,
    [
      '-NoProfile',
      '-NonInteractive',
      '-ExecutionPolicy',
      'Bypass',
      '-File',
      SCRIPT_PATH,
      '-RuntimeExe',
      'C:\\stub\\nohitch-runtime.exe',
      '-TitleExe',
      'C:\\stub\\title.exe',
      '-LogDir',
      'C:\\stub\\logs',
      '-Variant',
      'baseline',
      '-DryRun',
    ],
    {
      encoding: 'utf8',
      windowsHide: true,
      cwd: os.tmpdir(),
      env: {
        ...process.env,
        LARP_BIND_CACHE: '1',
        LARP_ASYNC_SUBMIT: '1',
        LARP_HEAP_COPY_QUEUE: '0',
        LARP_CORES: 'free',
        LARP_SUBRENDER_WORKERS: '5',
      },
    }
  );
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const plan = JSON.parse(res.stdout);
  assert.equal(plan.env.LARP_BIND_CACHE, '0');
  assert.equal(plan.env.LARP_ASYNC_SUBMIT, '0');
  assert.equal(plan.env.LARP_HEAP_COPY_QUEUE, '1');
  assert.equal(plan.env.LARP_CORES, 'fast');
  assert.equal(plan.env.LARP_SUBRENDER_WORKERS, '8');
  assert.deepEqual(plan.envDiff, {});
});
