// release-audit.test.mjs: node --test suite for release-audit.mjs.
// Every repository is a real temporary `git init` repo with isolated git config.
// Leak fixtures are assembled at runtime from fragments, so this file itself
// carries no literal path, address, key or personal email (see the self-audit tests).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync, spawnSync } from 'node:child_process';
import { scanText, credentialFileRule, isNoreplyEmail, CONTENT_RULES, GPL3_TEXT } from './release-audit.mjs';

const HERE = import.meta.dirname;
const AUDIT = path.join(HERE, 'release-audit.mjs');
const TMP_BASE = process.env.RUNNER_TEMP || process.env.TMPDIR || process.env.TEMP || process.env.TMP || '/tmp';
const NOREPLY = ['1000+nohitch-ci', 'users.noreply.github.com'].join('@');
const BS = '\\';

// Fixtures built from fragments (never literal in this file).
const FX = {
  winPath: () => ['C:', 'Users', 'jdoe', 'secret-notes.txt'].join(BS),
  macPath: () => '/' + ['Users', 'jdoe', 'Desktop', ''].join('/'),
  lanIp: () => ['192', '168', '1', '42'].join('.'),
  lanIp10: () => ['10', '0', '7', '3'].join('.'),
  lanIp172: () => ['172', '20', '0', '9'].join('.'),
  ghToken: () => 'gh' + 'p_' + 'A1b2C3d4'.repeat(5),
  ghoToken: () => 'gh' + 'o_' + 'Z9y8X7w6'.repeat(5),
  skKey: () => 's' + 'k-' + 'proj' + 'Ab3De6Gh9Jk2Mn5Pq8St1'.repeat(2),
  googleKey: () => 'AI' + 'za' + 'Sy' + 'D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8s9T', // 2 + 33 = 35 chars after the prefix
  pemHeader: () => '-----BEGIN ' + 'RSA PRIVATE ' + 'KEY-----',
  awsKey: () => 'AK' + 'IA' + 'ABCDEFGHIJ234567',
  personalEmail: () => 'jane.doe' + '@' + 'gmail' + '.com',
};

// The canonical GNU GPL v3 text ships inside the auditor (one copy, used by both files).
const GPL3 = GPL3_TEXT;
const GPL3_STUB = `                    GNU GENERAL PUBLIC LICENSE
                       Version 3, 29 June 2007

 Copyright (C) 2007 Free Software Foundation, Inc. <https://fsf.org/>
  The GNU General Public License is a free, copyleft license for
                       TERMS AND CONDITIONS
                     END OF TERMS AND CONDITIONS
`;

const LGPL3 = `                   GNU LESSER GENERAL PUBLIC LICENSE
                       Version 3, 29 June 2007

 Copyright (C) 2007 Free Software Foundation, Inc. <https://fsf.org/>
 Everyone is permitted to copy and distribute verbatim copies
 of this license document, but changing it is not allowed.

  This version of the GNU Lesser General Public License incorporates
the terms and conditions of version 3 of the GNU General Public
License, supplemented by the additional permissions listed below.
`;

// ------------------------------------------------------------ harness

const CFG_DIR = fs.mkdtempSync(path.join(TMP_BASE, 'ra-cfg-'));
const EMPTY_CFG = path.join(CFG_DIR, 'gitconfig');
fs.writeFileSync(EMPTY_CFG, '');

function gitEnv(extra = {}) {
  const env = { ...process.env };
  for (const k of ['GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_OBJECT_DIRECTORY', 'GIT_CEILING_DIRECTORIES']) delete env[k];
  return {
    ...env,
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: EMPTY_CFG,
    GIT_TERMINAL_PROMPT: '0',
    GIT_AUTHOR_NAME: 'NoHitch CI',
    GIT_AUTHOR_EMAIL: NOREPLY,
    GIT_COMMITTER_NAME: 'NoHitch CI',
    GIT_COMMITTER_EMAIL: NOREPLY,
    ...extra,
  };
}

