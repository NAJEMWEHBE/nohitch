// Tests for tools/package-nohitch.ps1 and the release workflow that calls it:
// SDL3.dll (PlayStation pads through SDL's gamepad API) must ship beside
// nohitch-runtime.exe, with SDL's zlib licence, both listed in SHA256SUMS.txt.
import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const SCRIPT_PATH = path.join(__dirname, 'package-nohitch.ps1');
const WORKFLOW_PATH = path.join(REPO_ROOT, '.github', 'workflows', 'release.yml');
const README_PATH = path.join(REPO_ROOT, 'README.md');
const PS_EXE = 'powershell.exe';
const IS_WINDOWS = process.platform === 'win32';
const VERSION = '9.8.7';
const PACKAGE = `NoHitch-${VERSION}-win64`;

// Enough of the GPL-3.0 header for the packager's licence gate.
const GPL3_STUB = 'GNU GENERAL PUBLIC LICENSE\nVersion 3, 29 June 2007\n';
// zlib licence shape, with no address in it (the privacy scan forbids one).
const ZLIB_STUB = [
  'Copyright (C) 1997-2026 Test Author',
  '',
  "This software is provided 'as-is', without any express or implied",
  'warranty.  In no event will the authors be held liable for any damages',
  'arising from the use of this software.',
  '',
  'Permission is granted to anyone to use this software for any purpose,',
  'including commercial applications, and to alter it and redistribute it',
  'freely, subject to the following restrictions:',
  '',
].join('\n');

const sha256 = (buf) => crypto.createHash('sha256').update(buf).digest('hex');

/** A minimal PE image: MZ header, e_lfanew, "PE\0\0" and the machine field. */
function fakePe(machine) {
  const buf = Buffer.alloc(0x100);
  buf.write('MZ', 0, 'latin1');
  buf.writeUInt32LE(0x80, 0x3c);
  buf.write('PE\0\0', 0x80, 'latin1');
  buf.writeUInt16LE(machine, 0x84);
  return buf;
}

/** Entry name -> bytes for every file in a zip (central directory walk). */
function readZip(zipPath) {
  const buf = fs.readFileSync(zipPath);
  let eocd = buf.length - 22;
  while (eocd >= 0 && buf.readUInt32LE(eocd) !== 0x06054b50) eocd -= 1;
  assert.ok(eocd >= 0, 'zip has no end-of-central-directory record');
  const count = buf.readUInt16LE(eocd + 10);
  let p = buf.readUInt32LE(eocd + 16);
  const out = new Map();
  for (let i = 0; i < count; i += 1) {
    assert.equal(buf.readUInt32LE(p), 0x02014b50, 'bad central directory entry');
    const method = buf.readUInt16LE(p + 10);
    const compSize = buf.readUInt32LE(p + 20);
    const nameLen = buf.readUInt16LE(p + 28);
    const extraLen = buf.readUInt16LE(p + 30);
    const commentLen = buf.readUInt16LE(p + 32);
    const local = buf.readUInt32LE(p + 42);
    const name = buf.subarray(p + 46, p + 46 + nameLen).toString('utf8');
    const dataStart = local + 30 + buf.readUInt16LE(local + 26) + buf.readUInt16LE(local + 28);
    const raw = buf.subarray(dataStart, dataStart + compSize);
    out.set(name, method === 8 ? zlib.inflateRawSync(raw) : Buffer.from(raw));
    p += 46 + nameLen + extraLen + commentLen;
  }
  return out;
}

/** Temp inputs for one packager run. `sdl`: 'x64' | 'x86' | null; `sdlLicense`: 'beside' | 'explicit' | null. */
const BINDINGS_STUB = '# test layout\nA = Enter\n';

// AMD FidelityFX runtime (FSR upscaling and frame generation): the three DLLs the
// Runtime loads from LARP_FSR_PATH, and the SDK's licence (MIT for these files).
const FFX_DLLS = [
  'amd_fidelityfx_loader_dx12.dll',
  'amd_fidelityfx_upscaler_dx12.dll',
  'amd_fidelityfx_framegeneration_dx12.dll',
];
const FFX_LICENSE_STUB = [
  'Copyright (C) Advanced Micro Devices, Inc. All rights reserved.',
  '',
  'Permission is hereby granted, free of charge, to any person obtaining a copy of this software',
  '',
].join('\n');

