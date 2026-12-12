import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  GiB,
  evaluatePreflight,
  computeExitCode,
  formatPlainReport,
  parseCliArgs,
} from './preflight-cli.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const CLI_PATH = path.join(__dirname, 'preflight-cli.mjs');

function makeHealthyFixture(overrides = {}) {
  const baseEnv = {
    platform: 'win32',
    arch: 'x64',
    release: '10.0.22631',
    totalMemBytes: 32 * GiB,
    freeMemBytes: 18 * GiB,
    cpuCores: 12,
    ...(overrides.env ?? {}),
  };

  const baseProbes = {
    checkWritable: () => ({ writable: true }),
    statFreeDiskBytes: () => 120 * GiB,
    realpath: (p) => p,
    ...(overrides.probes ?? {}),
  };

  return {
    cacheDir: overrides.cacheDir ?? 'C:\\NoHitchData\\ShaderCache',
    saveDir: overrides.saveDir ?? 'C:\\NoHitchData\\Saves',
    shadersDir: overrides.shadersDir ?? null,
    strict: overrides.strict ?? false,
    env: baseEnv,
    probes: baseProbes,
  };
}

function getCheck(report, id) {
  const found = report.checks.find((c) => c.id === id);
  assert.ok(found, `Expected check "${id}" in report`);
  return found;
}

// The verdict is the worst check (SKIP counts as nothing), and the JSON exit code
// and the process exit code both follow it.
function expectedVerdictOf(checks) {
  if (checks.some((c) => c.status === 'BLOCKED')) return 'BLOCKED';
  if (checks.some((c) => c.status === 'CHECK')) return 'CHECK';
  return 'READY';
}

function assertCliContract(proc, json, strict) {
  assert.equal(json.verdict, expectedVerdictOf(json.checks));
  assert.equal(json.exitCode, computeExitCode(json.verdict, strict));
  assert.equal(proc.status, json.exitCode, `stderr: ${proc.stderr}`);
}

test('1. Healthy host fixture produces READY verdict and exit code 0', () => {
  const report = evaluatePreflight(makeHealthyFixture());

  assert.equal(report.verdict, 'READY');
  assert.equal(report.exitCode, 0);
  assert.equal(report.checks.length, 6);
  assert.equal(getCheck(report, 'os_arch').status, 'PASS');
  assert.equal(getCheck(report, 'ram_commit').status, 'PASS');
  assert.equal(getCheck(report, 'cpu_cores').status, 'PASS');
  assert.equal(getCheck(report, 'cache_save_isolation').status, 'PASS');
  assert.equal(getCheck(report, 'disk_space').status, 'PASS');
  assert.equal(getCheck(report, 'shader_replacements').status, 'SKIP');

  const strictReport = evaluatePreflight(makeHealthyFixture({ strict: true }));
  assert.equal(strictReport.verdict, 'READY');
  assert.equal(strictReport.exitCode, 0);
});

test('2. Nested cacheDir inside saveDir is BLOCKED (critical safety invariant)', () => {
  const report = evaluatePreflight(
    makeHealthyFixture({
      saveDir: 'C:\\NoHitchData\\Saves',
      cacheDir: 'C:\\NoHitchData\\SAVES\\DerivedCache',
    })
  );

  assert.equal(report.verdict, 'BLOCKED');
  assert.equal(report.exitCode, 1);
  const check = getCheck(report, 'cache_save_isolation');
  assert.equal(check.status, 'BLOCKED');
  assert.match(check.detail, /nested|inside/i);
});

