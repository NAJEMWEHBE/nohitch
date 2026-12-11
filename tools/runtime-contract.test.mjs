import test from 'node:test';
import assert from 'node:assert/strict';
import path from 'node:path';

import {
  STATE_DIR_VAR,
  CACHE_DIR_VAR,
  DATA_DIR_VAR,
  DISK_BLOCK_GIB,
  DISK_WARN_GIB,
  resolveStateDir,
  resolveCacheDir,
  resolveDataDir,
  shaderCacheLayout,
} from './runtime-contract.mjs';
import { checkDiskSpace } from './preflight-cli.mjs';
import { evaluateHostProbe } from './hostProbeAdapter.mjs';
import { checkCacheAndSaveSafety } from './setup-doctor.mjs';

const GIB = 1024 ** 3;
const LAD = ['X:', 'Profile', 'AppData', 'Local'].join(path.sep);

test('state dir follows the Runtime: NOHITCH_STATE_DIR, else %LOCALAPPDATA%\\NoHitch, else none', () => {
  assert.equal(STATE_DIR_VAR, 'NOHITCH_STATE_DIR');
  const custom = ['X:', 'Tuning', 'state'].join(path.sep);
  assert.equal(resolveStateDir({ NOHITCH_STATE_DIR: custom, LOCALAPPDATA: LAD }), custom);
  assert.equal(resolveStateDir({ LOCALAPPDATA: LAD }), path.join(LAD, 'NoHitch'));
  // Empty means unset, as in telemetry.rs resolve_state_dir.
  assert.equal(resolveStateDir({ NOHITCH_STATE_DIR: '', LOCALAPPDATA: LAD }), path.join(LAD, 'NoHitch'));
  assert.equal(resolveStateDir({}), null);
  assert.equal(resolveStateDir({ LOCALAPPDATA: '' }), null);
});

test('state dir ignores the legacy KEROSENE_STATE_DIR, as the Runtime does', () => {
  const legacy = ['X:', 'Legacy', 'state'].join(path.sep);
  assert.equal(resolveStateDir({ KEROSENE_STATE_DIR: legacy, LOCALAPPDATA: LAD }), path.join(LAD, 'NoHitch'));
  assert.equal(resolveStateDir({ KEROSENE_STATE_DIR: legacy }), null);
});

test('shader cache dir follows config.rs: LARP_CACHE_DIR, else %LOCALAPPDATA%\\larp\\cache', () => {
  assert.equal(CACHE_DIR_VAR, 'LARP_CACHE_DIR');
  const custom = ['X:', 'FastDisk', 'larp-cache'].join(path.sep);
  assert.equal(resolveCacheDir({ LARP_CACHE_DIR: custom, LOCALAPPDATA: LAD }), custom);
  assert.equal(resolveCacheDir({ LOCALAPPDATA: LAD }), path.join(LAD, 'larp', 'cache'));
  assert.equal(resolveCacheDir({ LARP_CACHE_DIR: '', LOCALAPPDATA: LAD }), path.join(LAD, 'larp', 'cache'));
  const xdg = ['X:', 'xdg-cache'].join(path.sep);
  assert.equal(resolveCacheDir({ XDG_CACHE_HOME: xdg }), path.join(xdg, 'larp', 'cache'));
  const home = ['X:', 'home'].join(path.sep);
  assert.equal(resolveCacheDir({ HOME: home }), path.join(home, '.cache', 'larp', 'cache'));
  assert.equal(resolveCacheDir({}), null);
});