function git(dir, args, { env, input } = {}) {
  return execFileSync('git', ['-C', dir, ...args], { env: gitEnv(env), input, encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
}

function makeRepo(t) {
  const dir = fs.mkdtempSync(path.join(TMP_BASE, 'ra-repo-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  git(dir, ['init', '-q', '-b', 'main']);
  return dir;
}

/** Writes files (null deletes), stages everything and commits. Returns the sha. */
function commit(dir, files, message = 'chore: update', env) {
  for (const [rel, content] of Object.entries(files)) {
    const abs = path.join(dir, rel);
    if (content === null) fs.rmSync(abs, { force: true });
    else {
      fs.mkdirSync(path.dirname(abs), { recursive: true });
      fs.writeFileSync(abs, content);
    }
  }
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '--allow-empty', '-F', '-'], { env, input: message });
  return git(dir, ['rev-parse', 'HEAD']).trim();
}

/** A clean, passing baseline: GPL-3.0 licence, README, app source. */
function baseline(t) {
  const dir = makeRepo(t);
  commit(dir, {
    LICENSE: GPL3,
    'README.md': '# NoHitch\n\nFrame pacing tool. Public DNS example: 8.8.8.8, version 10.2.1.\n',
    'app/src/main.rs': 'fn main() {\n    println!("ready");\n}\n',
    'crates/core/src/lib.rs': 'pub fn pace() -> u32 { 60 }\n',
    '.env.example': 'API_KEY=\n',
  }, 'feat: initial commit');
  return dir;
}

function audit(dir, ...args) {
  return auditWith({}, dir, ...args);
}

function auditWith(envExtra, dir, ...args) {
  const r = spawnSync(process.execPath, [AUDIT, '--root', dir, '--json', ...args], { env: gitEnv(envExtra), encoding: 'utf8', windowsHide: true });
  let report = null;
  try {
    report = JSON.parse(r.stdout);
  } catch {
    /* usage errors print no JSON */
  }
  return { code: r.status, report, stdout: r.stdout, stderr: r.stderr };
}

const gateOf = (report, id) => report.gates.find((g) => g.id === id);
const rulesOf = (report, id) => gateOf(report, id).findings.map((f) => f.rule);

// ------------------------------------------------------------ tests

test('1. clean repository passes every gate (exit 0), even with --check-history --require-clean', (t) => {
  const dir = baseline(t);
  const r = audit(dir, '--check-history', '--require-clean');
  assert.equal(r.code, 0, r.stdout + r.stderr);
  assert.equal(r.report.ok, true);
  assert.deepEqual(r.report.gates.map((g) => g.status), ['PASS', 'PASS', 'PASS', 'PASS', 'PASS', 'PASS']);
});

test('2. Co-Authored-By AI trailer anywhere in history fails gate 1 (exit 1)', (t) => {
  const dir = baseline(t);
  const sha = commit(dir, { 'docs/notes.md': 'notes\n' }, 'docs: notes\n\nCo-Authored-By: Some Model <noreply' + '@anthropic.com>\n');
  commit(dir, { 'docs/more.md': 'more\n' }, 'docs: more');
  const r = audit(dir);
  assert.equal(r.code, 1);
  const f = gateOf(r.report, 1).findings.find((x) => x.rule === 'co-authored-by-trailer');
  assert.ok(f, JSON.stringify(gateOf(r.report, 1)));
  assert.match(f.where, new RegExp(`commit ${sha.slice(0, 10)} message line 3`));
});

test('3. secret committed in an OLD commit and deleted in HEAD is caught only with --check-history', (t) => {
  const dir = baseline(t);
  const bad = commit(dir, { 'config/dev.toml': `name = "dev"\ntoken = "${FX.ghToken()}"\n` }, 'chore: dev config');
  commit(dir, { 'config/dev.toml': null }, 'chore: remove dev config');

  const shallow = audit(dir);
  assert.equal(shallow.code, 0, 'HEAD is clean, so the tree-only scan passes');
  assert.ok(gateOf(shallow.report, 2).notes.some((n) => /history NOT scanned/.test(n)));

  const deep = audit(dir, '--check-history');
  assert.equal(deep.code, 1);
  const f = gateOf(deep.report, 2).findings.find((x) => x.rule === 'github-token');
  assert.ok(f);
  assert.equal(f.where, `commit ${bad.slice(0, 10)} config/dev.toml:2`);
  assert.ok(!f.detail.includes(FX.ghToken()), 'the token is printed redacted');
  assert.ok(!deep.stdout.includes(FX.ghToken()), 'no full token anywhere in the output');
});

test('4. user-profile path and LAN IP in an old commit are caught with --check-history', (t) => {
  const dir = baseline(t);
  const bad = commit(dir, { 'tools/run.ps1': `# set up\n$out = "${FX.winPath()}"\n$host = "${FX.lanIp()}"\n` }, 'chore: script');
  commit(dir, { 'tools/run.ps1': '# set up\n$out = "$env:TEMP"\n' }, 'chore: scrub script');
  const r = audit(dir, '--check-history');
  assert.equal(r.code, 1);
  const where = gateOf(r.report, 2).findings.map((f) => `${f.rule} @ ${f.where}`);
  assert.ok(where.includes(`windows-user-path @ commit ${bad.slice(0, 10)} tools/run.ps1:2`), where.join('\n'));
  assert.ok(where.includes(`private-lan-ip @ commit ${bad.slice(0, 10)} tools/run.ps1:3`), where.join('\n'));
});

test('5. tracked .rpf game file fails gate 3; tracked .env and .pem fail gate 2', (t) => {
  const dir = baseline(t);
  commit(dir, { 'assets/x64a.rpf': 'RPF7', '.env': 'TOKEN=x\n', 'certs/server.pem': 'cert\n', 'bin/tool.exe': 'MZ' });
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 3).sort(), ['forbidden-binary', 'forbidden-binary']);
  const g2 = gateOf(r.report, 2).findings;
  assert.ok(g2.some((f) => f.where === '.env' && f.rule === 'dotenv-file'));
  assert.ok(g2.some((f) => f.where === 'certs/server.pem' && f.rule === 'key-or-cert-file'));
  assert.ok(!g2.some((f) => f.where === '.env.example'), '.env.example stays allowed');
});

test('6. .rpf added then deleted is still caught in history (gate 3, --check-history)', (t) => {
  const dir = baseline(t);
  const bad = commit(dir, { 'mods/update.rpf': 'RPF7' }, 'add mod');
  commit(dir, { 'mods/update.rpf': null }, 'remove mod');
  assert.equal(audit(dir).code, 0);
  const r = audit(dir, '--check-history');
  assert.equal(r.code, 1);
  assert.ok(gateOf(r.report, 3).findings.some((f) => f.rule === 'forbidden-binary-in-history' && f.where === `commit ${bad.slice(0, 10)} mods/update.rpf`));
});

