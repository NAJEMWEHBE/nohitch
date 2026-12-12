// release-workflow.test.mjs: runs the PowerShell of .github/workflows/release.yml
// as the runner would (pwsh, `$ErrorActionPreference = 'stop'`), with the
// runner's environment faked, so the release gates are checked before a tag.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';

const REPO = path.join(import.meta.dirname, '..');
const WORKFLOW = fs.readFileSync(path.join(REPO, '.github', 'workflows', 'release.yml'), 'utf8');
const PWSH = spawnSync('pwsh', ['-NoProfile', '-Command', 'exit 0']).status === 0;
const windowsOnly = { skip: process.platform !== 'win32' || !PWSH ? 'needs pwsh on Windows' : false };

/** The `run: |` block of the step named `name`, its indent removed. */
function stepScript(name) {
  const lines = WORKFLOW.split(/\r?\n/);
  const at = lines.findIndex((l) => l.trim() === `- name: ${name}`);
  assert.notEqual(at, -1, `no step named ${name}`);
  const run = lines.findIndex((l, i) => i > at && /^\s+run: \|\s*$/.test(l));
  assert.notEqual(run, -1, `step ${name} has no run block`);
  const indent = lines[run].search(/\S/);
  const body = [];
  for (const line of lines.slice(run + 1)) {
    if (line.trim() !== '' && line.search(/\S/) <= indent) break;
    body.push(line);
  }
  const strip = Math.min(...body.filter((l) => l.trim()).map((l) => l.search(/\S/)));
  return body.map((l) => l.slice(strip)).join('\n');
}

function runStep(name, env, extraPath, cwd = REPO) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'release-step-'));
  const output = path.join(dir, 'output.txt');
  fs.writeFileSync(output, '');
  const script = path.join(dir, 'step.ps1');
  fs.writeFileSync(script, `$ErrorActionPreference = 'stop'\n${stepScript(name)}\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) { exit $LASTEXITCODE }\n`);
  const PATH = extraPath ? `${extraPath}${path.delimiter}${process.env.PATH}` : process.env.PATH;
  const r = spawnSync('pwsh', ['-NoProfile', '-NonInteractive', '-File', script], {
    cwd,
    encoding: 'utf8',
    env: { ...process.env, PATH, GITHUB_OUTPUT: output, GITHUB_REPOSITORY: 'owner/repo', ...env },
  });
  const outputs = Object.fromEntries(
    fs.readFileSync(output, 'utf8').replace(/^﻿/, '').split(/\r?\n/).filter(Boolean).map((l) => l.split(/=(.*)/s).slice(0, 2)),
  );
  fs.rmSync(dir, { recursive: true, force: true });
  return { status: r.status, outputs, text: `${r.stdout}${r.stderr}` };
}

const resolve = (version, event = 'workflow_dispatch') =>
  runStep('Resolve version', event === 'push' ? { GITHUB_EVENT_NAME: 'push', GITHUB_REF_NAME: version } : { GITHUB_EVENT_NAME: event, INPUT_VERSION: version });

test('build metadata with a hyphen is not a prerelease; a pre-release part is', windowsOnly, () => {
  for (const [version, prerelease] of [
    ['1.1.0', 'false'],
    ['1.1.0+build-7', 'false'],
    ['1.1.0+build.7', 'false'],
    ['1.1.0-rc.1', 'true'],
    ['1.1.0-rc-2', 'true'],
  ]) {
    const r = resolve(version);
    assert.equal(r.status, 0, `${version}: ${r.text}`);
    assert.equal(r.outputs.prerelease, prerelease, `${version}: ${r.text}`);
    assert.equal(r.outputs.tag, `v${version}`);
  }
});

test('a tag push and a manual run of one version share one concurrency group', windowsOnly, () => {
  const group = WORKFLOW.match(/^concurrency:\s*\n\s+group:\s*(.+)$/m)?.[1].trim();
  assert.equal(group, "release-${{ github.event_name == 'workflow_dispatch' && format('v{0}', inputs.version) || github.ref_name }}");
  // The manual run's key is `v` + its input as typed, so only the exact
  // version (no leading v, no spaces) is accepted, the tag's key exactly.
  assert.equal(resolve('1.2.0').status, 0);
  assert.equal(resolve('v1.2.0', 'push').outputs.tag, 'v1.2.0');
  for (const typed of ['v1.2.0', ' 1.2.0', '1.2.0 ']) {
    const r = resolve(typed);
    assert.notEqual(r.status, 0, `"${typed}" accepted: ${r.text}`);
  }
});

