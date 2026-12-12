// node --test diag-bundle.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import crypto from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  scrubText,
  scrubValue,
  collectDiagnosticBundle,
  writeDiagnosticBundle,
  computeBundleHash,
  verifyBundle,
  MAX_ARTIFACT_BYTES,
  ARTIFACT_FILES,
} from './diag-bundle.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SCRIPT = path.join(HERE, 'diag-bundle.mjs');

// Synthetic identities only.
const USER = 'zqxuser';
const HOST = 'ZQX-HOST-77';
const IDS = { usernames: [USER], hostnames: [HOST] };
const SECRET_GH = 'ghp_' + 'A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8';
const SECRET_SK = 'sk-' + 'proj-abcdEFGH1234ijklMNOP5678';
const SECRET_AIZA = 'AIza' + 'SyD-abcdefghijklmnopqrstuvwxyz012345';
const BEARER = 'Bearer ' + 'eyJhbGciOiJIUzI1NiJ9.payload.sig';
const EMAIL = ['zqx.person', 'example-mail.test'].join('@');
const IP_LAN = ['192', '168', '7', '42'].join('.');
const IP_WAN = ['10', '20', '30', '40'].join('.');
const WIN_BS = ['C:', 'Users', USER, 'AppData', 'Local', 'NoHitch', 'log.txt'].join('\\');
const WIN_FS = ['C:', 'Users', USER, 'Documents', 'game.exe'].join('/');
const WIN_HOME = ['C:', 'Users', USER].join('\\');
const UNC = '\\\\fileserver01\\share\\nohitch\\dump.bin';
const LEAK_NEEDLES = [USER, HOST, 'fileserver01', SECRET_GH, SECRET_SK, SECRET_AIZA, 'eyJhbGciOiJIUzI1NiJ9', EMAIL, IP_LAN, IP_WAN];

function tmpDir(label) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `nohitch-diag-${label}-`));
}
function writeJson(dir, rel, obj) {
  const p = path.join(dir, ...rel.split('/'));
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, typeof obj === 'string' ? obj : JSON.stringify(obj));
  return p;
}
function assertNoLeaks(text, extra = []) {
  for (const n of [...LEAK_NEEDLES, ...extra]) {
    assert.equal(text.toLowerCase().includes(n.toLowerCase()), false, `leaked: ${n}`);
  }
}

test('scrubText removes Windows user paths (backslash, forward slash, JSON-escaped, and spaces)', () => {
  const spacedPath = ['C:', 'Users', 'John Smith', 'AppData', 'Local', 'NoHitch', 'log.txt'].join('\\');
  const out = scrubText(`a ${WIN_BS} b ${WIN_FS} c ${JSON.stringify(WIN_BS)} d ${spacedPath}`, { identities: IDS });
  assert.ok(out.includes('<REDACTED_PATH>\\AppData\\Local\\NoHitch\\log.txt'));
  assert.ok(out.includes('<REDACTED_PATH>/Documents/game.exe'));
  assert.equal(out.includes(USER), false);
  assert.equal(out.includes('John'), false);
  assert.equal(out.includes('Smith'), false);
  assert.equal(/Users[\\/]/i.test(out), false);
});

test('scrubText removes UNC paths, hostnames, emails and non-loopback IPs', () => {
  const input = `unc=${UNC} host=${HOST} fqdn=${HOST}.corp.local mail=${EMAIL} lan=${IP_LAN} wan=${IP_WAN} lo=127.0.0.1 ver=1.2.3`;
  const out = scrubText(input, { identities: IDS });
  assert.ok(out.includes('unc=<REDACTED_PATH>'));
  assert.ok(out.includes('host=<REDACTED_HOST>'));
  assert.ok(out.includes('fqdn=<REDACTED_HOST>'));
  assert.ok(out.includes('mail=<REDACTED_USER>'));
  assert.ok(out.includes('lan=<REDACTED_IP>'));
  assert.ok(out.includes('wan=<REDACTED_IP>'));
  assert.ok(out.includes('lo=127.0.0.1'), 'loopback kept');
  assert.ok(out.includes('ver=1.2.3'), 'version strings kept');
  assertNoLeaks(out);
});