test('3. Reverse nesting (saveDir inside cacheDir) and identical paths are BLOCKED, sibling prefix passes', () => {
  const reverse = evaluatePreflight(
    makeHealthyFixture({
      cacheDir: 'C:\\NoHitchData\\Cache',
      saveDir: 'C:\\NoHitchData\\Cache\\Saves',
    })
  );
  assert.equal(reverse.verdict, 'BLOCKED');
  assert.equal(getCheck(reverse, 'cache_save_isolation').status, 'BLOCKED');

  const identical = evaluatePreflight(
    makeHealthyFixture({
      cacheDir: 'C:\\NoHitchData\\Shared\\',
      saveDir: 'c:/nohitchdata/shared',
    })
  );
  assert.equal(identical.verdict, 'BLOCKED');
  assert.equal(getCheck(identical, 'cache_save_isolation').status, 'BLOCKED');

  const siblingPrefix = evaluatePreflight(
    makeHealthyFixture({
      saveDir: 'C:\\NoHitchData\\Saves',
      cacheDir: 'C:\\NoHitchData\\Saves_Cache',
    })
  );
  assert.equal(siblingPrefix.verdict, 'READY');
  assert.equal(getCheck(siblingPrefix, 'cache_save_isolation').status, 'PASS');
});

test('4. Low RAM thresholds: <16 GiB is CHECK with Low-Commit recommendation, <8 GiB is BLOCKED', () => {
  const check12 = evaluatePreflight(
    makeHealthyFixture({
      env: { totalMemBytes: 12 * GiB, freeMemBytes: 6 * GiB },
    })
  );
  assert.equal(check12.verdict, 'CHECK');
  assert.equal(check12.exitCode, 0);
  const ramCheck12 = getCheck(check12, 'ram_commit');
  assert.equal(ramCheck12.status, 'CHECK');
  assert.match(ramCheck12.recommendation ?? '', /Low-Commit/i);
  assert.equal(ramCheck12.metrics.recommendedProfile, 'low-commit');

  const check12Strict = evaluatePreflight(
    makeHealthyFixture({
      strict: true,
      env: { totalMemBytes: 12 * GiB, freeMemBytes: 6 * GiB },
    })
  );
  assert.equal(check12Strict.verdict, 'CHECK');
  assert.equal(check12Strict.exitCode, 1);

  const blocked6 = evaluatePreflight(
    makeHealthyFixture({
      env: { totalMemBytes: 6 * GiB, freeMemBytes: 3 * GiB },
    })
  );
  assert.equal(blocked6.verdict, 'BLOCKED');
  assert.equal(blocked6.exitCode, 1);
  assert.equal(getCheck(blocked6, 'ram_commit').status, 'BLOCKED');
});

test('5. CPU core thresholds: >=6 PASS, 4..5 CHECK, <4 BLOCKED', () => {
  const pass6 = evaluatePreflight(makeHealthyFixture({ env: { cpuCores: 6 } }));
  assert.equal(getCheck(pass6, 'cpu_cores').status, 'PASS');

  const check4 = evaluatePreflight(makeHealthyFixture({ env: { cpuCores: 4 } }));
  assert.equal(check4.verdict, 'CHECK');
  assert.equal(getCheck(check4, 'cpu_cores').status, 'CHECK');

  const check5 = evaluatePreflight(makeHealthyFixture({ env: { cpuCores: 5 } }));
  assert.equal(check5.verdict, 'CHECK');
  assert.equal(getCheck(check5, 'cpu_cores').status, 'CHECK');

  const blocked2 = evaluatePreflight(makeHealthyFixture({ env: { cpuCores: 2 } }));
  assert.equal(blocked2.verdict, 'BLOCKED');
  assert.equal(getCheck(blocked2, 'cpu_cores').status, 'BLOCKED');
});

test('6. OS & architecture boundaries: Win10 19041+ x64 passes, old builds or non-win32/x64 block', () => {
  const win10Min = evaluatePreflight(
    makeHealthyFixture({ env: { platform: 'win32', arch: 'x64', release: '10.0.19041' } })
  );
  assert.equal(getCheck(win10Min, 'os_arch').status, 'PASS');

  const win10Old = evaluatePreflight(
    makeHealthyFixture({ env: { platform: 'win32', arch: 'x64', release: '10.0.18363' } })
  );
  assert.equal(win10Old.verdict, 'BLOCKED');
  assert.equal(getCheck(win10Old, 'os_arch').status, 'BLOCKED');

  const nonWin = evaluatePreflight(
    makeHealthyFixture({ env: { platform: 'linux', arch: 'x64', release: '6.8.0' } })
  );
  assert.equal(nonWin.verdict, 'BLOCKED');
  assert.equal(getCheck(nonWin, 'os_arch').status, 'BLOCKED');

  const arm64 = evaluatePreflight(
    makeHealthyFixture({ env: { platform: 'win32', arch: 'arm64', release: '10.0.22631' } })
  );
  assert.equal(arm64.verdict, 'BLOCKED');
  assert.equal(getCheck(arm64, 'os_arch').status, 'BLOCKED');
});

