import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  STATUS,
  EXIT_CODE,
  runSetupDoctor,
  formatReportText,
  parseDriverDate,
  compareVersions,
  selectPrimaryGpu,
  createWindowsProbes,
  parseCliArgs,
} from './setup-doctor.mjs';

const GIB = 1024 ** 3;
const FIXED_NOW = Date.parse('2026-12-10T12:00:00Z');
const SCRIPT_PATH = path.join(path.dirname(fileURLToPath(import.meta.url)), 'setup-doctor.mjs');

function makeHealthyProbes(overrides = {}) {
  const base = {
    fileExists: () => true,
    listWorkingDirFiles: () => ['game.exe', 'config.json'],
    getMemoryCommit: () => ({
      totalRamBytes: 32 * GIB,
      commitLimitBytes: 40 * GIB,
      freeCommitBytes: 28 * GIB,
      pagefileBytes: 8 * GIB,
    }),
    getRunningProcesses: () => [],
    getDisplayAndHags: () => ({
      hwSchMode: 2,
      dpi: 96,
      osBuild: 26100,
    }),
    checkFolderSafety: (targetDir) => ({
      path: targetDir,
      writable: true,
      freeBytes: 80 * GIB,
      error: null,
    }),
    getGpuAdapters: () => [
      {
        name: 'NVIDIA GeForce RTX 4070',
        driverVersion: '32.0.15.6614',
        driverDate: '2026-11-15',
        status: 'OK',
      },
    ],
  };
  return { ...base, ...overrides };
}

function makeHealthyOptions(overrides = {}) {
  return {
    now: FIXED_NOW,
    system32Dir: 'C:\\Windows\\System32',
    workingDir: 'D:\\Games\\SampleTitle',
    cacheDir: 'D:\\Games\\NoHitch\\ShaderCache',
    dlssGRequested: false,
    ...overrides,
  };
}

function getCheck(report, id) {
  const found = report.checks.find((c) => c.id === id);
  assert.ok(found, `Expected check "${id}" in report`);
  return found;
}

// The report contract on any host: seven checks, each with a known status, the
// overall status is the worst one, and the exit code matches it.
function assertReportContract(report) {
  assert.equal(report.checks.length, 7);
  const known = new Set(Object.values(STATUS));
  for (const c of report.checks) assert.ok(known.has(c.status), `${c.id} has status ${c.status}`);
  const worst = report.checks.some((c) => c.status === STATUS.BLOCKED)
    ? STATUS.BLOCKED
    : report.checks.some((c) => c.status === STATUS.FIX_NEEDED)
      ? STATUS.FIX_NEEDED
      : STATUS.PASS;
  assert.equal(report.status, worst);
  assert.equal(report.exitCode, EXIT_CODE[worst]);
}

function countSentences(text) {
  const cleaned = String(text ?? '').trim();
  if (!cleaned) return 0;
  const parts = cleaned
    .split(/[.!?]+(?:\s+|$)/)
    .map((s) => s.trim())
    .filter(Boolean);
  return parts.length;
}

test('1. All 7 checks PASS on a healthy injected Windows profile', () => {
  const report = runSetupDoctor(makeHealthyOptions({ probes: makeHealthyProbes() }));

  assert.equal(report.checks.length, 7);
  assert.equal(report.status, STATUS.PASS);
  assert.equal(report.exitCode, EXIT_CODE[STATUS.PASS]);
  assert.deepEqual(report.counts, { pass: 7, fixNeeded: 0, blocked: 0, total: 7 });

  for (const check of report.checks) {
    assert.equal(check.status, STATUS.PASS, `Expected ${check.id} to PASS`);
    assert.equal(check.fix, null);
  }

  const formatted = formatReportText(report);
  assert.match(formatted, /NoHitch Setup Doctor: PASS \(7\/7 ready\)/);
  assert.match(formatted, /Everything looks ready\./);
});