test('scrubText removes secret tokens and the machine hostname/username by default', () => {
  const out = scrubText(`t1=${SECRET_GH} t2=${SECRET_SK} t3=${SECRET_AIZA} auth: ${BEARER}`, { identities: IDS });
  assert.equal(out, 't1=<REDACTED_SECRET> t2=<REDACTED_SECRET> t3=<REDACTED_SECRET> auth: Bearer <REDACTED_SECRET>');
  // The defaults come from os.hostname() and os.userInfo(). Feed them synthetic
  // names so the result never depends on the PC running the suite: a real
  // account named "user" or "host" is a reserved word the scrubber keeps.
  const d = withMachineIdentity(HOST, USER, () => scrubText(`machine ${HOST} user ${USER}`));
  assert.equal(d.includes(HOST), false);
  assert.equal(d.toLowerCase().includes(`user ${USER.toLowerCase()}`), false);
});

test('a machine account named like a reserved word keeps the word but still loses its profile path', () => {
  const profile = ['C:', 'Users', 'host', 'AppData', 'Local', 'NoHitch', 'log.txt'].join('\\');
  const d = withMachineIdentity(HOST, 'host', () => scrubText(`host mode log at ${profile} on ${HOST}`));
  assert.equal(d, 'host mode log at <REDACTED_PATH>\\AppData\\Local\\NoHitch\\log.txt on <REDACTED_HOST>');
});

function withMachineIdentity(hostname, username, fn) {
  const realHostname = os.hostname;
  const realUserInfo = os.userInfo;
  os.hostname = () => hostname;
  os.userInfo = (...args) => ({ ...realUserInfo(...args), username });
  try {
    return fn();
  } finally {
    os.hostname = realHostname;
    os.userInfo = realUserInfo;
  }
}

test('scrubValue scrubs nested keys and values and counts redactions', () => {
  const input = {
    [WIN_BS]: 'key-path',
    list: [EMAIL, { deep: [HOST, 42, true, null] }],
    n: 7,
  };
  const { value, redactions } = scrubValue(input, { identities: IDS });
  assert.ok(redactions >= 3);
  assert.equal(value.n, 7);
  assert.deepEqual(value.list[1].deep.slice(1), [42, true, null]);
  assertNoLeaks(JSON.stringify(value), [['C:', '', 'Users'].join('\\')]);
  assert.equal(input.list[0], EMAIL, 'input not mutated');
});

test('missing state dir and missing files are handled without throwing', () => {
  const missing = path.join(tmpDir('missing'), 'does-not-exist');
  const b = collectDiagnosticBundle({ stateDir: missing, identities: IDS });
  assert.equal(b.schema, 'nohitch.diag.v1');
  assert.equal(b.scrubbed, true);
  assert.ok(b.warnings.some((w) => /not found/.test(w)));
  for (const a of Object.values(b.artifacts)) assert.equal(a.status, 'missing');

  const empty = tmpDir('empty');
  const b2 = collectDiagnosticBundle({ stateDir: empty, identities: IDS });
  assert.deepEqual(Object.keys(b2.artifacts).sort(), ['profiles/active.json', 'stall.v1.json', 'telemetry.v1.json']);
  for (const a of Object.values(b2.artifacts)) assert.equal(a.status, 'missing');
  assert.equal(b2.warnings.length, 0);
  assert.ok(verifyBundle(b2));
});

test('only files the Runtime or profile-cli write are collected: no preflight.v1.json, never reported missing', () => {
  assert.deepEqual([...ARTIFACT_FILES].sort(), ['profiles/active.json', 'stall.v1.json', 'telemetry.v1.json']);
  const dir = tmpDir('nopreflight');
  writeJson(dir, 'preflight.v1.json', { stale: true });
  const b = collectDiagnosticBundle({ stateDir: dir, identities: IDS });
  assert.equal('preflight.v1.json' in b.artifacts, false);
  assert.equal(JSON.stringify(b).includes('preflight'), false);
});

