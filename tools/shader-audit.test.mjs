import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { auditShadersDir } from './shader-audit.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REAL_SHADERS = path.resolve(__dirname, '..', 'shaders', 'replace');

test('passes on real NoHitch unified-slot shaders/replace inventory', () => {
  const report = auditShadersDir(REAL_SHADERS);
  assert.equal(report.ok, true);
  assert.equal(report.totalShaders, 85);
  assert.equal(report.precisionFaults, 0);
  assert.equal(report.rootSigViolations, 0);
  assert.equal(report.orphanCompanions.length, 0);
  assert.ok(report.totalPreciseQualifiers > 90000);
  assert.equal(
    report.hardcodedNvNullCount,
    0,
    'all 85 shaders use unified NOHITCH_NULL_SLOT macro (zero hardcoded 999999u)'
  );
});

test('known-bad control: fails when ONLY the 3 RGB9E5 encode lines lose precise while 1,718 other precise remain', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kerosene-shader-partial-'));
  try {
    const src = fs.readFileSync(path.join(REAL_SHADERS, '2561af9577c47289.compute.hlsl'), 'utf8');
    // Strip `precise ` ONLY from the final RGB9E5 encode lines, leaving >1,700 other `precise` intact!
    const lines = src.split(/\r?\n/);
    let stripped = 0;
    const broken = lines
      .map((line) => {
        if (/precise\s+float\s+_(18784|18786|18788)\b/.test(line)) {
          stripped += 1;
          return line.replace(/\bprecise\s+/, '');
        }
        return line;
      })
      .join('\n');
    assert.equal(stripped, 3, 'expected to strip 3 RGB9E5 encode lines');
    fs.writeFileSync(path.join(tmp, '2561af9577c47289.compute.hlsl'), broken);
    const report = auditShadersDir(tmp);
    assert.equal(report.ok, false);
    assert.equal(report.precisionFaults, 1);
    assert.ok(report.items[0].unguardedRgb9e5Lines >= 3);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: fails when ONLY the 3 RGB9E5 encode lines lose precise on a 510u-mask shader too', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kerosene-shader-510u-'));
  try {
    const targetFile = fs
      .readdirSync(REAL_SHADERS)
      .find((f) => f.startsWith('08e50a38') && f.endsWith('.hlsl'));
    assert.ok(targetFile, 'expected 08e50a38*.hlsl in shaders/replace');
    const src = fs.readFileSync(path.join(REAL_SHADERS, targetFile), 'utf8');
    // Find any 510u pack line and strip `precise ` from the vars feeding it
    const lines = src.split(/\r?\n/);
    const packIdx = lines.findIndex((l) => /<<\s*18u?\b/.test(l) && /<<\s*9u?\b/.test(l) && /\b510u?\b/.test(l));
    assert.ok(packIdx > 0, `expected 510u pack line in ${targetFile}`);
    const vars = [...lines[packIdx].matchAll(/asuint\(\s*([A-Za-z_]\w*)\s*\)/g)].map((m) => m[1]);
    let stripped = 0;
    for (let j = Math.max(0, packIdx - 10); j < packIdx; j += 1) {
      for (const v of vars) {
        if (new RegExp(`precise\\s+float\\s+${v}\\s*=`).test(lines[j])) {
          lines[j] = lines[j].replace(/\bprecise\s+/, '');
          stripped += 1;
        }
      }
    }
    assert.ok(stripped >= 1, 'expected to strip precise on at least 1 feeding line');
    fs.writeFileSync(path.join(tmp, targetFile), lines.join('\n'));
    const report = auditShadersDir(tmp);
    assert.equal(report.ok, false);
    assert.equal(report.precisionFaults, 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: fails when an embedded RootSignature or orphan .views exists', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'kerosene-shader-rootsig-'));
  try {
    fs.writeFileSync(
      path.join(tmp, 'deadbeef00000001.compute.hlsl'),
      '[RootSignature("CBV(b0)")] void main() {}\n'
    );
    fs.writeFileSync(path.join(tmp, 'orphan0000000002.compute.views'), '0 1 24\n');
    const report = auditShadersDir(tmp);
    assert.equal(report.ok, false);
    assert.equal(report.rootSigViolations, 1);
    assert.equal(report.orphanCompanions.length, 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

function auditOne(name, body) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-shader-pack-'));
  try {
    fs.writeFileSync(path.join(tmp, name), body);
    return auditShadersDir(tmp);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}

const PACK_SPLIT = [
  '  uint packed = (asuint(x) & 511u)',
  '      | ((asuint(y) & 511u) << 9u)',
  '      | ((asuint(z) & 511u) << 18u);',
];

test('RGB9E5: a pack expression split across lines is found, and its unguarded inputs fail', () => {
  const unguarded = auditOne('a000000000000001.compute.hlsl', [
    'void main() {',
    '  precise float unrelated = 1.0f + 2.0f;',
    '  float x = a + bias;',
    '  float y = b + bias;',
    '  float z = c + bias;',
    ...PACK_SPLIT,
    '}',
  ].join('\n'));
  assert.equal(unguarded.items[0].hasRgb9e5, true);
  assert.equal(unguarded.items[0].precisionGuardStatus, 'fault');
  assert.equal(unguarded.ok, false);

  const guarded = auditOne('a000000000000002.compute.hlsl', [
    'void main() {',
    '  precise float x = a + bias;',
    '  precise float y = b + bias;',
    '  precise float z = c + bias;',
    ...PACK_SPLIT,
    '}',
  ].join('\n'));
  assert.equal(guarded.items[0].precisionGuardStatus, 'verified');
  assert.equal(guarded.ok, true);
});

test('RGB9E5: inputs declared apart from their value, or not found at all, are never verified', () => {
  // `float x;` then `x = value + bias;` - the declaration carries the qualifier.
  const declaredApart = auditOne('b000000000000001.compute.hlsl', [
    'void main() {',
    '  precise float unrelated = 1.0f + 2.0f;',
    '  float x;',
    '  precise float y = b + bias;',
    '  precise float z = c + bias;',
    '  x = a + bias;',
    '  uint packed = (asuint(x) & 511u) | ((asuint(y) & 511u) << 9u) | ((asuint(z) & 511u) << 18u);',
    '}',
  ].join('\n'));
  assert.equal(declaredApart.items[0].precisionGuardStatus, 'fault');

  // A precise declaration far above the pack (beyond any fixed window) still counts.
  const far = auditOne('b000000000000002.compute.hlsl', [
    'void main() {',
    '  precise float x;',
    '  precise float y = b + bias;',
    '  precise float z = c + bias;',
    ...Array.from({ length: 30 }, (_, i) => `  uint pad${i} = ${i}u;`),
    '  x = a + bias;',
    '  uint packed = (asuint(x) & 511u) | ((asuint(y) & 511u) << 9u) | ((asuint(z) & 511u) << 18u);',
    '}',
  ].join('\n'));
  assert.equal(far.items[0].precisionGuardStatus, 'verified');

  // An input with no declaration in the file cannot be shown to be precise.
  const missing = auditOne('b000000000000003.compute.hlsl', [
    'void main() {',
    '  precise float y = b + bias;',
    '  precise float z = c + bias;',
    '  uint packed = (asuint(w) & 511u) | ((asuint(y) & 511u) << 9u) | ((asuint(z) & 511u) << 18u);',
    '}',
  ].join('\n'));
  assert.equal(missing.items[0].precisionGuardStatus, 'fault');
  assert.equal(missing.items[0].unresolvedRgb9e5Inputs, 1);
});

test('the real inventory keeps its 7 verified RGB9E5 shaders under the statement-based check', () => {
  const report = auditShadersDir(REAL_SHADERS);
  assert.equal(report.items.filter((i) => i.precisionGuardStatus === 'verified').length, 7);
  assert.equal(report.precisionFaults, 0);
});