test('7. personal (non-noreply) author email fails gate 1', (t) => {
  const dir = baseline(t);
  const email = FX.personalEmail();
  commit(dir, { 'a.txt': 'a\n' }, 'feat: a', { GIT_AUTHOR_EMAIL: email, GIT_COMMITTER_EMAIL: email });
  const r = audit(dir);
  assert.equal(r.code, 1);
  const rules = rulesOf(r.report, 1);
  assert.ok(rules.includes('personal-author-email'));
  assert.ok(rules.includes('personal-committer-email'));
  assert.ok(!r.stdout.includes(email), 'email printed redacted');
});

test('8. author/committer email mismatch fails gate 1; GitHub web-flow committer is allowed', (t) => {
  const dir = baseline(t);
  commit(dir, { 'a.txt': 'a\n' }, 'feat: a', { GIT_COMMITTER_EMAIL: ['2000+other', 'users.noreply.github.com'].join('@') });
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 1), ['author-committer-mismatch']);

  const dir2 = baseline(t);
  commit(dir2, { 'b.txt': 'b\n' }, 'Merge pull request #1', { GIT_COMMITTER_NAME: 'GitHub', GIT_COMMITTER_EMAIL: ['noreply', 'github.com'].join('@') });
  assert.equal(audit(dir2).code, 0);
});

test('9. personal email in a Signed-off-by trailer fails gate 1', (t) => {
  const dir = baseline(t);
  commit(dir, { 'a.txt': 'a\n' }, `fix: a\n\nSigned-off-by: Jane <${FX.personalEmail()}>\n`);
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 1), ['personal-email-in-message']);
});

test('10. LGPL-3.0 masquerading as GPL-3.0 fails gate 4 (also AGPL and a missing LICENSE)', (t) => {
  const lgpl = baseline(t);
  commit(lgpl, { LICENSE: LGPL3 }, 'chore: license');
  let r = audit(lgpl);
  assert.equal(r.code, 1);
  assert.ok(rulesOf(r.report, 4).includes('license-title'));
  assert.ok(rulesOf(r.report, 4).includes('license-is-lgpl'));

  // GPL body with only the title swapped is still rejected.
  const sneaky = baseline(t);
  commit(sneaky, { LICENSE: GPL3.replace('GNU GENERAL', 'GNU LESSER GENERAL') });
  r = audit(sneaky);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 4), ['license-title', 'license-not-exact-gpl3']);
  assert.match(gateOf(r.report, 4).findings[1].where, /^LICENSE:1$/);

  const agpl = baseline(t);
  commit(agpl, { LICENSE: GPL3.replace('GNU GENERAL', 'GNU AFFERO GENERAL').replace('The GNU General Public License is a free', 'The GNU Affero General Public License is a free') });
  r = audit(agpl);
  assert.equal(r.code, 1);
  assert.ok(rulesOf(r.report, 4).includes('license-is-agpl'));

  const none = baseline(t);
  commit(none, { LICENSE: null });
  r = audit(none);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 4), ['license-missing']);
});

test('11. forbidden Vodka remote URL fails gate 3', (t) => {
  const dir = baseline(t);
  git(dir, ['remote', 'add', 'upstream', 'https://github.com/skuza-oss/vodka.git']);
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(gateOf(r.report, 3).findings.map((f) => [f.where, f.rule]), [['remote upstream', 'forbidden-remote']]);
});

test('12. Vodka-named root commit and --forbid-commit lineage fail gate 3', (t) => {
  const dir = makeRepo(t);
  const root = commit(dir, { LICENSE: GPL3, 'README.md': 'x\n' }, 'Import Vodka upstream snapshot');
  commit(dir, { 'a.txt': 'a\n' }, 'feat: a');
  let r = audit(dir);
  assert.equal(r.code, 1);
  assert.ok(rulesOf(r.report, 3).includes('vodka-root-commit'));

  const clean = baseline(t);
  const first = git(clean, ['rev-list', '--max-parents=0', 'HEAD']).trim();
  commit(clean, { 'b.txt': 'b\n' });
  r = audit(clean, '--forbid-commit', first);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 3), ['forbidden-ancestor']);
  assert.equal(audit(clean, '--forbid-commit', root).code, 0, 'a commit absent from this repo is no lineage');
});

test('13. time-lock screen in app/src fails gate 5; the same words outside app/src and crates pass', (t) => {
  const dir = baseline(t);
  commit(dir, { 'docs/policy.md': 'Never ship an EventLock or an event finished screen.\n' });
  assert.equal(audit(dir).code, 0);
  commit(dir, { 'app/src/lock.ts': 'import { EventLock } from "./kit";\nshow("Event finished, thank you");\n' });
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(gateOf(r.report, 5).findings.map((f) => `${f.where} ${f.rule}`), [
    'app/src/lock.ts:1 event-lock',
    'app/src/lock.ts:2 event-finished-screen',
  ]);
  commit(dir, { 'crates/core/src/expiry.rs': '// 24-hour test expiry\n' });
  assert.ok(rulesOf(audit(dir).report, 5).includes('test-expiry'));
});

