import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { auditShadersDir } from './shader-audit.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REAL_SHADERS = path.resolve(__dirname, '..', 'shaders', 'replace');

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

test('passes on the real shaders/replace inventory', () => {
  const report = auditShadersDir(REAL_SHADERS);
  assert.equal(report.ok, true);
  assert.equal(report.totalShaders, 12);
  assert.equal(report.precisionFaults, 0);
  assert.equal(report.rootSigViolations, 0);
  assert.equal(report.orphanCompanions.length, 0);
  assert.ok(report.totalPreciseQualifiers > 800);
  assert.equal(
    report.hardcodedNvNullCount,
    0,
    'all 12 shaders use unified NOHITCH_NULL_SLOT macro (zero hardcoded 999999u)'
  );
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
