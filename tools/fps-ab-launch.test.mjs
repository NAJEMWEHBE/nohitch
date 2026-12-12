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
const PWSH_EXE = 'pwsh.exe';

function hasExecutable(exeName) {
  if (!IS_WINDOWS) return false;
  const res = spawnSync(exeName, ['-NoProfile', '-NonInteractive', '-Command', 'Write-Output OK'], {
    encoding: 'utf8',
    windowsHide: true,
    cwd: os.tmpdir(),
  });
  return !res.error && res.status === 0;
}

const HAS_PWSH = hasExecutable(PWSH_EXE);
const AVAILABLE_SHELLS = IS_WINDOWS
  ? (HAS_PWSH ? [PS_EXE, PWSH_EXE] : [PS_EXE])
  : [];

const PRESERVED_ASSET_LARP_VARS = [
  'LARP_DLSS_PATH',
  'LARP_FSR_PATH',
  'LARP_MNK_BINDINGS',
  'LARP_STREAMLINE_DIR',
];

const SINGLE_VAR_VARIANTS = {
  'card-times': { key: 'LARP_CARD_TIMES', baseline: null, value: '1' },
  'async-submit': { key: 'LARP_ASYNC_SUBMIT', baseline: null, value: '1' },
  'bind-cache': { key: 'LARP_BIND_CACHE', baseline: null, value: '1' },
  'heap-inline': { key: 'LARP_HEAP_COPY_QUEUE', baseline: null, value: '0' },
  'subrender-5': { key: 'LARP_SUBRENDER_WORKERS', baseline: null, value: '5' },
  'cores-shared': { key: 'LARP_CORES', baseline: null, value: 'fast-shared' },
  'lockfree-views': { key: 'LARP_LOCKFREE_VIEWS', baseline: null, value: '1' },
  'feed-stripes': { key: 'LARP_FEED_STRIPES', baseline: null, value: '1' },
};

// Wave 2 pair: frame generation against async submit, each side setting both
// keys so the two runs differ only in which one is on.
const PAIRED_VARIANTS = {
  'fg-off-async-on': { LARP_FRAME_GENERATION: 'off', LARP_ASYNC_SUBMIT: '1' },
  'fg-on-async-off': { LARP_FRAME_GENERATION: '2x', LARP_ASYNC_SUBMIT: '0' },
};

const UNIMPLEMENTED_VARS = [
  'LARP_SHADOW_DIAG',
  'LARP_DLSSFG_DIAG',
  'LARP_TILED_SHADOW_LANE_PAIRS',
];