test('cache base follows config.rs default_dir presence checks: a set-but-empty variable is still chosen', () => {
  const xdg = ['X:', 'xdg-cache'].join(path.sep);
  const home = ['X:', 'home'].join(path.sep);
  // std::env::var_os("LOCALAPPDATA") is Some("") when set empty, so the Runtime
  // uses the relative larp/cache and never looks at XDG_CACHE_HOME or HOME.
  assert.equal(resolveCacheDir({ LOCALAPPDATA: '', XDG_CACHE_HOME: xdg, HOME: home }), path.join('larp', 'cache'));
  assert.equal(resolveCacheDir({ XDG_CACHE_HOME: '', HOME: home }), path.join('larp', 'cache'));
  assert.equal(resolveCacheDir({ HOME: '' }), path.join('.cache', 'larp', 'cache'));
  // The explicit override still treats empty as unset (env_path filters empty).
  assert.equal(resolveCacheDir({ LARP_CACHE_DIR: '', LOCALAPPDATA: LAD }), path.join(LAD, 'larp', 'cache'));
});

test('data dir (where saves live, <data>\\<title>\\storage) follows config.rs: LARP_DATA_DIR, else %LOCALAPPDATA%\\larp\\data', () => {
  assert.equal(DATA_DIR_VAR, 'LARP_DATA_DIR');
  const custom = ['X:', 'Saves', 'larp-data'].join(path.sep);
  assert.equal(resolveDataDir({ LARP_DATA_DIR: custom, LOCALAPPDATA: LAD }), custom);
  assert.equal(resolveDataDir({ LARP_DATA_DIR: '', LOCALAPPDATA: LAD }), path.join(LAD, 'larp', 'data'));
  const home = ['X:', 'home'].join(path.sep);
  assert.equal(resolveDataDir({ HOME: home }), path.join(home, '.cache', 'larp', 'data'));
  assert.equal(resolveDataDir({}), null);
});

test('shader cache layout names the folders the Runtime writes', () => {
  const root = ['X:', 'c'].join(path.sep);
  assert.deepEqual(shaderCacheLayout(root), {
    root,
    shaders: path.join(root, 'shaders'),
    pipelines: path.join(root, 'pipelines'),
    pipelineBlobs: path.join(root, 'pipelines', 'blobs'),
  });
});

// One verdict word per tool, so the three can be compared.
function preflightDisk(freeGiB) {
  const c = checkDiskSpace({ cacheDir: 'X:\\cache', probes: { statFreeDiskBytes: () => freeGiB * GIB } });
  return { BLOCKED: 'block', CHECK: 'warn', PASS: 'pass' }[c.status];
}

function hostProbeDisk(freeGiB) {
  const r = evaluateHostProbe({
    schema: 'nohitch.host_probe.v1',
    probe_mode: 'real_dxgi',
    free_disk_gb: freeGiB,
    disk_space_status: 'sufficient',
  });
  return { fail: 'block', warn: 'warn', pass: 'pass' }[r.checks.freeDiskSpace.status];
}

function doctorDisk(freeGiB) {
  const probes = { checkFolderSafety: (p) => ({ path: p, writable: true, freeBytes: freeGiB * GIB, error: null }) };
  const c = checkCacheAndSaveSafety(probes, { cacheDir: path.join(LAD, 'larp', 'cache') });
  return { BLOCKED: 'block', 'FIX NEEDED': 'warn', PASS: 'pass' }[c.status];
}

test('disk thresholds are 2 GiB block and 5 GiB warn in every tool', () => {
  assert.equal(DISK_BLOCK_GIB, 2);
  assert.equal(DISK_WARN_GIB, 5);
  const cases = [
    [0.5, 'block'],
    [1.5, 'block'],
    [1.97, 'block'], // rounds to 2.0 at one decimal: must still block
    [2, 'warn'],
    [3.5, 'warn'],
    [4.5, 'warn'],
    [4.97, 'warn'],
    [5, 'pass'],
    [80, 'pass'],
  ];
  for (const [gib, want] of cases) {
    assert.equal(preflightDisk(gib), want, `preflight-cli at ${gib} GiB`);
    assert.equal(hostProbeDisk(gib), want, `hostProbeAdapter at ${gib} GiB`);
    assert.equal(doctorDisk(gib), want, `setup-doctor at ${gib} GiB`);
  }
});
