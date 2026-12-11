import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync, spawnSync } from 'node:child_process';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const SCRIPT_PATH = path.join(__dirname, 'Start-NoHitch.ps1');
const PS_EXE = 'powershell.exe';

function runLauncher(args, extraEnv = {}) {
  const result = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', SCRIPT_PATH, ...args],
    {
      encoding: 'utf8',
      windowsHide: true,
      env: { ...process.env, ...extraEnv }
    }
  );
  if (result.error) {
    throw result.error;
  }
  return {
    status: result.status,
    stdout: result.stdout || '',
    stderr: result.stderr || ''
  };
}

function runLauncherJson(args, extraEnv = {}) {
  const res = runLauncher([...args, '-Json'], extraEnv);
  let parsed;
  try {
    parsed = JSON.parse(res.stdout.trim());
  } catch (err) {
    throw new Error(
      `Expected valid JSON from Start-NoHitch.ps1 (exit ${res.status}): ${err.message}\nSTDOUT:\n${res.stdout}\nSTDERR:\n${res.stderr}`
    );
  }
  return { ...res, data: parsed };
}

test('Start-NoHitch.ps1 is pure ASCII, follows PS 5.1 safety rules, and parses with 0 AST errors', () => {
  const rawBytes = fs.readFileSync(SCRIPT_PATH);
  assert.ok(rawBytes.length > 0, 'Script file must not be empty');

  // Verify no UTF-8 BOM and every byte is 7-bit ASCII (<= 0x7F).
  for (let i = 0; i < rawBytes.length; i++) {
    assert.ok(
      rawBytes[i] <= 0x7f,
      `Non-ASCII byte 0x${rawBytes[i].toString(16)} found at offset ${i}`
    );
  }

  const source = rawBytes.toString('ascii');
  assert.match(source, /\$ErrorActionPreference\s*=\s*'Stop'/);
  assert.match(source, /-LiteralPath/);
  assert.doesNotMatch(source, /\?\?/);
  assert.doesNotMatch(source, /&&/);
  assert.doesNotMatch(source, /\bRemove-Item\b/i);
  assert.doesNotMatch(source, /\bInvoke-(WebRequest|RestMethod)\b/i);
  assert.doesNotMatch(source, /\b(HKCU|HKLM):/i);
  assert.doesNotMatch(source, /\bSet-ItemProperty\b/i);

  const astCheckCommand = [
    '$tokens = $null;',
    '$errors = $null;',
    '$null = [System.Management.Automation.Language.Parser]::ParseFile($env:NOHITCH_AST_TARGET, [ref]$tokens, [ref]$errors);',
    'if ($errors.Count -gt 0) { $errors | ForEach-Object { Write-Output $_.Message }; exit 1 }',
    'Write-Output ("PARSE_OK:" + $tokens.Count)'
  ].join(' ');

  const astOut = execFileSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-Command', astCheckCommand],
    {
      encoding: 'utf8',
      windowsHide: true,
      env: { ...process.env, NOHITCH_AST_TARGET: SCRIPT_PATH }
    }
  );

  assert.match(astOut.trim(), /^PARSE_OK:\d+$/);
});

test('-Mode doctor -DryRun -Json plans tools/setup-doctor.mjs cleanly', () => {
  const { status, data } = runLauncherJson(['-Mode', 'doctor', '-DryRun']);

  assert.equal(status, 0);
  assert.equal(data.tool, 'Start-NoHitch');
  assert.equal(data.mode, 'doctor');
  assert.equal(data.dryRun, true);
  assert.equal(data.ok, true);
  assert.equal(data.node.available, true);
  assert.match(data.node.version, /^v\d+\.\d+\.\d+/);
  assert.deepEqual(data.guarantees, {
    modifiesRegistry: false,
    deletesUserSaves: false,
    phonesHome: false
  });
  assert.ok(Array.isArray(data.steps), 'steps must be a JSON array');
  assert.equal(data.steps.length, 1);
  assert.equal(data.steps[0].id, 'doctor');
  assert.equal(data.steps[0].script, 'tools/setup-doctor.mjs');
  assert.equal(data.steps[0].status, 'dry-run');
  assert.equal(data.steps[0].executed, false);
  assert.equal(data.summary.total, 1);
  assert.equal(data.summary.dryRun, 1);
});

test('-Mode autotune -DryRun -Json plans tools/profile-cli.mjs with list subcommand', () => {
  const { status, data } = runLauncherJson(['-Mode', 'autotune', '-DryRun']);

  assert.equal(status, 0);
  assert.equal(data.mode, 'autotune');
  assert.equal(data.dryRun, true);
  assert.equal(data.ok, true);
  assert.ok(Array.isArray(data.steps));
  assert.equal(data.steps.length, 1);
  assert.equal(data.steps[0].id, 'autotune');
  assert.equal(data.steps[0].script, 'tools/profile-cli.mjs');
  assert.equal(data.steps[0].status, 'dry-run');
  assert.ok(data.steps[0].args.includes('list'));
});