function psQuote(value) {
  return "'" + String(value).replace(/'/g, "''") + "'";
}

function buildStubRuntimeExe(targetExePath) {
  const csSource = [
    'using System;',
    'using System.Collections;',
    'public class StubRuntime {',
    '  public static void Main(string[] args) {',
    '    Console.WriteLine("ARGS=" + string.Join("|", args));',
    '    foreach (DictionaryEntry de in Environment.GetEnvironmentVariables()) {',
    '      string k = Convert.ToString(de.Key);',
    '      if (k != null && k.StartsWith("LARP_", StringComparison.OrdinalIgnoreCase)) {',
    '        string v = de.Value == null ? "" : Convert.ToString(de.Value);',
    '        Console.WriteLine("CHILD_ENV:" + k + "=" + v);',
    '      }',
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

function parseChildLarpEnv(logText) {
  const env = Object.create(null);
  for (const rawLine of logText.split(/\r?\n/)) {
    if (!rawLine.startsWith('CHILD_ENV:')) continue;
    const rest = rawLine.slice('CHILD_ENV:'.length);
    const eq = rest.indexOf('=');
    if (eq === -1) continue;
    const key = rest.slice(0, eq);
    const val = rest.slice(eq + 1);
    env[key] = val;
  }
  return env;
}

function runDryRun(extraArgs = [], { shellExe = PS_EXE, env = process.env } = {}) {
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
  const res = spawnSync(shellExe, args, { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env });
  if (res.error) throw res.error;
  return { status: res.status, stdout: res.stdout || '', stderr: res.stderr || '' };
}

test('fps-ab-launch.ps1 follows Windows PowerShell 5.1 discipline, avoids SetEnvironmentVariable($null), and has no unimplemented vars or personal paths', () => {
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

  // Never pass $null directly to SetEnvironmentVariable (PS 7 coerces $null to "")
  assert.doesNotMatch(
    text,
    /SetEnvironmentVariable\s*\([^)]*\$null/i,
    'fps-ab-launch.ps1 must use Remove-Item instead of SetEnvironmentVariable($key, $null)'
  );
  assert.match(
    text,
    /Remove-Item\s+-LiteralPath\s+"Env:\\/i,
    'fps-ab-launch.ps1 must clear env vars with Remove-Item -LiteralPath "Env:\\..."'
  );

  // Zero unimplemented LARP_* vars hardcoded in the launcher
  for (const v of UNIMPLEMENTED_VARS) {
    assert.doesNotMatch(text, new RegExp(`\\b${v}\\b`, 'i'), `unimplemented var ${v} must not appear in fps-ab-launch.ps1`);
  }

  // All expected variants are defined in the script
  for (const v of ['baseline', ...Object.keys(SINGLE_VAR_VARIANTS), ...Object.keys(PAIRED_VARIANTS), 'custom']) {
    assert.match(text, new RegExp(`'${v}'`), `variant '${v}' missing from fps-ab-launch.ps1`);
  }

  // Strictly no hardcoded user profile paths or private IPs
  assert.doesNotMatch(text, /[A-Z]:\\Users\\/i);
});

test('DryRun baseline sets ONLY LARP_FRAME_TIMELINE=1, documents preserved asset keys, and produces empty envDiff', { skip: !IS_WINDOWS }, () => {
  const cleanEnv = Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
  );
  for (const shellExe of AVAILABLE_SHELLS) {
    const res = runDryRun(['-Variant', 'baseline'], { shellExe, env: cleanEnv });
    assert.equal(res.status, 0, `${shellExe}: ${res.stderr || res.stdout}`);
    const plan = JSON.parse(res.stdout);

    assert.equal(plan.dryRun, true);
    assert.equal(plan.variant, 'baseline');
    assert.deepEqual(plan.arguments, ['run', 'C:\\stub\\title.exe', '--execute']);
    assert.deepEqual(plan.baselineEnv, { LARP_FRAME_TIMELINE: '1' });
    assert.deepEqual(plan.env, { LARP_FRAME_TIMELINE: '1' });
    assert.deepEqual(plan.envDiff, {});
    assert.deepEqual(plan.inheritedLarpEnv, {});
    assert.deepEqual(
      [...plan.preservedLarpKeys].sort(),
      [...PRESERVED_ASSET_LARP_VARS].sort()
    );
  }
});

test('every named A/B variant sets ONLY LARP_FRAME_TIMELINE=1 plus its single toggle', { skip: !IS_WINDOWS }, () => {
  const cleanEnv = Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
  );
  const baseRes = runDryRun(['-Variant', 'baseline'], { env: cleanEnv });
  assert.equal(baseRes.status, 0, baseRes.stderr);
  const basePlan = JSON.parse(baseRes.stdout);

  for (const [variant, expected] of Object.entries(SINGLE_VAR_VARIANTS)) {
    const res = runDryRun(['-Variant', variant], { env: cleanEnv });
    assert.equal(res.status, 0, `variant ${variant} failed: ${res.stderr || res.stdout}`);
    const plan = JSON.parse(res.stdout);

    assert.equal(plan.variant, variant);
    assert.equal(plan.env.LARP_FRAME_TIMELINE, '1', `${variant} must keep LARP_FRAME_TIMELINE=1`);
    assert.deepEqual(
      Object.keys(plan.env).sort(),
      ['LARP_FRAME_TIMELINE', expected.key].sort(),
      `${variant} must set only LARP_FRAME_TIMELINE and ${expected.key}`
    );

    const diffKeys = Object.keys(plan.envDiff);
    assert.deepEqual(diffKeys, [expected.key], `${variant} must change exactly one key (${expected.key}), got: ${diffKeys.join(', ')}`);
    assert.equal(plan.envDiff[expected.key].baseline, expected.baseline);
    assert.equal(plan.envDiff[expected.key].value, expected.value);

    // Cross-check full env maps directly against baseline
    const actualDiffs = Object.keys(plan.env).filter((k) => plan.env[k] !== basePlan.env[k]);
    assert.deepEqual(actualDiffs, [expected.key], `${variant} full env diff mismatch`);
  }
});

test('DryRun prints each paired FG/async variant env exactly, without launching', { skip: !IS_WINDOWS }, () => {
  const cleanEnv = Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
  );
  for (const [variant, expected] of Object.entries(PAIRED_VARIANTS)) {
    // The stub paths do not exist: a launch would fail, so exit 0 shows none was tried.
    const res = runDryRun(['-Variant', variant], { env: cleanEnv });
    assert.equal(res.status, 0, `variant ${variant} failed: ${res.stderr || res.stdout}`);
    const plan = JSON.parse(res.stdout);

    assert.equal(plan.dryRun, true);
    assert.equal(plan.variant, variant);
    assert.deepEqual(plan.env, { LARP_FRAME_TIMELINE: '1', ...expected });
    assert.deepEqual(Object.keys(plan.envDiff).sort(), Object.keys(expected).sort());
    for (const [key, value] of Object.entries(expected)) {
      assert.equal(plan.envDiff[key].baseline, null, `${variant}: ${key} baseline`);
      assert.equal(plan.envDiff[key].value, value, `${variant}: ${key} value`);
    }
  }
  // The pair differs in both keys and nothing else.
  const [a, b] = Object.values(PAIRED_VARIANTS);
  assert.deepEqual(Object.keys(a).sort(), Object.keys(b).sort());
  for (const key of Object.keys(a)) assert.notEqual(a[key], b[key], key);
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

test('DryRun snapshots inherited LARP_* vars, clears non-asset toggles, and preserves asset-path vars', { skip: !IS_WINDOWS }, () => {
  const cleanEnv = Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
  );
  const res = runDryRun(['-Variant', 'baseline'], {
    env: {
      ...cleanEnv,
      LARP_BIND_CACHE: '1',
      LARP_D3D12_GBV: '1',
      LARP_UPSCALER: 'fsr',
      LARP_RESOLUTION: '1280x720',
      LARP_FRAME_RATE: '30',
      LARP_PERF_OVERLAY: '1',
      LARP_MNK_BINDINGS: 'C:\\assets\\mnk.json',
      LARP_STREAMLINE_DIR: 'C:\\assets\\streamline',
    },
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const plan = JSON.parse(res.stdout);
  assert.deepEqual(plan.env, { LARP_FRAME_TIMELINE: '1' });
  assert.deepEqual(plan.envDiff, {});
  assert.equal(plan.inheritedLarpEnv.LARP_D3D12_GBV, '1');
  assert.equal(plan.inheritedLarpEnv.LARP_UPSCALER, 'fsr');
  assert.equal(plan.inheritedLarpEnv.LARP_RESOLUTION, '1280x720');
  assert.equal(plan.inheritedLarpEnv.LARP_FRAME_RATE, '30');
  assert.equal(plan.inheritedLarpEnv.LARP_PERF_OVERLAY, '1');
  assert.equal(plan.inheritedLarpEnv.LARP_MNK_BINDINGS, 'C:\\assets\\mnk.json');
  assert.deepEqual(plan.preservedLarpEnv, {
    LARP_MNK_BINDINGS: 'C:\\assets\\mnk.json',
    LARP_STREAMLINE_DIR: 'C:\\assets\\streamline',
  });
  assert.deepEqual(
    [...plan.clearedLarpEnv].sort(),
    [
      'LARP_BIND_CACHE',
      'LARP_D3D12_GBV',
      'LARP_FRAME_RATE',
      'LARP_PERF_OVERLAY',
      'LARP_RESOLUTION',
      'LARP_UPSCALER',
    ]
  );
});

for (const shellExe of [PS_EXE, PWSH_EXE]) {
  const skipShell = !IS_WINDOWS || (shellExe === PWSH_EXE && !HAS_PWSH);
  test(
    `[${shellExe}] lockfree-views variant sets ONLY LARP_FRAME_TIMELINE=1 and LARP_LOCKFREE_VIEWS=1 and restores cleanly`,
    { skip: skipShell },
    (t) => {
      const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-lfv-')));
      t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

      const stubExe = path.join(dir, 'nohitch-runtime.exe');
      const titleExe = path.join(dir, 'title.exe');
      const logsDir = path.join(dir, 'logs');
      buildStubRuntimeExe(stubExe);
      fs.writeFileSync(titleExe, 'stub title', 'utf8');

      const cleanEnv = Object.fromEntries(
        Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
      );

      const psLines = [
        'Remove-Item -LiteralPath Env:\\LARP_FRAME_TIMELINE -ErrorAction SilentlyContinue',
        'Remove-Item -LiteralPath Env:\\LARP_LOCKFREE_VIEWS -ErrorAction SilentlyContinue',
        "$env:LARP_D3D12_GBV = '1'",
        `& ${psQuote(SCRIPT_PATH)} -RuntimeExe ${psQuote(stubExe)} -TitleExe ${psQuote(titleExe)} -LogDir ${psQuote(logsDir)} -Variant lockfree-views`,
        'Write-Output ("AFTER_TIMELINE_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_FRAME_TIMELINE))',
        'Write-Output ("AFTER_LOCKFREE_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_LOCKFREE_VIEWS))',
        'Write-Output ("AFTER_GBV_VAL=" + [System.Environment]::GetEnvironmentVariable("LARP_D3D12_GBV", "Process"))',
      ];

      const res = spawnSync(
        shellExe,
        ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psLines.join('; ')],
        { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env: cleanEnv }
      );
      assert.equal(res.status, 0, `${shellExe} failed: ${res.stderr || res.stdout}`);

      const logName = fs.readdirSync(logsDir).find((f) => f.endsWith('.log'));
      assert.ok(logName, 'expected log file from lockfree-views launch');
      const childEnv = parseChildLarpEnv(fs.readFileSync(path.join(logsDir, logName), 'utf8'));

      assert.equal('LARP_D3D12_GBV' in childEnv, false, `${shellExe}: LARP_D3D12_GBV leaked into lockfree-views child`);
      assert.deepEqual({ ...childEnv }, {
        LARP_FRAME_TIMELINE: '1',
        LARP_LOCKFREE_VIEWS: '1',
      });
      assert.match(res.stdout, /^AFTER_TIMELINE_EXISTS=False\r?$/m);
      assert.match(res.stdout, /^AFTER_LOCKFREE_EXISTS=False\r?$/m);
      assert.match(res.stdout, /^AFTER_GBV_VAL=1\r?$/m);
    }
  );
}

test('resolves relative -RuntimeExe, -TitleExe, and -LogDir when Set-Location differs from process CWD', { skip: !IS_WINDOWS }, (t) => {
  const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-rel-')));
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
  assert.equal(fs.realpathSync.native(meta.runtimeExe), stubExe);
  assert.equal(fs.realpathSync.native(meta.titleExe), titleExe);
  assert.equal(fs.realpathSync.native(meta.logDir), logsDir);

  const logText = fs.readFileSync(path.join(logsDir, logName), 'utf8');
  assert.ok(
    logText.toLowerCase().includes(`args=run|${titleExe.toLowerCase()}|--execute`),
    `unexpected runtime args in log:\n${logText}`
  );
});

for (const shellExe of [PS_EXE, PWSH_EXE]) {
  const skipShell = !IS_WINDOWS || (shellExe === PWSH_EXE && !HAS_PWSH);
  test(
    `[${shellExe}] strips all non-asset LARP_* vars in baseline child, records inheritedLarpEnv, preserves LARP_MNK_BINDINGS, and truly removes added vars on restore`,
    { skip: skipShell },
    (t) => {
      const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-iso-')));
      t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

      const stubExe = path.join(dir, 'nohitch-runtime.exe');
      const titleExe = path.join(dir, 'title.exe');
      const logsDir = path.join(dir, 'logs');
      buildStubRuntimeExe(stubExe);
      fs.writeFileSync(titleExe, 'stub title', 'utf8');

      const dirtyVars = {
        LARP_D3D12_GBV: '1',
        LARP_UPSCALER: 'fsr',
        LARP_RESOLUTION: '1280x720',
        LARP_FRAME_RATE: '30',
        LARP_PERF_OVERLAY: '1',
        LARP_BARRIER_COALESCE: '1',
        LARP_ONE_QUEUE: '1',
        LARP_UPSCALER_SCALE: '0.33',
        LARP_PIPELINE_WORKERS: '2',
      };
      const mnkPath = 'C:\\custom\\mnk-bindings.json';

      const cleanEnv = Object.fromEntries(
        Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
      );

      const psLines = [
        'Remove-Item -LiteralPath Env:\\LARP_FRAME_TIMELINE -ErrorAction SilentlyContinue',
        'Remove-Item -LiteralPath Env:\\LARP_BIND_CACHE -ErrorAction SilentlyContinue',
        ...Object.entries(dirtyVars).map(([k, v]) => `$env:${k} = ${psQuote(v)}`),
        `$env:LARP_MNK_BINDINGS = ${psQuote(mnkPath)}`,
        `& ${psQuote(SCRIPT_PATH)} -RuntimeExe ${psQuote(stubExe)} -TitleExe ${psQuote(titleExe)} -LogDir ${psQuote(logsDir)} -Variant baseline`,
        'Write-Output ("AFTER_TIMELINE_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_FRAME_TIMELINE))',
        'Write-Output ("AFTER_BIND_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_BIND_CACHE))',
        ...Object.keys(dirtyVars).map(
          (k) => `Write-Output ("AFTER_${k}_EXISTS=" + (Test-Path -LiteralPath Env:\\${k}) + "|VAL=" + [System.Environment]::GetEnvironmentVariable(${psQuote(k)}, "Process"))`
        ),
        'Write-Output ("AFTER_MNK_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_MNK_BINDINGS) + "|VAL=" + [System.Environment]::GetEnvironmentVariable("LARP_MNK_BINDINGS", "Process"))',
      ];

      const res = spawnSync(
        shellExe,
        ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psLines.join('; ')],
        { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env: cleanEnv }
      );
      assert.equal(res.status, 0, `${shellExe} failed: ${res.stderr || res.stdout}`);

      const files = fs.readdirSync(logsDir);
      const logName = files.find((f) => f.endsWith('.log'));
      const metaName = files.find((f) => f.endsWith('.meta.json'));
      assert.ok(logName, 'expected log file from baseline launch');
      assert.ok(metaName, 'expected meta.json file from baseline launch');

      const logText = fs.readFileSync(path.join(logsDir, logName), 'utf8');
      const childEnv = parseChildLarpEnv(logText);

      // Every dirty caller var must be truly ABSENT (not present even as empty string)
      for (const k of Object.keys(dirtyVars)) {
        assert.equal(k in childEnv, false, `${shellExe}: ${k} leaked into baseline child env with value ${JSON.stringify(childEnv[k])}`);
      }
      // Preserved asset-path var must pass through, and LARP_FRAME_TIMELINE must be 1
      assert.equal(childEnv.LARP_MNK_BINDINGS, mnkPath);
      assert.equal(childEnv.LARP_FRAME_TIMELINE, '1');
      assert.deepEqual(
        Object.keys(childEnv).sort(),
        ['LARP_FRAME_TIMELINE', 'LARP_MNK_BINDINGS']
      );

      // meta.json must record the full inheritedLarpEnv snapshot
      const meta = JSON.parse(fs.readFileSync(path.join(logsDir, metaName), 'utf8'));
      for (const [k, v] of Object.entries(dirtyVars)) {
        assert.equal(meta.inheritedLarpEnv[k], v, `meta.json inheritedLarpEnv missing ${k}`);
      }
      assert.equal(meta.inheritedLarpEnv.LARP_MNK_BINDINGS, mnkPath);

      // Added vars that did not exist before must be truly ABSENT (Test-Path === False) after restore
      assert.match(res.stdout, /^AFTER_TIMELINE_EXISTS=False\r?$/m, `${shellExe}: LARP_FRAME_TIMELINE was not removed after restore:\n${res.stdout}`);
      assert.match(res.stdout, /^AFTER_BIND_EXISTS=False\r?$/m, `${shellExe}: LARP_BIND_CACHE should stay absent:\n${res.stdout}`);

      // Every snapshotted caller var must be restored cleanly
      for (const [k, v] of Object.entries(dirtyVars)) {
        const escapedVal = v.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        assert.match(
          res.stdout,
          new RegExp(`^AFTER_${k}_EXISTS=True\\|VAL=${escapedVal}\\r?$`, 'm'),
          `${shellExe}: ${k} was not restored cleanly:\n${res.stdout}`
        );
      }
      assert.match(
        res.stdout,
        new RegExp(`^AFTER_MNK_EXISTS=True\\|VAL=${mnkPath.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\r?$`, 'm'),
        `${shellExe}: LARP_MNK_BINDINGS was not preserved/restored cleanly:\n${res.stdout}`
      );
    }
  );

  test(
    `[${shellExe}] applies single variant toggle (bind-cache) in clean room and removes it on exit`,
    { skip: skipShell },
    (t) => {
      const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-var-')));
      t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

      const stubExe = path.join(dir, 'nohitch-runtime.exe');
      const titleExe = path.join(dir, 'title.exe');
      const logsDir = path.join(dir, 'logs');
      buildStubRuntimeExe(stubExe);
      fs.writeFileSync(titleExe, 'stub title', 'utf8');

      const cleanEnv = Object.fromEntries(
        Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
      );

      const psLines = [
        'Remove-Item -LiteralPath Env:\\LARP_FRAME_TIMELINE -ErrorAction SilentlyContinue',
        'Remove-Item -LiteralPath Env:\\LARP_BIND_CACHE -ErrorAction SilentlyContinue',
        "$env:LARP_D3D12_GBV = '1'",
        `& ${psQuote(SCRIPT_PATH)} -RuntimeExe ${psQuote(stubExe)} -TitleExe ${psQuote(titleExe)} -LogDir ${psQuote(logsDir)} -Variant bind-cache`,
        'Write-Output ("AFTER_TIMELINE_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_FRAME_TIMELINE))',
        'Write-Output ("AFTER_BIND_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_BIND_CACHE))',
        'Write-Output ("AFTER_GBV_VAL=" + [System.Environment]::GetEnvironmentVariable("LARP_D3D12_GBV", "Process"))',
      ];

      const res = spawnSync(
        shellExe,
        ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psLines.join('; ')],
        { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env: cleanEnv }
      );
      assert.equal(res.status, 0, `${shellExe} failed: ${res.stderr || res.stdout}`);

      const logName = fs.readdirSync(logsDir).find((f) => f.endsWith('.log'));
      assert.ok(logName, 'expected log file from bind-cache launch');
      const childEnv = parseChildLarpEnv(fs.readFileSync(path.join(logsDir, logName), 'utf8'));

      assert.equal('LARP_D3D12_GBV' in childEnv, false, `${shellExe}: LARP_D3D12_GBV leaked into bind-cache child`);
      assert.deepEqual({ ...childEnv }, {
        LARP_BIND_CACHE: '1',
        LARP_FRAME_TIMELINE: '1',
      });
      assert.match(res.stdout, /^AFTER_TIMELINE_EXISTS=False\r?$/m);
      assert.match(res.stdout, /^AFTER_BIND_EXISTS=False\r?$/m);
      assert.match(res.stdout, /^AFTER_GBV_VAL=1\r?$/m);
    }
  );
}

