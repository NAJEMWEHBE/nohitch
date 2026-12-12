import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  EXPECTED_SLOTS,
  SCHEMA_VERSION,
  auditDescriptorSlotParity,
  auditShaderPortability,
  auditVendorClampingMatrix,
  formatHumanReport,
  runCrossVendorAudit,
} from './cross-vendor-audit.mjs';
import { clampProfileForVendor } from './profile-cli.mjs';
import { recommendHardwareProfile } from './autoTune.mjs';
import { scanTextForLeaks } from './privacy-check.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const CLI_PATH = fileURLToPath(new URL('./cross-vendor-audit.mjs', import.meta.url));

function makeTempDir(prefix = 'nohitch-xvendor-test-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function writeSyntheticRepo(rootDir, overrides = {}) {
  const slotsText =
    overrides.slotsInRs ??
    [
      'pub const RESERVED_VIEW_SLOTS: u32 = 393_216;',
      'pub const HEAP_VIEW_SLOT: u32 = 606_783;',
      'pub const NULL_SLOT: u32 = 999_999;',
      'pub const TITLE_NULL_SLOT: u32 = 606_782;',
    ].join('\n');

  const layoutText =
    overrides.layoutRs ??
    [
      'include!("slots.in.rs");',
      'pub const PORTABLE_VIEWS: u32 = NULL_SLOT + 1;',
      'pub const UNCAPPED_VIEWS: u32 = 1 << 21;',
    ].join('\n');

  const headerText =
    overrides.slotsHeader ??
    [
      '#ifndef NOHITCH_SLOTS_HLSLI',
      '#define NOHITCH_SLOTS_HLSLI',
      '#define NOHITCH_HEAP_VIEW_SLOT 606783u',
      '#define NOHITCH_NULL_SLOT 999999u',
      '#define NOHITCH_TITLE_NULL_SLOT 606782u',
      '#define NOHITCH_RESERVED_VIEW_SLOTS 393216u',
      '#endif',
    ].join('\n');

  const descDir = path.join(rootDir, 'crates', 'larp-gpu', 'src', 'descriptor');
  const shadersDir = path.join(rootDir, 'shaders', 'replace');
  fs.mkdirSync(descDir, { recursive: true });
  fs.mkdirSync(shadersDir, { recursive: true });

  fs.writeFileSync(path.join(descDir, 'slots.in.rs'), `${slotsText}\n`);
  fs.writeFileSync(path.join(descDir, 'layout.rs'), `${layoutText}\n`);

  if (overrides.headerInTarget) {
    const outDir = path.join(rootDir, 'target', 'release', 'build', 'larp-synthetic', 'out', 'hlsl');
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(path.join(outDir, 'nohitch_slots.hlsli'), `${headerText}\n`);
  } else if (overrides.slotsHeader !== null) {
    fs.writeFileSync(path.join(shadersDir, 'nohitch_slots.hlsli'), `${headerText}\n`);
  }

  const shaders = overrides.shaders ?? {
    '0000000000000001.compute.hlsl': [
      '#include "nohitch_slots.hlsli"',
      '[WaveSize(32)]',
      '[numthreads(64, 1, 1)]',
      'void main() {',
      '  uint s = min(NOHITCH_HEAP_VIEW_SLOT, NOHITCH_NULL_SLOT);',
      '  uint lane = WaveGetLaneIndex() % 32u;',
      '}',
    ].join('\n'),
  };

  for (const [name, body] of Object.entries(shaders)) {
    fs.writeFileSync(path.join(shadersDir, name), `${body}\n`);
  }
}

