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
};

const ALL_RESET_LARP_VARS = [
  'LARP_ASYNC_COMPUTE',
  'LARP_ASYNC_SUBMIT',
  'LARP_BARRIER_COALESCE',
  'LARP_BIND_CACHE',
  'LARP_CARD_TIMES',
  'LARP_COMPUTE_DIRECT',
  'LARP_COMPUTE_QUEUE',
  'LARP_CORES',
  'LARP_DLSSFG_DIAG',
  'LARP_EDGE_DPI_AWARE',
  'LARP_EDGE_LINEAR',
  'LARP_EDGE_SCALING',
  'LARP_FRAME_TIMELINE',
  'LARP_HEAP_CHECK',
  'LARP_HEAP_COPY_QUEUE',
  'LARP_ONE_QUEUE',
  'LARP_PIPELINE_WORKERS',
  'LARP_RESOLUTION_MAX',
  'LARP_SHADER_REPLACE',
  'LARP_SHADOW_DIAG',
  'LARP_SUBRENDER_WORKERS',
  'LARP_TILED_SHADOW_LANE_PAIRS',
  'LARP_UPSCALER_SCALE',
];

function psQuote(value) {
  return "'" + String(value).replace(/'/g, "''") + "'";
}

function buildStubRuntimeExe(targetExePath) {
  const csSource = [
    'using System;',
    'public class StubRuntime {',
    '  public static void Main(string[] args) {',
    '    Console.WriteLine("ARGS=" + string.Join("|", args));',
    '    string[] keys = new string[] {',
    '      "LARP_BARRIER_COALESCE", "LARP_ONE_QUEUE", "LARP_UPSCALER_SCALE",',
    '      "LARP_PIPELINE_WORKERS", "LARP_BIND_CACHE", "LARP_FRAME_TIMELINE"',
    '    };',
    '    foreach (string k in keys) {',
    '      string v = Environment.GetEnvironmentVariable(k);',
    '      Console.WriteLine(k + "=" + (v == null ? "<unset>" : v));',
    '    }',
    '  }',
    '}',
  ].join('\n');
  const script = `Add-Type -TypeDefinition ${psQuote(csSource)} -OutputType ConsoleApplication -OutputAssembly ${psQuote(targetExePath)}`;
  const res = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', script],
    { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir() }
  );
  if (res.error) throw res.error;
  assert.equal(res.status, 0, `Failed to compile stub runtime exe: ${res.stderr || res.stdout}`);
}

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
  for (const key of ALL_RESET_LARP_VARS) {
    assert.ok(Object.prototype.hasOwnProperty.call(plan.baselineEnv, key), `baselineEnv missing ${key}`);
    assert.ok(Object.prototype.hasOwnProperty.call(plan.env, key), `env missing ${key}`);
  }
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

test('rejects lockfree-views variant until runtime supports LARP_LOCKFREE_VIEWS', { skip: !IS_WINDOWS }, () => {
  const text = fs.readFileSync(SCRIPT_PATH, 'utf8');
  assert.doesNotMatch(text, /lockfree-views/i);
  assert.doesNotMatch(text, /LARP_LOCKFREE_VIEWS/i);

  const res = runDryRun(['-Variant', 'lockfree-views']);
  assert.notEqual(res.status, 0, 'lockfree-views should be rejected by ValidateSet');
});

test('resolves relative -RuntimeExe, -TitleExe, and -LogDir when Set-Location differs from process CWD', { skip: !IS_WINDOWS }, (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-rel-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const stubExe = path.join(dir, 'nohitch-runtime.exe');
  const titleExe = path.join(dir, 'title.exe');
  buildStubRuntimeExe(stubExe);
  fs.writeFileSync(titleExe, 'stub title', 'utf8');

  const psCmd = [
    `Set-Location ${psQuote(dir)}`,
    `& ${psQuote(SCRIPT_PATH)} -RuntimeExe '.\\nohitch-runtime.exe' -TitleExe '.\\title.exe' -LogDir '.\\logs' -Variant baseline`,
  ].join('; ');

  const res = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psCmd],
    { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir() }
  );
  assert.equal(res.status, 0, res.stderr || res.stdout);

  const logsDir = path.join(dir, 'logs');
  assert.ok(fs.existsSync(logsDir), 'relative .\\logs directory was not created in Set-Location target');
  const files = fs.readdirSync(logsDir);
  const metaName = files.find((f) => f.endsWith('.meta.json'));
  const logName = files.find((f) => f.endsWith('.log'));
  assert.ok(metaName, 'meta.json not written into resolved .\\logs directory');
  assert.ok(logName, 'log file not written into resolved .\\logs directory');

  const meta = JSON.parse(fs.readFileSync(path.join(logsDir, metaName), 'utf8'));
  assert.equal(meta.runtimeExe, stubExe);
  assert.equal(meta.titleExe, titleExe);
  assert.equal(meta.logDir, logsDir);

  const logText = fs.readFileSync(path.join(logsDir, logName), 'utf8');
  assert.ok(logText.includes(`ARGS=run|${titleExe}|--execute`), `unexpected runtime args in log:\n${logText}`);
});

