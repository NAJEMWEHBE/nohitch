// One version everywhere the Control Deck carries one: the release, the update check,
// the installer name and the Windows file version all read a different file.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');

function deckVersions() {
  const cargoToml = read('app/src-tauri/Cargo.toml');
  const pkgName = /^\[package\][^[]*?^name\s*=\s*"([^"]+)"/ms.exec(cargoToml)?.[1];
  const cargoVersion = /^\[package\][^[]*?^version\s*=\s*"([^"]+)"/ms.exec(cargoToml)?.[1];
  const lock = read('app/src-tauri/Cargo.lock');
  const lockVersion = new RegExp(`\\[\\[package\\]\\]\\r?\\nname = "${pkgName}"\\r?\\nversion = "([^"]+)"`).exec(lock)?.[1];
  return {
    'app/package.json': JSON.parse(read('app/package.json')).version,
    'app/src-tauri/tauri.conf.json': JSON.parse(read('app/src-tauri/tauri.conf.json')).version,
    'app/src-tauri/Cargo.toml': cargoVersion,
    'app/src-tauri/Cargo.lock': lockVersion,
    'app/src/services/updateCheck.ts': /CURRENT_APP_VERSION\s*=\s*'([^']+)'/.exec(read('app/src/services/updateCheck.ts'))?.[1],
    'CHANGELOG.md (newest release)': /^## \[(\d+\.\d+\.\d+)\]/m.exec(read('CHANGELOG.md'))?.[1],
  };
}

test('every Control Deck version field names the same release', () => {
  const versions = deckVersions();
  for (const [where, v] of Object.entries(versions)) {
    assert.match(String(v), /^\d+\.\d+\.\d+$/, `${where} has no readable version`);
  }
  const distinct = new Set(Object.values(versions));
  assert.equal(distinct.size, 1, `versions disagree:\n${JSON.stringify(versions, null, 2)}`);
});
