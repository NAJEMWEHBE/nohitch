// package-notices.test.mjs: node --test check that the portable package
// carries the licence and notices of the third-party code compiled into the
// runtime (the vendored AMD D3D12 Memory Allocator is MIT: its copyright and
// permission notice must travel with every binary copy).
// Runs tools/package-nohitch.ps1 on stand-in inputs in a temporary folder.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { GPL3_TEXT } from './release-audit.mjs';

const HERE = import.meta.dirname;
const REPO = path.resolve(HERE, '..');
const SCRIPT = path.join(HERE, 'package-nohitch.ps1');
const VENDORED = path.join(REPO, 'crates', 'larp-gpu', 'd3d12ma');

function powershell() {
  for (const exe of ['pwsh', 'powershell']) {
    const probe = spawnSync(exe, ['-NoProfile', '-Command', 'exit 0'], { windowsHide: true });
    if (probe.status === 0) return exe;
  }
  return null;
}

const PS = powershell();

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

const FFX_LICENSE_STUB = [
  'Copyright (C) Advanced Micro Devices, Inc. All rights reserved.',
  '',
  'Permission is hereby granted, free of charge, to any person obtaining a copy of this software',
  '',
].join('\n');

function fakePeX64() {
  const buf = Buffer.alloc(0x100);
  buf.write('MZ', 0, 'latin1');
  buf.writeUInt32LE(0x80, 0x3c);
  buf.write('PE\0\0', 0x80, 'latin1');
  buf.writeUInt16LE(0x8664, 0x84);
  return buf;
}

test('the portable package carries the vendored allocator licence and notices', { skip: PS ? false : 'no PowerShell here' }, () => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-pkg-'));
  try {
    const inputs = path.join(work, 'in');
    const shaders = path.join(inputs, 'shader-replace');
    const sdlDir = path.join(inputs, 'sdl');
    const ffxDir = path.join(inputs, 'fidelityfx');
    fs.mkdirSync(shaders, { recursive: true });
    fs.mkdirSync(sdlDir, { recursive: true });
    fs.mkdirSync(ffxDir, { recursive: true });
    fs.writeFileSync(path.join(inputs, 'deck.exe'), 'stand-in control deck');
    fs.writeFileSync(path.join(inputs, 'runtime.exe'), 'stand-in runtime');
    fs.writeFileSync(path.join(shaders, 'a.cso'), 'stand-in shader');
    fs.writeFileSync(path.join(inputs, 'LICENSE'), GPL3_TEXT);
    fs.writeFileSync(path.join(inputs, 'README.md'), '# stand-in\n');
    const sdlDll = path.join(sdlDir, 'SDL3.dll');
    const sdlLicense = path.join(sdlDir, 'LICENSE.txt');
    fs.writeFileSync(sdlDll, fakePeX64());
    fs.writeFileSync(sdlLicense, ZLIB_STUB);
    for (const name of [
      'amd_fidelityfx_loader_dx12.dll',
      'amd_fidelityfx_upscaler_dx12.dll',
      'amd_fidelityfx_framegeneration_dx12.dll',
    ]) {
      fs.writeFileSync(path.join(ffxDir, name), fakePeX64());
    }
    fs.writeFileSync(path.join(ffxDir, 'license.md'), FFX_LICENSE_STUB);
    const out = path.join(work, 'out');

    const run = spawnSync(PS, [
      '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', SCRIPT,
      '-Version', '0.0.1', '-RepoRoot', REPO, '-OutputDir', out,
      '-ControlDeckExe', path.join(inputs, 'deck.exe'),
      '-RuntimeExe', path.join(inputs, 'runtime.exe'),
      '-ShaderReplaceDir', shaders,
      '-LicensePath', path.join(inputs, 'LICENSE'),
      '-ReadmePath', path.join(inputs, 'README.md'),
      '-SdlDll', sdlDll,
      '-SdlLicense', sdlLicense,
      '-FidelityFxDir', ffxDir,
      '-KeepStage',
    ], { encoding: 'utf8', windowsHide: true });
    assert.equal(run.status, 0, `packager failed:\n${run.stdout}\n${run.stderr}`);

    const stage = path.join(out, '.stage-NoHitch-0.0.1-win64', 'NoHitch-0.0.1-win64');
    const shipped = path.join(stage, 'third-party', 'D3D12MemoryAllocator');
    for (const name of ['LICENSE.txt', 'NOTICES.txt']) {
      const file = path.join(shipped, name);
      assert.ok(fs.existsSync(file), `package lacks third-party/D3D12MemoryAllocator/${name}`);
      assert.deepEqual(fs.readFileSync(file), fs.readFileSync(path.join(VENDORED, name)));
    }
    const sums = fs.readFileSync(path.join(stage, 'SHA256SUMS.txt'), 'utf8');
    assert.match(sums, /third-party\/D3D12MemoryAllocator\/LICENSE\.txt/);
  } finally {
    fs.rmSync(work, { recursive: true, force: true });
  }
});