test('14. dirty tree WARNs by default (exit 0) and FAILs with --require-clean (exit 1)', (t) => {
  const dir = baseline(t);
  fs.writeFileSync(path.join(dir, 'scratch.txt'), 'wip\n');
  fs.appendFileSync(path.join(dir, 'README.md'), 'edit\n');
  const soft = audit(dir);
  assert.equal(soft.code, 0);
  assert.equal(gateOf(soft.report, 6).status, 'WARN');
  const hard = audit(dir, '--require-clean');
  assert.equal(hard.code, 1);
  assert.deepEqual(rulesOf(hard.report, 6).sort(), ['dirty', 'untracked']);
});

test('15. every content rule fires on its fixture and ignores look-alikes', () => {
  const positives = {
    'windows-user-path': FX.winPath(),
    'macos-user-path': FX.macPath(),
    'github-token': FX.ghToken() + ' ' + FX.ghoToken(),
    'sk-api-key': FX.skKey(),
    'google-api-key': FX.googleKey(),
    'private-key-block': FX.pemHeader(),
    'aws-access-key-id': FX.awsKey(),
    'personal-email': FX.personalEmail(),
  };
  for (const [rule, sample] of Object.entries(positives)) {
    assert.ok(scanText(`x = "${sample}"`).some((h) => h.rule === rule), `${rule} should fire`);
  }
  for (const ip of [FX.lanIp(), FX.lanIp10(), FX.lanIp172()]) assert.deepEqual(scanText(`host ${ip}`).map((h) => h.rule), ['private-lan-ip']);
  const negatives = [
    'public 8.8.8.8 and 172.32.0.1 and v10.0.0.1 and 10.2.3',
    'icon' + '@' + '2x.png and git' + '@' + 'github.com:o/r.git',
    'C:' + BS + 'Users' + BS + 'Public and C:' + BS + 'Users' + BS + '%USERNAME%',
    'task-assessment-framework-documentation and risk-management',
    'ci ' + NOREPLY + ' and dev' + '@' + 'example.com',
  ];
  for (const n of negatives) assert.deepEqual(scanText(n), [], n);
  assert.equal(credentialFileRule('.env.local'), 'dotenv-file');
  assert.equal(credentialFileRule('keys/id_ed25519'), 'ssh-private-key-file');
  assert.equal(credentialFileRule('keys/id_ed25519.pub'), null);
  assert.equal(isNoreplyEmail(NOREPLY), true);
  assert.equal(isNoreplyEmail(FX.personalEmail()), false);
  assert.ok(CONTENT_RULES.length >= 12);
});

test('16. self-audit: both source files have zero privacy hits (no false positives)', () => {
  for (const f of ['release-audit.mjs', 'release-audit.test.mjs']) {
    const hits = scanText(fs.readFileSync(path.join(HERE, f), 'utf8'));
    assert.deepEqual(hits, [], `${f}: ${JSON.stringify(hits)}`);
  }
});

test('17. self-audit end to end: a repo holding the auditor itself passes all gates with history', (t) => {
  const dir = makeRepo(t);
  commit(dir, {
    LICENSE: GPL3,
    'tools/release-audit.mjs': fs.readFileSync(AUDIT),
    'tools/release-audit.test.mjs': fs.readFileSync(path.join(HERE, 'release-audit.test.mjs')),
  }, 'chore: add release auditor');
  const r = audit(dir, '--check-history', '--require-clean');
  assert.equal(r.code, 0, r.stdout);
});

test('18. usage errors exit 2; human output names each gate and the result', (t) => {
  const notRepo = fs.mkdtempSync(path.join(TMP_BASE, 'ra-plain-'));
  t.after(() => fs.rmSync(notRepo, { recursive: true, force: true }));
  assert.equal(audit(notRepo).code, 2);
  const dir = baseline(t);
  assert.equal(audit(dir, '--bogus').code, 2);
  assert.equal(audit(dir, '--since', 'no-such-rev').code, 2);
  const human = spawnSync(process.execPath, [AUDIT, '--root', dir], { env: gitEnv(), encoding: 'utf8', windowsHide: true });
  assert.equal(human.status, 0);
  for (let i = 1; i <= 6; i++) assert.match(human.stdout, new RegExp(`\\[PASS\\] ${i} `));
  assert.match(human.stdout, /RESULT: PASS \(all 6 gates\)/);
});

test('19. --since limits the history range to newer commits', (t) => {
  const dir = makeRepo(t);
  commit(dir, { LICENSE: GPL3 }, 'init\n\nCo-Authored-By: Old <noreply' + '@anthropic.com>\n');
  const mark = git(dir, ['rev-parse', 'HEAD']).trim();
  commit(dir, { 'a.txt': 'a\n' }, 'feat: a');
  assert.equal(audit(dir).code, 1);
  const r = audit(dir, '--since', mark);
  assert.equal(r.code, 0, r.stdout);
  assert.match(gateOf(r.report, 1).notes[0], /^1 commit\(s\) checked since /);
});

// ------------------------------------------------------------ review round 1 (each test proved a miss)

