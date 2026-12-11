// The Control Deck's Windows icon (title bar, taskbar, Explorer) is the NoHitch "N" mark,
// made by tools/make-deck-icon.py from assets/nohitch-logo.svg, at every size Windows asks for.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function icoSizes(buf) {
  assert.equal(buf.readUInt16LE(2), 1, 'not an .ico file');
  const sizes = [];
  for (let i = 0; i < buf.readUInt16LE(4); i++) sizes.push(buf[6 + 16 * i] || 256);
  return sizes.sort((a, b) => a - b);
}

test('the Deck icon holds every size Windows shows', () => {
  const sizes = icoSizes(fs.readFileSync(path.join(root, 'app/src-tauri/icons/icon.ico')));
  for (const want of [16, 24, 32, 48, 64, 128, 256]) {
    assert.ok(sizes.includes(want), `icon.ico has no ${want}px picture (has ${sizes.join(', ')})`);
  }
});

test('the Deck icon is made from the NoHitch logo by a script in the repo', () => {
  const script = fs.readFileSync(path.join(root, 'tools/make-deck-icon.py'), 'utf8');
  assert.match(script, /assets\/nohitch-logo\.svg/);
  assert.match(script, /app\/src-tauri\/icons\/icon\.ico/);
});
