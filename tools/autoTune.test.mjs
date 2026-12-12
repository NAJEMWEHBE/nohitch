// NoHitch auto-tuner tests. Run: node --test autoTune.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { recommendHardwareProfile, PROFILE_DATA } from './autoTune.mjs';
import { createAutoTuner } from './autoTuneCore.mjs';

const KEYS = [
  'profileId', 'upscalerMode', 'presentMode', 'targetFps', 'commitReserveGb',
  'compileWorkersCap', 'subrenderWorkers', 'vramShieldEnabled', 'sparseUmaEnabled', 'reason',
];

const noDlss = (r) => {
  assert.doesNotMatch(r.upscalerMode, /DLSS/i);
  assert.doesNotMatch(r.presentMode, /DLSS|reflex/i);
  assert.equal(r.frameGenEnabled, false);
};

test('returns every required field with sane types', () => {
  const r = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4070 SUPER', vramGb: 12, ramGb: 64, logicalCores: 16, displayHz: 144, dxrTier: 1.1 });
  for (const k of KEYS) assert.ok(k in r, `missing ${k}`);
  assert.equal(typeof r.reason, 'string');
  assert.ok(r.reason.length > 40);
});

test('RTX 4070 SUPER 12 GB + 64 GB RAM + 144 Hz: DLSS Quality + Frame Gen (Ada, high refresh)', () => {
  const r = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4070 SUPER', vramGb: 12, ramGb: 64, logicalCores: 16, displayHz: 144, dxrTier: 1.1 });
  assert.equal(r.arch, 'ada');
  assert.equal(r.upscalerMode, 'DLSS SR Quality + DLSS Frame Gen');
  assert.equal(r.frameGenEnabled, true);
  assert.equal(r.presentMode, 'reflex-framegen-vrr');
  assert.equal(r.targetFps, 70); // the game's own rate: half of the 141 output cap
  assert.equal(r.vramShieldEnabled, false);
  assert.equal(r.vramShieldMiB, 0);
  assert.equal(r.lowCommitSafeCompile, false);
  assert.equal(r.commitReserveGb, 4);
  assert.equal(r.sparseUmaEnabled, false);
  assert.equal(r.compileWorkersCap, 12);
  assert.equal(r.subrenderWorkers, 7);
  assert.equal(r.profileId, 'nvidia-ada-vram12-std');
  assert.match(r.reason, /Frame Generation on/);
});

test('RTX 3060 12 GB + 16 GB RAM + 60 Hz: DLSS Quality, no Frame Gen, Low-Commit Safe Compile', () => {
  const r = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 3060', vramGb: 12, ramGb: 16, logicalCores: 12, displayHz: 60, dxrTier: 1.1 });
  assert.equal(r.arch, 'ampere');
  assert.equal(r.upscalerMode, 'DLSS SR Quality');
  assert.equal(r.frameGenEnabled, false);
  assert.equal(r.presentMode, 'flip-discard-vsync');
  assert.equal(r.targetFps, 57); // VRR unsure: 3 under the 60 Hz refresh
  assert.equal(r.vramShieldEnabled, false);
  assert.equal(r.lowCommitSafeCompile, true);
  assert.equal(r.commitReserveGb, 6);
  assert.equal(r.sparseUmaEnabled, true);
  assert.equal(r.compileWorkersCap, 4); // min(4, 9)
  assert.equal(r.profileId, 'nvidia-ampere-vram12-lowcommit');
  assert.match(r.reason, /Low-Commit Safe Compile/);
});

test('RTX 3060 Ti 8 GB + 64 GB RAM + 144 Hz: VRAM shield ON, no DLSS-G on Ampere', () => {
  const r = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 3060 Ti', vramGb: 8, ramGb: 64, logicalCores: 16, displayHz: 144, dxrTier: 1.1 });
  assert.equal(r.arch, 'ampere');
  assert.equal(r.upscalerMode, 'DLSS SR Balanced');
  assert.equal(r.frameGenEnabled, false);
  assert.doesNotMatch(r.upscalerMode, /Frame Gen/);
  assert.equal(r.vramShieldEnabled, true);
  assert.equal(r.vramShieldMiB, 512);
  assert.equal(r.presentMode, 'vrr-tearing-qpc');
  assert.equal(r.targetFps, 141);
  assert.equal(r.lowCommitSafeCompile, false);
  assert.match(r.reason, /Ampere/);
});

test('AMD RX 7800 XT 16 GB + 165 Hz: FSR 3.1, zero DLSS, unified 2M heap, VRR + QPC pacing', () => {
  const r = recommendHardwareProfile({ vendor: 'amd', gpuName: 'AMD Radeon RX 7800 XT', vramGb: 16, ramGb: 32, logicalCores: 16, displayHz: 165, dxrTier: 1.1 });
  assert.equal(r.arch, 'rdna3');
  assert.equal(r.upscalerMode, 'FSR 3.1 Quality');
  noDlss(r);
  assert.equal(r.presentMode, 'vrr-tearing-qpc');
  assert.equal(r.descriptorHeapMode, 'unified-2M');
  assert.equal(r.vramShieldEnabled, false);
  assert.equal(r.targetFps, 162);
});

test('AMD RX 6600 8 GB + 16 GB RAM: Low-Commit + VRAM shield, FSR 3.1, zero DLSS', () => {
  const r = recommendHardwareProfile({ vendor: 'amd', gpuName: 'AMD Radeon RX 6600', vramGb: 8, ramGb: 16, logicalCores: 12, displayHz: 60, dxrTier: 1.1 });
  assert.equal(r.arch, 'rdna2');
  assert.equal(r.upscalerMode, 'FSR 3.1 Balanced');
  noDlss(r);
  assert.equal(r.vramShieldEnabled, true);
  assert.equal(r.vramShieldMiB, 512);
  assert.equal(r.lowCommitSafeCompile, true);
  assert.equal(r.commitReserveGb, 6);
  assert.equal(r.sparseUmaEnabled, true);
  assert.equal(r.descriptorHeapMode, 'unified-2M');
  assert.equal(r.profileId, 'amd-rdna2-vram8-lowcommit');
});

