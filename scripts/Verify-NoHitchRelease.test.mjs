import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const SCRIPT_PATH = path.join(__dirname, 'Verify-NoHitchRelease.ps1');
// Windows PowerShell 5.1 on purpose: it is what every Windows 10/11 user has.
const PS_EXE = 'powershell.exe';
const IS_WINDOWS = process.platform === 'win32';
const VERSION = '9.8.7';
const MANIFEST_NAME = `NoHitch-${VERSION}-win64.sha256.txt`;

function sha256(buf) {
  return crypto.createHash('sha256').update(buf).digest('hex');
}

function runVerifier(args, cwd) {
  const result = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', SCRIPT_PATH, ...args],
    { encoding: 'utf8', windowsHide: true, cwd: cwd || os.tmpdir() }
  );
  if (result.error) throw result.error;
  return {
    status: result.status,
    stdout: result.stdout || '',
    stderr: result.stderr || '',
    all: `${result.stdout || ''}\n${result.stderr || ''}`,
  };
}

/** A temp release folder with three files and a manifest naming them. */
function makeRelease(t, { dirName = 'release', eol = '\n', bom = false, upper = false, star = false } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-verify-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const dir = path.join(root, dirName);
  fs.mkdirSync(dir, { recursive: true });
  const files = {
    [`NoHitch-${VERSION}-win64.zip`]: Buffer.from('PK\u0003\u0004 fake zip body for tests', 'latin1'),
    'NoHitch-Control-Deck.exe': Buffer.from('MZ fake control deck', 'latin1'),
    'nohitch-runtime.exe': Buffer.from('MZ fake runtime', 'latin1'),
  };
  const lines = [];
  for (const [name, body] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, name), body);
    const hash = upper ? sha256(body).toUpperCase() : sha256(body);
    lines.push(`${hash}${star ? ' *' : '  '}${name}`);
  }
  let text = lines.join(eol) + eol;
  const manifestPath = path.join(dir, MANIFEST_NAME);
  const bytes = Buffer.from(text, 'utf8');
  fs.writeFileSync(manifestPath, bom ? Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), bytes]) : bytes);
  return { root, dir, files, manifestPath };
}

function countMatches(text, re) {
  return (text.match(re) || []).length;
}

test('script exists, is pure ASCII without a BOM, and parses with 0 errors in Windows PowerShell 5.1', { skip: !IS_WINDOWS }, () => {
  assert.ok(fs.existsSync(SCRIPT_PATH), 'scripts/Verify-NoHitchRelease.ps1 must exist');
  const raw = fs.readFileSync(SCRIPT_PATH);
  assert.ok(raw.length > 0, 'script must not be empty');
  assert.ok(!(raw[0] === 0xef && raw[1] === 0xbb && raw[2] === 0xbf), 'script must not start with a UTF-8 BOM');
  for (let i = 0; i < raw.length; i += 1) {
    assert.ok(raw[i] < 0x80, `non-ASCII byte 0x${raw[i].toString(16)} at offset ${i}`);
  }
  const text = raw.toString('ascii');
  for (const op of ['??', '?.', '&&', '||']) {
    assert.ok(!text.includes(op), `PowerShell 7-only operator "${op}" must not appear`);
  }
  const parse = spawnSync(
    PS_EXE,
    [
      '-NoProfile', '-NonInteractive', '-Command',
      '$t=$null;$e=$null;[void][System.Management.Automation.Language.Parser]::ParseFile($env:NH_VERIFY_SCRIPT,[ref]$t,[ref]$e);' +
        'Write-Output ("MAJOR=" + $PSVersionTable.PSVersion.Major);Write-Output ("ERRORS=" + $e.Count);foreach($x in $e){Write-Output $x.Message}',
    ],
    { encoding: 'utf8', windowsHide: true, env: { ...process.env, NH_VERIFY_SCRIPT: SCRIPT_PATH } }
  );
  assert.equal(parse.status, 0, parse.stderr);
  assert.match(parse.stdout, /MAJOR=5\b/, `expected Windows PowerShell 5.x, got: ${parse.stdout}`);
  assert.match(parse.stdout, /ERRORS=0\b/, `AST errors:\n${parse.stdout}`);
});

test('valid release: every file PASSes and the script exits 0', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.equal(res.status, 0, res.all);
  for (const name of Object.keys(rel.files)) {
    assert.match(res.stdout, new RegExp(`PASS\\s+${name.replace(/[.]/g, '\\.')}`), res.all);
  }
  assert.equal(countMatches(res.stdout, /\bFAIL\b/g), 0, res.all);
  assert.match(res.stdout, /3 passed, 0 failed/, res.all);
});

test('one tampered byte is caught: FAIL for that file, PASS for the rest, non-zero exit', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  const victim = path.join(rel.dir, 'nohitch-runtime.exe');
  const bytes = fs.readFileSync(victim);
  bytes[bytes.length - 1] ^= 0x01;
  fs.writeFileSync(victim, bytes);
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.stdout, /FAIL\s+nohitch-runtime\.exe/, res.all);
  assert.match(res.stdout, /PASS\s+NoHitch-Control-Deck\.exe/, res.all);
  assert.match(res.stdout, /2 passed, 1 failed/, res.all);
});