test('7. Free disk space thresholds: >=5 GiB PASS, 2..5 GiB CHECK, <2 GiB BLOCKED', () => {
  const pass5 = evaluatePreflight(
    makeHealthyFixture({ probes: { statFreeDiskBytes: () => 5 * GiB } })
  );
  assert.equal(getCheck(pass5, 'disk_space').status, 'PASS');

  const check3 = evaluatePreflight(
    makeHealthyFixture({ probes: { statFreeDiskBytes: () => 3.5 * GiB } })
  );
  assert.equal(check3.verdict, 'CHECK');
  assert.equal(getCheck(check3, 'disk_space').status, 'CHECK');

  const blocked1 = evaluatePreflight(
    makeHealthyFixture({ probes: { statFreeDiskBytes: () => 1.5 * GiB } })
  );
  assert.equal(blocked1.verdict, 'BLOCKED');
  assert.equal(blocked1.exitCode, 1);
  assert.equal(getCheck(blocked1, 'disk_space').status, 'BLOCKED');
});

test('8. Shader replacement folder verification: missing, empty, zero-byte, and valid .dxil/.hlsl', () => {
  const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-shaders-test-'));
  try {
    const missingDir = path.join(tmpBase, 'does-not-exist');
    const missingReport = evaluatePreflight(makeHealthyFixture({ shadersDir: missingDir }));
    assert.equal(missingReport.verdict, 'BLOCKED');
    assert.equal(missingReport.exitCode, 1);
    assert.equal(getCheck(missingReport, 'shader_replacements').status, 'BLOCKED');

    const emptyDir = path.join(tmpBase, 'empty-dir');
    fs.mkdirSync(emptyDir);
    // An empty folder is how NoHitch ships today (no replacement shaders): it passes and says so.
    const emptyReport = evaluatePreflight(makeHealthyFixture({ shadersDir: emptyDir }));
    assert.equal(emptyReport.verdict, 'READY');
    assert.equal(emptyReport.exitCode, 0);
    const emptyCheck = getCheck(emptyReport, 'shader_replacements');
    assert.equal(emptyCheck.status, 'PASS');
    assert.match(emptyCheck.detail, /no replacement shaders/i);
    assert.match(emptyCheck.detail, /every program runs as translated/i);
    assert.equal(emptyCheck.metrics.validDxilCount, 0);
    assert.equal(emptyCheck.metrics.validHlslCount, 0);

    const zeroByteDir = path.join(tmpBase, 'zero-byte-dir');
    fs.mkdirSync(zeroByteDir);
    fs.writeFileSync(path.join(zeroByteDir, 'broken.dxil'), Buffer.alloc(0));
    const zeroReport = evaluatePreflight(makeHealthyFixture({ shadersDir: zeroByteDir }));
    assert.equal(zeroReport.verdict, 'BLOCKED');
    assert.equal(getCheck(zeroReport, 'shader_replacements').status, 'BLOCKED');

    const validDir = path.join(tmpBase, 'valid-shaders');
    fs.mkdirSync(path.join(validDir, 'passes'), { recursive: true });
    fs.writeFileSync(path.join(validDir, 'passes', 'main.dxil'), Buffer.from('DXBC_MOCK_PAYLOAD'));
    fs.writeFileSync(path.join(validDir, 'lighting.hlsl'), 'float4 main() : SV_Target { return 1; }\n');
    const validReport = evaluatePreflight(makeHealthyFixture({ shadersDir: validDir }));
    assert.equal(validReport.verdict, 'READY');
    const shaderCheck = getCheck(validReport, 'shader_replacements');
    assert.equal(shaderCheck.status, 'PASS');
    assert.equal(shaderCheck.metrics.validDxilCount, 1);
    assert.equal(shaderCheck.metrics.validHlslCount, 1);

    // Mixed valid + empty 0-byte shader -> CHECK
    fs.writeFileSync(path.join(validDir, 'empty_extra.hlsl'), '');
    const mixedReport = evaluatePreflight(makeHealthyFixture({ shadersDir: validDir }));
    assert.equal(mixedReport.verdict, 'CHECK');
    assert.equal(mixedReport.exitCode, 0);
    assert.equal(getCheck(mixedReport, 'shader_replacements').status, 'CHECK');
    assert.equal(getCheck(mixedReport, 'shader_replacements').metrics.emptyShaderCount, 1);
  } finally {
    fs.rmSync(tmpBase, { recursive: true, force: true });
  }
});