test('20. --check-history scans what a merge commit itself adds, without repeating side-branch hits', (t) => {
  const dir = baseline(t);
  git(dir, ['checkout', '-q', '-b', 'side']);
  const side = commit(dir, { 'side.txt': `ok\ntoken ${FX.ghoToken()}\n` }, 'feat: side');
  git(dir, ['checkout', '-q', 'main']);
  commit(dir, { 'main.txt': 'main\n' }, 'feat: main');
  git(dir, ['merge', '-q', '--no-ff', '--no-commit', 'side']);
  fs.mkdirSync(path.join(dir, 'config'));
  fs.mkdirSync(path.join(dir, 'bin'));
  fs.writeFileSync(path.join(dir, 'config/dev.toml'), `token = "${FX.ghToken()}"\n`);
  fs.writeFileSync(path.join(dir, '.env'), 'PASSWORD=x\n');
  fs.writeFileSync(path.join(dir, 'bin/tool.exe'), 'MZ');
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'Merge branch side']);
  const merge = git(dir, ['rev-parse', 'HEAD']).trim();
  commit(dir, { 'config/dev.toml': null, '.env': null, 'bin/tool.exe': null, 'side.txt': 'ok\n' }, 'chore: scrub');

  const r = audit(dir, '--check-history');
  assert.equal(r.code, 1);
  const g2 = gateOf(r.report, 2).findings.map((f) => `${f.rule} @ ${f.where}`);
  assert.ok(g2.includes(`github-token @ commit ${merge.slice(0, 10)} config/dev.toml:1`), g2.join('\n'));
  assert.ok(g2.includes(`dotenv-file @ commit ${merge.slice(0, 10)} .env`), g2.join('\n'));
  assert.deepEqual(g2.filter((x) => x.includes('side.txt')), [`github-token @ commit ${side.slice(0, 10)} side.txt:2`]);
  assert.ok(gateOf(r.report, 3).findings.some((f) => f.rule === 'forbidden-binary-in-history' && f.where === `commit ${merge.slice(0, 10)} bin/tool.exe`));
});

test('21. history scan ignores .gitattributes -diff / binary markings', (t) => {
  const dir = baseline(t);
  const bad = commit(dir, {
    '.gitattributes': '*.lock -diff\n*.svg binary\n',
    'deps.lock': `token ${FX.ghToken()}\n`,
    'art/logo.svg': `<svg><!-- ${FX.winPath()} --></svg>\n`,
  }, 'chore: add');
  commit(dir, { 'deps.lock': 'clean\n', 'art/logo.svg': '<svg></svg>\n' }, 'chore: scrub');
  const r = audit(dir, '--check-history');
  assert.equal(r.code, 1);
  const g2 = gateOf(r.report, 2).findings.map((f) => `${f.rule} @ ${f.where}`);
  assert.ok(g2.includes(`github-token @ commit ${bad.slice(0, 10)} deps.lock:1`), g2.join('\n'));
  assert.ok(g2.includes(`windows-user-path @ commit ${bad.slice(0, 10)} art/logo.svg:1`), g2.join('\n'));
});

test('22. UTF-16 text files are decoded and scanned, in the tree and in history', (t) => {
  const dir = baseline(t);
  const utf16 = Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(`out = ${FX.winPath()}\r\ntoken = ${FX.ghToken()}\r\n`, 'utf16le')]);
  const bad = commit(dir, { 'notes.txt': utf16 }, 'docs: notes');
  let r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(gateOf(r.report, 2).findings.map((f) => `${f.where} ${f.rule}`), ['notes.txt:1 windows-user-path', 'notes.txt:2 github-token']);
  commit(dir, { 'notes.txt': null }, 'docs: drop notes');
  assert.equal(audit(dir).code, 0);
  r = audit(dir, '--check-history');
  assert.equal(r.code, 1);
  const g2 = gateOf(r.report, 2).findings.map((f) => `${f.where} ${f.rule}`);
  assert.ok(g2.includes(`commit ${bad.slice(0, 10)} notes.txt:2 github-token`), g2.join('\n'));
});

test('23. a secret still in HEAD fails even when the working copy is edited or deleted', (t) => {
  const dir = baseline(t);
  commit(dir, { 'config/dev.toml': `token = "${FX.ghToken()}"\n`, 'old/creds.txt': `key ${FX.skKey()}\n` }, 'chore: dev config');
  fs.writeFileSync(path.join(dir, 'config/dev.toml'), 'token = ""\n');
  fs.rmSync(path.join(dir, 'old/creds.txt'));
  const r = audit(dir);
  assert.equal(r.code, 1);
  const g2 = gateOf(r.report, 2).findings.map((f) => `${f.where} ${f.rule}`);
  assert.deepEqual(g2.sort(), ['HEAD:config/dev.toml:1 github-token', 'HEAD:old/creds.txt:1 sk-api-key']);
});

test('24. a remote NAMED vodka fails gate 3 even with an innocent URL', (t) => {
  const dir = baseline(t);
  git(dir, ['remote', 'add', 'vodka', 'https://example.invalid/mirror/upstream.git']);
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 3), ['forbidden-remote']);
});

test('25. EventLock inside longer names is caught; look-alikes such as preventLock are not', (t) => {
  const dir = baseline(t);
  commit(dir, {
    'app/src/App.tsx': 'import { EventLockScreen } from "./x";\nconst lock = useEventLock();\nconst ok = preventLock(true);\n',
    'crates/core/src/event_lock.rs': 'pub struct EventLockState;\npub fn event_lock_expired() -> bool { true }\nconst EVENT_LOCK: u8 = 1;\n',
  }, 'feat: lock');
  const r = audit(dir);
  assert.equal(r.code, 1);
  assert.deepEqual(gateOf(r.report, 5).findings.map((f) => f.where), [
    'app/src/App.tsx:1',
    'app/src/App.tsx:2',
    'crates/core/src/event_lock.rs:1',
    'crates/core/src/event_lock.rs:2',
    'crates/core/src/event_lock.rs:3',
  ]);
});

