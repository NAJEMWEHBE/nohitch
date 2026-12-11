import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { scanRepo, scanTextForLeaks } from './privacy-check.mjs';

test('tracked NoHitch repository has zero privacy or secret leaks', () => {
  const res = scanRepo();
  assert.equal(res.ok, true, `Unexpected leaks: ${JSON.stringify(res.violations)}`);
  assert.ok(res.filesScanned > 400);
});

test('known-bad control: catches private IP, local Windows user path, personal email, and API key', () => {
  assert.deepEqual(scanTextForLeaks('host at ' + ['192', '168', '1', '42'].join('.')), ['private-ip']);
  assert.deepEqual(scanTextForLeaks(['C:', 'Users', 'Alice', 'Desktop', 'secret.txt'].join('\\')), ['user-path']);
  assert.deepEqual(scanTextForLeaks('contact ' + ['person', 'example.com'].join('@')), ['personal-email']);
  assert.deepEqual(scanTextForLeaks('token ' + 'ghp_' + '1234567890abcdefghij123456'), ['secret-token']);
});

test('the upstream exception covers only the exact placeholder, not the rest of the file', () => {
  const storage = 'crates/larp-hle/src/modules/storage.rs';
  const placeholder = ['C:', 'Users', '<name>'].join('\\');
  assert.deepEqual(scanTextForLeaks(`/// a host folder such as \`${placeholder}\` would`, storage), []);
  // Anything else in that file is still scanned by all four rules.
  const token = 'ghp_' + '1234567890abcdefghij123456';
  assert.deepEqual(scanTextForLeaks(`/// ${placeholder}\nlet t = "${token}";`, storage), ['secret-token']);
  const realPath = ['C:', 'Users', 'Alice', 'x'].join('\\');
  assert.deepEqual(scanTextForLeaks(realPath, storage), ['user-path']);
  assert.deepEqual(scanTextForLeaks(realPath, 'crates/larp-gpu/src/capture.rs'), ['user-path']);
});

test('UTF-16 files are decoded before the rules run', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-privacy-utf16-'));
  try {
    spawnSync('git', ['init', '-q'], { cwd: dir });
    const text = 'host at ' + ['192', '168', '1', '42'].join('.') + '\r\n';
    fs.writeFileSync(path.join(dir, 'le.txt'), Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(text, 'utf16le')]));
    fs.writeFileSync(path.join(dir, 'le-nobom.log'), Buffer.from(text, 'utf16le'));
    fs.writeFileSync(path.join(dir, 'plain.txt'), text);
    spawnSync('git', ['add', '.'], { cwd: dir });
    const res = scanRepo(dir);
    assert.deepEqual(res.violations, {
      'le-nobom.log': ['private-ip'],
      'le.txt': ['private-ip'],
      'plain.txt': ['private-ip'],
    });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('a NUL-padded UTF-16LE prefix cannot hide a plaintext UTF-8 secret token later in the file', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-privacy-mixed-'));
  try {
    spawnSync('git', ['init', '-q'], { cwd: dir });
    const prefix = Buffer.from('x\0'.repeat(100), 'latin1');
    const token = 'ghp_' + '1234567890abcdefghij123456';
    const tail = Buffer.from(`token ${token}\r\n`, 'utf8');
    fs.writeFileSync(path.join(dir, 'mixed.log'), Buffer.concat([prefix, tail]));
    spawnSync('git', ['add', '.'], { cwd: dir });
    const res = scanRepo(dir);
    assert.equal(res.ok, false, 'mixed NUL-prefix + plaintext token must fail');
    assert.deepEqual(res.violations, { 'mixed.log': ['secret-token'] });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