test('restores caller env vars and removes added vars even when wpr -cancel throws during finally cleanup', { skip: !IS_WINDOWS }, (t) => {
  const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-wpr-')));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const badRuntime = path.join(dir, 'not-a-valid-exe.exe');
  const titleExe = path.join(dir, 'title.exe');
  const logsDir = path.join(dir, 'logs');
  fs.writeFileSync(badRuntime, 'not a valid win32 PE executable', 'utf8');
  fs.writeFileSync(titleExe, 'stub title', 'utf8');

  const cleanEnv = Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
  );

  for (const shellExe of AVAILABLE_SHELLS) {
    const psCmd = [
      'Remove-Item -LiteralPath Env:\\LARP_FRAME_TIMELINE -ErrorAction SilentlyContinue',
      "$env:LARP_BIND_CACHE = '1'",
      "$env:LARP_D3D12_GBV = '1'",
      "function global:wpr { param([Parameter(ValueFromRemainingArguments=$true)]$a) if ($a -contains '-start') { $global:LASTEXITCODE = 0; return }; throw 'simulated wpr -cancel error' }",
      `try { & ${psQuote(SCRIPT_PATH)} -RuntimeExe ${psQuote(badRuntime)} -TitleExe ${psQuote(titleExe)} -LogDir ${psQuote(logsDir)} -Variant baseline -EtwSeconds 5 } catch { Write-Output ('CAUGHT=' + $_.Exception.Message) }`,
      'Write-Output ("TIMELINE_EXISTS=" + (Test-Path -LiteralPath Env:\\LARP_FRAME_TIMELINE))',
      'Write-Output ("RESTORED_BIND=" + [System.Environment]::GetEnvironmentVariable("LARP_BIND_CACHE", "Process"))',
      'Write-Output ("RESTORED_GBV=" + [System.Environment]::GetEnvironmentVariable("LARP_D3D12_GBV", "Process"))',
    ].join('; ');

    const res = spawnSync(
      shellExe,
      ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', psCmd],
      { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env: cleanEnv }
    );
    assert.equal(res.status, 0, `${shellExe}: ${res.stderr || res.stdout}`);
    assert.match(res.stdout, /^CAUGHT=/m);
    assert.match(res.stdout, /^TIMELINE_EXISTS=False\r?$/m, `${shellExe}: LARP_FRAME_TIMELINE leaked after wpr error`);
    assert.match(res.stdout, /^RESTORED_BIND=1\r?$/m);
    assert.match(res.stdout, /^RESTORED_GBV=1\r?$/m);
  }
});