test('a file named in the manifest but not downloaded is a FAIL (missing), non-zero exit', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  fs.rmSync(path.join(rel.dir, 'NoHitch-Control-Deck.exe'));
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.stdout, /FAIL\s+NoHitch-Control-Deck\.exe.*missing/i, res.all);
  assert.match(res.stdout, /2 passed, 1 failed/, res.all);
});

test('-Directory alone finds the single NoHitch-*-win64.sha256.txt inside it (folder name with a space)', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t, { dirName: 'my downloads' });
  const res = runVerifier(['-Directory', rel.dir]);
  assert.equal(res.status, 0, res.all);
  assert.match(res.stdout, /3 passed, 0 failed/, res.all);
});

test('-ManifestPath and -Directory can point at different folders', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  const elsewhere = path.join(rel.root, 'manifest only');
  fs.mkdirSync(elsewhere);
  const moved = path.join(elsewhere, MANIFEST_NAME);
  fs.renameSync(rel.manifestPath, moved);
  const res = runVerifier(['-ManifestPath', moved, '-Directory', rel.dir]);
  assert.equal(res.status, 0, res.all);
  assert.match(res.stdout, /3 passed, 0 failed/, res.all);
});

test('with no arguments it checks the folder it was started from', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  const res = runVerifier([], rel.dir);
  assert.equal(res.status, 0, res.all);
  assert.match(res.stdout, /3 passed, 0 failed/, res.all);
});

test('CRLF line endings, a UTF-8 BOM, uppercase hashes and the "*" binary marker are all accepted', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t, { eol: '\r\n', bom: true, upper: true, star: true });
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.equal(res.status, 0, res.all);
  assert.match(res.stdout, /3 passed, 0 failed/, res.all);
});

test('a missing manifest is a usage error (exit 2), never a silent pass', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  const res = runVerifier(['-ManifestPath', path.join(rel.dir, 'NoHitch-0.0.0-win64.sha256.txt')]);
  assert.equal(res.status, 2, res.all);
});

test('an empty manifest fails (exit 2) instead of passing with zero files', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  fs.writeFileSync(rel.manifestPath, '\n# nothing here\n');
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.equal(res.status, 2, res.all);
});

test('a malformed manifest line is a FAIL and makes the exit non-zero', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  fs.appendFileSync(rel.manifestPath, 'not-a-hash  something.exe\n');
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.stdout, /FAIL.*malformed/i, res.all);
});

test('names that climb out of the folder or are absolute are rejected, never read', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  // A real file one level up whose hash would otherwise match.
  const outside = Buffer.from('outside the release folder');
  fs.writeFileSync(path.join(rel.root, 'outside.bin'), outside);
  fs.appendFileSync(rel.manifestPath, `${sha256(outside)}  ../outside.bin\n`);
  fs.appendFileSync(rel.manifestPath, `${sha256(outside)}  ${path.join(rel.root, 'outside.bin')}\n`);
  const res = runVerifier(['-ManifestPath', rel.manifestPath]);
  assert.notEqual(res.status, 0, res.all);
  assert.equal(countMatches(res.stdout, /FAIL.*unsafe/gi), 2, res.all);
  assert.match(res.stdout, /3 passed, 2 failed/, res.all);
});

test('subfolder names with "/" (the zip\'s internal SHA256SUMS.txt format) are checked', { skip: !IS_WINDOWS }, (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-verify-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'shader-replace'));
  const shader = Buffer.from('DXBC fake shader');
  const deck = Buffer.from('MZ deck');
  fs.writeFileSync(path.join(root, 'shader-replace', '0123456789abcdef.compute.dxil'), shader);
  fs.writeFileSync(path.join(root, 'NoHitch-Control-Deck.exe'), deck);
  const sums = path.join(root, 'SHA256SUMS.txt');
  fs.writeFileSync(
    sums,
    `${sha256(deck)}  NoHitch-Control-Deck.exe\n${sha256(shader)}  shader-replace/0123456789abcdef.compute.dxil\n`
  );
  let res = runVerifier(['-ManifestPath', sums]);
  assert.equal(res.status, 0, res.all);
  assert.match(res.stdout, /PASS\s+shader-replace\/0123456789abcdef\.compute\.dxil/, res.all);
  fs.writeFileSync(path.join(root, 'shader-replace', '0123456789abcdef.compute.dxil'), Buffer.from('DXBC tampered'));
  res = runVerifier(['-ManifestPath', sums]);
  assert.notEqual(res.status, 0, res.all);
  assert.match(res.stdout, /FAIL\s+shader-replace\/0123456789abcdef\.compute\.dxil/, res.all);
});

test('a copy of the script inside the download folder finds the manifest beside itself from any cwd', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  const copy = path.join(rel.dir, 'Verify-NoHitchRelease.ps1');
  fs.copyFileSync(SCRIPT_PATH, copy);
  const result = spawnSync(
    PS_EXE,
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', copy],
    { encoding: 'utf8', windowsHide: true, cwd: rel.root }
  );
  assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);
  // The script itself is not in the manifest here, so only the three files count.
  assert.match(result.stdout, /3 passed, 0 failed/, result.stdout);
});

test('two manifests in one folder with no -ManifestPath is a usage error (exit 2)', { skip: !IS_WINDOWS }, (t) => {
  const rel = makeRelease(t);
  fs.copyFileSync(rel.manifestPath, path.join(rel.dir, 'NoHitch-1.0.0-win64.sha256.txt'));
  const res = runVerifier(['-Directory', rel.dir]);
  assert.equal(res.status, 2, res.all);
});