test('positive real-repo audit passes all 4 cross-vendor parity checks', () => {
  const report = runCrossVendorAudit({ root: REPO_ROOT });

  assert.equal(report.schema, SCHEMA_VERSION);
  assert.equal(report.ok, true, JSON.stringify(report.checks, null, 2));
  assert.equal(report.exitCode, 0);

  // Check (a): Descriptor Slot Parity
  const { slotParity, shaderPortability, clampingMatrix, siliconCoverage } = report.checks;
  assert.equal(slotParity.ok, true);
  assert.equal(slotParity.rustSlots.HEAP_VIEW_SLOT, EXPECTED_SLOTS.HEAP_VIEW_SLOT);
  assert.equal(slotParity.rustSlots.TITLE_NULL_SLOT, EXPECTED_SLOTS.TITLE_NULL_SLOT);
  assert.equal(slotParity.rustSlots.NULL_SLOT, EXPECTED_SLOTS.NULL_SLOT);
  assert.equal(slotParity.rustSlots.RESERVED_VIEW_SLOTS, EXPECTED_SLOTS.RESERVED_VIEW_SLOTS);
  assert.equal(slotParity.layoutBounds.PORTABLE_VIEWS, 1000000);
  assert.equal(slotParity.layoutBounds.UNCAPPED_VIEWS, 2097152);
  assert.equal(slotParity.replaceOutVerified, true);

  // Check (b): Shader Portability Audit
  // No replacement shaders ship: the check passes on the empty folder and says so.
  assert.equal(shaderPortability.ok, true);
  assert.equal(shaderPortability.totalShaders, 0);
  assert.equal(shaderPortability.noReplacementShaders, true);
  assert.equal(shaderPortability.withSlotsInclude, 0);
  assert.equal(shaderPortability.missingSlotsInclude.length, 0);
  assert.equal(shaderPortability.hardcodedSlotViolations.length, 0);
  assert.equal(shaderPortability.waveSummary.nonPortableWaveSizeAttrs.length, 0);
  assert.equal(shaderPortability.waveSummary.unsafeWave32Violations.length, 0);

  // Check (c): Vendor Upscaler Clamping Matrix
  assert.equal(clampingMatrix.ok, true);
  assert.equal(clampingMatrix.counts.hardwareCombinations, 90);
  assert.equal(clampingMatrix.counts.profileCliPermutations, 630);
  assert.equal(clampingMatrix.counts.autoTunePermutations, 180);
  assert.equal(clampingMatrix.counts.totalPermutations, 810);
  assert.equal(clampingMatrix.counts.violations, 0);

  // Check (d): Honest Silicon Coverage Summary
  assert.equal(siliconCoverage.ok, true);
  assert.equal(siliconCoverage.automatedParity, 'PASS');
  assert.equal(siliconCoverage.vendors.amd.physicalSilicon, 'NOT_CHECKED (pending physical hardware)');
  assert.equal(siliconCoverage.vendors.intel.physicalSilicon, 'NOT_CHECKED (pending physical hardware)');
});