test('9. Unwritable cache or save directory is BLOCKED', () => {
  const report = evaluatePreflight(
    makeHealthyFixture({
      probes: {
        checkWritable: (dir) =>
          dir.toLowerCase().includes('cache')
            ? { writable: false, reason: 'EACCES: permission denied' }
            : { writable: true },
      },
    })
  );
  assert.equal(report.verdict, 'BLOCKED');
  assert.equal(getCheck(report, 'cache_save_isolation').status, 'BLOCKED');
});

test('10. CLI --json output and exit codes (0 on READY, 1 on BLOCKED)', () => {
  const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-test-'));
  try {
    const cacheDir = path.join(tmpBase, 'cache');
    const saveDir = path.join(tmpBase, 'saves');
    const shadersDir = path.join(tmpBase, 'shaders');
    fs.mkdirSync(cacheDir);
    fs.mkdirSync(saveDir);
    fs.mkdirSync(shadersDir);
    fs.writeFileSync(path.join(shadersDir, 'override.hlsl'), 'float4 ps() : SV_Target { return 0; }\n');

    const okProc = spawnSync(
      process.execPath,
      [CLI_PATH, '--json', '--cache-dir', cacheDir, '--save-dir', saveDir, '--shaders', shadersDir],
      { encoding: 'utf8' }
    );
    // The real host decides READY, CHECK or BLOCKED (RAM, cores, free disk, OS);
    // the CLI must report it and exit with the matching code either way.
    const okJson = JSON.parse(okProc.stdout);
    assert.equal(okJson.tool, 'nohitch-preflight');
    assert.equal(okJson.checks.length, 6);
    assertCliContract(okProc, okJson, false);
    assert.equal(getCheck(okJson, 'cache_save_isolation').status, 'PASS');
    assert.equal(getCheck(okJson, 'shader_replacements').status, 'PASS');

    // Trigger BLOCKED via nested cache inside saves
    const nestedCache = path.join(saveDir, 'nested-cache');
    fs.mkdirSync(nestedCache);
    const blockedProc = spawnSync(
      process.execPath,
      [CLI_PATH, '--json', '--cache-dir', nestedCache, '--save-dir', saveDir],
      { encoding: 'utf8' }
    );
    assert.equal(blockedProc.status, 1, `Expected exit 1 on BLOCKED, stderr: ${blockedProc.stderr}`);
    const blockedJson = JSON.parse(blockedProc.stdout);
    assert.equal(blockedJson.verdict, 'BLOCKED');
    assert.equal(blockedJson.exitCode, 1);

    // Trigger BLOCKED via missing shader dir
    const missingShaderProc = spawnSync(
      process.execPath,
      [CLI_PATH, '--json', '--cache-dir', cacheDir, '--save-dir', saveDir, '--shaders', path.join(tmpBase, 'nope')],
      { encoding: 'utf8' }
    );
    assert.equal(missingShaderProc.status, 1);
    const missingShaderJson = JSON.parse(missingShaderProc.stdout);
    assert.equal(missingShaderJson.verdict, 'BLOCKED');

    // Trigger CHECK via valid + empty 0-byte shader: exit 0 normally, exit 1 with --strict
    fs.writeFileSync(path.join(shadersDir, 'empty.dxil'), Buffer.alloc(0));
    const checkDefaultProc = spawnSync(
      process.execPath,
      [CLI_PATH, '--json', `--cache-dir=${cacheDir}`, `--save-dir=${saveDir}`, `--shaders=${shadersDir}`],
      { encoding: 'utf8' }
    );
    // The empty shader always makes it at least CHECK; a host problem can make it BLOCKED.
    const checkDefaultJson = JSON.parse(checkDefaultProc.stdout);
    assert.equal(getCheck(checkDefaultJson, 'shader_replacements').status, 'CHECK');
    assert.ok(['CHECK', 'BLOCKED'].includes(checkDefaultJson.verdict));
    assertCliContract(checkDefaultProc, checkDefaultJson, false);

    const checkStrictProc = spawnSync(
      process.execPath,
      [CLI_PATH, '--json', '--strict', `--cache-dir=${cacheDir}`, `--save-dir=${saveDir}`, `--shaders=${shadersDir}`],
      { encoding: 'utf8' }
    );
    assert.equal(checkStrictProc.status, 1);
    const checkStrictJson = JSON.parse(checkStrictProc.stdout);
    assert.ok(['CHECK', 'BLOCKED'].includes(checkStrictJson.verdict));
    assertCliContract(checkStrictProc, checkStrictJson, true);
  } finally {
    fs.rmSync(tmpBase, { recursive: true, force: true });
  }
});

