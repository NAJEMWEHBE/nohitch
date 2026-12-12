import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  SCHEMA_ID,
  VALID_STATUSES,
  validateCompatibilityData,
  scanPrivacyLeaks,
  summarizeCompatibilityData,
  renderCompatibilityMarkdown,
  parseArgs,
} from './compat-tracker.mjs';
import { scanTextForLeaks } from './privacy-check.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const LIVE_JSON_PATH = path.join(REPO_ROOT, 'docs', 'compatibility.json');
const LIVE_MD_PATH = path.join(REPO_ROOT, 'COMPATIBILITY.md');
const CLI_PATH = path.join(__dirname, 'compat-tracker.mjs');

function loadLiveData() {
  return JSON.parse(fs.readFileSync(LIVE_JSON_PATH, 'utf8'));
}

function cloneData(data) {
  return JSON.parse(JSON.stringify(data));
}

function makeSampleEntry(overrides = {}) {
  return {
    titleId: 'SAMPLE-0001',
    title: 'Sample Clean-Room Benchmark Title',
    status: 'Ingame',
    hardwareTier: 'amd-radeon-rdna-2-3-4',
    gpuFamily: 'AMD Radeon RX 7800 XT (16 GB)',
    driver: 'Adrenalin 25.x',
    os: 'Windows 11 24H2 x64',
    nohitchVersion: '0.1.0',
    testedDate: '2026-12-11',
    issueNumber: 42,
    notes: 'Entered gameplay with 2M unified descriptor heap; minor shader hitch on first zone transition.',
    ...overrides,
  };
}

test('live docs/compatibility.json passes strict schema and privacy validation', () => {
  const data = loadLiveData();
  assert.equal(data.schema, SCHEMA_ID);
  const result = validateCompatibilityData(data);
  assert.equal(result.ok, true, `Validation failed: ${JSON.stringify(result.errors)}`);
  assert.deepEqual(Object.keys(data.statusDefinitions), [...VALID_STATUSES]);
  assert.equal(data.hardwareMatrix.length, 5);
  assert.deepEqual(data.entries, []);

  const tiersById = new Map(data.hardwareMatrix.map((row) => [row.id, row]));
  assert.equal(tiersById.get('amd-radeon-rdna-2-3-4')?.physicalSilicon, 'pending-hardware');
  assert.equal(tiersById.get('intel-arc-a-b')?.physicalSilicon, 'pending-hardware');
  // No saved DXGI probe output is kept in the repo, so no tier may claim a probe result.
  assert.equal(tiersById.get('nvidia-rtx-40-50')?.physicalSilicon, 'pending-hardware');
  assert.equal(tiersById.get('nvidia-rtx-20-30')?.physicalSilicon, 'pending-hardware');
  assert.equal(tiersById.get('ram-16gb-safe')?.physicalSilicon, 'verified-unit-stress');
});

test('validation rejects wrong schema version and missing required fields', () => {
  const badSchema = cloneData(loadLiveData());
  badSchema.schema = 'nohitch.compatibility.v99';
  const res1 = validateCompatibilityData(badSchema);
  assert.equal(res1.ok, false);
  assert.ok(res1.errors.some((e) => /schema/i.test(e)));

  const missingHardwareField = cloneData(loadLiveData());
  delete missingHardwareField.hardwareMatrix[0].descriptorHeap;
  const res2 = validateCompatibilityData(missingHardwareField);
  assert.equal(res2.ok, false);
  assert.ok(res2.errors.some((e) => /descriptorHeap/i.test(e)));
});

test('validation rejects invalid title status and invalid hardware silicon states', () => {
  const badStatus = cloneData(loadLiveData());
  badStatus.entries.push(makeSampleEntry({ status: 'Perfect' }));
  const res1 = validateCompatibilityData(badStatus);
  assert.equal(res1.ok, false);
  assert.ok(res1.errors.some((e) => /status/i.test(e)));

  const badSilicon = cloneData(loadLiveData());
  badSilicon.hardwareMatrix[2].physicalSilicon = 'totally-verified-trust-me';
  const res2 = validateCompatibilityData(badSilicon);
  assert.equal(res2.ok, false);
  assert.ok(res2.errors.some((e) => /physicalSilicon/i.test(e)));

  const unknownTier = cloneData(loadLiveData());
  unknownTier.entries.push(makeSampleEntry({ hardwareTier: 'nonexistent-tier' }));
  const res3 = validateCompatibilityData(unknownTier);
  assert.equal(res3.ok, false);
  assert.ok(res3.errors.some((e) => /hardwareTier/i.test(e)));
});

