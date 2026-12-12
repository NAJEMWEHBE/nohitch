// The project is NoHitch. The old name may appear only where the code says it is legacy:
// the KEROSENE_STATE_DIR variable that is no longer read, the kerosene.*.v1 schemas still
// accepted from old files, the --kd-kerosene colour token, and temp-folder names in tests.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
// Built from parts so this file does not name the old project itself and trip its own check.
const OLD = ['ker', 'osene'].join('');
const OLD_UPPER = OLD.toUpperCase();
const ALLOWED = [
  new RegExp(`${OLD_UPPER}_STATE_DIR`),
  new RegExp(`${OLD}\\.(telemetry|stall)\\.v1`),
  new RegExp(`--kd-${OLD}`),
  new RegExp(`${OLD}-[a-z-]+test|${OLD}-shader-|${OLD}-target|\\\\src\\\\${OLD}`),
  /legacy/i,
];
const OLD_ANY_CASE = new RegExp(OLD, 'i');

test('no file names the project Kerosene outside the legacy notes', () => {
  const files = execFileSync('git', ['ls-files'], { cwd: root, encoding: 'utf8' }).split('\n').filter(Boolean);
  const hits = [];
  for (const rel of files) {
    if (!/\.(md|mjs|ts|tsx|rs|html|json|yml|ps1|css|toml)$/.test(rel)) continue;
    if (rel === 'tools/brand-name.test.mjs') continue; // this file names the old name to find it
    const text = fs.readFileSync(path.join(root, rel), 'utf8');
    text.split(/\r?\n/).forEach((line, i) => {
      if (OLD_ANY_CASE.test(line) &&!ALLOWED.some((re) => re.test(line))) hits.push(`${rel}:${i + 1}: ${line.trim().slice(0, 100)}`);
    });
  }
  assert.deepEqual(hits, [], `old name found:\n${hits.join('\n')}`);
});