test('26. Git Bash, WSL and Cygwin spellings of a Windows user path are caught', () => {
  for (const sample of [
    '/c/' + 'Users/jdoe/projects/app',
    '/mnt/c/' + 'Users/jdoe/Desktop/a.txt',
    '/cygdrive/c/' + 'Users/jdoe/',
  ]) {
    assert.ok(scanText(`cd ${sample}`).some((h) => h.rule === 'windows-user-path'), sample);
  }
  assert.deepEqual(scanText('cd /c/' + 'Users/Public/x'), []);
});

test('27. gate 4 demands the exact GPL v3 text: stub, added clause and cut-off text fail; official variants pass', (t) => {
  const check = (text) => {
    const dir = makeRepo(t);
    commit(dir, { LICENSE: text });
    return audit(dir);
  };
  for (const [label, text] of [
    ['stub', GPL3_STUB],
    ['added clause', GPL3.replace('  0. Definitions.', '  0. Definitions.\n\n  You may not use this program for commercial purposes.\n')],
    ['cut off', GPL3.slice(0, GPL3.indexOf('  2. Basic Permissions.')) + '\n                     END OF TERMS AND CONDITIONS\n'],
  ]) {
    const r = check(text);
    assert.equal(r.code, 1, label);
    assert.ok(rulesOf(r.report, 4).includes('license-not-exact-gpl3'), label);
  }
  const added = check(GPL3.replace('  0. Definitions.', '  0. Definitions.\n\n  You may not use this program for commercial purposes.\n'));
  assert.match(gateOf(added.report, 4).findings[0].detail, /You may not use/);

  const termsOnly = GPL3.slice(0, GPL3.indexOf('END OF TERMS AND CONDITIONS') + 'END OF TERMS AND CONDITIONS'.length) + '\n';
  const httpCrlf = GPL3.replace(/https:\/\//g, 'http://').replace(/\n/g, '\r\n');
  for (const [label, text] of [['terms only', termsOnly], ['http + CRLF', httpCrlf]]) {
    const r = check(text);
    assert.equal(gateOf(r.report, 4).status, 'PASS', `${label}: ${JSON.stringify(gateOf(r.report, 4).findings)}`);
  }
});

test('28. review nits: .env names, IP edges, redaction, paths with spaces, slow lines, git config, web-flow, big files', (t) => {
  // *.env files
  assert.equal(credentialFileRule('deploy/production.env'), 'dotenv-file');
  assert.equal(credentialFileRule('app.env'), 'dotenv-file');
  assert.equal(credentialFileRule('config/sample.env.example'), null);
  // LAN IP after an underscore; no hit on SVG path data or an assembly version
  assert.deepEqual(scanText('cam_' + FX.lanIp()).map((h) => h.rule), ['private-lan-ip']);
  assert.deepEqual(scanText('<path d="M20 4l-' + ['10', '5', '5', '5'].join('.') + ' 3z"/>'), []);
  assert.deepEqual(scanText('Newtonsoft.Json, Version=' + ['10', '0', '0', '0'].join('.') + ', Culture=neutral'), []);
  // linear time on one long line
  const started = Date.now();
  scanText('ab12'.repeat(50000) + '@x');
  assert.ok(Date.now() - started < 2000, `slow scan: ${Date.now() - started} ms`);

  // secrets never printed in gate 3 / gate 5 diagnostics
  const dir = baseline(t);
  git(dir, ['remote', 'add', 'upstream', `https://user:${FX.ghToken()}@github.com/skuza-oss/vodka.git`]);
  commit(dir, { 'app/src/lock.ts': `new EventLock({ key: "${FX.skKey()}" });\n` }, 'feat: lock');
  let r = audit(dir);
  assert.equal(r.code, 1);
  assert.ok(!r.stdout.includes(FX.ghToken()) && !r.stdout.includes(FX.skKey()), 'secrets redacted in every gate');

  // path with a space: no stray tab in the diagnostic
  const sp = baseline(t);
  const bad = commit(sp, { 'my notes/dev file.txt': `a\ntoken ${FX.ghToken()}\n` }, 'docs: notes');
  commit(sp, { 'my notes/dev file.txt': 'a\n' }, 'docs: scrub');
  r = audit(sp, '--check-history');
  assert.deepEqual(gateOf(r.report, 2).findings.map((f) => f.where), [`commit ${bad.slice(0, 10)} my notes/dev file.txt:2`]);

  // a user git config with log.showRoot=false still gets the root commit scanned
  const rootLeak = makeRepo(t);
  commit(rootLeak, { LICENSE: GPL3, 'dev.toml': `x\ntoken ${FX.ghToken()}\n` }, 'feat: init');
  commit(rootLeak, { 'dev.toml': 'x\n' }, 'chore: scrub');
  const cfg = path.join(CFG_DIR, 'showroot-false');
  fs.writeFileSync(cfg, '[log]\n\tshowRoot = false\n\tshowSignature = true\n');
  r = auditWith({ GIT_CONFIG_GLOBAL: cfg }, rootLeak, '--check-history');
  assert.equal(r.code, 1);
  assert.ok(rulesOf(r.report, 2).includes('github-token'));

  // web-flow exception needs the GitHub committer name too
  const wf = baseline(t);
  commit(wf, { 'b.txt': 'b\n' }, 'feat: b', { GIT_COMMITTER_NAME: 'Someone', GIT_COMMITTER_EMAIL: ['noreply', 'github.com'].join('@') });
  assert.deepEqual(rulesOf(audit(wf).report, 1), ['author-committer-mismatch']);

  // a tracked text file over the size cap FAILs instead of passing silently
  const big = baseline(t);
  commit(big, { 'data/dump.sql': '-- filler\n'.repeat(5000) }); // 50 000 bytes; LICENSE is about 35 000
  r = audit(big, '--max-file-bytes', '40000');
  assert.equal(r.code, 1);
  assert.deepEqual(rulesOf(r.report, 2), ['unscanned-large-file']);
});

// ------------------------------------------------------------ review round 2

const utf16 = (text) => Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(text, 'utf16le')]);