for (const shellExe of [PS_EXE, PWSH_EXE]) {
  const skipShell = !IS_WINDOWS || (shellExe === PWSH_EXE && !HAS_PWSH);
  test(
    `[${shellExe}] exits non-zero, cancels trace, warns on stderr, and records etwCaptured=false when wpr -stop fails`,
    { skip: skipShell },
    (t) => {
      const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-wpr-stop-')));
      t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

      const stubExe = path.join(dir, 'nohitch-runtime.exe');
      const titleExe = path.join(dir, 'title.exe');
      const logsDir = path.join(dir, 'logs');
      const fakeBin = path.join(dir, 'bin');
      const wprCallsLog = path.join(dir, 'wpr-calls.log');
      fs.mkdirSync(fakeBin, { recursive: true });
      buildStubRuntimeExe(stubExe);
      fs.writeFileSync(titleExe, 'stub title', 'utf8');

      const fakeWprCmd = [
        '@echo off',
        `echo %*>>"${wprCallsLog}"`,
        'if /I "%~1"=="-start" exit /b 0',
        'if /I "%~1"=="-stop" exit /b 5',
        'if /I "%~1"=="-cancel" exit /b 0',
        'exit /b 0',
        '',
      ].join('\r\n');
      fs.writeFileSync(path.join(fakeBin, 'wpr.cmd'), fakeWprCmd, 'utf8');

      const cleanEnv = Object.fromEntries(
        Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
      );
      const pathKey = Object.keys(cleanEnv).find((k) => k.toLowerCase() === 'path') || 'PATH';
      const testEnv = {
        ...cleanEnv,
        [pathKey]: `${fakeBin};${cleanEnv[pathKey] || ''}`,
      };

      const res = spawnSync(
        shellExe,
        [
          '-NoProfile',
          '-NonInteractive',
          '-ExecutionPolicy',
          'Bypass',
          '-File',
          SCRIPT_PATH,
          '-RuntimeExe',
          stubExe,
          '-TitleExe',
          titleExe,
          '-LogDir',
          logsDir,
          '-Variant',
          'baseline',
          '-EtwSeconds',
          '2',
        ],
        { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env: testEnv }
      );

      assert.notEqual(
        res.status,
        0,
        `${shellExe}: expected non-zero exit when wpr -stop returns exit 5 and creates no .etl`
      );
      assert.match(res.stderr, /ETW|wpr -stop/i, `${shellExe}: expected stderr warning, got: ${res.stderr}`);

      const files = fs.readdirSync(logsDir);
      const metaName = files.find((f) => f.endsWith('.meta.json'));
      const logName = files.find((f) => f.endsWith('.log'));
      assert.ok(metaName, `${shellExe}: expected meta.json`);
      assert.ok(logName, `${shellExe}: expected runtime log even after wpr -stop failure`);
      assert.equal(
        files.some((f) => f.endsWith('.etl')),
        false,
        `${shellExe}: fake wpr -stop must not create an .etl file`
      );

      const meta = JSON.parse(fs.readFileSync(path.join(logsDir, metaName), 'utf8'));
      assert.equal(meta.etwCaptured, false, `${shellExe}: meta.json must record etwCaptured: false`);
      assert.equal(meta.etwTraceFile, null, `${shellExe}: meta.json must clear etwTraceFile when capture fails`);
      assert.ok(
        typeof meta.etwError === 'string' && meta.etwError.length > 0,
        `${shellExe}: meta.json must record a non-empty etwError`
      );

      const wprCalls = fs.readFileSync(wprCallsLog, 'utf8');
      assert.match(wprCalls, /-start\b/i, `${shellExe}: expected wpr -start invocation`);
      assert.match(wprCalls, /-stop\b/i, `${shellExe}: expected wpr -stop invocation`);
      assert.match(wprCalls, /-cancel\b/i, `${shellExe}: expected wpr -cancel cleanup after failed -stop`);
    }
  );

  test(
    `[${shellExe}] records etwCaptured=true and exits 0 when wpr -stop creates the .etl cleanly`,
    { skip: skipShell },
    (t) => {
      const dir = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-ab-wpr-ok-')));
      t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

      const stubExe = path.join(dir, 'nohitch-runtime.exe');
      const titleExe = path.join(dir, 'title.exe');
      const logsDir = path.join(dir, 'logs');
      const fakeBin = path.join(dir, 'bin');
      fs.mkdirSync(fakeBin, { recursive: true });
      buildStubRuntimeExe(stubExe);
      fs.writeFileSync(titleExe, 'stub title', 'utf8');

      const fakeWprCmd = [
        '@echo off',
        'if /I "%~1"=="-start" exit /b 0',
        'if /I "%~1"=="-stop" (echo fake-etl>"%~2" & exit /b 0)',
        'exit /b 0',
        '',
      ].join('\r\n');
      fs.writeFileSync(path.join(fakeBin, 'wpr.cmd'), fakeWprCmd, 'utf8');

      const cleanEnv = Object.fromEntries(
        Object.entries(process.env).filter(([k]) => !/^LARP_/i.test(k))
      );
      const pathKey = Object.keys(cleanEnv).find((k) => k.toLowerCase() === 'path') || 'PATH';
      const testEnv = {
        ...cleanEnv,
        [pathKey]: `${fakeBin};${cleanEnv[pathKey] || ''}`,
      };

      const res = spawnSync(
        shellExe,
        [
          '-NoProfile',
          '-NonInteractive',
          '-ExecutionPolicy',
          'Bypass',
          '-File',
          SCRIPT_PATH,
          '-RuntimeExe',
          stubExe,
          '-TitleExe',
          titleExe,
          '-LogDir',
          logsDir,
          '-Variant',
          'baseline',
          '-EtwSeconds',
          '2',
        ],
        { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir(), env: testEnv }
      );

      assert.equal(res.status, 0, `${shellExe} failed: ${res.stderr || res.stdout}`);
      const files = fs.readdirSync(logsDir);
      const metaName = files.find((f) => f.endsWith('.meta.json'));
      const etlName = files.find((f) => f.endsWith('.etl'));
      assert.ok(metaName, `${shellExe}: expected meta.json`);
      assert.ok(etlName, `${shellExe}: expected .etl file`);
      const meta = JSON.parse(fs.readFileSync(path.join(logsDir, metaName), 'utf8'));
      assert.equal(meta.etwCaptured, true);
      assert.equal(meta.etwError, null);
    }
  );
}
