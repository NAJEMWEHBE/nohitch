import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { auditShadersDir } from './shader-audit.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REAL_SHADERS = path.resolve(__dirname, '..', 'shaders', 'replace');

  const report = auditShadersDir(REAL_SHADERS);
  assert.equal(report.ok, true);
  assert.equal(report.precisionFaults, 0);
  assert.equal(report.rootSigViolations, 0);
  assert.equal(report.orphanCompanions.length, 0);
  assert.equal(
    report.hardcodedNvNullCount,
    0,
  );
});

  try {
        }
      })
    const report = auditShadersDir(tmp);
    assert.equal(report.ok, false);
    assert.equal(report.precisionFaults, 1);
    assert.ok(report.items[0].unguardedRgb9e5Lines >= 3);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

  try {
        }
      }
    }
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