test('-Mode diag -DryRun -Json plans tools/diag-bundle.mjs cleanly', () => {
  const { status, data } = runLauncherJson(['-Mode', 'diag', '-DryRun']);

  assert.equal(status, 0);
  assert.equal(data.mode, 'diag');
  assert.equal(data.dryRun, true);
  assert.equal(data.ok, true);
  assert.ok(Array.isArray(data.steps));
  assert.equal(data.steps.length, 1);
  assert.equal(data.steps[0].id, 'diag');
  assert.equal(data.steps[0].script, 'tools/diag-bundle.mjs');
  assert.equal(data.steps[0].status, 'dry-run');
});

test('-Mode verify -DryRun -Json plans tools/verify-all.mjs cleanly', () => {
  const { status, data } = runLauncherJson(['-Mode', 'verify', '-DryRun']);

  assert.equal(status, 0);
  assert.equal(data.mode, 'verify');
  assert.equal(data.dryRun, true);
  assert.equal(data.ok, true);
  assert.ok(Array.isArray(data.steps));
  assert.equal(data.steps.length, 1);
  assert.equal(data.steps[0].id, 'verify');
  assert.equal(data.steps[0].script, 'tools/verify-all.mjs');
  assert.equal(data.steps[0].status, 'dry-run');
});

test('-Mode all -DryRun -Json plans all four built-in CLI tools in order', () => {
  const { status, data } = runLauncherJson(['-Mode', 'all', '-DryRun']);

  assert.equal(status, 0);
  assert.equal(data.mode, 'all');
  assert.equal(data.ok, true);
  assert.ok(Array.isArray(data.steps));
  assert.deepEqual(
    data.steps.map((s) => [s.id, s.script]),
    [
      ['doctor', 'tools/setup-doctor.mjs'],
      ['autotune', 'tools/profile-cli.mjs'],
      ['diag', 'tools/diag-bundle.mjs'],
      ['verify', 'tools/verify-all.mjs']
    ]
  );
  assert.equal(data.summary.total, 4);
  assert.equal(data.summary.dryRun, 4);
});

test('Default state dir is the one the Runtime and Deck read: NOHITCH_STATE_DIR, else %LOCALAPPDATA%\\NoHitch', () => {
  const lad = ['X:', 'Profile', 'AppData', 'Local'].join(path.sep);
  const custom = ['X:', 'Tuning', 'nohitch-state'].join(path.sep);
  const appRoot = ['X:', 'PortableApps', 'NoHitch'].join(path.sep);

  const byLad = runLauncherJson(['-Mode', 'diag', '-AppRoot', appRoot, '-DryRun'], {
    LOCALAPPDATA: lad,
    NOHITCH_STATE_DIR: ''
  });
  assert.equal(byLad.status, 0);
  assert.equal(byLad.data.stateDir, path.join(lad, 'NoHitch'));
  assert.notEqual(byLad.data.stateDir, path.join(appRoot, 'state'));

  const byEnv = runLauncherJson(['-Mode', 'diag', '-AppRoot', appRoot, '-DryRun'], {
    LOCALAPPDATA: lad,
    NOHITCH_STATE_DIR: custom
  });
  assert.equal(byEnv.data.stateDir, custom);

  // The legacy variable is not read: the Runtime never writes there.
  const legacy = runLauncherJson(['-Mode', 'diag', '-AppRoot', appRoot, '-DryRun'], {
    LOCALAPPDATA: lad,
    NOHITCH_STATE_DIR: '',
    KEROSENE_STATE_DIR: custom
  });
  assert.equal(legacy.data.stateDir, path.join(lad, 'NoHitch'));

  // -StateDir still wins.
  const explicit = ['X:', 'Elsewhere', 'state'].join(path.sep);
  const byFlag = runLauncherJson(['-Mode', 'diag', '-AppRoot', appRoot, '-StateDir', explicit, '-DryRun'], {
    NOHITCH_STATE_DIR: custom
  });
  assert.equal(byFlag.data.stateDir, explicit);
});

test('Launcher help and docs no longer point the state dir at <AppRoot>\\state', () => {
  const source = fs.readFileSync(SCRIPT_PATH, 'ascii');
  assert.doesNotMatch(source, /Defaults to <AppRoot>\\state/);
  assert.doesNotMatch(source, /Combine\(\$resolvedAppRoot, 'state'\)/);
});