function runDiagCli(env, args) {
  const clean = { ...process.env };
  delete clean.NOHITCH_STATE_DIR;
  delete clean.KEROSENE_STATE_DIR;
  delete clean.LOCALAPPDATA;
  const out = path.join(tmpDir('env-out'), 'diag.json');
  const r = spawnSync(process.execPath, [SCRIPT, '--out', out, '--json', ...args], {
    encoding: 'utf8',
    env: { ...clean, ...env },
  });
  assert.equal(r.status, 0, r.stderr);
  return JSON.parse(fs.readFileSync(out, 'utf8'));
}

test('CLI state dir default matches the Runtime: NOHITCH_STATE_DIR, else %LOCALAPPDATA%\\NoHitch, never KEROSENE_STATE_DIR', () => {
  const custom = tmpDir('env-custom');
  writeJson(custom, 'telemetry.v1.json', { schema: 'nohitch.telemetry.v1', frames: 3 });
  const viaEnv = runDiagCli({ NOHITCH_STATE_DIR: custom }, []);
  assert.equal(viaEnv.artifacts['telemetry.v1.json'].status, 'ok');
  assert.equal(viaEnv.artifacts['telemetry.v1.json'].data.frames, 3);

  const lad = tmpDir('env-lad');
  writeJson(path.join(lad, 'NoHitch'), 'stall.v1.json', { schema: 'nohitch.stall.v1' });
  const viaLad = runDiagCli({ NOHITCH_STATE_DIR: '', LOCALAPPDATA: lad }, []);
  assert.equal(viaLad.artifacts['stall.v1.json'].status, 'ok');

  // The legacy variable is not read: the Runtime never writes there.
  const legacy = runDiagCli({ KEROSENE_STATE_DIR: custom, LOCALAPPDATA: lad }, []);
  assert.equal(legacy.artifacts['telemetry.v1.json'].status, 'missing');
  assert.equal(legacy.artifacts['stall.v1.json'].status, 'ok');

  // Neither set: the Runtime writes nothing, so there is no state dir to guess.
  const none = runDiagCli({}, []);
  assert.ok(none.warnings.includes('no state directory given'));

  // --state-dir still wins.
  const flag = runDiagCli({ NOHITCH_STATE_DIR: lad }, ['--state-dir', custom]);
  assert.equal(flag.artifacts['telemetry.v1.json'].status, 'ok');
});

test('corrupt JSON and oversized files are reported safely', () => {
  const dir = tmpDir('corrupt');
  writeJson(dir, 'telemetry.v1.json', `{"path": "${WIN_FS}", broken`);
  const big = path.join(dir, 'stall.v1.json');
  fs.writeFileSync(big, Buffer.alloc(MAX_ARTIFACT_BYTES + 16, 0x20));
  const b = collectDiagnosticBundle({ stateDir: dir, identities: IDS });
  assert.equal(b.artifacts['telemetry.v1.json'].status, 'parse_error');
  assert.equal(b.artifacts['telemetry.v1.json'].error, 'invalid JSON');
  assert.equal(b.artifacts['telemetry.v1.json'].data, undefined);
  assert.equal(b.artifacts['stall.v1.json'].status, 'too_large');
  assert.equal(b.artifacts['stall.v1.json'].bytes, MAX_ARTIFACT_BYTES + 16);
  assert.ok(b.warnings.length >= 2);
  assertNoLeaks(JSON.stringify(b));
});