test('11. Real host self-check on this Windows PC (real os, fs.statfsSync, plain report formatting)', () => {
  const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-selfcheck-'));
  try {
    const cacheDir = path.join(tmpBase, 'cache');
    const saveDir = path.join(tmpBase, 'saves');
    fs.mkdirSync(cacheDir);
    fs.mkdirSync(saveDir);

    // One memory sample, used by both the report and the expected result, so free
    // RAM moving between two reads cannot flip the expectation. Disk probes stay real.
    const totalBytes = os.totalmem();
    const freeBytes = os.freemem();
    const logicalCores = os.cpus().length;
    const report = evaluatePreflight({
      cacheDir,
      saveDir,
      env: { totalMemBytes: totalBytes, freeMemBytes: freeBytes, cpuCores: logicalCores },
    });
    const expectedRamStatus =
      totalBytes < 8 * GiB
        ? 'BLOCKED'
        : totalBytes < 16 * GiB || freeBytes < 2 * GiB
          ? 'CHECK'
          : 'PASS';
    const expectedCpuStatus =
      logicalCores < 4 ? 'BLOCKED' : logicalCores < 6 ? 'CHECK' : 'PASS';
    const isWin64 = process.platform === 'win32' && process.arch === 'x64';

    assert.equal(report.checks.length, 6);
    // Off Windows x64 the OS check blocks by design; free disk is the host's.
    assert.equal(getCheck(report, 'os_arch').status, isWin64 ? 'PASS' : 'BLOCKED');
    assert.equal(getCheck(report, 'ram_commit').status, expectedRamStatus);
    assert.equal(getCheck(report, 'cpu_cores').status, expectedCpuStatus);
    assert.equal(getCheck(report, 'cache_save_isolation').status, 'PASS');
    assert.ok(['PASS', 'CHECK', 'BLOCKED'].includes(getCheck(report, 'disk_space').status));
    assert.equal(getCheck(report, 'shader_replacements').status, 'SKIP');
    const expectedVerdict = expectedVerdictOf(report.checks);
    assert.equal(report.verdict, expectedVerdict);
    assert.equal(report.exitCode, computeExitCode(expectedVerdict, false));

    const plain = formatPlainReport(report);
    assert.match(plain, new RegExp(`VERDICT: ${expectedVerdict}`));
    assert.match(plain, /OS & Architecture/);
    assert.match(plain, /Cache & Save Isolation/);
  } finally {
    fs.rmSync(tmpBase, { recursive: true, force: true });
  }
});