test('AMD RX 9070 XT is RDNA 4 and still never gets DLSS', () => {
  const r = recommendHardwareProfile({ vendor: 0x1002, gpuName: 'AMD Radeon RX 9070 XT', vramGb: 16, ramGb: 32, logicalCores: 16, displayHz: 240, dxrTier: 1.1 });
  assert.equal(r.vendor, 'amd');
  assert.equal(r.arch, 'rdna4');
  noDlss(r);
});

test('Intel Arc B580 12 GB + 120 Hz: XeSS, zero DLSS, VRR + QPC pacing, no shield', () => {
  const r = recommendHardwareProfile({ vendor: 'intel', gpuName: 'Intel(R) Arc(TM) B580 Graphics', vramGb: 12, ramGb: 32, logicalCores: 12, displayHz: 120, dxrTier: 1.1 });
  assert.equal(r.arch, 'battlemage');
  assert.equal(r.upscalerMode, 'XeSS Quality');
  noDlss(r);
  assert.equal(r.presentMode, 'vrr-tearing-qpc');
  assert.equal(r.vramShieldEnabled, false);
  assert.equal(r.targetFps, 117);
});

test('Intel Arc A750 8 GB: conservative 768 MiB VRAM shield, XeSS Balanced', () => {
  const r = recommendHardwareProfile({ vendor: '0x8086', gpuName: 'Intel(R) Arc(TM) A750 Graphics', vramGb: 8, ramGb: 32, logicalCores: 8, displayHz: 60, dxrTier: 1.1 });
  assert.equal(r.arch, 'alchemist');
  assert.equal(r.upscalerMode, 'XeSS Balanced');
  noDlss(r);
  assert.equal(r.vramShieldEnabled, true);
  assert.equal(r.vramShieldMiB, 768);
});

test('RTX 50 (Blackwell) 16 GB + 240 Hz gets Frame Gen; RTX 4060 at 60 Hz does not', () => {
  const b = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 5080', vramGb: 16, ramGb: 64, logicalCores: 24, displayHz: 240, dxrTier: 1.1 });
  assert.equal(b.arch, 'blackwell');
  assert.equal(b.frameGenEnabled, true);
  assert.equal(b.targetFps, 112); // half of the 225 output cap
  const a = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4060', vramGb: 8, ramGb: 32, logicalCores: 12, displayHz: 60, dxrTier: 1.1 });
  assert.equal(a.arch, 'ada');
  assert.equal(a.frameGenEnabled, false);
  assert.equal(a.vramShieldEnabled, true);
  assert.match(a.reason, /only 28 fps before generation, below the 60 fps it needs/);
});

test('RTX 20 (Turing) 8 GB: DLSS SR only, shield on; NVIDIA with unknown name uses dxrTier', () => {
  const t = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 2080 SUPER', vramGb: 8, ramGb: 32, logicalCores: 16, displayHz: 144, dxrTier: 11 });
  assert.equal(t.arch, 'turing');
  assert.equal(t.frameGenEnabled, false);
  assert.match(t.upscalerMode, /^DLSS SR/);
  const u = recommendHardwareProfile({ vendor: '0x10DE', vramGb: 10, ramGb: 32, logicalCores: 16, displayHz: 144, dxrTier: 1.1 });
  assert.equal(u.arch, 'rtx-unknown');
  assert.match(u.upscalerMode, /^DLSS SR/);
  assert.equal(u.frameGenEnabled, false); // generation unknown -> never guess Frame Gen
  assert.equal(u.vramShieldEnabled, true); // 10 GB is inside the <= 10 GB line
  const g = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce GTX 1660 SUPER', vramGb: 6, ramGb: 16, logicalCores: 8, displayHz: 60, dxrTier: 0 });
  assert.equal(g.arch, 'gtx');
  noDlss(g);
  assert.match(g.upscalerMode, /^FSR 3\.1/);
});