test('2. Missing vcruntime140_1.dll triggers BLOCKED with clear 1-sentence fix', () => {
  const probes = makeHealthyProbes({
    fileExists: (filePath) => !String(filePath).toLowerCase().endsWith('vcruntime140_1.dll'),
  });

  const report = runSetupDoctor(makeHealthyOptions({ probes }));
  const vcpp = getCheck(report, 'vcpp-redist');

  assert.equal(vcpp.status, STATUS.BLOCKED);
  assert.ok(vcpp.details.missing.includes('vcruntime140_1.dll'));
  assert.match(vcpp.summary, /vcruntime140_1\.dll/);
  assert.match(vcpp.fix, /Visual C\+\+ 2015-2022 Redistributable/i);
  assert.equal(countSentences(vcpp.fix), 1);
  assert.equal(report.status, STATUS.BLOCKED);
  assert.equal(report.exitCode, 2);
});

test('3. Missing DirectX 12 or DXGI runtime DLLs trigger BLOCKED', () => {
  const probesMissingD3d12 = makeHealthyProbes({
    fileExists: (filePath) => !String(filePath).toLowerCase().endsWith('d3d12.dll'),
  });
  const report1 = runSetupDoctor(makeHealthyOptions({ probes: probesMissingD3d12 }));
  const dx1 = getCheck(report1, 'dx12-runtime');

  assert.equal(dx1.status, STATUS.BLOCKED);
  assert.deepEqual(dx1.details.missing, ['d3d12.dll']);
  assert.equal(countSentences(dx1.fix), 1);

  const probesMissingBoth = makeHealthyProbes({
    fileExists: (filePath) => {
      const low = String(filePath).toLowerCase();
      return !low.endsWith('d3d12.dll') && !low.endsWith('dxgi.dll');
    },
  });
  const report2 = runSetupDoctor(makeHealthyOptions({ probes: probesMissingBoth }));
  const dx2 = getCheck(report2, 'dx12-runtime');

  assert.equal(dx2.status, STATUS.BLOCKED);
  assert.deepEqual(dx2.details.missing, ['d3d12.dll', 'dxgi.dll']);
  assert.equal(report2.exitCode, 2);
});

test('4. Low commit (< 24 GiB) on 16 GB RAM PC flags FIX NEEDED with exact Windows pagefile guidance', () => {
  const probesLowCommit = makeHealthyProbes({
    getMemoryCommit: () => ({
      totalRamBytes: 16 * GIB,
      commitLimitBytes: 19 * GIB,
      freeCommitBytes: 10 * GIB,
      pagefileBytes: 3 * GIB,
    }),
  });

  const report = runSetupDoctor(makeHealthyOptions({ probes: probesLowCommit }));
  const mem = getCheck(report, 'pagefile-commit');

  assert.equal(mem.status, STATUS.FIX_NEEDED);
  assert.equal(mem.details.isSixteenGbClass, true);
  assert.equal(mem.details.commitLimitGiB, 19);
  assert.match(mem.summary, /16 GB-class/i);
  assert.match(mem.fix, /Advanced system settings/i);
  assert.match(mem.fix, /Virtual Memory/i);
  assert.match(mem.fix, /pagefile/i);
  assert.equal(countSentences(mem.fix), 1);
  assert.equal(report.status, STATUS.FIX_NEEDED);
  assert.equal(report.exitCode, 1);

  const probesNoPagefile = makeHealthyProbes({
    getMemoryCommit: () => ({
      totalRamBytes: 15.5 * GIB,
      commitLimitBytes: 15.5 * GIB,
      freeCommitBytes: 7 * GIB,
      pagefileBytes: 0,
    }),
  });
  const blockedReport = runSetupDoctor(makeHealthyOptions({ probes: probesNoPagefile }));
  assert.equal(getCheck(blockedReport, 'pagefile-commit').status, STATUS.BLOCKED);
  assert.equal(blockedReport.exitCode, 2);
});