function makeInputs(
  t,
  { sdl = 'x64', sdlLicense = 'explicit', bindings = true, bindingsText = BINDINGS_STUB, ffx = 'x64', ffxLicense = true, shaders = true, d3d12ma = false } = {}
) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-pkg-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const inDir = path.join(root, 'in');
  const shadersDir = path.join(inDir, 'shader-replace');
  const sdlDir = path.join(inDir, 'sdl');
  fs.mkdirSync(shadersDir, { recursive: true });
  fs.mkdirSync(sdlDir, { recursive: true });
  const files = {
    deck: path.join(inDir, 'deck.exe'),
    runtime: path.join(inDir, 'larp.exe'),
    license: path.join(inDir, 'LICENSE'),
    readme: path.join(inDir, 'README.md'),
  };
  fs.writeFileSync(files.deck, Buffer.from('MZ fake control deck', 'latin1'));
  fs.writeFileSync(files.runtime, Buffer.from('MZ fake runtime', 'latin1'));
  fs.writeFileSync(files.license, GPL3_STUB);
  fs.writeFileSync(files.readme, '# NoHitch test readme\n');
  if (shaders) {
    fs.writeFileSync(path.join(shadersDir, 'a.dxil'), Buffer.from('DXBC fake shader', 'latin1'));
  }
  if (d3d12ma) {
    const d3d12maDir = path.join(root, 'crates', 'larp-gpu', 'd3d12ma');
    fs.mkdirSync(d3d12maDir, { recursive: true });
    fs.copyFileSync(path.join(REPO_ROOT, 'crates', 'larp-gpu', 'd3d12ma', 'LICENSE.txt'), path.join(d3d12maDir, 'LICENSE.txt'));
    fs.copyFileSync(path.join(REPO_ROOT, 'crates', 'larp-gpu', 'd3d12ma', 'NOTICES.txt'), path.join(d3d12maDir, 'NOTICES.txt'));
  }
  const shaders = shadersDir;
  if (bindings) {
    fs.mkdirSync(path.join(root, 'assets'), { recursive: true });
    fs.writeFileSync(path.join(root, 'assets', 'bindings.ini'), bindingsText);
  }
  const d3d12maDir = path.join(root, 'crates', 'larp-gpu', 'd3d12ma');
  fs.mkdirSync(d3d12maDir, { recursive: true });
  fs.writeFileSync(path.join(d3d12maDir, 'LICENSE.txt'), 'MIT License (test stand-in)\n');
  fs.writeFileSync(path.join(d3d12maDir, 'NOTICES.txt'), 'D3D12 Memory Allocator notices (test stand-in)\n');

  const args = [
    '-Version', VERSION,
    '-RepoRoot', root,
    '-OutputDir', path.join(root, 'out'),
    '-ControlDeckExe', files.deck,
    '-RuntimeExe', files.runtime,
    '-ShaderReplaceDir', shaders,
    '-LicensePath', files.license,
    '-ReadmePath', files.readme,
  ];
  let sdlBytes = null;
  if (sdl) {
    sdlBytes = fakePe(sdl === 'x64' ? 0x8664 : 0x014c);
    const dll = path.join(sdlDir, 'SDL3.dll');
    fs.writeFileSync(dll, sdlBytes);
    args.push('-SdlDll', dll);
  }
  if (sdlLicense === 'beside') {
    fs.writeFileSync(path.join(sdlDir, 'LICENSE.txt'), ZLIB_STUB);
  } else if (sdlLicense === 'explicit') {
    const lic = path.join(inDir, 'sdl-licence.txt');
    fs.writeFileSync(lic, ZLIB_STUB);
    args.push('-SdlLicense', lic);
  }
  const ffxBytes = new Map();
  if (ffx) {
    const ffxDir = path.join(inDir, 'fidelityfx');
    fs.mkdirSync(ffxDir, { recursive: true });
    FFX_DLLS.forEach((name, i) => {
      const bytes = fakePe(ffx === 'x64' ? 0x8664 : 0x014c);
      bytes.write(name, 0x100 - name.length - 1 - i, 'latin1'); // each file its own bytes
      fs.writeFileSync(path.join(ffxDir, name), bytes);
      ffxBytes.set(name, bytes);
    });
    if (ffxLicense) fs.writeFileSync(path.join(ffxDir, 'license.md'), FFX_LICENSE_STUB);
    args.push('-FidelityFxDir', ffxDir);
  }
  return { root, args, sdlBytes, ffxBytes, zipPath: path.join(root, 'out', `${PACKAGE}.zip`) };
}