test('known-bad control: catches planted 606783u and 999999u hardcoded descriptor literals', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      shaders: {
        'deadbeef00000001.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[numthreads(64, 1, 1)]',
          'void main() {',
          '  uint badHeap = 606783u;',
          '  uint badNull = min(badHeap, 999999u);',
          '}',
        ].join('\n'),
      },
    });

    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, false);
    assert.equal(result.hardcodedSlotViolations.length, 2);
    assert.deepEqual(
      result.hardcodedSlotViolations.map((v) => v.literal),
      ['606783u', '999999u'],
    );
    assert.equal(result.hardcodedSlotViolations[0].line, 4);
    assert.equal(result.hardcodedSlotViolations[1].line, 5);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('zero replacement shaders: the portability check passes and says none ship', () => {
  // No replacement shaders is a supported state: every program runs as the translator gives it.
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, { shaders: {} });

    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, true, JSON.stringify(result.errors));
    assert.equal(result.totalShaders, 0);
    assert.equal(result.noReplacementShaders, true);
    assert.deepEqual(result.errors, []);

    const report = runCrossVendorAudit({ root: tmp });
    assert.equal(report.checks.shaderPortability.ok, true);
    assert.equal(report.summary.shadersAudited, 0);
    const human = formatHumanReport(report);
    assert.match(human, /\[PASS\] Shader Portability Audit/);
    assert.match(human, /no replacement shaders ship; every program runs as translated/i);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('a missing replacement folder still fails the portability check', () => {
  // The folder (and its README) stays for future hand-written replacements; its absence is a fault.
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, { shaders: {} });
    fs.rmSync(path.join(tmp, 'shaders', 'replace'), { recursive: true, force: true });
    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, false);
    assert.match(result.errors.join('\n'), /Missing shaders directory/);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: catches shader missing #include "nohitch_slots.hlsli"', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      shaders: {
        'deadbeef00000002.compute.hlsl': [
          '[numthreads(64, 1, 1)]',
          'void main() { uint x = 1u; }',
        ].join('\n'),
      },
    });

    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, false);
    assert.deepEqual(result.missingSlotsInclude, ['deadbeef00000002.compute.hlsl']);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: catches unguarded wave32 assumptions and non-portable [WaveSize(64)]', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      shaders: {
        'badwave000000001.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[numthreads(64, 1, 1)]',
          'void main() {',
          '  uint a = WaveGetLaneIndex() % 32u;',
          '  uint ballot = WaveActiveBallot(a == 0u).x;',
          '}',
        ].join('\n'),
        'badwave000000002.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[numthreads(64, 1, 1)]',
          'void main() {',
          '  uint lane = WaveGetLaneIndex();',
          '  uint masked = lane & 31u;',
          '}',
        ].join('\n'),
        'badwave000000003.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[WaveSize(64)]',
          '[numthreads(64, 1, 1)]',
          'void main() { uint x = WaveGetLaneIndex(); }',
        ].join('\n'),
        'goodwave00000004.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[numthreads(64, 1, 1)]',
          'void main() {',
          '  uint n = WaveGetLaneCount();',
          '  uint lane = WaveGetLaneIndex() % n;',
          '}',
        ].join('\n'),
      },
    });

    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, false);
    assert.equal(result.waveSummary.nonPortableWaveSizeAttrs.length, 1);
    assert.equal(result.waveSummary.nonPortableWaveSizeAttrs[0].waveSize, 64);
    assert.equal(result.waveSummary.unsafeWave32Violations.length, 3);
    assert.equal(result.waveSummary.dynamicWaveGetLaneCount, 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: catches mismatched HLSL vs Rust slot constant and broken heap bounds', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      slotsHeader: [
        '#ifndef NOHITCH_SLOTS_HLSLI',
        '#define NOHITCH_SLOTS_HLSLI',
        '#define NOHITCH_HEAP_VIEW_SLOT 606784u',
        '#define NOHITCH_NULL_SLOT 999999u',
        '#define NOHITCH_TITLE_NULL_SLOT 606782u',
        '#define NOHITCH_RESERVED_VIEW_SLOTS 393216u',
        '#endif',
      ].join('\n'),
      layoutRs: [
        'include!("slots.in.rs");',
        'pub const PORTABLE_VIEWS: u32 = NULL_SLOT + 1;',
        'pub const UNCAPPED_VIEWS: u32 = 1 << 20;',
      ].join('\n'),
    });

    const result = auditDescriptorSlotParity(tmp);
    assert.equal(result.ok, false);
    assert.ok(
      result.errors.some((e) => /NOHITCH_HEAP_VIEW_SLOT=606784u does not match Rust HEAP_VIEW_SLOT=606783/.test(e)),
      `Unexpected errors: ${result.errors.join(' | ')}`,
    );
    assert.ok(
      result.errors.some((e) => /UNCAPPED_VIEWS expected 2097152/.test(e)),
      `Unexpected errors: ${result.errors.join(' | ')}`,
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: catches generated target/ nohitch_slots.hlsli drift', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      headerInTarget: true,
      slotsHeader: [
        '#ifndef NOHITCH_SLOTS_HLSLI',
        '#define NOHITCH_SLOTS_HLSLI',
        '#define NOHITCH_HEAP_VIEW_SLOT 606783u',
        '#define NOHITCH_NULL_SLOT 999998u',
        '#define NOHITCH_TITLE_NULL_SLOT 606782u',
        '#define NOHITCH_RESERVED_VIEW_SLOTS 393216u',
        '#endif',
      ].join('\n'),
    });

    const result = auditDescriptorSlotParity(tmp);
    assert.equal(result.ok, false);
    assert.equal(result.headersChecked, 1);
    assert.ok(result.errors.some((e) => /NOHITCH_NULL_SLOT=999998u/.test(e)));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('known-bad control: catches planted AMD-with-DLSS profile violation', () => {
  const leakyAmdClamp = (profile, hw) => {
    const res = clampProfileForVendor(profile, hw);
    if (hw.vendor === 'amd') {
      res.profile.settings.upscaler = 'dlss';
      res.profile.settings.frame_gen = 'dlss-fg';
    }
    return res;
  };

  const result = auditVendorClampingMatrix({ clampProfileForVendor: leakyAmdClamp });
  assert.equal(result.ok, false);
  assert.ok(result.violations.some((v) => v.rule === 'amd-never-dlss'));
  assert.ok(result.violations.some((v) => v.rule === 'amd-always-fsr3'));
});