test('valid telemetry, stall and active profile round-trip with paths scrubbed', () => {
  const dir = tmpDir('valid');
  const telemetry = { version: 1, fps_p1: 58.2, frames: [16.6, 17.1], log: WIN_BS, peer: IP_LAN };
  const stall = { version: 1, stalls: [{ ms: 120, module: WIN_FS, host: HOST }], token: SECRET_GH };
  const profile = { name: 'balanced', owner: EMAIL, cache: UNC, flags: { vsync: false } };
  writeJson(dir, 'telemetry.v1.json', '\uFEFF' + JSON.stringify(telemetry));
  writeJson(dir, 'stall.v1.json', stall);
  writeJson(dir, 'profiles/active.json', profile);
  const b = collectDiagnosticBundle({ stateDir: dir, identities: IDS });
  const t = b.artifacts['telemetry.v1.json'];
  assert.equal(t.status, 'ok');
  assert.equal(t.data.fps_p1, 58.2);
  assert.deepEqual(t.data.frames, [16.6, 17.1]);
  assert.equal(t.data.log, '<REDACTED_PATH>\\AppData\\Local\\NoHitch\\log.txt');
  assert.equal(t.data.peer, '<REDACTED_IP>');
  const s = b.artifacts['stall.v1.json'].data.stalls[0];
  assert.deepEqual(s, { ms: 120, module: '<REDACTED_PATH>/Documents/game.exe', host: '<REDACTED_HOST>' });
  const p = b.artifacts['profiles/active.json'].data;
  assert.deepEqual(p, { name: 'balanced', owner: '<REDACTED_USER>', cache: '<REDACTED_PATH>', flags: { vsync: false } });
  assert.equal(b.artifacts['stall.v1.json'].data.token, '<REDACTED_SECRET>');
  assert.ok(b.redaction_count >= 7);
});

test('written bundle has zero leaks, sha256 matches and no .tmp. files remain', () => {
  const dir = tmpDir('write');
  writeJson(dir, 'telemetry.v1.json', { log: WIN_BS, mail: EMAIL, h: HOST, ip: IP_WAN, k: SECRET_SK, auth: BEARER });
  writeJson(dir, 'profiles/active.json', { [`${HOST}-profile`]: { root: WIN_FS, unc: UNC, key: SECRET_AIZA } });
  const hostInfo = { platform: 'win32', cpu_model: 'Test CPU', machine: HOST, home: WIN_HOME };
  const b = collectDiagnosticBundle({ stateDir: dir, identities: IDS, hostInfo });
  const outDir = path.join(tmpDir('out'), 'nested', 'deeper');
  const outPath = path.join(outDir, 'bundle.json');
  const res = writeDiagnosticBundle(b, outPath);
  assert.equal(res.path, path.resolve(outPath));

  const text = fs.readFileSync(outPath, 'utf8');
  assertNoLeaks(text, ['Users\\\\', 'Users/']);
  const parsed = JSON.parse(text);
  assert.equal(parsed.sha256, computeBundleHash(parsed));
  assert.ok(verifyBundle(parsed));
  assert.equal(parsed.host.machine, '<REDACTED_HOST>');
  assert.equal(fs.readdirSync(outDir).filter((f) => f.includes('.tmp.')).length, 0);
  assert.deepEqual(fs.readdirSync(outDir), ['bundle.json']);

  // Overwrite in place stays atomic and clean.
  writeDiagnosticBundle(b, outPath);
  assert.deepEqual(fs.readdirSync(outDir), ['bundle.json']);
  // Tampering breaks the hash.
  parsed.redaction_count += 1;
  assert.equal(verifyBundle(parsed), false);
});