function runPackager(args) {
  const res = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', SCRIPT_PATH, ...args],
    { encoding: 'utf8', windowsHide: true, cwd: os.tmpdir() }
  );
  if (res.error) throw res.error;
  return { status: res.status, all: `${res.stdout || ''}\n${res.stderr || ''}` };
}

test('SDL3.dll ships beside nohitch-runtime.exe with its zlib licence, both in SHA256SUMS.txt', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t);
  const res = runPackager(inputs.args);
  assert.equal(res.status, 0, res.all);
  const zip = readZip(inputs.zipPath);
  const runtime = `${PACKAGE}/nohitch-runtime.exe`;
  const dll = `${PACKAGE}/SDL3.dll`;
  const lic = `${PACKAGE}/licenses/SDL3-LICENSE.txt`;
  assert.ok(zip.has(runtime), [...zip.keys()].join('\n'));
  assert.ok(zip.has(dll), `SDL3.dll must sit beside nohitch-runtime.exe:\n${[...zip.keys()].join('\n')}`);
  assert.ok(zip.has(lic), `SDL's licence must ship:\n${[...zip.keys()].join('\n')}`);
  assert.deepEqual(zip.get(dll), inputs.sdlBytes, 'SDL3.dll must be copied byte for byte');
  assert.equal(zip.get(lic).toString('utf8'), ZLIB_STUB);

  const sums = zip.get(`${PACKAGE}/SHA256SUMS.txt`).toString('utf8');
  assert.match(sums, new RegExp(`^${sha256(inputs.sdlBytes)}  SDL3\\.dll$`, 'm'), sums);
  assert.match(sums, new RegExp(`^${sha256(Buffer.from(ZLIB_STUB))}  licenses/SDL3-LICENSE\\.txt$`, 'm'), sums);
});

test('bindings.ini (mouse and keyboard layout) ships beside nohitch-runtime.exe, in SHA256SUMS.txt', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t);
  const res = runPackager(inputs.args);
  assert.equal(res.status, 0, res.all);
  const zip = readZip(inputs.zipPath);
  assert.equal(zip.get(`${PACKAGE}/bindings.ini`)?.toString('utf8'), BINDINGS_STUB, [...zip.keys()].join('\n'));
  const sums = zip.get(`${PACKAGE}/SHA256SUMS.txt`).toString('utf8');
  assert.match(sums, new RegExp(`^${sha256(Buffer.from(BINDINGS_STUB))}  bindings\\.ini$`, 'm'), sums);
});

// CI's steps run in PowerShell 7, and Windows PowerShell 5.1 started from it
// inherits its module path, so 5.1 cannot load the commands its Utility
// module defines in script (CI failed: "The term 'Get-FileHash' is not
// recognized"). The packager uses .NET for those jobs instead.
test('the packager calls no command Windows PowerShell loads from a script module', () => {
  const text = fs.readFileSync(SCRIPT_PATH, 'utf8');
  for (const cmd of ['Get-FileHash', 'New-TemporaryFile', 'New-Guid', 'Format-Hex', 'Import-PowerShellDataFile', 'Compress-Archive', 'Expand-Archive']) {
    assert.ok(!new RegExp(`\\b${cmd}\\b`, 'i').test(text), `package-nohitch.ps1 calls ${cmd}`);
  }
});

