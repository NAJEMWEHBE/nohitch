import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { auditShadersDir } from './shader-audit.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REAL_SHADERS = path.resolve(__dirname, '..', 'shaders', 'replace');
const INVENTORY_JSON = path.resolve(__dirname, '..', 'app', 'src', 'data', 'shaderInventory.json');
const SYNTHETIC_SHADERS = path.resolve(__dirname, '..', 'app', 'tests', 'fixtures', 'synthetic-shader-replace');
const SYNTHETIC_INVENTORY_JSON = path.resolve(__dirname, '..', 'app', 'tests', 'fixtures', 'syntheticShaderInventory.json');

function withoutGeneratedAt(report) {
  const { generatedAt: _ignored, ...rest } = report;
  return rest;
}

// A small RGB9E5 pack written for these tests (no title code): three biased channels, each
// declared `precise`, packed with the shared-exponent shifts and a 9-bit mask.
function rgb9e5Shader(mask) {
  return [
    '[numthreads(1, 1, 1)]',
    'void main(uint3 id : SV_DispatchThreadID)',
    '{',
    '    float e = float(id.x) + 15.0f;',
    '    precise float pr = e + 1.0f;',
    '    precise float pg = e + 2.0f;',
    '    precise float pb = e + 3.0f;',
    `    uint packed = (asuint(pb) << 18u) | ((asuint(pg) & ${mask}) << 9u) | (asuint(pr) & ${mask});`,
    '}',
    '',
  ].join('\n');
}

function auditOne(name, text) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-shader-audit-'));
  try {
    fs.writeFileSync(path.join(tmp, name), text);
    return auditShadersDir(tmp);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}

test('passes on the real shaders/replace inventory, which ships no replacement shaders', () => {
  // The 7 hand-written replacements were removed (written from the console program's
  // disassembly); the folder stays, with its README, for future clean hand-written ones.
  assert.ok(fs.statSync(path.join(REAL_SHADERS, 'README.md')).isFile(), 'shaders/replace/README.md stays');
  const report = auditShadersDir(REAL_SHADERS);
  assert.equal(report.ok, true);
  assert.equal(report.totalShaders, 0);
  assert.deepEqual(report.items, []);
  assert.deepEqual(report.byStage, {});
  assert.equal(report.precisionFaults, 0);
  assert.equal(report.rootSigViolations, 0);
  assert.equal(report.orphanCompanions.length, 0);
  assert.equal(report.totalPreciseQualifiers, 0);
  assert.equal(report.hardcodedNvHeapCount, 0);
  assert.equal(
    report.hardcodedNvNullCount,
    0,
    'no shipped shader writes the null slot in (zero hardcoded 999999u)'
  );
});

