import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SCRIPT_PATH = path.join(__dirname, 'package-nohitch.ps1');
const IS_WINDOWS = process.platform === 'win32';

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

test('packager stages D3D12MemoryAllocator LICENSE.txt and NOTICES.txt into the ZIP, SHA256SUMS.txt, and text hygiene scan', { skip: !IS_WINDOWS }, () => {
  const repoRoot = path.resolve(__dirname, '..');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-pkg-d3d12ma-'));
  try {
    const fakeRepo = path.join(dir, 'repo');
    const outDir = path.join(dir, 'out');
    const shadersDir = path.join(fakeRepo, 'target', 'shader-replace');
    const d3d12maDir = path.join(fakeRepo, 'crates', 'larp-gpu', 'd3d12ma');
    fs.mkdirSync(shadersDir, { recursive: true });
    fs.mkdirSync(d3d12maDir, { recursive: true });

    const deckExe = path.join(fakeRepo, 'nohitch-control-deck.exe');
    const runtimeExe = path.join(fakeRepo, 'larp.exe');
    fs.writeFileSync(deckExe, 'MZ_CLEAN_DECK', 'ascii');
    fs.writeFileSync(runtimeExe, 'MZ_CLEAN_RUNTIME', 'ascii');
    fs.writeFileSync(path.join(shadersDir, '0000000000000001.dxil'), 'DXIL', 'ascii');
    fs.copyFileSync(path.join(repoRoot, 'LICENSE'), path.join(fakeRepo, 'LICENSE'));
    fs.writeFileSync(path.join(fakeRepo, 'README.md'), '# Clean Test README\n', 'utf8');
    fs.copyFileSync(path.join(repoRoot, 'crates', 'larp-gpu', 'd3d12ma', 'LICENSE.txt'), path.join(d3d12maDir, 'LICENSE.txt'));
    fs.copyFileSync(path.join(repoRoot, 'crates', 'larp-gpu', 'd3d12ma', 'NOTICES.txt'), path.join(d3d12maDir, 'NOTICES.txt'));

    const runPkg = (targetOut) =>
      spawnSync(
        'powershell.exe',
        [
          '-NoProfile',
          '-NonInteractive',
          '-ExecutionPolicy',
          'Bypass',
          '-File',
          SCRIPT_PATH,
          '-Version',
          '0.2.0',
          '-RepoRoot',
          fakeRepo,
          '-OutputDir',
          targetOut,
          '-ControlDeckExe',
          deckExe,
          '-RuntimeExe',
          runtimeExe,
          '-ShaderReplaceDir',
          shadersDir,
        ],
        { encoding: 'utf8', windowsHide: true, cwd: dir, env: cleanPs51Env() }
      );

    const ok = runPkg(outDir);
    assert.equal(ok.status, 0, `${ok.stdout}\n${ok.stderr}`);

    const zipPath = path.join(outDir, 'NoHitch-0.2.0-win64.zip');
    const inspectScript = path.join(dir, 'inspect.ps1');
    fs.writeFileSync(
      inspectScript,
      [
        'Add-Type -AssemblyName System.IO.Compression.FileSystem',
        `$z = [System.IO.Compression.ZipFile]::OpenRead('${zipPath.replace(/'/g, "''")}')`,
        'try {',
        '  $entries = @($z.Entries | ForEach-Object { $_.FullName })',
        '  $manifestEntry = $z.GetEntry("NoHitch-0.2.0-win64/SHA256SUMS.txt")',
        '  $manifest = $null',
        '  if ($manifestEntry) {',
        '    $sr = New-Object System.IO.StreamReader($manifestEntry.Open())',
        '    try { $manifest = $sr.ReadToEnd() } finally { $sr.Dispose() }',
        '  }',
        '  [pscustomobject]@{ entries = $entries; manifest = $manifest } | ConvertTo-Json -Compress',
        '} finally { $z.Dispose() }',
        '',
      ].join('\r\n'),
      'ascii'
    );
    const inspected = spawnSync(
      'powershell.exe',
      ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', inspectScript],
      { encoding: 'utf8', windowsHide: true, cwd: dir, env: cleanPs51Env() }
    );
    assert.equal(inspected.status, 0, inspected.stderr);
    // A PowerShell error that does not stop the script still exits 0, so an
    // empty report must show what PowerShell said instead of a bare JSON error.
    assert.ok(inspected.stdout.trim(), `ZIP inspection printed nothing.\nstderr:\n${inspected.stderr}`);
    const parsed = JSON.parse(inspected.stdout.trim());
    assert.ok(
      parsed.entries.includes('NoHitch-0.2.0-win64/third-party/D3D12MemoryAllocator/LICENSE.txt'),
      `ZIP missing LICENSE.txt: ${parsed.entries.join(', ')}`
    );
    assert.ok(
      parsed.entries.includes('NoHitch-0.2.0-win64/third-party/D3D12MemoryAllocator/NOTICES.txt'),
      `ZIP missing NOTICES.txt: ${parsed.entries.join(', ')}`
    );
    assert.ok(parsed.manifest, `ZIP has no NoHitch-0.2.0-win64/SHA256SUMS.txt: ${parsed.entries.join(', ')}`);
    assert.match(parsed.manifest, /third-party\/D3D12MemoryAllocator\/LICENSE\.txt/);
    assert.match(parsed.manifest, /third-party\/D3D12MemoryAllocator\/NOTICES\.txt/);

    // Hygiene scan must inspect the staged D3D12MA notice files too.
    const dirtyToken = 'ghp_' + 'AbCdEf1234567890GhIjKlMnOpQrStUvWxYz';
    fs.appendFileSync(path.join(d3d12maDir, 'NOTICES.txt'), `\n${dirtyToken}\n`, 'utf8');
    const bad = runPkg(path.join(dir, 'out-dirty'));
    assert.notEqual(bad.status, 0, 'Expected hygiene failure when NOTICES.txt contains a token');
    assert.match(`${bad.stdout}\n${bad.stderr}`, /Hygiene check failed.*NOTICES\.txt/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