/** The 8.3 short form of a folder (the same string back where the drive keeps no short names). */
function shortFolder(dir) {
  const res = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-Command', '(New-Object -ComObject Scripting.FileSystemObject).GetFolder($args[0]).ShortPath', dir],
    { encoding: 'utf8', windowsHide: true }
  );
  return (res.stdout || '').trim() || dir;
}

// CI's temp folder comes as an 8.3 short path (a RUNNER~1 part), while
// the files listed under it come back in their long form: entry names cut at
// the short path's length came out as "NoHitch-x-win64/n64/LICENSE".
// Drives without 8.3 names (most dev PCs) can't run the test below, so this
// guard keeps the packager off length-cut paths everywhere.
test('the packager builds relative paths from names, never by cutting at a root\'s length', () => {
  const text = fs.readFileSync(SCRIPT_PATH, 'utf8');
  assert.ok(!/\.Substring\(/.test(text), 'package-nohitch.ps1 cuts a path with .Substring(');
});

test('entry names stay right when the package is built under an 8.3 short path', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t);
  const short = shortFolder(inputs.root);
  if (short.toLowerCase() === inputs.root.toLowerCase()) {
    t.skip('this drive keeps no 8.3 short names');
    return;
  }
  const args = inputs.args.map((a) => (a.startsWith(inputs.root) ? short + a.slice(inputs.root.length) : a));
  const res = runPackager(args);
  assert.equal(res.status, 0, res.all);
  const zip = readZip(inputs.zipPath);
  assert.ok(zip.has(`${PACKAGE}/nohitch-runtime.exe`), [...zip.keys()].join('\n'));
  assert.ok(zip.has(`${PACKAGE}/shader-replace/a.dxil`), [...zip.keys()].join('\n'));
  const sums = zip.get(`${PACKAGE}/SHA256SUMS.txt`).toString('utf8');
  assert.match(sums, new RegExp(`^${sha256(inputs.sdlBytes)}  SDL3\\.dll$`, 'm'), sums);
  assert.match(sums, /^[0-9a-f]{64} {2}shader-replace\/a\.dxil$/m, sums);
});

test('packaging fails, and writes no zip, without assets/bindings.ini', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { bindings: false });
  const res = runPackager(inputs.args);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.all, /bindings\.ini/, res.all);
  assert.ok(!fs.existsSync(inputs.zipPath), 'no zip may be written without bindings.ini');
});

test('a user profile path in the staged bindings.ini fails the hygiene check, and no zip is written', { skip: !IS_WINDOWS }, (t) => {
  // Built here so the repo's own privacy scan does not see a profile path in this file.
  const leak = `# notes in ${['C:', 'Users', 'someone', 'Documents', 'keys.txt'].join('/')}\n`;
  const inputs = makeInputs(t, { bindingsText: `${leak}A = Enter\n` });
  const res = runPackager(inputs.args);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.all, /Hygiene check failed[^\n]*bindings\.ini/, res.all);
  assert.ok(!fs.existsSync(inputs.zipPath), 'no zip may be written with a leak in bindings.ini');
});

test('packaging fails, and writes no zip, when SDL3.dll is not given', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { sdl: null, sdlLicense: null });
  const res = runPackager(inputs.args);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.all, /SDL3\.dll/, res.all);
  assert.ok(!fs.existsSync(inputs.zipPath), 'no zip may be written without SDL3.dll');
});

test('packaging refuses an SDL3.dll that is not x64', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { sdl: 'x86' });
  const res = runPackager(inputs.args);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.all, /SDL3\.dll.*x64/i, res.all);
  assert.ok(!fs.existsSync(inputs.zipPath));
});

test('packaging fails when SDL3.dll has no licence beside it or given', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { sdlLicense: null });
  const res = runPackager(inputs.args);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.all, /SDL3 licen[cs]e/i, res.all);
  assert.ok(!fs.existsSync(inputs.zipPath));
});