/** A `gh` that answers every call with `out` and exit code `code`. */
function fakeGh(out, code) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'fake-gh-'));
  const stream = code === 0 ? '' : ' 1>&2';
  fs.writeFileSync(path.join(dir, 'gh.cmd'), `@echo off\r\necho ${out}${stream}\r\nexit /b ${code}\r\n`);
  return dir;
}

test('a manual draft run refuses a version that already has a published release', windowsOnly, () => {
  const step = 'Refuse a draft over a published release';
  assert.match(WORKFLOW, /if: github\.event_name == 'workflow_dispatch' && inputs\.draft\r?\n/);
  const publish = WORKFLOW.indexOf('uses: softprops/action-gh-release');
  assert.ok(WORKFLOW.indexOf(`- name: ${step}`) < publish, 'the check runs before the release is touched');
  const cases = [
    ['false', 0, false], // published: refused
    ['gh: Not Found (HTTP 404)', 1, true], // no published release: a draft is made
    ['gh: Server Error (HTTP 502)', 1, false], // unknown: refused
  ];
  for (const [out, code, passes] of cases) {
    const dir = fakeGh(out, code);
    const r = runStep(step, { RELEASE_TAG: 'v1.2.0', GH_TOKEN: 'unused' }, dir);
    fs.rmSync(dir, { recursive: true, force: true });
    assert.equal(r.status === 0, passes, `gh "${out}" exit ${code}: ${r.text}`);
  }
});

test('the build-output check takes an empty shader-replace folder and refuses a missing one', windowsOnly, () => {
  // No replacement shaders ship today: the build leaves target/shader-replace empty, and the
  // Runtime refuses to start without that folder, so only its absence stops a release.
  const step = 'Check build outputs';
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'release-outputs-'));
  try {
    for (const exe of ['target/release/larp.exe', 'app/src-tauri/target/release/nohitch-control-deck.exe']) {
      fs.mkdirSync(path.dirname(path.join(dir, exe)), { recursive: true });
      fs.writeFileSync(path.join(dir, exe), 'MZ');
    }

    const missing = runStep(step, {}, undefined, dir);
    assert.notEqual(missing.status, 0, `no shader-replace folder accepted: ${missing.text}`);
    assert.match(missing.text, /target\/shader-replace/);

    fs.mkdirSync(path.join(dir, 'target', 'shader-replace'));
    const empty = runStep(step, {}, undefined, dir);
    assert.equal(empty.status, 0, empty.text);
    assert.match(empty.text, /Compiled shader replacements: 0/);
    assert.match(empty.text, /no replacement shaders ship/i);

    fs.writeFileSync(path.join(dir, 'target', 'shader-replace', '0123456789abcdef.compute.dxil'), 'DXBC');
    const one = runStep(step, {}, undefined, dir);
    assert.equal(one.status, 0, one.text);
    assert.match(one.text, /Compiled shader replacements: 1/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('the release notes describe the shader-replace folder as it ships, empty today', windowsOnly, () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'release-notes-'));
  try {
    const up = path.join(dir, 'release-upload');
    fs.mkdirSync(up);
    fs.writeFileSync(path.join(up, 'NoHitch-1.2.0-win64.sha256.txt'), `${'0'.repeat(64)}  NoHitch-1.2.0-win64.zip\n`);
    fs.writeFileSync(path.join(up, 'nohitch-runtime.exe'), 'MZ');
    const r = runStep('Write release notes', { RELEASE_VERSION: '1.2.0', REPO: 'owner/repo', RUNNER_TEMP: dir }, undefined, dir);
    assert.equal(r.status, 0, r.text);
    const notes = fs.readFileSync(path.join(dir, 'release-notes.md'), 'utf8');
    const row = notes.split('\n').find((l) => l.startsWith('| `NoHitch-1.2.0-win64.zip`'));
    assert.ok(row, notes);
    assert.match(row, /an empty `shader-replace\\` folder \(no replacement shaders ship; every program runs as translated\)/);
    assert.doesNotMatch(notes, /\.dxil/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