test('29. UTF-16 history edge cases: added by a merge, a name with " and ", a file over 4 MB', (t) => {
  const dir = baseline(t);
  git(dir, ['checkout', '-q', '-b', 'side']);
  commit(dir, { 'side.txt': 'side\n' }, 'feat: side');
  git(dir, ['checkout', '-q', 'main']);
  commit(dir, { 'main.txt': 'main\n' }, 'feat: main');
  git(dir, ['merge', '-q', '--no-ff', '--no-commit', 'side']);
  fs.writeFileSync(path.join(dir, 'notes16.txt'), utf16(`ok\r\ntoken = ${FX.ghToken()}\r\n`));
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'Merge branch side']);
  const merge = git(dir, ['rev-parse', 'HEAD']).trim();
  const named = commit(dir, { 'notes16.txt': null, 'salt and pepper.txt': utf16(`token ${FX.ghoToken()}\r\n`) }, 'docs: notes');
  const big = commit(dir, { 'salt and pepper.txt': null, 'logs/run.log': utf16('filler line of text\r\n'.repeat(110000) + `key ${FX.skKey()}\r\n`) }, 'chore: log');
  commit(dir, { 'logs/run.log': null }, 'chore: scrub');
  const r = audit(dir, '--check-history');
  assert.equal(r.code, 1);
  const g2 = gateOf(r.report, 2).findings.map((f) => `${f.where} ${f.rule}`);
  assert.ok(g2.includes(`commit ${merge.slice(0, 10)} notes16.txt:2 github-token`), g2.join('\n'));
  assert.ok(g2.includes(`commit ${named.slice(0, 10)} salt and pepper.txt:1 github-token`), g2.join('\n'));
  assert.ok(g2.includes(`commit ${big.slice(0, 10)} logs/run.log:110001 sk-api-key`), g2.join('\n'));
});

test('30. attribute pinning never makes a clean tree look dirty (eol=crlf, clean/smudge filter)', (t) => {
  const src = makeRepo(t);
  commit(src, { LICENSE: GPL3, '.gitattributes': '*.ps1 text eol=crlf\n', 'run.ps1': 'Write-Host hi\r\n' }, 'feat: init');
  const clone = fs.mkdtempSync(path.join(TMP_BASE, 'ra-clone-'));
  t.after(() => fs.rmSync(clone, { recursive: true, force: true, maxRetries: 5 }));
  execFileSync('git', ['clone', '-q', src, clone], { env: gitEnv(), stdio: 'pipe', windowsHide: true });
  assert.equal(git(clone, ['status', '--porcelain']), '');
  let r = audit(clone, '--require-clean');
  assert.equal(r.code, 0, JSON.stringify(gateOf(r.report, 6)));

  const filt = makeRepo(t);
  git(filt, ['config', 'filter.upper.clean', 'tr a-z A-Z']);
  git(filt, ['config', 'filter.upper.smudge', 'tr A-Z a-z']);
  commit(filt, { LICENSE: GPL3, '.gitattributes': '*.dat filter=upper -text\n', 'asset.dat': 'payload\n' }, 'feat: init');
  assert.equal(git(filt, ['status', '--porcelain']), '');
  r = audit(filt, '--require-clean');
  assert.equal(r.code, 0, JSON.stringify(gateOf(r.report, 6)));
});

test('31. gates 2-5 judge what HEAD holds, not only the local copy', (t) => {
  const lock = baseline(t);
  commit(lock, { 'app/src/lock.ts': 'import { EventLock } from "./kit";\n' }, 'feat: lock');
  fs.writeFileSync(path.join(lock, 'app/src/lock.ts'), 'export {};\n');
  let r = audit(lock);
  assert.equal(r.code, 1);
  assert.deepEqual(gateOf(r.report, 5).findings.map((f) => `${f.where} ${f.rule}`), ['HEAD:app/src/lock.ts:1 event-lock']);

  const lic = makeRepo(t);
  commit(lic, { LICENSE: 'MIT License\n\nPermission is hereby granted, free of charge.\n' }, 'feat: init');
  fs.writeFileSync(path.join(lic, 'LICENSE'), GPL3);
  r = audit(lic);
  assert.equal(r.code, 1);
  assert.ok(gateOf(r.report, 4).findings.every((f) => f.where.startsWith('HEAD:LICENSE')), JSON.stringify(gateOf(r.report, 4)));
  assert.ok(rulesOf(r.report, 4).includes('license-not-exact-gpl3'));

  const names = baseline(t);
  commit(names, { '.env': 'PASSWORD=x\n', 'bin/tool.exe': 'MZ' }, 'chore: add');
  git(names, ['rm', '-q', '--cached', '.env', 'bin/tool.exe']);
  r = audit(names);
  assert.equal(r.code, 1);
  assert.ok(gateOf(r.report, 2).findings.some((f) => f.where === 'HEAD:.env' && f.rule === 'dotenv-file'));
  assert.ok(gateOf(r.report, 3).findings.some((f) => f.where === 'HEAD:bin/tool.exe' && f.rule === 'forbidden-binary'));
});