test('the SDL licence defaults to LICENSE.txt beside SDL3.dll (the layout of SDL\'s own zip)', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { sdlLicense: 'beside' });
  const res = runPackager(inputs.args);
  assert.equal(res.status, 0, res.all);
  const zip = readZip(inputs.zipPath);
  assert.equal(zip.get(`${PACKAGE}/licenses/SDL3-LICENSE.txt`)?.toString('utf8'), ZLIB_STUB);
});

test("AMD's FidelityFX runtime ships in fidelityfx\\ beside the Runtime with its licence, all in SHA256SUMS.txt", { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t);
  const res = runPackager(inputs.args);
  assert.equal(res.status, 0, res.all);
  const zip = readZip(inputs.zipPath);
  const sums = zip.get(`${PACKAGE}/SHA256SUMS.txt`).toString('utf8');
  for (const name of FFX_DLLS) {
    const entry = `${PACKAGE}/fidelityfx/${name}`;
    assert.ok(zip.has(entry), `${name} must sit in fidelityfx\\ (the Deck's LARP_FSR_PATH):\n${[...zip.keys()].join('\n')}`);
    assert.deepEqual(zip.get(entry), inputs.ffxBytes.get(name), `${name} must be copied byte for byte`);
    assert.match(sums, new RegExp(`^${sha256(inputs.ffxBytes.get(name))}  fidelityfx/${name.replace(/\./g, '\\.')}$`, 'm'), sums);
  }
  assert.equal(zip.get(`${PACKAGE}/licenses/FidelityFX-LICENSE.md`)?.toString('utf8'), FFX_LICENSE_STUB);
  // NVIDIA's files are never in the zip (ADR 0006): the Deck fetches them on the user's click.
  for (const name of zip.keys()) assert.doesNotMatch(name, /sl\.interposer|nvngx|streamline/i, name);
});

test('packaging fails, and writes no zip, without the AMD FidelityFX runtime or its licence', { skip: !IS_WINDOWS }, (t) => {
  for (const opts of [{ ffx: null }, { ffxLicense: false }, { ffx: 'x86' }]) {
    const inputs = makeInputs(t, opts);
    const res = runPackager(inputs.args);
    assert.notEqual(res.status, 0, `${JSON.stringify(opts)}\n${res.all}`);
    assert.match(res.all, /FidelityFX/, res.all);
    assert.ok(!fs.existsSync(inputs.zipPath), `no zip may be written: ${JSON.stringify(opts)}`);
  }
});

test('release.yml pins the AMD FidelityFX runtime by commit and per-file SHA-256 and hands it to the packager', () => {
  const yml = fs.readFileSync(WORKFLOW_PATH, 'utf8');
  assert.match(yml, /^\s*FFX_SDK_VERSION:\s*"?\d+\.\d+\.\d+"?\s*$/m, 'env FFX_SDK_VERSION must pin an exact release');
  assert.match(yml, /^\s*FFX_SDK_COMMIT:\s*"?[0-9a-f]{40}"?\s*$/m, 'env FFX_SDK_COMMIT must pin the commit of that tag');
  for (const name of [...FFX_DLLS, 'license.md']) {
    assert.match(yml, new RegExp(`'${name.replace(/\./g, '\\.')}'\\s*=\\s*'[0-9a-f]{64}'`), `${name} must be pinned by SHA-256`);
  }
  assert.match(
    yml,
    /https:\/\/raw\.githubusercontent\.com\/GPUOpen-LibrariesAndSDKs\/FidelityFX-SDK\/\$\(\$env:FFX_SDK_COMMIT\)\//,
    "the files must come from AMD's FidelityFX-SDK repository at the pinned commit"
  );
  const pkgStep = /& \.\/tools\/package-nohitch\.ps1[\s\S]*?\r?\n\r?\n/.exec(yml)?.[0] || '';
  assert.match(pkgStep, /-FidelityFxDir\s/, 'the packager must get -FidelityFxDir');
  assert.doesNotMatch(yml, /NVIDIA-RTX\/Streamline/, "NVIDIA's files are never fetched into the release");
});