test('16 GB RAM commit protection: 16 GB -> Low-Commit, 17 GB and 32 GB -> standard', () => {
  const base = { vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4080', vramGb: 16, logicalCores: 32, displayHz: 144, dxrTier: 1.1 };
  const low = recommendHardwareProfile({ ...base, ramGb: 16 });
  const mid = recommendHardwareProfile({ ...base, ramGb: 17 });
  const high = recommendHardwareProfile({ ...base, ramGb: 32 });
  assert.equal(low.lowCommitSafeCompile, true);
  assert.equal(low.commitReserveGb, 6);
  assert.equal(low.compileWorkersCap, 4); // min(4, 24)
  assert.equal(low.sparseUmaEnabled, true);
  assert.equal(mid.lowCommitSafeCompile, false);
  assert.equal(high.lowCommitSafeCompile, false);
  assert.equal(high.compileWorkersCap, 24); // min(24, 30), the Runtime maximum
  assert.equal(high.sparseUmaEnabled, false);
  const tiny = recommendHardwareProfile({ ...base, ramGb: 8 });
  assert.equal(tiny.lowCommitSafeCompile, true);
});

test('CPU clamps: 4 cores -> 2 compile / 5 subrender (the Runtime takes 5-8); 2 cores low RAM -> 1 compile; 64 cores -> 24 / 8', () => {
  const gpu = { vendor: 'amd', gpuName: 'AMD Radeon RX 7600', vramGb: 8, displayHz: 60, dxrTier: 1.1 };
  const four = recommendHardwareProfile({ ...gpu, ramGb: 32, logicalCores: 4 });
  assert.equal(four.compileWorkersCap, 2);
  assert.equal(four.subrenderWorkers, 5);
  const fourLow = recommendHardwareProfile({ ...gpu, ramGb: 16, logicalCores: 4 });
  assert.equal(fourLow.compileWorkersCap, 2); // min(4, 2)
  const two = recommendHardwareProfile({ ...gpu, ramGb: 8, logicalCores: 2 });
  assert.equal(two.compileWorkersCap, 1);
  assert.equal(two.subrenderWorkers, 5);
  const big = recommendHardwareProfile({ ...gpu, ramGb: 128, logicalCores: 64 });
  assert.equal(big.compileWorkersCap, 24);
  assert.equal(big.subrenderWorkers, 8);
  const odd = recommendHardwareProfile({ ...gpu, ramGb: 32, logicalCores: 6 });
  assert.equal(odd.compileWorkersCap, 4);
});

test('unknown / integrated GPUs get the safe fallback with no vendor upscaler', () => {
  const cases = [
    { vendor: 'intel', gpuName: 'Intel(R) UHD Graphics 630', vramGb: 0.125 },
    { vendor: 'amd', gpuName: 'AMD Radeon(TM) 780M Graphics', vramGb: 0.5 },
    { vendor: 'qualcomm', gpuName: 'Adreno X1-85', vramGb: 0 },
    { vendor: 0x1414, gpuName: 'Microsoft Basic Render Driver', vramGb: 0 },
    {},
  ];
  for (const c of cases) {
    const r = recommendHardwareProfile({ ramGb: 16, logicalCores: 8, displayHz: 60, dxrTier: 0, ...c });
    assert.match(r.profileId, /^fallback-/, JSON.stringify(c));
    assert.equal(r.upscalerMode, 'Native (no vendor upscaler)');
    noDlss(r);
    assert.equal(r.presentMode, 'flip-discard-vsync');
    assert.equal(r.targetFps, 60);
    assert.equal(r.vramShieldEnabled, true);
    assert.equal(r.sparseUmaEnabled, true);
  }
});

test('invariant sweep across the whole matrix', () => {
  const gpus = [
    ['nvidia', 'NVIDIA GeForce RTX 2070'], ['nvidia', 'NVIDIA GeForce RTX 3080'],
    ['nvidia', 'NVIDIA GeForce RTX 4090'], ['nvidia', 'NVIDIA GeForce RTX 5070'],
    ['amd', 'AMD Radeon RX 6800'], ['amd', 'AMD Radeon RX 7900 XTX'], ['amd', 'AMD Radeon RX 9070'],
    ['intel', 'Intel(R) Arc(TM) A770 Graphics'], ['intel', 'Intel(R) Arc(TM) B570 Graphics'],
  ];
  // With the default VRR answer (unsure), half of the output cap reaches 60 from these rates up.
  const frameGenRates = [144, 165, 240];
  let n = 0;
  for (const [vendor, gpuName] of gpus)
    for (const vramGb of [8, 10, 12, 16, 24, 32])
      for (const ramGb of [8, 16, 24, 32, 64])
        for (const logicalCores of [2, 4, 6, 8, 12, 16, 24, 32])
          for (const displayHz of [60, 75, 100, 120, 144, 165, 240]) {
            const r = recommendHardwareProfile({ vendor, gpuName, vramGb, ramGb, logicalCores, displayHz, dxrTier: 1.1 });
            n++;
            if (vendor !== 'nvidia') noDlss(r);
            const fgAllowed = vendor === 'nvidia' && (r.arch === 'ada' || r.arch === 'blackwell') && frameGenRates.includes(displayHz);
            assert.equal(r.frameGenEnabled, fgAllowed);
            assert.equal(r.vramShieldEnabled, vramGb <= 10);
            assert.equal(r.lowCommitSafeCompile, ramGb <= 16);
            assert.equal(r.sparseUmaEnabled, ramGb <= 16);
            assert.ok(r.compileWorkersCap >= 1 && r.compileWorkersCap <= 24);
            if (ramGb <= 16) assert.ok(r.compileWorkersCap <= 4);
            assert.ok(r.subrenderWorkers >= 5 && r.subrenderWorkers <= 8);
            assert.ok(r.targetFps > 0 && r.targetFps <= displayHz);
          }
  assert.equal(n, 9 * 6 * 5 * 8 * 7);
  // Every bias and VRR answer: the same limits hold, and quality never gets Frame Generation.
  for (const [vendor, gpuName] of gpus)
    for (const bias of ['performance', 'balanced', 'quality'])
      for (const vrr of ['yes', 'no', 'unsure'])
        for (const displayHz of [24, 50, 59.94, 60, 119.88, 120, 144, 239.76, 240, 360, 1000]) {
          const r = recommendHardwareProfile({ vendor, gpuName, vramGb: 12, ramGb: 32, logicalCores: 16, displayHz, bias, vrr, dxrTier: 1.1 });
          assert.ok(Number.isInteger(r.targetFps) && r.targetFps >= 1 && r.targetFps <= 1000);
          assert.ok(r.outputFpsCap <= Math.round(displayHz));
          assert.equal(r.targetFps, r.frameGenEnabled ? Math.floor(r.outputFpsCap / 2) : r.outputFpsCap);
          if (r.frameGenEnabled) {
            assert.equal(vendor, 'nvidia');
            assert.notEqual(bias, 'quality');
            assert.ok(r.targetFps >= 60);
            assert.match(r.upscalerMode, /^DLSS SR /);
          }
        }
});

test('deterministic and pure: same input -> same output, input not mutated', () => {
  const input = { vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4070 SUPER', vramGb: 12, ramGb: 64, logicalCores: 16, displayHz: 144, dxrTier: 1.1 };
  const copy = structuredClone(input);
  assert.deepEqual(recommendHardwareProfile(input), recommendHardwareProfile(input));
  assert.deepEqual(input, copy);
});

test('bad input: non-object throws TypeError; junk numbers fall back to safe defaults', () => {
  assert.throws(() => recommendHardwareProfile(), TypeError);
  assert.throws(() => recommendHardwareProfile(null), TypeError);
  assert.throws(() => recommendHardwareProfile('rtx'), TypeError);
  const r = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4070', vramGb: 12, ramGb: NaN, logicalCores: -3, displayHz: 'fast', dxrTier: 1.1 });
  assert.equal(r.lowCommitSafeCompile, true); // unknown RAM -> assume 16 GB (safe)
  assert.equal(r.compileWorkersCap, 2);       // unknown cores -> assume 4
  assert.equal(r.displayHz, 60);              // unknown refresh -> assume 60 Hz
  assert.equal(r.targetFps, 57);              // VRR unsure: 3 under it
  assert.equal(r.frameGenEnabled, false);
});

test('workstation names: Quadro RTX 4000/5000 are Turing, RTX A4000 is Ampere, RTX 4000 Ada is Ada', () => {
  const run = (gpuName) => recommendHardwareProfile({ vendor: 'nvidia', gpuName, vramGb: 16, ramGb: 32, logicalCores: 16, displayHz: 144, dxrTier: 1.1 });
  for (const n of ['NVIDIA Quadro RTX 4000', 'NVIDIA Quadro RTX 5000', 'Quadro RTX 8000']) {
    const r = run(n);
    assert.equal(r.arch, 'turing', n);
    assert.equal(r.frameGenEnabled, false, n);
  }
  assert.equal(run('NVIDIA RTX A4000').arch, 'ampere');
  assert.equal(run('NVIDIA RTX A4000').frameGenEnabled, false);
  assert.equal(run('NVIDIA RTX 4000 Ada Generation').arch, 'ada');
  assert.equal(run('NVIDIA RTX PRO 6000 Blackwell Workstation Edition').arch, 'blackwell');
  assert.equal(run('NVIDIA GeForce RTX 4070 Laptop GPU').arch, 'ada');
});

test('vendor spellings: OS vendor strings, VEN_ ids and decimal ids all resolve; unmatched vendor falls back to the name', () => {
  const amd = (vendor) => recommendHardwareProfile({ vendor, gpuName: 'AMD Radeon RX 7900 XTX', vramGb: 24, ramGb: 32, logicalCores: 16, displayHz: 144, dxrTier: 1.1 });
  for (const v of ['Advanced Micro Devices, Inc.', 'ATI Technologies Inc.', 'VEN_1002', '1002', '4098', 0x1002]) {
    const r = amd(v);
    assert.equal(r.vendor, 'amd', String(v));
    assert.equal(r.arch, 'rdna3', String(v));
  }
  assert.equal(amd('Some OEM Rebrand Ltd').vendor, 'amd'); // unknown vendor text -> read gpuName
  const nv = recommendHardwareProfile({ vendor: 'NVIDIA Corporation', gpuName: 'NVIDIA GeForce RTX 3080', vramGb: 10, ramGb: 32, logicalCores: 16, displayHz: 60, dxrTier: 1.1 });
  assert.equal(nv.vendor, 'nvidia');
  assert.equal(recommendHardwareProfile({ vendor: 'VEN_10DE', gpuName: '', vramGb: 10, ramGb: 32, logicalCores: 16, displayHz: 60, dxrTier: 1.1 }).vendor, 'nvidia');
});

test('integrated GPUs with a large UMA carve-out still get the fallback, whatever the spelling', () => {
  const names = [
    ['amd', 'AMD Radeon 780M Graphics'], ['amd', 'AMD Radeon(TM) 780M Graphics'],
    ['amd', 'AMD Radeon(TM) 8060S Graphics'], ['amd', 'AMD Radeon(TM) Graphics'],
    ['intel', 'Intel(R) Arc(TM) Graphics'], ['intel', 'Intel(R) Arc(TM) 140V GPU (16GB)'],
    ['intel', 'Intel(R) Iris(R) Xe Graphics'],
  ];
  for (const [vendor, gpuName] of names) {
    const r = recommendHardwareProfile({ vendor, gpuName, vramGb: 8, ramGb: 32, logicalCores: 16, displayHz: 120, dxrTier: 1.1 });
    assert.match(r.profileId, /^fallback-/, gpuName);
    assert.equal(r.sparseUmaEnabled, true, gpuName);
    assert.match(r.reason, /integrated/, gpuName);
    assert.doesNotMatch(r.reason, /under 4 GB/, gpuName); // 8 GB carve-out: the name decided, not the size
  }
});

test('reported VRAM a hair off the line snaps to the marketed size (DXGI 8100 MiB = 8 GB card)', () => {
  const q = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 3060', vramGb: 11.996, ramGb: 32, logicalCores: 16, displayHz: 60, dxrTier: 1.1 });
  assert.equal(q.upscalerMode, 'DLSS SR Quality');
  const s = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 3080', vramGb: 10.004, ramGb: 32, logicalCores: 16, displayHz: 60, dxrTier: 1.1 });
  assert.equal(s.vramShieldEnabled, true);
  const i = recommendHardwareProfile({ vendor: 'intel', gpuName: 'Intel(R) Arc(TM) A750 Graphics', vramGb: 8.001, ramGb: 32, logicalCores: 8, displayHz: 60, dxrTier: 1.1 });
  assert.equal(i.vramShieldMiB, 768);
  const d = recommendHardwareProfile({ vendor: 0x10de, gpuName: 'NVIDIA GeForce RTX 3060 Ti', vramGb: 8100 / 1024, ramGb: 32, logicalCores: 16, displayHz: 60, dxrTier: 1.1 });
  assert.equal(d.profileId, 'nvidia-ampere-vram8-std');
  assert.match(d.reason, /with 8 GB VRAM/);
});

test('display rate: gates snap to the nominal whole Hz within 0.1 Hz, targets use the rounded one; junk rates under 24 Hz fall back to 60 Hz', () => {
  const base = { vendor: 'nvidia', gpuName: 'Example RTX 4070', vramGb: 12, ramGb: 32, logicalCores: 16, dxrTier: 1.1 };
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 99.5 }).frameGenEnabled, false);
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 99.5 }).presentMode, 'flip-discard-vsync'); // 0.5 Hz off: stays under 100 Hz
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 99.95 }).presentMode, 'vrr-tearing-qpc'); // within 0.1 Hz of 100 Hz
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 239.972 }).outputFpsCap, 225); // within 0.1 Hz of 240 Hz -> formula
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 239.76 }).outputFpsCap, 237); // 0.24 Hz off: outside 0.1 Hz tolerance
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 23.976, vrr: 'no' }).displayHz, 24); // within 0.1 Hz of 24 Hz
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 0.4 }).targetFps, 57);
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 143.98 }).targetFps, 70);
});