test('privacy scanner and validator reject local paths, hostnames, private IPs, personal emails, and tokens', () => {
  const winUserPath = ['C:', 'Users', 'ExamplePerson', 'Documents', 'log.txt'].join('\\');
  const drivePath = ['D:', 'private-games', 'dump'].join('\\');
  const posixHomePath = ['', 'home', 'exampleuser', 'logs', 'run.log'].join('/');
  const lanIp = ['192', '168', '10', '55'].join('.');
  const personalEmail = ['tester', 'example.org'].join('@');
  const githubToken = 'ghp_' + 'AbCdEf1234567890GhIjKlMnOpQrStUvWxYz';
  const desktopHost = ['DESKTOP', '9X4K2M1'].join('-');
  const officeHost = ['ALPHA', 'OFFICE'].join('-');

  for (const [label, sample] of [
    ['windows user path', winUserPath],
    ['windows drive path', drivePath],
    ['posix home path', posixHomePath],
    ['private IP', lanIp],
    ['personal email', personalEmail],
    ['secret token', githubToken],
    ['desktop hostname', desktopHost],
    ['office hostname', officeHost],
  ]) {
    const leaks = scanPrivacyLeaks(sample, { includeHostIdentity: false });
    assert.ok(leaks.length > 0, `Expected privacy leak for ${label}`);

    const dirty = cloneData(loadLiveData());
    dirty.entries.push(makeSampleEntry({ notes: `Observed on ${sample}` }));
    const result = validateCompatibilityData(dirty, { includeHostIdentity: false });
    assert.equal(result.ok, false, `Expected validator rejection for ${label}`);
    assert.ok(result.errors.some((e) => /privacy/i.test(e)), `Expected privacy error for ${label}`);
  }

  // GitHub noreply addresses remain permitted if ever needed in contributor metadata
  const safeNoreply = ['12345+contributor', 'users.noreply.github.com'].join('@');
  assert.deepEqual(scanPrivacyLeaks(safeNoreply, { includeHostIdentity: false }), []);
});

test('renderCompatibilityMarkdown is deterministic and includes honest verification sections and 1-click report link', () => {
  const data = loadLiveData();
  const md1 = renderCompatibilityMarkdown(data);
  const md2 = renderCompatibilityMarkdown(data);
  assert.equal(md1, md2);
  assert.ok(md1.includes('What Is Verified vs Pending'));
  assert.ok(md1.includes('Verified Subsystem & Hardware-Probe Validation Matrix'));
  assert.ok(md1.includes('Title Compatibility Registry'));
  assert.ok(md1.includes('Status Legend'));
  assert.ok(md1.includes('pending-hardware'));
  assert.ok(md1.includes('hardware_report.yml'));
  assert.ok(md1.includes('0 registry entries'));
});

test('the registry count says registry entries, since one title on two tiers or an Untested row is still one entry each', () => {
  const data = cloneData(loadLiveData());
  data.entries.push(
    makeSampleEntry({ titleId: 'CLEAN-01', status: 'Playable' }),
    makeSampleEntry({ titleId: 'CLEAN-01', status: 'Playable', hardwareTier: 'intel-arc-a-b' }),
    makeSampleEntry({ titleId: 'CLEAN-02', status: 'Untested' }),
  );
  assert.equal(validateCompatibilityData(data, { includeHostIdentity: false }).ok, true);
  const md = renderCompatibilityMarkdown(data);
  assert.ok(md.includes('**3 registry entries**'), md.split('\n').find((l) => l.includes('Registry')));
  assert.equal(md.includes('titles tested'), false);
});