test('release.yml pins SDL3 by version and SHA-256, checks the hash, and hands SDL3.dll to the packager', () => {
  const yml = fs.readFileSync(WORKFLOW_PATH, 'utf8');
  const ver = /^\s*SDL3_VERSION:\s*"?(3\.\d+\.\d+)"?\s*$/m.exec(yml);
  assert.ok(ver, 'env SDL3_VERSION must pin an exact 3.x.y release');
  assert.match(yml, /^\s*SDL3_ZIP_SHA256:\s*"?[0-9a-f]{64}"?\s*$/m, 'env SDL3_ZIP_SHA256 must pin a lowercase SHA-256');
  assert.match(
    yml,
    /https:\/\/github\.com\/libsdl-org\/SDL\/releases\/download\/release-\$\(\$env:SDL3_VERSION\)\/SDL3-\$\(\$env:SDL3_VERSION\)-win32-x64\.zip/,
    'the SDL3 zip must come from libsdl-org/SDL releases, named from SDL3_VERSION'
  );
  assert.match(yml, /Get-FileHash[^\n]*-Algorithm SHA256/, 'the download must be hashed');
  assert.match(yml, /-ne\s+\$env:SDL3_ZIP_SHA256/, 'the hash must be compared with SDL3_ZIP_SHA256');
  // The packager call itself (the header comment names the script too).
  const pkgStep = /& \.\/tools\/package-nohitch\.ps1[\s\S]*?\r?\n\r?\n/.exec(yml)?.[0] || '';
  assert.match(pkgStep, /-SdlDll\s/, 'the packager must get -SdlDll');
  assert.match(pkgStep, /-SdlLicense\s/, 'the packager must get -SdlLicense');
  assert.match(yml, /SDL3\.dll/, 'release notes must name SDL3.dll in the zip');
});

test('README credits SDL under its zlib licence', () => {
  const readme = fs.readFileSync(README_PATH, 'utf8');
  assert.match(readme, /\[SDL\]\(https:\/\/(?:www\.)?libsdl\.org\/?\)[^\n]*zlib/i, 'README must credit SDL (zlib licence)');
});

test("README credits AMD's FidelityFX runtime (MIT) and says NVIDIA's frame generation files are fetched, not shipped", () => {
  const readme = fs.readFileSync(README_PATH, 'utf8');
  assert.match(readme, /FidelityFX[^\n]*MIT/i, 'README must credit AMD FidelityFX (MIT licence)');
  assert.match(readme, /Streamline[^\n]*(not (?:shipped|included)|never (?:shipped|included|in the zip))/i, "README must say NVIDIA's files are not in the zip");
});
// Strip PSModulePath before spawning Windows PowerShell 5.1 so a parent pwsh
// (PowerShell 7+) environment cannot shadow 5.1 built-in modules.
function cleanPs51Env() {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.toLowerCase() === 'psmodulepath') {
      delete env[key];
    }
  }
  return env;
}