test('AMD and Intel use VRR + QPC pacing even at 60 Hz; NVIDIA at 60 Hz uses vsync flip', () => {
  const at60 = (vendor, gpuName) => recommendHardwareProfile({ vendor, gpuName, vramGb: 16, ramGb: 32, logicalCores: 12, displayHz: 60, dxrTier: 1.1 });
  assert.equal(at60('amd', 'AMD Radeon RX 7800 XT').presentMode, 'vrr-tearing-qpc');
  assert.equal(at60('intel', 'Intel(R) Arc(TM) A770 Graphics').presentMode, 'vrr-tearing-qpc');
  assert.equal(at60('nvidia', 'NVIDIA GeForce RTX 4080').presentMode, 'flip-discard-vsync');
});

test('mid-range cores and the reason text reflect the real numbers', () => {
  const r = recommendHardwareProfile({ vendor: 'amd', gpuName: 'AMD Radeon RX 6800', vramGb: 16, ramGb: 32, logicalCores: 12, displayHz: 144, dxrTier: 1.1 });
  assert.equal(r.subrenderWorkers, 6);
  assert.equal(r.compileWorkersCap, 9);
  assert.match(r.reason, /12 logical cores: 6 subrender workers/);
  assert.match(r.reason, /9 compile workers/);
  assert.match(r.reason, /RDNA 2 \(RX 6000\) with 16 GB VRAM: AMD FSR 3\.1 Quality/);
  assert.match(r.reason, /unified 2M/);
  assert.match(r.reason, /Target 141 fps/);
  assert.match(r.reason, /32 GB RAM: standard compile with a 4 GiB commit reserve/);
  const intel = recommendHardwareProfile({ vendor: 'intel', vramGb: 12, ramGb: 32, logicalCores: 8, displayHz: 60, dxrTier: 1.1 });
  assert.doesNotMatch(intel.reason, /Intel Intel/);
});