test('known-bad control: catches Intel-with-DLSS, 16 GB RAM worker cap > 2, and 59.94 Hz truncated to 59', () => {
  const brokenClamp = (profile, hw) => {
    const res = clampProfileForVendor(profile, hw);
    if (hw.vendor === 'intel') {
      res.profile.settings.upscaler = 'dlss';
    }
    if (hw.ramGb <= 16) {
      res.profile.settings.pso_workers = 4;
    }
    if (hw.refreshHz === 59.94) {
      res.profile.settings.frame_cap_hz = 59;
    }
    return res;
  };

  const brokenRecommend = (hw) => {
    const rec = recommendHardwareProfile(hw);
    if (hw.displayHz === 59.94) {
      return { ...rec, targetFps: 59 };
    }
    return rec;
  };

  const result = auditVendorClampingMatrix({
    clampProfileForVendor: brokenClamp,
    recommendHardwareProfile: brokenRecommend,
  });

  assert.equal(result.ok, false);
  assert.ok(result.violations.some((v) => v.rule === 'intel-never-dlss'));
  assert.ok(result.violations.some((v) => v.rule === 'ram16-pso-workers-cap'));
  assert.ok(result.violations.some((v) => v.rule === 'refresh-5994-rational-pacing'));
  assert.ok(result.violations.some((v) => v.rule === 'refresh-5994-never-truncated-59'));
});

test('59.94 Hz: the display rate with VRR off and 3 under it otherwise, each checked', () => {
  const rules = (result) => result.violations.filter((v) => v.rule === 'refresh-5994-never-truncated-59');
  assert.equal(rules(auditVendorClampingMatrix()).length, 0);

  const planted = (vrr, fps) => (hw) => {
    const rec = recommendHardwareProfile(hw);
    return hw.displayHz === 59.94 && hw.vrr === vrr ? { ...rec, targetFps: fps } : rec;
  };
  assert.ok(rules(auditVendorClampingMatrix({ recommendHardwareProfile: planted('no', 59) })).length > 0);
  assert.ok(rules(auditVendorClampingMatrix({ recommendHardwareProfile: planted(undefined, 60) })).length > 0);
});

test('CLI end-to-end: --json, human report, failing --root, and argument errors', () => {
  const jsonRun = spawnSync(process.execPath, [CLI_PATH, '--json', '--root', REPO_ROOT], {
    encoding: 'utf8',
    windowsHide: true,
  });
  assert.equal(jsonRun.status, 0, jsonRun.stderr);
  const parsed = JSON.parse(jsonRun.stdout);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.summary.automatedParity, 'PASS');
  assert.equal(parsed.summary.totalMatrixPermutations, 810);
  assert.equal(parsed.summary.physicalAmdSilicon, 'NOT_CHECKED (pending physical hardware)');
  assert.equal(parsed.summary.physicalIntelSilicon, 'NOT_CHECKED (pending physical hardware)');

  const humanRun = spawnSync(process.execPath, [CLI_PATH, '--root', REPO_ROOT], {
    encoding: 'utf8',
    windowsHide: true,
  });
  assert.equal(humanRun.status, 0, humanRun.stderr);
  assert.match(humanRun.stdout, /Automated Cross-Vendor Parity\s*:\s*PASS/);
  assert.match(humanRun.stdout, /Physical AMD Radeon Silicon\s*:\s*NOT_CHECKED \(pending physical hardware\)/);
  assert.match(humanRun.stdout, /Physical Intel Arc Silicon\s*:\s*NOT_CHECKED \(pending physical hardware\)/);

  const badFlag = spawnSync(process.execPath, [CLI_PATH, '--unknown-flag'], {
    encoding: 'utf8',
    windowsHide: true,
  });
  assert.equal(badFlag.status, 2);

  const badTmp = makeTempDir();
  try {
    writeSyntheticRepo(badTmp, {
      shaders: {
        'bad0000000000001.compute.hlsl': '#include "nohitch_slots.hlsli"\nvoid main(){ uint s = 606783u; }\n',
      },
    });
    const failRun = spawnSync(process.execPath, [CLI_PATH, '--root', badTmp], {
      encoding: 'utf8',
      windowsHide: true,
    });
    assert.equal(failRun.status, 1);
    assert.match(failRun.stdout, /Automated Cross-Vendor Parity\s*:\s*FAIL/);
  } finally {
    fs.rmSync(badTmp, { recursive: true, force: true });
  }
});