test('clears caller LARP_BARRIER_COALESCE, LARP_ONE_QUEUE, LARP_UPSCALER_SCALE, LARP_PIPELINE_WORKERS for baseline and restores them afterwards', { skip: !IS_WINDOWS }, (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-env-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const stubExe = path.join(dir, 'nohitch-runtime.exe');
  const titleExe = path.join(dir, 'title.exe');
  const logsDir = path.join(dir, 'logs');
  buildStubRuntimeExe(stubExe);
  fs.writeFileSync(titleExe, 'stub title', 'utf8');

  const psCmd = [
    "$env:LARP_BARRIER_COALESCE = '1'",
    "$env:LARP_ONE_QUEUE = '1'",
    "$env:LARP_UPSCALER_SCALE = '0.33'",
    "$env:LARP_PIPELINE_WORKERS = '2'",
    `& ${psQuote(SCRIPT_PATH)} -RuntimeExe ${psQuote(stubExe)} -TitleExe ${psQuote(titleExe)} -LogDir ${psQuote(logsDir)} -Variant baseline`,
    'Write-Output ("AFTER_BC=" + [System.Environment]::GetEnvironmentVariable("LARP_BARRIER_COALESCE", "Process"))',
    'Write-Output ("AFTER_OQ=" + [System.Environment]::GetEnvironmentVariable("LARP_ONE_QUEUE", "Process"))',
    'Write-Output ("AFTER_US=" + [System.Environment]::GetEnvironmentVariable("LARP_UPSCALER_SCALE", "Process"))',
    'Write-Output ("AFTER_PW=" + [System.Environment]::GetEnvironmentVariable("LARP_PIPELINE_WORKERS", "Process"))',
  ].join('; ');

  const res = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psCmd],
    { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir() }
  );
  assert.equal(res.status, 0, res.stderr || res.stdout);

  const logName = fs.readdirSync(logsDir).find((f) => f.endsWith('.log'));
  assert.ok(logName, 'expected log file from baseline launch');
  const logText = fs.readFileSync(path.join(logsDir, logName), 'utf8');

  assert.match(logText, /^LARP_BARRIER_COALESCE=<unset>\r?$/m);
  assert.match(logText, /^LARP_ONE_QUEUE=<unset>\r?$/m);
  assert.match(logText, /^LARP_UPSCALER_SCALE=<unset>\r?$/m);
  assert.match(logText, /^LARP_PIPELINE_WORKERS=<unset>\r?$/m);
  assert.match(logText, /^LARP_FRAME_TIMELINE=1\r?$/m);

  assert.match(res.stdout, /^AFTER_BC=1\r?$/m);
  assert.match(res.stdout, /^AFTER_OQ=1\r?$/m);
  assert.match(res.stdout, /^AFTER_US=0\.33\r?$/m);
  assert.match(res.stdout, /^AFTER_PW=2\r?$/m);
});

test('restores caller env vars even when wpr -cancel throws during finally cleanup', { skip: !IS_WINDOWS }, (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-wpr-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const badRuntime = path.join(dir, 'not-a-valid-exe.exe');
  const titleExe = path.join(dir, 'title.exe');
  const logsDir = path.join(dir, 'logs');
  fs.writeFileSync(badRuntime, 'not a valid win32 PE executable', 'utf8');
  fs.writeFileSync(titleExe, 'stub title', 'utf8');

  const psCmd = [
    "$env:LARP_BIND_CACHE = '1'",
    "$env:LARP_BARRIER_COALESCE = '1'",
    "function global:wpr { param([Parameter(ValueFromRemainingArguments=$true)]$a) if ($a -contains '-start') { $global:LASTEXITCODE = 0; return }; throw 'simulated wpr -cancel error' }",
    `try { & ${psQuote(SCRIPT_PATH)} -RuntimeExe ${psQuote(badRuntime)} -TitleExe ${psQuote(titleExe)} -LogDir ${psQuote(logsDir)} -Variant baseline -EtwSeconds 5 } catch { Write-Output ('CAUGHT=' + $_.Exception.Message) }`,
    'Write-Output ("RESTORED_BIND=" + [System.Environment]::GetEnvironmentVariable("LARP_BIND_CACHE", "Process"))',
    'Write-Output ("RESTORED_BC=" + [System.Environment]::GetEnvironmentVariable("LARP_BARRIER_COALESCE", "Process"))',
  ].join('; ');

  const res = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psCmd],
    { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir() }
  );
  assert.equal(res.status, 0, res.stderr || res.stdout);
  assert.match(res.stdout, /^CAUGHT=/m);
  assert.match(res.stdout, /^RESTORED_BIND=1\r?$/m);
  assert.match(res.stdout, /^RESTORED_BC=1\r?$/m);
});