test('an empty pending-hardware list does not claim physical validation', () => {
  const data = cloneData(loadLiveData());
  for (const row of data.hardwareMatrix) row.physicalSilicon = 'verified-unit-stress';
  const md = renderCompatibilityMarkdown(data);
  assert.equal(md.includes('physical silicon validation'), false);
  assert.ok(md.includes('no tiers are marked `pending-hardware`'));
});

test('a leak inside a JSON key or a rejected value never reaches the error text unmasked', () => {
  const token = 'ghp_' + 'AbCdEf1234567890GhIjKlMnOpQrStUvWxYz';
  const dirty = cloneData(loadLiveData());
  dirty.entries.push({ ...makeSampleEntry(), [`note_${token}`]: 'x' });
  dirty.hardwareMatrix[0].physicalSilicon = `bad ${token}`;
  const result = validateCompatibilityData(dirty, { includeHostIdentity: false });
  assert.equal(result.ok, false);
  assert.ok(result.errors.some((e) => /Privacy violation \(secret-token\)/.test(e)), result.errors.join('\n'));
  for (const e of result.errors) assert.equal(e.includes(token), false, e);

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-compat-leak-'));
  try {
    const file = path.join(dir, 'compatibility.json');
    fs.writeFileSync(file, JSON.stringify(dirty));
    for (const extra of [[], ['--json']]) {
      const r = spawnSync(process.execPath, [CLI_PATH, 'validate', '--file', file, ...extra], { encoding: 'utf8' });
      assert.notEqual(r.status, 0);
      assert.equal(`${r.stdout}${r.stderr}`.includes(token), false, extra.join(' '));
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('stats.schema masks tokens in string schemas and sanitizes non-string object schemas across validate and render --json', () => {
  const token = 'ghp_' + 'AbCdEf1234567890GhIjKlMnOpQrStUvWxYz';
  const strDirty = cloneData(loadLiveData());
  strDirty.schema = `bad_${token}`;

  const objDirty = cloneData(loadLiveData());
  objDirty.schema = { [`key_${token}`]: `val_${token}` };

  for (const dirty of [strDirty, objDirty]) {
    const summary = summarizeCompatibilityData(dirty, { includeHostIdentity: false });
    assert.equal(JSON.stringify(summary).includes(token), false, JSON.stringify(summary));

    const result = validateCompatibilityData(dirty, { includeHostIdentity: false });
    assert.equal(result.ok, false);
    assert.equal(JSON.stringify(result).includes(token), false, JSON.stringify(result));

    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-compat-schema-leak-'));
    try {
      const file = path.join(dir, 'compatibility.json');
      fs.writeFileSync(file, JSON.stringify(dirty));
      for (const cmd of ['validate', 'render']) {
        const r = spawnSync(process.execPath, [CLI_PATH, cmd, '--file', file, '--json'], { encoding: 'utf8' });
        assert.notEqual(r.status, 0, cmd);
        assert.equal(`${r.stdout}${r.stderr}`.includes(token), false, `${cmd} --json leaked schema token`);
      }
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }

  // Valid SCHEMA_ID stays intact.
  const validSummary = summarizeCompatibilityData(loadLiveData(), { includeHostIdentity: false });
  assert.equal(validSummary.schema, SCHEMA_ID);
});

test('renderCompatibilityMarkdown renders populated entries cleanly and updates summary counts', () => {
  const data = cloneData(loadLiveData());
  data.entries.push(
    makeSampleEntry({ titleId: 'CLEAN-01', title: 'Alpha Test', status: 'Playable' }),
    makeSampleEntry({ titleId: 'CLEAN-02', title: 'Beta Test', status: 'Boots', hardwareTier: 'intel-arc-a-b' }),
  );
  const validation = validateCompatibilityData(data, { includeHostIdentity: false });
  assert.equal(validation.ok, true, `Unexpected errors: ${JSON.stringify(validation.errors)}`);

  const summary = summarizeCompatibilityData(data);
  assert.equal(summary.totalEntries, 2);
  assert.equal(summary.byStatus.Playable, 1);
  assert.equal(summary.byStatus.Boots, 1);
  assert.equal(summary.byStatus.Ingame, 0);
  assert.equal(summary.hardwareTiers.total, 5);
  // AMD, Intel and both NVIDIA tiers: no saved probe output in the repo.
  assert.equal(summary.hardwareTiers.pendingHardware, 4);

  const md = renderCompatibilityMarkdown(data);
  assert.ok(md.includes('CLEAN-01'));
  assert.ok(md.includes('Alpha Test'));
  assert.ok(md.includes('CLEAN-02'));
  assert.ok(md.includes('Beta Test'));
});

test('CLI validate, summary, and render --check pass on live repository files', () => {
  const validateRun = spawnSync(process.execPath, [CLI_PATH, 'validate', '--file', LIVE_JSON_PATH, '--json'], {
    cwd: REPO_ROOT,
    encoding: 'utf8',
  });
  assert.equal(validateRun.status, 0, validateRun.stderr || validateRun.stdout);
  const validateJson = JSON.parse(validateRun.stdout);
  assert.equal(validateJson.ok, true);

  const checkRun = spawnSync(
    process.execPath,
    [CLI_PATH, 'render', '--file', LIVE_JSON_PATH, '--out', LIVE_MD_PATH, '--check'],
    { cwd: REPO_ROOT, encoding: 'utf8' },
  );
  assert.equal(checkRun.status, 0, checkRun.stderr || checkRun.stdout);

  const summaryRun = spawnSync(process.execPath, [CLI_PATH, 'summary', '--file', LIVE_JSON_PATH, '--json'], {
    cwd: REPO_ROOT,
    encoding: 'utf8',
  });
  assert.equal(summaryRun.status, 0, summaryRun.stderr || summaryRun.stdout);
  const summaryJson = JSON.parse(summaryRun.stdout);
  assert.equal(summaryJson.totalEntries, 0);
  assert.equal(summaryJson.hardwareTiers.pendingHardware, 4);
  assert.equal(summaryJson.hardwareTiers.probeVerified, 0);
});

test('CLI render --check detects drift when output Markdown is stale or modified', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-compat-'));
  try {
    const outPath = path.join(tmpDir, 'COMPATIBILITY.md');
    fs.writeFileSync(outPath, '# Stale Compatibility File\n', 'utf8');

    const driftRun = spawnSync(
      process.execPath,
      [CLI_PATH, 'render', '--file', LIVE_JSON_PATH, '--out', outPath, '--check'],
      { cwd: REPO_ROOT, encoding: 'utf8' },
    );
    assert.equal(driftRun.status, 1, 'Expected non-zero exit when Markdown drifts');
    assert.match(driftRun.stderr + driftRun.stdout, /out of date|drift/i);

    const writeRun = spawnSync(
      process.execPath,
      [CLI_PATH, 'render', '--file', LIVE_JSON_PATH, '--out', outPath],
      { cwd: REPO_ROOT, encoding: 'utf8' },
    );
    assert.equal(writeRun.status, 0, writeRun.stderr || writeRun.stdout);

    const freshCheck = spawnSync(
      process.execPath,
      [CLI_PATH, 'render', '--file', LIVE_JSON_PATH, '--out', outPath, '--check'],
      { cwd: REPO_ROOT, encoding: 'utf8' },
    );
    assert.equal(freshCheck.status, 0, freshCheck.stderr || freshCheck.stdout);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('parseArgs validates flags and rejects unknown commands', () => {
  const parsed = parseArgs(['render', '--file', 'docs/compatibility.json', '--out', 'COMPATIBILITY.md', '--check']);
  assert.equal(parsed.command, 'render');
  assert.equal(parsed.check, true);
  assert.throws(() => parseArgs(['unknown-cmd']), /Unknown command/i);
  assert.throws(() => parseArgs(['validate', '--bogus']), /Unknown argument/i);
});

test('all four compatibility tracker files pass NoHitch privacy-check scan', () => {
  for (const rel of [
    'docs/compatibility.json',
    'tools/compat-tracker.mjs',
    'tools/compat-tracker.test.mjs',
    'COMPATIBILITY.md',
  ]) {
    const full = path.join(REPO_ROOT, rel);
    const text = fs.readFileSync(full, 'utf8');
    const hits = scanTextForLeaks(text, rel);
    assert.deepEqual(hits, [], `Privacy scan hit in ${rel}: ${hits.join(', ')}`);
  }
});