test('exported PROFILE_DATA is deep-frozen so callers cannot change later results', () => {
  assert.ok(Object.isFrozen(PROFILE_DATA.thresholds));
  assert.ok(Object.isFrozen(PROFILE_DATA.vendors.nvidia.archRules[0]));
  assert.throws(() => { 'use strict'; PROFILE_DATA.thresholds.lowRamMaxGb = 64; }, TypeError);
});

test('shipped files are clean: no personal paths, emails or keys', () => {
  for (const f of ['hardwareProfiles.json', 'autoTune.mjs', 'autoTune.test.mjs']) {
    const text = readFileSync(new URL(`./${f}`, import.meta.url), 'utf8');
    assert.doesNotMatch(text, /[A-Z]:\\\\?Users|\/home\/|\/Users\//i, f);
    assert.doesNotMatch(text, /[\w.+-]+@[\w-]+\.[\w.]+/, f);
  }
  for (const f of ['hardwareProfiles.json', 'autoTune.mjs']) {
    const text = readFileSync(new URL(`./${f}`, import.meta.url), 'utf8');
    assert.doesNotMatch(text, /api[_-]?key|secret|password|token/i, f);
  }
  assert.equal(PROFILE_DATA.vendors.nvidia.pciVendorId, '0x10DE');
});

// ---------------------------------------------------------------------------
// Worker rules
// ---------------------------------------------------------------------------

const EXAMPLE_4070 = { vendor: 'nvidia', gpuName: 'Example RTX 4070', vramGb: 12, ramGb: 32, logicalCores: 16, displayHz: 144, dxrTier: 1.1 };
const rec = (over = {}) => recommendHardwareProfile({ ...EXAMPLE_4070, ...over });

test('compile workers: 75% of the logical cores, at least 2 left free, kept between 1 and 24', () => {
  const table = { 1: 1, 2: 1, 4: 2, 6: 4, 8: 6, 12: 9, 16: 12, 24: 18, 32: 24, 64: 24, 128: 24 };
  for (const [cores, workers] of Object.entries(table)) {
    assert.equal(rec({ logicalCores: Number(cores) }).compileWorkersCap, workers, `${cores} cores`);
  }
});

test('compile workers on low RAM: the same rule, then capped at 4', () => {
  const table = { 2: 1, 4: 2, 6: 4, 8: 4, 16: 4, 32: 4 };
  for (const [cores, workers] of Object.entries(table)) {
    assert.equal(rec({ ramGb: 16, logicalCores: Number(cores) }).compileWorkersCap, workers, `${cores} cores`);
  }
});

test('sub-render workers: a table by logical cores (<=8: 5, 9-12: 6, 13-16: 7, over 16: 8)', () => {
  const table = { 2: 5, 4: 5, 8: 5, 9: 6, 12: 6, 13: 7, 16: 7, 17: 8, 24: 8, 64: 8 };
  for (const [cores, workers] of Object.entries(table)) {
    assert.equal(rec({ logicalCores: Number(cores) }).subrenderWorkers, workers, `${cores} cores`);
  }
});

// ---------------------------------------------------------------------------
// Bias, VRR answer, frame rate cap, Frame Generation and present mode
// ---------------------------------------------------------------------------

const EXAMPLE_AMD = { vendor: 'amd', gpuName: 'Example RX 7800', vramGb: 16 };
const EXAMPLE_ARC = { vendor: 'intel', gpuName: 'Intel(R) Arc(TM) B580 Graphics', vramGb: 12 };
const EXAMPLE_UNKNOWN = { vendor: 'unknown', gpuName: 'Example Render Adapter', vramGb: 0 };

test('bias and vrr: valid values are kept, anything else becomes balanced / unsure', () => {
  const given = rec({ bias: 'quality', vrr: 'no' });
  assert.equal(given.bias, 'quality');
  assert.equal(given.vrr, 'no');
  for (const junk of [undefined, null, '', 'Quality', 'NO', 1, true, {}, 'fast']) {
    const r = rec({ bias: junk, vrr: junk });
    assert.equal(r.bias, 'balanced', String(junk));
    assert.equal(r.vrr, 'unsure', String(junk));
    assert.deepEqual(r, rec(), String(junk));
  }
});

test('upscaler quality: VRAM sets the base, bias moves it one step, the upscaler stays on', () => {
  const run = (vramGb, bias) => rec({ vramGb, bias });
  const table = [
    [12, 'balanced', 'Quality'], [12, 'quality', 'Native AA'], [12, 'performance', 'Balanced'],
    [8, 'balanced', 'Balanced'], [8, 'quality', 'Quality'], [8, 'performance', 'Performance'],
  ];
  for (const [vramGb, bias, tier] of table) {
    const r = run(vramGb, bias);
    assert.equal(r.upscalerQuality, tier, `${vramGb} GB ${bias}`);
    assert.equal(r.baseUpscalerQuality, vramGb >= 12 ? 'Quality' : 'Balanced');
    assert.match(r.upscalerMode, new RegExp(`^DLSS SR ${tier}( \\+ DLSS Frame Gen)?$`), `${vramGb} GB ${bias}`);
  }
  assert.equal(rec({ ...EXAMPLE_AMD, bias: 'quality' }).upscalerMode, 'FSR 3.1 Native AA');
  assert.equal(rec({ ...EXAMPLE_ARC, bias: 'performance' }).upscalerMode, 'XeSS Balanced');
  for (const bias of ['performance', 'balanced', 'quality']) {
    const f = rec({ ...EXAMPLE_UNKNOWN, bias });
    assert.equal(f.upscalerQuality, 'Native AA', `fallback ${bias}`);
    assert.equal(f.upscalerMode, 'Native (no vendor upscaler)');
  }
});

test('frame rate cap: the display with VRR off, else 3 under it, and the lower VRR formula from 240 Hz', () => {
  const cap = (displayHz, vrr) => {
    const r = rec({ ...EXAMPLE_AMD, displayHz, vrr }); // AMD: no Frame Generation, so the target is the cap
    assert.equal(r.targetFps, r.outputFpsCap, `${displayHz} ${vrr}`);
    return r.targetFps;
  };
  const table = [
    // Hz, VRR off, VRR on or unsure
    [60, 60, 57], [75, 75, 72], [100, 100, 97], [120, 120, 117], [144, 144, 141], [165, 165, 162],
    [239, 239, 236], [240, 240, 225], [360, 360, 327], [500, 500, 439],
    [59.94, 60, 57], [143.98, 144, 141],
  ];
  for (const [hz, off, on] of table) {
    assert.equal(cap(hz, 'no'), off, `${hz} Hz VRR off`);
    assert.equal(cap(hz, 'yes'), on, `${hz} Hz VRR on`);
    assert.equal(cap(hz, 'unsure'), on, `${hz} Hz VRR unsure`);
  }
  // The old VRAM-based caps are gone: the same cap on 8 GB and 24 GB.
  assert.equal(rec({ ...EXAMPLE_AMD, vramGb: 8, displayHz: 165 }).targetFps, 162);
  assert.equal(rec({ ...EXAMPLE_AMD, vramGb: 24, displayHz: 165 }).targetFps, 162);
});

test('Frame Generation at 120 Hz with VRR yes or unsure: cap 117, base 58, off', () => {
  for (const vrr of ['yes', 'unsure']) {
    const r = rec({ displayHz: 120, vrr });
    assert.equal(r.outputFpsCap, 117, vrr);
    assert.equal(r.frameGenEnabled, false, vrr);
    assert.equal(r.frameGenBlock, 'refresh', vrr);
    assert.equal(r.targetFps, 117, vrr);
    assert.doesNotMatch(r.upscalerMode, /Frame Gen/);
  }
});

test('Frame Generation at 120 Hz with VRR off: cap 120, base 60, on, and the game targets 60', () => {
  const r = rec({ displayHz: 120, vrr: 'no' });
  assert.equal(r.outputFpsCap, 120);
  assert.equal(r.frameGenEnabled, true);
  assert.equal(r.frameGenBlock, null);
  assert.equal(r.targetFps, 60);
  assert.equal(r.upscalerMode, 'DLSS SR Quality + DLSS Frame Gen');
});

test('Frame Generation at 144 Hz with VRR unsure: cap 141, base 70, on; the target is the base rate', () => {
  const r = rec({ displayHz: 144 });
  assert.equal(r.outputFpsCap, 141);
  assert.equal(r.frameGenEnabled, true);
  assert.equal(r.targetFps, 70);
  const fast = rec({ displayHz: 240 });
  assert.equal(fast.outputFpsCap, 225);
  assert.equal(fast.targetFps, 112);
});

test('Frame Generation: bias quality turns it off, bias performance leaves it on', () => {
  const sharp = rec({ displayHz: 144, bias: 'quality' });
  assert.equal(sharp.frameGenEnabled, false);
  assert.equal(sharp.frameGenBlock, 'bias');
  assert.equal(sharp.targetFps, 141);
  assert.equal(rec({ displayHz: 144, bias: 'performance' }).frameGenEnabled, true);
});

test('Frame Generation off names the hardware first: vendor, DLSS, architecture, then bias and refresh', () => {
  const block = (over) => rec({ displayHz: 60, bias: 'quality', ...over }).frameGenBlock;
  assert.equal(block(EXAMPLE_AMD), 'vendor');
  assert.equal(block({ gpuName: 'Example GTX 1660', vramGb: 6 }), 'no-dlss');
  assert.equal(block({ gpuName: 'Example RTX 3080' }), 'arch');
  assert.equal(block(EXAMPLE_UNKNOWN), 'fallback');
  assert.equal(block({}), 'bias');
  assert.equal(block({ bias: 'balanced' }), 'refresh');
});

test('safe fallback targets 60, or the display rate if lower, whatever the VRR answer', () => {
  for (const vrr of ['yes', 'no', 'unsure']) {
    for (const [displayHz, fps] of [[144, 60], [60, 60], [50, 50], [30, 30]]) {
      const r = rec({ ...EXAMPLE_UNKNOWN, displayHz, vrr });
      assert.equal(r.targetFps, fps, `${displayHz} ${vrr}`);
      assert.equal(r.outputFpsCap, fps, `${displayHz} ${vrr}`);
      assert.equal(r.presentMode, 'flip-discard-vsync');
    }
  }
  assert.equal(PROFILE_DATA.fallback.targetFps, 60);
});

test('present mode: Frame Generation first, then the VRR answer, then the vendor rule when unsure', () => {
  const mode = (over) => rec(over).presentMode;
  assert.equal(mode({ displayHz: 144, vrr: 'no' }), 'reflex-framegen-vrr');
  assert.equal(mode({ ...EXAMPLE_AMD, displayHz: 60, vrr: 'yes' }), 'vrr-tearing-qpc');
  assert.equal(mode({ displayHz: 60, vrr: 'yes' }), 'vrr-tearing-qpc');
  assert.equal(mode({ ...EXAMPLE_AMD, displayHz: 144, vrr: 'no' }), 'flip-discard-vsync');
  assert.equal(mode({ gpuName: 'Example RTX 3080', displayHz: 240, vrr: 'no' }), 'flip-discard-vsync');
  assert.equal(mode({ ...EXAMPLE_AMD, displayHz: 60 }), 'vrr-tearing-qpc');
  assert.equal(mode({ displayHz: 60 }), 'flip-discard-vsync');
  assert.equal(mode({ gpuName: 'Example RTX 3080', displayHz: 144 }), 'vrr-tearing-qpc');
  assert.doesNotMatch(rec({ displayHz: 144, vrr: 'no' }).reason, /Reflex low-latency mode with VRR/);
});

// ---------------------------------------------------------------------------
// DRED, certainty tags, and reasons built from the profile data
// ---------------------------------------------------------------------------

const CERTAINTY_KEYS = [
  'upscaler', 'upscalerQuality', 'frameGeneration', 'targetFps',
  'compileWorkers', 'commitReserve', 'prewarmMode', 'subrenderWorkers', 'dred',
  'reflex', 'anisotropy', 'textureDetail', 'cores',
];

test('DRED is off, prewarmMode is smart, and every result carries one certainty tag per setting', () => {
  for (const over of [{}, EXAMPLE_AMD, EXAMPLE_ARC, EXAMPLE_UNKNOWN]) {
    const r = rec(over);
    assert.equal(r.dred, 'off');
    assert.equal(r.prewarmMode, 'smart');
    assert.deepEqual(Object.keys(r.certainty).sort(), [...CERTAINTY_KEYS].sort());
    for (const v of Object.values(r.certainty)) assert.match(v, /^(certain|estimate)$/);
    assert.equal(r.certainty.dred, 'certain');
    assert.equal(r.certainty.commitReserve, 'certain');
    assert.equal(r.certainty.prewarmMode, 'certain');
    assert.equal(r.certainty.upscalerQuality, 'estimate');
    assert.equal(r.certainty.compileWorkers, 'estimate');
    assert.equal(r.certainty.subrenderWorkers, 'estimate');
    assert.match(r.reason, /DRED off: .*2 to 5%/);
  }
  assert.equal(rec({ ramGb: undefined }).certainty.commitReserve, 'estimate');
  assert.equal(rec({ ramGb: 0 }).certainty.commitReserve, 'estimate');
  assert.equal(rec({ ramGb: 16 }).certainty.commitReserve, 'certain');
  assert.equal(rec({ ramGb: 32 }).certainty.commitReserve, 'certain');
});

test('certainty of the upscaler: sure from a name rule, an AMD or Intel vendor or the safe fallback', () => {
  const tag = (over) => rec(over).certainty.upscaler;
  assert.equal(tag({}), 'certain');
  assert.equal(tag({ gpuName: 'Example GTX 1660', vramGb: 6 }), 'certain');
  assert.equal(tag(EXAMPLE_AMD), 'certain');
  assert.equal(tag({ vendor: 'amd', gpuName: 'Example Radeon Card' }), 'certain');
  assert.equal(tag({ vendor: 'intel', gpuName: 'Example Arc Card' }), 'certain');
  assert.equal(tag(EXAMPLE_UNKNOWN), 'certain');
  assert.equal(tag({ gpuName: 'Example NVIDIA Card' }), 'estimate'); // rtx-unknown
  assert.equal(tag({ gpuName: 'Example NVIDIA Card', dxrTier: 0 }), 'estimate'); // nvidia-unknown
});

test('certainty of Frame Generation: sure when confirmed hardware rules it out, an estimate otherwise', () => {
  const tag = (over) => rec(over).certainty.frameGeneration;
  assert.equal(tag(EXAMPLE_AMD), 'certain');
  assert.equal(tag({ vendor: 'amd', gpuName: 'Example Radeon Card' }), 'certain');
  assert.equal(tag({ vendor: 'intel', gpuName: 'Example Arc Card' }), 'certain');
  assert.equal(tag({ gpuName: 'Example RTX 3080' }), 'certain');
  assert.equal(tag({ gpuName: 'Example GTX 1660', vramGb: 6 }), 'certain');
  assert.equal(tag(EXAMPLE_UNKNOWN), 'certain');
  assert.equal(tag({ gpuName: 'Example NVIDIA GeForce', dxrTier: 1.1 }), 'estimate'); // rtx-unknown: generation not in name
  assert.equal(tag({ gpuName: 'Example NVIDIA GeForce', dxrTier: 0 }), 'estimate'); // nvidia-unknown: generation not in name
  assert.equal(tag({ displayHz: 144 }), 'estimate'); // on
  assert.equal(tag({ displayHz: 144, bias: 'quality' }), 'estimate'); // off by choice
  assert.equal(tag({ displayHz: 60 }), 'estimate'); // off by refresh
});

test('certainty of the target FPS: sure only when it equals the detected display with VRR off', () => {
  const tag = (over) => rec(over).certainty.targetFps;
  assert.equal(tag({ ...EXAMPLE_AMD, displayHz: 144, vrr: 'no' }), 'certain');
  assert.equal(tag({ displayHz: 60, vrr: 'no' }), 'certain'); // Frame Generation off at 60 Hz
  assert.equal(tag({ ...EXAMPLE_AMD, displayHz: 144, vrr: 'yes' }), 'estimate');
  assert.equal(tag({ ...EXAMPLE_AMD, displayHz: 144 }), 'estimate');
  assert.equal(tag({ displayHz: 144, vrr: 'no' }), 'estimate'); // Frame Generation on
  assert.equal(tag({ ...EXAMPLE_UNKNOWN, displayHz: 60, vrr: 'no' }), 'certain');
  assert.equal(tag({ ...EXAMPLE_UNKNOWN, displayHz: 144, vrr: 'no' }), 'estimate'); // 60, not the display
  assert.equal(tag({ ...EXAMPLE_AMD, displayHz: undefined, vrr: 'no' }), 'estimate'); // display not detected
});

test('values and reasons both follow the numbers in hardwareProfiles.json', () => {
  const data = structuredClone(PROFILE_DATA);
  Object.assign(data.thresholds, {
    upscalerQualityMinVramGb: 14,
    vrrCapHeadroomFps: 7,
    frameGenMultiplier: 3,
    frameGenMinBaseFps: 40,
    lowRamMaxGb: 24,
    lowRamCompileWorkersMax: 3,
    compileWorkers: { coreFraction: 0.5, coresKeptFree: 4, min: 1, max: 20 },
    subrenderWorkers: [{ maxLogicalCores: 10, workers: 6 }, { workers: 7 }],
  });
  data.fallback.targetFps = 40;
  Object.assign(data.dred, { costPercentMin: 7, costPercentMax: 9 });
  const tuned = createAutoTuner(data).recommendHardwareProfile;

  const r = tuned({ ...EXAMPLE_4070, logicalCores: 16, displayHz: 144 });
  assert.equal(r.outputFpsCap, 137);
  assert.equal(r.targetFps, 45); // 137 / 3
  assert.equal(r.upscalerQuality, 'Balanced');
  assert.equal(r.compileWorkersCap, 8);
  assert.equal(r.subrenderWorkers, 7);
  for (const text of [
    /under 14 GB VRAM/,
    /45 fps before generation \(40 or more is needed\)/,
    /shows about 135 fps/,
    /more than 10 cores/,
    /50% of the cores with 4 left free, kept between 1 and 20/,
    /7 to 9%/,
  ]) assert.match(r.reason, text);
  const low = tuned({ ...EXAMPLE_4070, ramGb: 24, displayHz: 60 });
  assert.equal(low.compileWorkersCap, 3);
  assert.match(low.reason, /24 GB or less.*compile workers capped at 3/);
  assert.match(low.reason, /below the 40 fps it needs/);
  assert.equal(tuned({ ...EXAMPLE_UNKNOWN, displayHz: 144 }).targetFps, 40);
});

test('Phase 1 auto-detect fields: reflex, anisotropy, textureDetail, and cores', () => {
  // Reflex: boost when Frame Gen active on NVIDIA, on otherwise
  const rtx40Fg = rec({ displayHz: 144, bias: 'balanced' });
  assert.equal(rtx40Fg.frameGenEnabled, true);
  assert.equal(rtx40Fg.reflex, 'boost');
  const rtx40NoFg = rec({ displayHz: 60, bias: 'balanced' });
  assert.equal(rtx40NoFg.frameGenEnabled, false);
  assert.equal(rtx40NoFg.reflex, 'on');
  const rtx30 = rec({ gpuName: 'Example RTX 3080', displayHz: 144 });
  assert.equal(rtx30.reflex, 'on');
  const amd = rec({ ...EXAMPLE_AMD, displayHz: 144 });
  assert.equal(amd.reflex, 'on');
  const fallback = rec({ ...EXAMPLE_UNKNOWN });
  assert.equal(fallback.reflex, 'on');

  // Anisotropy: 16 on Balanced/Quality, 8 on Performance
  assert.equal(rec({ bias: 'balanced' }).anisotropy, 16);
  assert.equal(rec({ bias: 'quality' }).anisotropy, 16);
  assert.equal(rec({ bias: 'performance' }).anisotropy, 8);
  assert.equal(rec({ ...EXAMPLE_UNKNOWN, bias: 'performance' }).anisotropy, 8);
  assert.equal(rec({ ...EXAMPLE_UNKNOWN, bias: 'balanced' }).anisotropy, 16);

  // Texture detail: 1 on <= 8 GB VRAM cards (and fallback), full above 8 GB
  assert.equal(rec({ vramGb: 8 }).textureDetail, '1');
  assert.equal(rec({ vramGb: 8100 / 1024 }).textureDetail, '1');
  assert.equal(rec({ vramGb: 6 }).textureDetail, '1');
  assert.equal(rec({ vramGb: 10 }).textureDetail, 'full');
  assert.equal(rec({ vramGb: 12 }).textureDetail, 'full');
  assert.equal(fallback.textureDetail, '1');

  // Cores: always fast
  assert.equal(rtx40Fg.cores, 'fast');
  assert.equal(amd.cores, 'fast');
  assert.equal(fallback.cores, 'fast');
});