test('an empty replacement folder audits as ok with zero shaders', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-shader-audit-empty-'));
  try {
    const report = auditShadersDir(tmp);
    assert.equal(report.ok, true);
    assert.equal(report.totalShaders, 0);
    assert.equal(report.precisionFaults, 0);
    assert.deepEqual(report.items, []);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('committed app/tests/fixtures/syntheticShaderInventory.json matches a fresh audit of the synthetic shader folder', () => {
  // The Control Deck's tests read this fixture in place of a shipped inventory.
  const committed = JSON.parse(fs.readFileSync(SYNTHETIC_INVENTORY_JSON, 'utf8'));
  const live = auditShadersDir(SYNTHETIC_SHADERS);
  assert.equal(live.totalShaders, 1);
  assert.equal(live.ok, true);
  assert.deepEqual(
    withoutGeneratedAt(committed),
    withoutGeneratedAt(live),
    'app/tests/fixtures/syntheticShaderInventory.json is stale — regenerate with: node tools/shader-audit.mjs --dir app/tests/fixtures/synthetic-shader-replace --out app/tests/fixtures/syntheticShaderInventory.json'
  );
});

test('committed app/src/data/shaderInventory.json matches live shaders/replace inventory', () => {
  const committed = JSON.parse(fs.readFileSync(INVENTORY_JSON, 'utf8'));
  const live = auditShadersDir(REAL_SHADERS);
  assert.deepEqual(
    withoutGeneratedAt(committed),
    withoutGeneratedAt(live),
    'app/src/data/shaderInventory.json is stale — regenerate with: node tools/shader-audit.mjs --out app/src/data/shaderInventory.json'
  );
});

test('control: shader byte counts are line-ending independent (CRLF matches LF)', () => {
  const lf = rgb9e5Shader('511u');
  const crlf = lf.replace(/\n/g, '\r\n');
  const rLf = auditOne('0000000000000004.compute.hlsl', lf);
  const rCrlf = auditOne('0000000000000004.compute.hlsl', crlf);
  assert.equal(rCrlf.items[0].bytes, rLf.items[0].bytes);
  assert.equal(rCrlf.items[0].lines, rLf.items[0].lines);
});

test('control: an RGB9E5 pack whose biased channels are all precise is verified', () => {
  const report = auditOne('0000000000000001.compute.hlsl', rgb9e5Shader('511u'));
  assert.equal(report.ok, true);
  assert.equal(report.precisionFaults, 0);
  assert.equal(report.items[0].hasRgb9e5, true);
  assert.equal(report.items[0].precisionGuardStatus, 'verified');
});

test('known-bad control: fails when the 3 RGB9E5 channel lines lose precise', () => {
  // Only the three channel lines lose precise; an unrelated precise line
  // stays, so the audit must look at the pack's own channels.
  const broken = rgb9e5Shader('511u')
    .replace(/precise float p([rgb])/g, 'float p$1')
    .replace('{\n', '{\n    precise float kept = float(id.y) * 2.0f;\n');
  assert.match(broken, /precise float kept/);
  const report = auditOne('0000000000000002.compute.hlsl', broken);
  assert.equal(report.ok, false);
  assert.equal(report.precisionFaults, 1);
  assert.ok(report.items[0].unguardedRgb9e5Lines >= 3);
});

test('known-bad control: fails when one channel of a 510u-mask pack loses precise', () => {
  const broken = rgb9e5Shader('510u').replace('precise float pg', 'float pg');
  const report = auditOne('0000000000000003.compute.hlsl', broken);
  assert.equal(report.ok, false);
  assert.equal(report.precisionFaults, 1);
  assert.equal(report.items[0].unguardedRgb9e5Lines, 1);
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

test('RGB9E5: component accesses (asuint(v.x)) and arbitrary expressions are accounted for', () => {
  const unguardedVec = auditOne('c000000000000001.compute.hlsl', [
    'void main() {',
    '  precise float unrelated = 1.0f + 2.0f;',
    '  float3 v = float3(a + bias, b + bias, c + bias);',
    '  uint packed = (asuint(v.x) & 511u)',
    '      | ((asuint(v.y) & 511u) << 9u)',
    '      | ((asuint(v.z) & 511u) << 18u);',
    '}',
  ].join('\n'));
  assert.equal(unguardedVec.ok, false);
  assert.equal(unguardedVec.items[0].precisionGuardStatus, 'fault');
  assert.ok(unguardedVec.items[0].unguardedRgb9e5Lines >= 3);

  const guardedVec = auditOne('c000000000000002.compute.hlsl', [
    'void main() {',
    '  precise float3 v = float3(a + bias, b + bias, c + bias);',
    '  uint packed = (asuint(v.x) & 511u)',
    '      | ((asuint(v.y) & 511u) << 9u)',
    '      | ((asuint(v.z) & 511u) << 18u);',
    '}',
  ].join('\n'));
  assert.equal(guardedVec.ok, true);
  assert.equal(guardedVec.items[0].precisionGuardStatus, 'verified');
  assert.equal(guardedVec.items[0].unresolvedRgb9e5Inputs, 0);

  const inlineExpr = auditOne('c000000000000003.compute.hlsl', [
    'void main() {',
    '  precise float unrelated = 1.0f + 2.0f;',
    '  precise float y = b + bias;',
    '  precise float z = c + bias;',
    '  uint packed = (asuint(a + bias) & 511u)',
    '      | ((asuint(y) & 511u) << 9u)',
    '      | ((asuint(z) & 511u) << 18u);',
    '}',
  ].join('\n'));
  assert.equal(inlineExpr.ok, false);
  assert.equal(inlineExpr.items[0].precisionGuardStatus, 'fault');
  assert.equal(inlineExpr.items[0].unresolvedRgb9e5Inputs, 1);
});

test('RGB9E5: comma-separated declarations preserve shared type and precise qualifier', () => {
  const guarded = auditOne('d000000000000001.compute.hlsl', [
    'void main() {',
    '  precise float x = a + bias, y = b + bias, z = c + bias;',
    ...PACK_SPLIT,
    '}',
  ].join('\n'));
  assert.equal(guarded.ok, true);
  assert.equal(guarded.items[0].unresolvedRgb9e5Inputs, 0);
  assert.equal(guarded.items[0].unguardedRgb9e5Lines, 0);
  assert.equal(guarded.items[0].precisionGuardStatus, 'verified');

  const unguarded = auditOne('d000000000000002.compute.hlsl', [
    'void main() {',
    '  precise float unrelated = 1.0f + 2.0f;',
    '  float x = a + bias, y = b + bias, z = c + bias;',
    ...PACK_SPLIT,
    '}',
  ].join('\n'));
  assert.equal(unguarded.ok, false);
  assert.equal(unguarded.items[0].unguardedRgb9e5Lines, 3);
  assert.equal(unguarded.items[0].precisionGuardStatus, 'fault');
});

test('RGB9E5: declaration lookup respects block scope boundaries', () => {
  const expiredInner = auditOne('e000000000000001.compute.hlsl', [
    'void main() {',
    '  float x;',
    '  {',
    '    precise float x = other + bias;',
    '  }',
    '  precise float y = b + bias;',
    '  precise float z = c + bias;',
    '  x = a + bias;',
    ...PACK_SPLIT,
    '}',
  ].join('\n'));
  assert.equal(expiredInner.ok, false);
  assert.equal(expiredInner.items[0].unguardedRgb9e5Lines, 1);
  assert.equal(expiredInner.items[0].precisionGuardStatus, 'fault');
});

test('the real (empty) inventory has zero precision faults under the statement-based check', () => {
  const report = auditShadersDir(REAL_SHADERS);
  assert.equal(report.totalShaders, 0);
  assert.equal(report.items.filter((i) => i.hasRgb9e5).length, 0);
  assert.equal(report.items.filter((i) => i.precisionGuardStatus === 'guarded').length, 0);
  assert.equal(report.precisionFaults, 0);
});
