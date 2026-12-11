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
      { encoding: 'utf8', windowsHide: true, cwd: dir }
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