test('real CLI --state-dir --out --json exits 0 and writes a clean bundle', () => {
  const dir = tmpDir('cli');
  writeJson(dir, 'telemetry.v1.json', { log: ['C:', 'Users', os.userInfo().username, 'x.log'].join('\\'), host: os.hostname(), ip: IP_LAN });
  writeJson(dir, 'stall.v1.json', '{ not json');
  const out = path.join(tmpDir('cli-out'), 'diag.json');
  const r = spawnSync(process.execPath, [SCRIPT, '--state-dir', dir, '--out', out, '--json'], { encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
  const summary = JSON.parse(r.stdout.trim());
  assert.equal(summary.ok, true);
  assert.equal(path.resolve(summary.out), path.resolve(out));
  const text = fs.readFileSync(out, 'utf8');
  const parsed = JSON.parse(text);
  assert.equal(parsed.sha256, summary.sha256);
  assert.ok(verifyBundle(parsed));
  assert.equal(parsed.artifacts['stall.v1.json'].status, 'parse_error');
  assert.equal(text.includes(os.hostname()), false);
  assert.equal(text.includes(IP_LAN), false);
  assert.equal(/Users[\\/]+/i.test(text), false);
  assert.equal(fs.readdirSync(path.dirname(out)).filter((f) => f.includes('.tmp.')).length, 0);
  const fileHash = crypto.createHash('sha256').update(text).digest('hex');
  assert.match(fileHash, /^[0-9a-f]{64}$/);

  const bad = spawnSync(process.execPath, [SCRIPT, '--bogus'], { encoding: 'utf8' });
  assert.equal(bad.status, 2);
});

test('hostname and username next to an underscore are redacted; placeholders stay intact', () => {
  for (const text of [`${HOST}_dump.log`, `pc_${HOST}`, `x_${USER}`, `${USER}_notes.txt`]) {
    const out = scrubText(text, { identities: IDS });
    assert.equal(out.includes(HOST), false, out);
    assert.equal(out.includes(USER), false, out);
  }
  // Running the scrub again leaves the placeholders alone.
  const once = scrubText(`${HOST}_dump.log by ${USER}`, { identities: IDS });
  assert.equal(scrubText(once, { identities: IDS }), once);
});

test('the e-mail rule is linear on long runs of local-part characters and still finds e-mails', () => {
  // Quadratic before the fix: 40,000 characters took about 0.5 s, so 200,000 took over 10 s.
  const run = 'a'.repeat(200_000);
  const t0 = performance.now();
  scrubText(run, { identities: { usernames: [], hostnames: [] } });
  const ms = performance.now() - t0;
  assert.ok(ms < 2000, `scrub of a 200,000-char run took ${Math.round(ms)} ms`);
  const withMail = scrubText(`${'b'.repeat(50)} and ${EMAIL} done`, { identities: { usernames: [], hostnames: [] } });
  assert.equal(withMail.includes(EMAIL), false);
  assert.equal(scrubText(`x.${EMAIL}`, { identities: { usernames: [], hostnames: [] } }).includes(EMAIL), false);

  // Back-to-back emails separated by a local-part char like "+" must BOTH be redacted.
  const first = ['alice', 'example.test'].join('@');
  const second = ['bob', 'example.test'].join('@');
  const joined = `${first}+${second}`;
  const scrubbedJoined = scrubText(joined, { identities: { usernames: [], hostnames: [] } });
  assert.equal(scrubbedJoined.includes('alice'), false, scrubbedJoined);
  assert.equal(scrubbedJoined.includes('bob'), false, scrubbedJoined);
  assert.equal(scrubbedJoined.includes('example.test'), false, scrubbedJoined);
  assert.equal(scrubbedJoined.includes('@'), false, scrubbedJoined);
});

test('a short write is finished, never left as a truncated bundle', () => {
  const out = path.join(tmpDir('short-write'), 'diag.json');
  const bundle = collectDiagnosticBundle({ stateDir: tmpDir('short-state'), identities: IDS, now: new Date(0) });
  const realWrite = fs.writeSync;
  let calls = 0;
  // Each call writes at most 7 bytes, as a nearly full disk can.
  fs.writeSync = (fd, data, ...rest) => {
    calls += 1;
    if (typeof data === 'string') {
      const buf = Buffer.from(data, rest[1] ?? 'utf8');
      return realWrite(fd, buf, 0, Math.min(7, buf.length));
    }
    const [offset = 0, length = data.length - offset] = rest;
    return realWrite(fd, data, offset, Math.min(7, length));
  };
  try {
    writeDiagnosticBundle(bundle, out);
  } finally {
    fs.writeSync = realWrite;
  }
  assert.ok(calls > 1);
  const parsed = JSON.parse(fs.readFileSync(out, 'utf8'));
  assert.ok(verifyBundle(parsed));
});