test('32. a LAN IP after a hyphen in a host or file name is caught; SVG path data stays clean', () => {
  assert.deepEqual(scanText('ssh nas-' + FX.lanIp() + ' and backup-' + FX.lanIp10() + '.tar').map((h) => h.rule), ['private-lan-ip', 'private-lan-ip']);
  assert.deepEqual(scanText('<path d="M20 4l-' + ['10', '5', '5', '5'].join('.') + ' 3z"/>'), []);
  assert.deepEqual(scanText('offset -' + ['10', '0', '0', '1'].join('.') + ' in a list'), []);
});

test('33. a Linux user-home path is caught; generic placeholders are not', () => {
  const linuxHome = '/' + ['home', 'jdoe', 'build', 'crash.log'].join('/');
  assert.deepEqual(scanText(`log at ${linuxHome}`).map((h) => h.rule), ['linux-user-path']);
  // Username terminating at a quote, whitespace, or end of input (no trailing slash).
  const bareHome = '/' + ['home', 'builduser'].join('/');
  assert.deepEqual(scanText(`HOME="${bareHome}"`).map((h) => h.rule), ['linux-user-path']);
  assert.deepEqual(scanText(`HOME='${bareHome}'`).map((h) => h.rule), ['linux-user-path']);
  assert.deepEqual(scanText(`cd ${bareHome} && ls`).map((h) => h.rule), ['linux-user-path']);
  assert.deepEqual(scanText(`HOME=${bareHome}`).map((h) => h.rule), ['linux-user-path']);
  for (const placeholder of ['<user>', '$USER', '${USER}', '%USERNAME%', '{user}']) {
    const sample = '/' + ['home', placeholder, 'x'].join('/');
    assert.deepEqual(scanText(sample), [], sample);
    const barePlaceholder = '/' + ['home', placeholder].join('/');
    assert.deepEqual(scanText(`HOME="${barePlaceholder}"`), [], barePlaceholder);
  }
  assert.deepEqual(scanText('see ' + 'docs' + '/' + ['home', 'page.md'].join('/')), [], 'a relative docs/home/ path is not a home folder');
});

test('34. a HEAD or index copy over --max-file-bytes is reported, not silently skipped', (t) => {
  const dir = baseline(t);
  const big = `token ${FX.ghToken()}\n` + 'x'.repeat(50_000) + '\n';
  commit(dir, { 'logs/run.log': big }, 'chore: add a log');
  fs.writeFileSync(path.join(dir, 'logs/run.log'), 'clean\n');
  const r = audit(dir, '--max-file-bytes', '40000');
  assert.equal(r.code, 1, r.stdout);
  const g2 = gateOf(r.report, 2).findings.map((f) => `${f.where} ${f.rule}`);
  assert.ok(g2.includes('HEAD:logs/run.log unscanned-large-file'), g2.join('\n'));

  // Replacing the working file with a symlink to an identical external file must NOT skip
  // the HEAD unscanned-large-file finding.
  const symRepo = baseline(t);
  commit(symRepo, { 'logs/run.log': big }, 'chore: add a log');
  const extDir = fs.mkdtempSync(path.join(TMP_BASE, 'ra-symtarget-'));
  t.after(() => fs.rmSync(extDir, { recursive: true, force: true }));
  const target = path.join(extDir, 'same.log');
  fs.writeFileSync(target, big);
  fs.rmSync(path.join(symRepo, 'logs/run.log'));
  let symlinkCreated = false;
  try {
    fs.symlinkSync(target, path.join(symRepo, 'logs/run.log'), 'file');
    symlinkCreated = true;
  } catch (err) {
    if (err?.code !== 'EPERM' && err?.code !== 'EACCES') throw err;
  }
  if (symlinkCreated) {
    const sr = audit(symRepo, '--max-file-bytes', '40000');
    assert.equal(sr.code, 1, sr.stdout);
    const sg2 = gateOf(sr.report, 2).findings.map((f) => `${f.where} ${f.rule}`);
    assert.ok(sg2.includes('HEAD:logs/run.log unscanned-large-file'), sg2.join('\n'));
  }

  // A copy within the limit is still scanned as before.
  const small = baseline(t);
  commit(small, { 'logs/run.log': `token ${FX.ghToken()}\n` }, 'chore: add a log');
  fs.writeFileSync(path.join(small, 'logs/run.log'), 'clean\n');
  const s = audit(small, '--max-file-bytes', '40000');
  assert.ok(gateOf(s.report, 2).findings.some((f) => f.where === 'HEAD:logs/run.log:1' && f.rule === 'github-token'));
});

process.on('exit', () => fs.rmSync(CFG_DIR, { recursive: true, force: true }));