// Runs the packager's own `$versionPattern = ...` line in Windows PowerShell 5.1 and
// returns, per installer name, whether it is accepted for that -Version.
function versionMatches(version, names) {
  const source = fs.readFileSync(SCRIPT_PATH, 'utf8');
  const line = source.split(/\r?\n/).find((l) => /^\s*\$versionPattern\s*=/.test(l));
  assert.ok(line, 'package-nohitch.ps1 defines $versionPattern');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-pkg-version-'));
  try {
    const probe = path.join(dir, 'probe.ps1');
    const quoted = names.map((n) => `'${n}'`).join(', ');
    fs.writeFileSync(
      probe,
      [
        `$Version = '${version}'`,
        line.trim(),
        `foreach ($n in @(${quoted})) { Write-Output ("{0}={1}" -f $n, ($n -match $versionPattern)) }`,
        '',
      ].join('\r\n'),
      'ascii'
    );
    const r = spawnSync(
      'powershell.exe',
      ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', probe],
      { encoding: 'utf8', windowsHide: true, cwd: dir, env: cleanPs51Env() }
    );
    if (r.error) throw r.error;
    assert.equal(r.status, 0, r.stderr);
    return Object.fromEntries(
      r.stdout
        .split(/\r?\n/)
        .filter((l) => l.includes('='))
        .map((l) => {
          const i = l.lastIndexOf('=');
          return [l.slice(0, i), l.slice(i + 1).trim() === 'True'];
        })
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test('the installer check takes only the exact -Version, never a pre-release or build of it', { skip: !IS_WINDOWS }, () => {
  const got = versionMatches('0.2.0', [
    'NoHitch_0.2.0_x64-setup.exe',
    'NoHitch_0.2.0-beta.1_x64-setup.exe',
    'NoHitch_0.2.0+build.5_x64-setup.exe',
    'NoHitch_0.2.0.1_x64-setup.exe',
    'NoHitch_10.2.0_x64-setup.exe',
  ]);
  assert.deepEqual(got, {
    'NoHitch_0.2.0_x64-setup.exe': true,
    'NoHitch_0.2.0-beta.1_x64-setup.exe': false,
    'NoHitch_0.2.0+build.5_x64-setup.exe': false,
    'NoHitch_0.2.0.1_x64-setup.exe': false,
    'NoHitch_10.2.0_x64-setup.exe': false,
  });

  // A pre-release -Version matches its own installer.
  assert.deepEqual(versionMatches('0.2.0-beta.1', ['NoHitch_0.2.0-beta.1_x64-setup.exe']), {
    'NoHitch_0.2.0-beta.1_x64-setup.exe': true,
  });
});

test('packager stages D3D12MemoryAllocator LICENSE.txt and NOTICES.txt into the ZIP, SHA256SUMS.txt, and text hygiene scan', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { d3d12ma: true });
  const ok = runPackager(inputs.args);
  assert.equal(ok.status, 0, ok.all);
  const zip = readZip(inputs.zipPath);
  assert.ok(zip.has(`${PACKAGE}/third-party/D3D12MemoryAllocator/LICENSE.txt`), [...zip.keys()].join('\n'));
  assert.ok(zip.has(`${PACKAGE}/third-party/D3D12MemoryAllocator/NOTICES.txt`), [...zip.keys()].join('\n'));
  const sums = zip.get(`${PACKAGE}/SHA256SUMS.txt`).toString('utf8');
  assert.match(sums, /third-party\/D3D12MemoryAllocator\/LICENSE\.txt/);
  assert.match(sums, /third-party\/D3D12MemoryAllocator\/NOTICES\.txt/);

  // Hygiene scan must inspect the staged D3D12MA notice files too.
  const dirtyToken = 'ghp_' + 'AbCdEf1234567890GhIjKlMnOpQrStUvWxYz';
  fs.appendFileSync(path.join(inputs.root, 'crates', 'larp-gpu', 'd3d12ma', 'NOTICES.txt'), `\n${dirtyToken}\n`, 'utf8');
  const bad = runPackager(inputs.args);
  assert.notEqual(bad.status, 0, 'Expected hygiene failure when NOTICES.txt contains a token');
  assert.match(bad.all, /Hygiene check failed.*NOTICES\.txt/);
});

test('with zero replacement shaders the ZIP still ships an empty shader-replace folder', { skip: !IS_WINDOWS }, (t) => {
  const inputs = makeInputs(t, { shaders: false });
  const first = runPackager(inputs.args);
  assert.equal(first.status, 0, first.all);
  assert.match(first.all, /0 shader file\(s\)/);
  const firstBytes = fs.readFileSync(inputs.zipPath);
  const second = runPackager(inputs.args);
  assert.equal(second.status, 0, second.all);
  assert.ok(firstBytes.equals(fs.readFileSync(inputs.zipPath)), 'two packagings with zero shaders differ');

  const zip = readZip(inputs.zipPath);
  assert.ok(zip.has(`${PACKAGE}/shader-replace/`), `empty shader-replace/ entry missing: ${[...zip.keys()].join(', ')}`);
  const sums = zip.get(`${PACKAGE}/SHA256SUMS.txt`).toString('utf8');
  assert.doesNotMatch(sums, /shader-replace\/$/m, 'SHA256SUMS.txt lists files only');
});