test('privacy hygiene: cross-vendor audit source and test files contain zero personal paths or secrets', () => {
  for (const rel of ['cross-vendor-audit.mjs', 'cross-vendor-audit.test.mjs']) {
    const text = fs.readFileSync(new URL(`./${rel}`, import.meta.url), 'utf8');
    assert.deepEqual(scanTextForLeaks(text, `tools/${rel}`), [], `privacy leak in tools/${rel}`);
  }
});

// The generator's table as apps/larp/src/replace_out.rs writes it, with one row overridable.
function replaceOutRs({ heapViewConst = 'HEAP_VIEW_SLOT' } = {}) {
  return [
    'include!("../../../crates/larp-gpu/src/descriptor/slots.in.rs");',
    'pub const SLOTS: [(&str, u32); 3] = [',
    `    ("NOHITCH_HEAP_VIEW_SLOT", ${heapViewConst}),`,
    '    ("NOHITCH_NULL_SLOT", NULL_SLOT),',
    '    ("NOHITCH_TITLE_NULL_SLOT", TITLE_NULL_SLOT),',
    '];',
    'pub fn slots_header() -> String {',
    '    text.push_str(&format!("#define NOHITCH_RESERVED_VIEW_SLOTS {RESERVED_VIEW_SLOTS}u\\n#endif\\n"));',
    '}',
  ].join('\n');
}