test('Portable folder safety warns on synthetic OneDrive and Program Files paths and passes on safe paths', () => {
  const safeRoot = ['X:', 'PortableApps', 'NoHitch'].join(path.sep);
  const safeState = ['X:', 'PortableApps', 'NoHitch', 'state'].join(path.sep);
  const oneDriveState = ['X:', 'CloudSync', 'OneDrive', 'NoHitch', 'state'].join(path.sep);
  const oneDriveOrgState = ['X:', 'CloudSync', 'OneDrive - Contoso', 'NoHitch', 'state'].join(path.sep);
  const progFilesState = ['X:', 'Program Files', 'NoHitch', 'state'].join(path.sep);
  const progFilesX86Root = ['X:', 'Program Files (x86)', 'NoHitch'].join(path.sep);

  const safeRes = runLauncherJson(['-Mode', 'doctor', '-AppRoot', safeRoot, '-StateDir', safeState, '-DryRun']);
  assert.equal(safeRes.status, 0);
  assert.equal(safeRes.data.portableSafety.safe, true);
  assert.ok(Array.isArray(safeRes.data.portableSafety.warnings));
  assert.equal(safeRes.data.portableSafety.warnings.length, 0);

  const odRes = runLauncherJson(['-Mode', 'doctor', '-AppRoot', safeRoot, '-StateDir', oneDriveState, '-DryRun']);
  assert.equal(odRes.status, 0);
  assert.equal(odRes.data.portableSafety.safe, false);
  assert.ok(odRes.data.portableSafety.warnings.some((w) => w.code === 'UNSAFE_ONEDRIVE'));

  const odOrgRes = runLauncherJson(['-Mode', 'doctor', '-AppRoot', safeRoot, '-StateDir', oneDriveOrgState, '-DryRun']);
  assert.equal(odOrgRes.status, 0);
  assert.equal(odOrgRes.data.portableSafety.safe, false);
  assert.ok(odOrgRes.data.portableSafety.warnings.some((w) => w.code === 'UNSAFE_ONEDRIVE'));

  const pfRes = runLauncherJson(['-Mode', 'doctor', '-AppRoot', safeRoot, '-StateDir', progFilesState, '-DryRun']);
  assert.equal(pfRes.status, 0);
  assert.equal(pfRes.data.portableSafety.safe, false);
  assert.ok(pfRes.data.portableSafety.warnings.some((w) => w.code === 'UNSAFE_PROGRAM_FILES'));

  const pf86Res = runLauncherJson(['-Mode', 'doctor', '-AppRoot', progFilesX86Root, '-StateDir', safeState, '-DryRun']);
  assert.equal(pf86Res.status, 0);
  assert.equal(pf86Res.data.portableSafety.safe, false);
  assert.ok(pf86Res.data.portableSafety.warnings.some((w) => w.code === 'UNSAFE_PROGRAM_FILES'));
});

test('Live execution runs mock tools cleanly, emits ASCII table, and strips raw stack traces on failure', () => {
  const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-launcher-test-'));
  const toolsDir = path.join(sandbox, 'tools');
  const stateDir = path.join(sandbox, 'state');
  fs.mkdirSync(toolsDir, { recursive: true });

  try {
    fs.writeFileSync(
      path.join(toolsDir, 'setup-doctor.mjs'),
      'console.log(JSON.stringify({ ok: true, summary: "All portable checks passed." }));\n',
      'ascii'
    );
    fs.writeFileSync(
      path.join(toolsDir, 'verify-all.mjs'),
      'console.error("Verify check failed: missing fixture\\n    at Object.run (file:///sandbox/verify.mjs:12:5)\\n    at ModuleJob.run (node:internal/modules:1:1)");\nprocess.exit(1);\n',
      'ascii'
    );

    const passJson = runLauncherJson(['-Mode', 'doctor', '-AppRoot', sandbox, '-StateDir', stateDir]);
    assert.equal(passJson.status, 0);
    assert.equal(passJson.data.ok, true);
    assert.equal(passJson.data.steps[0].status, 'pass');
    assert.equal(passJson.data.steps[0].executed, true);
    assert.equal(passJson.data.steps[0].summary, 'All portable checks passed.');

    const failJson = runLauncherJson(['-Mode', 'verify', '-AppRoot', sandbox, '-StateDir', stateDir]);
    assert.equal(failJson.status, 1);
    assert.equal(failJson.data.ok, false);
    assert.equal(failJson.data.steps[0].status, 'fail');
    assert.equal(failJson.data.steps[0].summary, 'Verify check failed: missing fixture');
    assert.doesNotMatch(failJson.stdout, /at Object\.run/);
    assert.doesNotMatch(failJson.stdout, /System\.Management\.Automation/);

    const humanRes = runLauncher(['-Mode', 'doctor', '-AppRoot', sandbox, '-StateDir', stateDir]);
    assert.equal(humanRes.status, 0);
    assert.match(humanRes.stdout, /NoHitch Portable Quick-Start Launcher/);
    assert.match(humanRes.stdout, /STEP\s+TOOL\s+STATUS\s+EXIT\s+SUMMARY/);
    assert.match(humanRes.stdout, /All portable checks passed\./);
    assert.match(humanRes.stdout, /No user saves deleted\. No registry changes\. Offline only\./);
  } finally {
    fs.rmSync(sandbox, { recursive: true, force: true });
  }
});
