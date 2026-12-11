import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SITE = fs.readFileSync(path.join(__dirname, '..', 'site', 'index.html'), 'utf8');

// The source of `function <name>(...) { ... }` as the page ships it, by brace matching.
function extractFunction(name) {
  const start = SITE.indexOf(`function ${name}(`);
  assert.ok(start >= 0, `site/index.html defines ${name}`);
  let depth = 0;
  for (let i = SITE.indexOf('{', start); i < SITE.length; i += 1) {
    if (SITE[i] === '{') depth += 1;
    if (SITE[i] === '}' && --depth === 0) return SITE.slice(start, i + 1);
  }
  throw new Error(`unbalanced ${name}`);
}

// Runs the page's copyText/fallbackCopy against a fake document whose copy command
// returns `result` (or throws when `result` is an Error), with no async clipboard API.
function runCopy(result, { initialClasses = [] } = {}) {
  const attached = new Set();
  const timers = [];
  const document = {
    createElement: () => ({ style: {}, setAttribute() {}, select() {} }),
    body: { appendChild: (n) => attached.add(n), removeChild: (n) => attached.delete(n) },
    execCommand: () => {
      if (result instanceof Error) throw result;
      return result;
    },
  };
  const classes = new Set(initialClasses);
  const btn = {
    textContent: 'Copy',
    dataset: {},
    classList: { add: (c) => classes.add(c), remove: (c) => classes.delete(c) },
  };
  const run = new Function(
    'document',
    'navigator',
    'setTimeout',
    'clearTimeout',
    `${extractFunction('fallbackCopy')}\n${extractFunction('copyText')}\nreturn copyText;`
  );
  const copyText = run(document, {}, (fn) => timers.push(fn), () => {});
  copyText('nohitch-runtime --help', btn);
  return { btn, classes, attached, timers };
}

test('site copy button: "Copied" only when the copy command succeeded', () => {
  const ok = runCopy(true);
  assert.equal(ok.btn.textContent, 'Copied');
  assert.equal(ok.attached.size, 0, 'temporary textarea removed');

  for (const outcome of [false, new Error('blocked')]) {
    const failed = runCopy(outcome, { initialClasses: ['btn-copied'] });
    assert.notEqual(failed.btn.textContent, 'Copied', String(outcome));
    assert.match(failed.btn.textContent, /copy failed/i);
    assert.ok(!failed.classes.has('btn-copied'), 'btn-copied must be removed when a copy fails');
    assert.equal(failed.attached.size, 0, 'temporary textarea removed on failure too');
    // The label comes back after a moment, so the button can be tried again.
    failed.timers.forEach((fn) => fn());
    assert.equal(failed.btn.textContent, 'Copy');
  }
});