test('12. Helper functions: computeExitCode and parseCliArgs validation', () => {
  assert.equal(computeExitCode('READY', false), 0);
  assert.equal(computeExitCode('CHECK', false), 0);
  assert.equal(computeExitCode('BLOCKED', false), 1);
  assert.equal(computeExitCode('READY', true), 0);
  assert.equal(computeExitCode('CHECK', true), 1);
  assert.equal(computeExitCode('BLOCKED', true), 1);

  const parsed = parseCliArgs(['--json', '--strict', '--shaders', 'S:\\Shaders']);
  assert.equal(parsed.json, true);
  assert.equal(parsed.strict, true);
  assert.equal(parsed.shadersDir, 'S:\\Shaders');

  assert.throws(() => parseCliArgs(['--unknown-flag']), /Unknown option/i);
  assert.throws(() => parseCliArgs(['--shaders']), /Missing value/i);
});

test('13. A directory option followed by -h is a missing value, not a folder named -h', () => {
  assert.throws(() => parseCliArgs(['--shaders', '-h']), /Missing value for option --shaders/);
  assert.throws(() => parseCliArgs(['--cache-dir', '-h']), /Missing value for option --cache-dir/);
  // The = form can still name a folder literally called -h.
  assert.equal(parseCliArgs(['--shaders=-h']).shadersDir, '-h');
});

test('14. With no folder options, Preflight checks the Runtime cache and data folders, never temp', () => {
  const seen = [];
  const probes = {
    checkWritable: (dir) => {
      seen.push(dir);
      return { writable: true };
    },
    statFreeDiskBytes: (dir) => {
      seen.push(dir);
      return 120 * GiB;
    },
    realpath: (p) => p,
  };
  const lad = ['X:', 'Profile', 'AppData', 'Local'].join(path.sep);
  const report = evaluatePreflight({ runtimeEnv: { LOCALAPPDATA: lad }, probes });
  assert.ok(seen.includes(path.join(lad, 'larp', 'cache')), `cache probed: ${seen.join(' | ')}`);
  assert.ok(seen.includes(path.join(lad, 'larp', 'data')), `data probed: ${seen.join(' | ')}`);
  assert.ok(!seen.some((d) => d.startsWith(os.tmpdir())), 'nothing under the temp folder is checked');
  assert.equal(getCheck(report, 'cache_save_isolation').status, 'PASS');

  const moved = ['Y:', 'FastDisk', 'cache'].join(path.sep);
  seen.length = 0;
  evaluatePreflight({ runtimeEnv: { LOCALAPPDATA: lad, LARP_CACHE_DIR: moved }, probes });
  assert.ok(seen.includes(moved), 'LARP_CACHE_DIR wins, as in config.rs');
});

test('15. When the Runtime folders cannot be resolved, Preflight says so instead of checking temp', () => {
  const seen = [];
  const probes = {
    checkWritable: (dir) => {
      seen.push(dir);
      return { writable: true };
    },
    statFreeDiskBytes: (dir) => {
      seen.push(dir);
      return 120 * GiB;
    },
    realpath: (p) => p,
  };
  const report = evaluatePreflight({ runtimeEnv: {}, probes });
  assert.deepEqual(seen, []);
  const iso = getCheck(report, 'cache_save_isolation');
  assert.equal(iso.status, 'BLOCKED');
  assert.match(iso.recommendation, /--cache-dir/);
  const disk = getCheck(report, 'disk_space');
  assert.equal(disk.status, 'BLOCKED');
  assert.match(disk.detail, /cache folder/i);
});

test('16. The RAM check says it reads physical RAM only, never commit headroom', () => {
  for (const env of [
    { totalMemBytes: 32 * GiB, freeMemBytes: 18 * GiB },
    { totalMemBytes: 32 * GiB, freeMemBytes: 1 * GiB },
    { totalMemBytes: 12 * GiB, freeMemBytes: 6 * GiB },
    { totalMemBytes: 6 * GiB, freeMemBytes: 3 * GiB },
  ]) {
    const ram = getCheck(evaluatePreflight(makeHealthyFixture({ env })), 'ram_commit');
    assert.doesNotMatch(ram.name, /commit headroom/i);
    assert.match(ram.name, /physical RAM/i);
    assert.equal(ram.metrics.commitChecked, false);
  }
});