test('5. ReShade and proxy hook DLLs in working folder warn cleanly without modifying files', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-reshade-test-'));
  try {
    const reshadeFile = path.join(tmpDir, 'ReShade64.dll');
    const proxyFile = path.join(tmpDir, 'dxgi.dll');
    fs.writeFileSync(reshadeFile, 'stub-reshade', 'utf8');
    fs.writeFileSync(proxyFile, 'stub-proxy', 'utf8');

    const probes = makeHealthyProbes({
      listWorkingDirFiles: (dir) => fs.readdirSync(dir),
    });

    const report = runSetupDoctor(makeHealthyOptions({ workingDir: tmpDir, probes }));
    const hookCheck = getCheck(report, 'hook-overlay-conflicts');

    assert.equal(hookCheck.status, STATUS.FIX_NEEDED);
    assert.equal(hookCheck.details.hookFilesFound.length, 2);
    assert.match(hookCheck.summary, /ReShade64\.dll/);
    assert.match(hookCheck.summary, /dxgi\.dll/);
    assert.equal(countSentences(hookCheck.fix), 1);

    // Confirm strictly read-only behavior: files remain intact on disk.
    assert.equal(fs.readFileSync(reshadeFile, 'utf8'), 'stub-reshade');
    assert.equal(fs.readFileSync(proxyFile, 'utf8'), 'stub-proxy');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('6. Conflicting overlay processes: old RTSS and OBS warn, modern RTSS 7.3.6+ passes', () => {
  const probesOldOverlays = makeHealthyProbes({
    getRunningProcesses: () => [
      { name: 'RTSS', version: '7.3.3.28046' },
      { name: 'obs64', version: '30.2.0' },
    ],
  });
  const reportConflict = runSetupDoctor(makeHealthyOptions({ probes: probesOldOverlays }));
  const conflictCheck = getCheck(reportConflict, 'hook-overlay-conflicts');

  assert.equal(conflictCheck.status, STATUS.FIX_NEEDED);
  assert.equal(conflictCheck.details.conflictingProcesses.length, 2);
  assert.match(conflictCheck.fix, /7\.3\.6/);
  assert.match(conflictCheck.fix, /OBS/i);
  assert.equal(countSentences(conflictCheck.fix), 1);

  const probesModernRtss = makeHealthyProbes({
    getRunningProcesses: () => [{ name: 'RTSS', version: '7.3.6.28301' }],
  });
  const reportClean = runSetupDoctor(makeHealthyOptions({ probes: probesModernRtss }));
  const cleanCheck = getCheck(reportClean, 'hook-overlay-conflicts');

  assert.equal(cleanCheck.status, STATUS.PASS);
  assert.equal(cleanCheck.details.conflictingProcesses.length, 0);
  assert.equal(compareVersions('7.3.6.28301', '7.3.6'), 1);
});

test('7. HAGS-off warning triggers FIX NEEDED when DLSS-G is requested, and passes with note otherwise', () => {
  const probesHagsOff = makeHealthyProbes({
    getDisplayAndHags: () => ({
      hwSchMode: 1,
      dpi: 144,
      osBuild: 26100,
    }),
  });

  const reportWithDlssG = runSetupDoctor(
    makeHealthyOptions({ dlssGRequested: true, probes: probesHagsOff }),
  );
  const hagsWarn = getCheck(reportWithDlssG, 'display-hags');

  assert.equal(hagsWarn.status, STATUS.FIX_NEEDED);
  assert.equal(hagsWarn.details.hagsState, 'disabled');
  assert.equal(hagsWarn.details.scalingPercent, 150);
  assert.match(hagsWarn.summary, /HAGS.*OFF/i);
  assert.match(hagsWarn.summary, /DLSS Frame Generation/i);
  assert.match(hagsWarn.fix, /Hardware-accelerated GPU scheduling/i);
  assert.equal(countSentences(hagsWarn.fix), 1);
  assert.equal(reportWithDlssG.exitCode, 1);

  const reportWithoutDlssG = runSetupDoctor(
    makeHealthyOptions({ dlssGRequested: false, probes: probesHagsOff }),
  );
  const hagsPass = getCheck(reportWithoutDlssG, 'display-hags');
  assert.equal(hagsPass.status, STATUS.PASS);
  assert.match(hagsPass.summary, /150%/);
  assert.match(hagsPass.summary, /HAGS off/i);
});

test('8. Shader cache & save folder safety catches unwritable, OneDrive, and low-disk cases', () => {
  const probesUnwritable = makeHealthyProbes({
    checkFolderSafety: (p) => ({ path: p, writable: false, freeBytes: 50 * GIB, error: 'EACCES' }),
  });
  const blocked = runSetupDoctor(makeHealthyOptions({ probes: probesUnwritable }));
  assert.equal(getCheck(blocked, 'cache-save-safety').status, STATUS.BLOCKED);

  const probesOneDrive = makeHealthyProbes();
  const oneDriveReport = runSetupDoctor(
    makeHealthyOptions({
      cacheDir: 'C:\\Synced\\OneDrive\\NoHitch\\Cache',
      probes: probesOneDrive,
    }),
  );
  const oneDriveCheck = getCheck(oneDriveReport, 'cache-save-safety');
  assert.equal(oneDriveCheck.status, STATUS.FIX_NEEDED);
  assert.equal(oneDriveCheck.details.isolationReason, 'cloud-synced-folder');
  assert.equal(countSentences(oneDriveCheck.fix), 1);

  const probesLowSpace = makeHealthyProbes({
    checkFolderSafety: (p) => ({ path: p, writable: true, freeBytes: 2.2 * GIB, error: null }),
  });
  const lowSpaceReport = runSetupDoctor(makeHealthyOptions({ probes: probesLowSpace }));
  assert.equal(getCheck(lowSpaceReport, 'cache-save-safety').status, STATUS.FIX_NEEDED);

  const probesNoSpace = makeHealthyProbes({
    checkFolderSafety: (p) => ({ path: p, writable: true, freeBytes: 0.4 * GIB, error: null }),
  });
  const noSpaceReport = runSetupDoctor(makeHealthyOptions({ probes: probesNoSpace }));
  assert.equal(getCheck(noSpaceReport, 'cache-save-safety').status, STATUS.BLOCKED);
});

test('9. GPU adapter check prefers discrete GPU over old iGPU and flags stale/basic drivers', () => {
  const primary = selectPrimaryGpu([
    { name: 'Intel(R) UHD Graphics 770', driverDate: '2022-09-02', status: 'OK' },
    { name: 'NVIDIA GeForce RTX 3060', driverDate: '2026-11-28', status: 'OK' },
  ]);
  assert.equal(primary.name, 'NVIDIA GeForce RTX 3060');
  assert.equal(primary.isDiscrete, true);

  const probesStale = makeHealthyProbes({
    getGpuAdapters: () => [
      {
        name: 'AMD Radeon RX 7800 XT',
        driverVersion: '31.0.24002.92',
        driverDate: '2026-03-01',
        status: 'OK',
      },
    ],
  });
  const staleReport = runSetupDoctor(makeHealthyOptions({ probes: probesStale }));
  const staleCheck = getCheck(staleReport, 'gpu-driver');
  assert.equal(staleCheck.status, STATUS.FIX_NEEDED);
  assert.ok(staleCheck.details.primaryAdapter.driverAgeDays > 180);
  assert.equal(countSentences(staleCheck.fix), 1);

  const probesBasic = makeHealthyProbes({
    getGpuAdapters: () => [
      {
        name: 'Microsoft Basic Display Adapter',
        driverVersion: '10.0.26100.1',
        driverDate: '2006-06-21',
        status: 'OK',
      },
    ],
  });
  const basicReport = runSetupDoctor(makeHealthyOptions({ probes: probesBasic }));
  assert.equal(getCheck(basicReport, 'gpu-driver').status, STATUS.BLOCKED);

  assert.equal(parseDriverDate('/Date(1795824000000)/').toISOString().slice(0, 10), '2026-11-28');
  assert.equal(parseDriverDate('20261128000000.000000-000').toISOString().slice(0, 10), '2026-11-28');
});

test('10. Action list formatter enforces max 1 plain sentence per fix across all failing checks', () => {
  const failingProbes = {
    fileExists: () => false,
    listWorkingDirFiles: () => ['ReShade64.dll'],
    getMemoryCommit: () => ({
      totalRamBytes: 16 * GIB,
      commitLimitBytes: 18 * GIB,
      freeCommitBytes: 8 * GIB,
      pagefileBytes: 2 * GIB,
    }),
    getRunningProcesses: () => [{ name: 'RTSS', version: '7.3.1' }],
    getDisplayAndHags: () => ({ hwSchMode: 1, dpi: 120, osBuild: 26100 }),
    checkFolderSafety: (p) => ({ path: p, writable: false, freeBytes: 0.5 * GIB, error: 'EACCES' }),
    getGpuAdapters: () => [
      { name: 'Microsoft Basic Display Adapter', driverVersion: '10.0', driverDate: '2006-06-21', status: 'OK' },
    ],
  };

  const report = runSetupDoctor(
    makeHealthyOptions({ dlssGRequested: true, probes: failingProbes }),
  );
  assert.equal(report.status, STATUS.BLOCKED);
  assert.equal(report.counts.pass, 0);

  for (const check of report.checks) {
    assert.ok(check.fix, `Expected fix text for ${check.id}`);
    assert.equal(
      countSentences(check.fix),
      1,
      `Expected max 1 sentence for ${check.id} fix, got: ${check.fix}`,
    );
  }

  const text = formatReportText(report);
  assert.match(text, /Action list:/);
  assert.match(text, /7\. \[/);
});

test('11. Real Windows self-check runs cleanly on the host with zero mocked probes', {
  skip: process.platform !== 'win32',
}, () => {
  const tmpWork = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-selfcheck-work-'));
  const tmpCache = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-selfcheck-cache-'));

  try {
    const report = runSetupDoctor({
      workingDir: tmpWork,
      cacheDir: tmpCache,
      dlssGRequested: false,
    });

    // A real PC may have a real setup problem (low commit, an overlay running, a
    // slow probe), so this test checks the report's contract, not a healthy host.
    // The fixed verdicts live in the injected-probe tests above.
    assertReportContract(report);
    // A fresh empty work folder has no hook DLLs; overlay processes may still run.
    assert.deepEqual(getCheck(report, 'hook-overlay-conflicts').details.hookFilesFound, []);

    const gpuCheck = getCheck(report, 'gpu-driver');
    const isCiBasicAdapter = Boolean(
      process.env.CI && (!gpuCheck.details.primaryAdapter || gpuCheck.details.primaryAdapter.isBasic),
    );
    if (isCiBasicAdapter) {
      // Headless CI VMs have no physical GPU; Setup Doctor must honestly report BLOCKED.
      assert.equal(gpuCheck.status, STATUS.BLOCKED);
      assert.equal(report.exitCode, 2);
    }

    // Verify cache probe cleaned up its temporary file.
    assert.deepEqual(fs.readdirSync(tmpCache), []);
  } finally {
    fs.rmSync(tmpWork, { recursive: true, force: true });
    fs.rmSync(tmpCache, { recursive: true, force: true });
  }
});

test('12. CLI --json returns valid JSON and expected host status on real check', {
  skip: process.platform !== 'win32',
}, () => {
  const tmpWork = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-pass-work-'));
  const tmpCache = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-pass-cache-'));

  try {
    const res = spawnSync(
      process.execPath,
      [SCRIPT_PATH, '--json', '--work-dir', tmpWork, '--cache-dir', tmpCache],
      { windowsHide: true, encoding: 'utf8', timeout: 20000 },
    );

    const payload = JSON.parse(res.stdout);
    assert.equal(payload.tool, 'nohitch-setup-doctor');
    assertReportContract(payload);
    assert.equal(res.status, payload.exitCode, `stderr: ${res.stderr}`);

    const gpuCheck = payload.checks.find((c) => c.id === 'gpu-driver');
    const isCiBasicAdapter = Boolean(
      process.env.CI && (!gpuCheck.details.primaryAdapter || gpuCheck.details.primaryAdapter.isBasic),
    );
    if (isCiBasicAdapter) {
      assert.equal(payload.status, STATUS.BLOCKED);
      assert.equal(res.status, 2);
    }
  } finally {
    fs.rmSync(tmpWork, { recursive: true, force: true });
    fs.rmSync(tmpCache, { recursive: true, force: true });
  }
});

test('13. CLI --json flags hook-overlay-conflicts (FIX NEEDED) when ReShade DLL is present in working dir', {
  skip: process.platform !== 'win32',
}, () => {
  const tmpWork = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-fix-work-'));
  const tmpCache = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-fix-cache-'));

  try {
    const reshadePath = path.join(tmpWork, 'ReShade64.dll');
    fs.writeFileSync(reshadePath, 'readonly-check', 'utf8');

    const res = spawnSync(
      process.execPath,
      [SCRIPT_PATH, '--json', '--work-dir', tmpWork, '--cache-dir', tmpCache],
      { windowsHide: true, encoding: 'utf8', timeout: 20000 },
    );

    const payload = JSON.parse(res.stdout);
    const hookCheck = payload.checks.find((c) => c.id === 'hook-overlay-conflicts');
    assert.equal(hookCheck.status, STATUS.FIX_NEEDED);
    assert.deepEqual(hookCheck.details.hookFilesFound.map((h) => h.file), ['ReShade64.dll']);
    // The planted DLL can never leave the report at PASS; other host checks may
    // make it worse (BLOCKED), which is the host's business, not this test's.
    assertReportContract(payload);
    assert.notEqual(payload.status, STATUS.PASS);
    assert.equal(res.status, payload.exitCode, `stderr: ${res.stderr}`);
    assert.equal(fs.existsSync(reshadePath), true);
  } finally {
    fs.rmSync(tmpWork, { recursive: true, force: true });
    fs.rmSync(tmpCache, { recursive: true, force: true });
  }
});

test('14. CLI --json returns exit code 2 (BLOCKED) when required System32 DLLs are missing', {
  skip: process.platform !== 'win32',
}, () => {
  const tmpSys32 = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-sys32-'));
  const tmpWork = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-blk-work-'));
  const tmpCache = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-cli-blk-cache-'));

  try {
    const res = spawnSync(
      process.execPath,
      [
        SCRIPT_PATH,
        '--json',
        '--system32',
        tmpSys32,
        '--work-dir',
        tmpWork,
        '--cache-dir',
        tmpCache,
      ],
      { windowsHide: true, encoding: 'utf8', timeout: 20000 },
    );

    assert.equal(res.status, 2, `stderr: ${res.stderr}`);
    const payload = JSON.parse(res.stdout);
    assert.equal(payload.status, STATUS.BLOCKED);
    assert.equal(payload.exitCode, 2);
    assert.equal(payload.checks.find((c) => c.id === 'vcpp-redist').status, STATUS.BLOCKED);
    assert.equal(payload.checks.find((c) => c.id === 'dx12-runtime').status, STATUS.BLOCKED);
  } finally {
    fs.rmSync(tmpSys32, { recursive: true, force: true });
    fs.rmSync(tmpWork, { recursive: true, force: true });
    fs.rmSync(tmpCache, { recursive: true, force: true });
  }
});

test('15. Default cache dir is the Runtime shader cache (%LOCALAPPDATA%\\larp\\cache), LARP_CACHE_DIR wins', () => {
  const seen = [];
  const probes = makeHealthyProbes({
    checkFolderSafety: (p) => {
      seen.push(p);
      return { path: p, writable: true, freeBytes: 80 * GIB, error: null };
    },
  });
  const lad = ['X:', 'Profile', 'AppData', 'Local'].join(path.sep);
  const custom = ['X:', 'FastDisk', 'larp-cache'].join(path.sep);

  const byDefault = runSetupDoctor(
    makeHealthyOptions({ cacheDir: undefined, probes, env: { LOCALAPPDATA: lad } }),
  );
  const expected = path.join(lad, 'larp', 'cache');
  assert.equal(seen.at(-1), expected);
  const details = getCheck(byDefault, 'cache-save-safety').details;
  assert.equal(details.cacheDir, expected);
  assert.equal(details.shaderDir, path.join(expected, 'shaders'));
  assert.equal(details.pipelineBlobDir, path.join(expected, 'pipelines', 'blobs'));
  assert.ok(!seen.some((p) => /ShaderCache/.test(p)), 'never the old NoHitch\\ShaderCache guess');

  runSetupDoctor(
    makeHealthyOptions({ cacheDir: undefined, probes, env: { LOCALAPPDATA: lad, LARP_CACHE_DIR: custom } }),
  );
  assert.equal(seen.at(-1), custom);

  // An explicit --cache-dir still wins over both.
  runSetupDoctor(makeHealthyOptions({ probes, env: { LARP_CACHE_DIR: custom } }));
  assert.equal(seen.at(-1), 'D:\\Games\\NoHitch\\ShaderCache');
});

test('16. Disk thresholds are 2 GiB block and 5 GiB fix, on raw bytes, with fixes that say 5 GiB', () => {
  const at = (gib) =>
    getCheck(
      runSetupDoctor(
        makeHealthyOptions({
          probes: makeHealthyProbes({
            checkFolderSafety: (p) => ({ path: p, writable: true, freeBytes: gib * GIB, error: null }),
          }),
        }),
      ),
      'cache-save-safety',
    );
  assert.equal(at(1.5).status, STATUS.BLOCKED);
  assert.equal(at(1.97).status, STATUS.BLOCKED);
  assert.match(at(1.5).summary, /minimum 2 GiB/);
  assert.match(at(1.5).fix, /5 GiB/);
  assert.equal(at(2).status, STATUS.FIX_NEEDED);
  assert.equal(at(4.5).status, STATUS.FIX_NEEDED);
  assert.equal(at(4.97).status, STATUS.FIX_NEEDED);
  assert.match(at(4.5).fix, /5 GiB/);
  assert.equal(at(5).status, STATUS.PASS);
});

test('17. Real disk probe of a cache dir that does not exist yet creates nothing', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-doctor-fresh-'));
  try {
    const target = path.join(tmp, 'larp', 'cache');
    // Every probe mocked except the real on-disk folder probe.
    const probes = makeHealthyProbes();
    delete probes.checkFolderSafety;
    const report = runSetupDoctor(makeHealthyOptions({ cacheDir: target, probes }));
    const check = getCheck(report, 'cache-save-safety');
    assert.equal(check.details.writable, true);
    assert.equal(typeof check.details.freeGiB, 'number');
    assert.deepEqual(fs.readdirSync(tmp), [], 'no larp\\ folder left behind');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('18. A failed Windows probe is reported as unverified, not as no GPU or no overlays', () => {
  // null from a probe means "the probe failed"; [] means "it ran and found none".
  const failed = runSetupDoctor(
    makeHealthyOptions({
      probes: makeHealthyProbes({ getGpuAdapters: () => null, getRunningProcesses: () => null }),
    }),
  );
  const gpu = getCheck(failed, 'gpu-driver');
  assert.equal(gpu.status, STATUS.FIX_NEEDED);
  assert.match(gpu.summary, /could not read/i);
  assert.match(gpu.fix, /run Setup Doctor again/i);
  assert.doesNotMatch(gpu.fix, /install/i);
  const overlay = getCheck(failed, 'hook-overlay-conflicts');
  assert.equal(overlay.status, STATUS.FIX_NEEDED);
  assert.match(overlay.summary, /could not read/i);

  const empty = runSetupDoctor(
    makeHealthyOptions({
      probes: makeHealthyProbes({ getGpuAdapters: () => [], getRunningProcesses: () => [] }),
    }),
  );
  assert.equal(getCheck(empty, 'gpu-driver').status, STATUS.BLOCKED);
  assert.equal(getCheck(empty, 'hook-overlay-conflicts').status, STATUS.PASS);

  // The real Windows probes keep the failure instead of turning it into an empty list.
  const probes = createWindowsProbes({
    platform: 'win32',
    runBatch: () => {
      throw new Error('timed out');
    },
  });
  assert.equal(probes.getGpuAdapters(), null);
  assert.equal(probes.getRunningProcesses(), null);
  assert.equal(probes.getMemoryCommit().commitLimitBytes, null);

  // Empty PowerShell output returns null from runBatch; that is also a failed probe, not [].
  const nullProbes = createWindowsProbes({
    platform: 'win32',
    runBatch: () => null,
  });
  assert.equal(nullProbes.getGpuAdapters(), null);
  assert.equal(nullProbes.getRunningProcesses(), null);
  assert.equal(nullProbes.getMemoryCommit().commitLimitBytes, null);
});

test('19. Commit thresholds compare raw bytes, not the rounded figure shown', () => {
  const at = (limitGiB, freeGiB = 10) =>
    getCheck(
      runSetupDoctor(
        makeHealthyOptions({
          probes: makeHealthyProbes({
            getMemoryCommit: () => ({
              totalRamBytes: 16 * GIB,
              commitLimitBytes: limitGiB * GIB,
              freeCommitBytes: freeGiB * GIB,
              pagefileBytes: Math.max(0, limitGiB - 16) * GIB,
            }),
          }),
        }),
      ),
      'pagefile-commit',
    );
  // 15.96875 GiB shows as 16 but is under the 16 GiB hard minimum.
  assert.equal(at(15.96875).status, STATUS.BLOCKED);
  assert.equal(at(15.96875).details.commitLimitGiB, 16);
  assert.equal(at(16).status, STATUS.FIX_NEEDED);
  // 23.96875 GiB is under the 24 GiB recommendation; 3.96875 GiB free is under 4.
  assert.equal(at(23.96875).status, STATUS.FIX_NEEDED);
  assert.equal(at(32, 3.96875).status, STATUS.FIX_NEEDED);
  assert.equal(at(32, 4).status, STATUS.PASS);
});

test('20. OBS advice is to close OBS, because the check sees the process, not its capture mode', () => {
  const fixFor = (procs) =>
    getCheck(
      runSetupDoctor(makeHealthyOptions({ probes: makeHealthyProbes({ getRunningProcesses: () => procs }) })),
      'hook-overlay-conflicts',
    ).fix;
  for (const procs of [
    [{ name: 'obs64', version: '30.2.0' }],
    [
      { name: 'RTSS', version: '7.3.3.28046' },
      { name: 'obs64', version: '30.2.0' },
    ],
  ]) {
    const fix = fixFor(procs);
    assert.match(fix, /close OBS/i);
    assert.doesNotMatch(fix, /Capture/i);
    assert.equal(countSentences(fix), 1);
  }
});

test('21. The cache check claims nothing about the save folder, and unmeasured free space is not "available"', () => {
  const check = (freeBytes) =>
    getCheck(
      runSetupDoctor(
        makeHealthyOptions({
          probes: makeHealthyProbes({
            checkFolderSafety: (p) => ({ path: p, writable: true, freeBytes, error: null }),
          }),
        }),
      ),
      'cache-save-safety',
    );
  const ok = check(80 * GIB);
  assert.equal(ok.status, STATUS.PASS);
  assert.doesNotMatch(ok.name, /save/i);
  assert.doesNotMatch(ok.summary, /and save folder|save folder is (writable|isolated)/i);
  assert.match(ok.summary, /save folder is not checked/i);

  const unknown = check(null);
  assert.equal(unknown.status, STATUS.FIX_NEEDED);
  assert.match(unknown.summary, /free space could not be measured/i);
  assert.doesNotMatch(unknown.summary, /available/i);
  assert.match(unknown.fix, /free space/i);
  assert.equal(unknown.details.writable, true);
});

test('22. No cache override and no Runtime default is a configuration error, not a temp-folder probe', () => {
  const seen = [];
  const probes = makeHealthyProbes({
    checkFolderSafety: (p) => {
      seen.push(p);
      return { path: p, writable: true, freeBytes: 80 * GIB, error: null };
    },
  });
  const report = runSetupDoctor(makeHealthyOptions({ cacheDir: undefined, probes, env: {} }));
  const check = getCheck(report, 'cache-save-safety');
  assert.deepEqual(seen, []);
  assert.equal(check.status, STATUS.BLOCKED);
  assert.match(check.summary, /cannot find its shader cache/i);
  assert.match(check.fix, /LARP_CACHE_DIR/);
  assert.equal(check.details.cacheDir, null);
});

test('23. --cache-dir, --work-dir and --system32 need a value that is not another option', () => {
  for (const argv of [
    ['--cache-dir'],
    ['--cache-dir', '--json'],
    ['--work-dir', '--json'],
    ['--system32', '--dlss-g'],
  ]) {
    assert.throws(() => parseCliArgs(argv), /Missing value for/, argv.join(' '));
  }
  assert.equal(parseCliArgs(['--cache-dir', 'D:\\Cache']).cacheDir, 'D:\\Cache');

  const res = spawnSync(process.execPath, [SCRIPT_PATH, '--cache-dir', '--json'], {
    windowsHide: true,
    encoding: 'utf8',
    timeout: 20000,
  });
  assert.equal(res.status, 3);
  assert.equal(res.stdout, '');
  assert.match(res.stderr, /Missing value for --cache-dir/);
});