test('slot parity: a generator row that names the wrong Rust constant fails, and no header means numeric parity is not checked', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, { slotsHeader: null });
    const genPath = path.join(tmp, 'apps', 'larp', 'src', 'replace_out.rs');
    fs.mkdirSync(path.dirname(genPath), { recursive: true });

    fs.writeFileSync(genPath, replaceOutRs());
    const good = auditDescriptorSlotParity(tmp);
    assert.equal(good.ok, true, good.errors.join(' | '));
    assert.equal(good.headersChecked, 0);
    assert.match(good.numericParity, /^NOT_CHECKED/);

    fs.writeFileSync(genPath, replaceOutRs({ heapViewConst: 'TITLE_NULL_SLOT' }));
    const bad = auditDescriptorSlotParity(tmp);
    assert.equal(bad.ok, false);
    assert.equal(bad.replaceOutVerified, false);
    assert.ok(
      bad.errors.some((e) => /NOHITCH_HEAP_VIEW_SLOT.*TITLE_NULL_SLOT.*HEAP_VIEW_SLOT/.test(e)),
      bad.errors.join(' | '),
    );

    // With a header present the values are compared, and the report says so.
    writeSyntheticRepo(tmp);
    fs.writeFileSync(genPath, replaceOutRs());
    const checked = auditDescriptorSlotParity(tmp);
    assert.equal(checked.ok, true, checked.errors.join(' | '));
    assert.equal(checked.numericParity, 'CHECKED');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('slot parity: the whole macro value must be one integer literal (999999u + 1u is not 999999)', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      slotsHeader: [
        '#define NOHITCH_HEAP_VIEW_SLOT 606783u',
        '#define NOHITCH_NULL_SLOT 999999u + 1u',
        '#define NOHITCH_TITLE_NULL_SLOT 606782U',
        '#define NOHITCH_RESERVED_VIEW_SLOTS 393216',
      ].join('\n'),
    });
    const result = auditDescriptorSlotParity(tmp);
    assert.equal(result.ok, false);
    assert.ok(result.errors.some((e) => /NOHITCH_NULL_SLOT/.test(e)), result.errors.join(' | '));
    assert.ok(!result.errors.some((e) => /NOHITCH_(HEAP_VIEW|TITLE_NULL|RESERVED_VIEW)_SLOT/.test(e)), result.errors.join(' | '));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('wave safety: a WaveGetLaneCount() query does not hide a hardcoded % 32u elsewhere in the shader', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      shaders: {
        'mixedwave0000001.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[numthreads(64, 1, 1)]',
          'void main() {',
          '  uint n = WaveGetLaneCount();',
          '  uint ok = WaveGetLaneIndex() % n;',
          '  uint bad = WaveGetLaneIndex() % 32u;',
          '}',
        ].join('\n'),
      },
    });
    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, false);
    assert.equal(result.waveSummary.unsafeWave32Violations.length, 1);
    assert.equal(result.waveSummary.unsafeWave32Violations[0].line, 6);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('wave safety: wave data literals like WaveActiveSum(32u) pass in unpinned shaders using WaveGetLaneCount()', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp, {
      shaders: {
        'goodwavedata0001.compute.hlsl': [
          '#include "nohitch_slots.hlsli"',
          '[numthreads(64, 1, 1)]',
          'void main() {',
          '  uint n = WaveGetLaneCount();',
          '  uint lane = WaveGetLaneIndex() % n;',
          '  uint sum = WaveActiveSum(32u);',
          '  uint total = sum + lane;',
          '}',
        ].join('\n'),
      },
    });
    const result = auditShaderPortability(tmp);
    assert.equal(result.ok, true, JSON.stringify(result.waveSummary.unsafeWave32Violations));
    assert.equal(result.waveSummary.unsafeWave32Violations.length, 0);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('clamping matrix: an empty input list never reports PASS from zero checks', () => {
  for (const key of ['presets', 'vendors', 'vramGb', 'ramGb', 'refreshHz', 'autoTuneCoreTiers']) {
    const result = auditVendorClampingMatrix({ [key]: [] });
    assert.equal(result.ok, false, key);
    assert.ok(result.errors.some((e) => e.includes(key)), `${key}: ${result.errors.join(' | ')}`);
  }
  for (const key of ['presets', 'vendors', 'vramGb', 'ramGb', 'refreshHz', 'autoTuneCoreTiers']) {
    const result = auditVendorClampingMatrix({ [key]: {} });
    assert.equal(result.ok, false, `non-array ${key}`);
    assert.ok(result.errors.some((e) => e.includes(key)), `non-array ${key}: ${result.errors.join(' | ')}`);
    assert.equal(result.counts.totalPermutations, 0);
  }
  const full = auditVendorClampingMatrix();
  assert.equal(full.ok, true);
  assert.ok(full.counts.profileCliPermutations > 0 && full.counts.autoTunePermutations > 0);
});

test('--root at another checkout: the matrix is not checked and parity is reported as static only', () => {
  const tmp = makeTempDir();
  try {
    writeSyntheticRepo(tmp);
    const report = runCrossVendorAudit({ root: tmp });
    assert.equal(report.checks.clampingMatrix.checked, false);
    assert.match(report.checks.clampingMatrix.reason, /--root/);
    assert.equal(report.summary.automatedParity, 'STATIC_ONLY');
    assert.equal(report.summary.totalMatrixPermutations, 0);

    const run = spawnSync(process.execPath, [CLI_PATH, '--root', tmp], { encoding: 'utf8', windowsHide: true });
    assert.match(run.stdout, /Automated Cross-Vendor Parity\s*:\s*STATIC_ONLY/);
    assert.match(run.stdout, /\[NOT CHECKED\] Vendor Upscaler Clamping Matrix/);

    // The script's own checkout, under another spelling, still runs the matrix.
    const self = runCrossVendorAudit({ root: path.join(REPO_ROOT, 'tools', '..') });
    assert.equal(self.checks.clampingMatrix.checked, true);
    assert.equal(self.summary.automatedParity, 'PASS');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
