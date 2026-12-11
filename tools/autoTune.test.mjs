// NoHitch auto-tuner tests. Run: node --test autoTune.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { recommendHardwareProfile, PROFILE_DATA } from './autoTune.mjs';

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
  assert.equal(r.targetFps, 144);
  assert.equal(r.vramShieldEnabled, false);
  assert.equal(r.vramShieldMiB, 0);
  assert.equal(r.lowCommitSafeCompile, false);
  assert.equal(r.commitReserveGb, 4);
  assert.equal(r.sparseUmaEnabled, false);
  assert.equal(r.compileWorkersCap, 8);
  assert.equal(r.subrenderWorkers, 8);
  assert.equal(r.profileId, 'nvidia-ada-vram12-std');
  assert.match(r.reason, /Frame Generation on/);
});

test('RTX 3060 12 GB + 16 GB RAM + 60 Hz: DLSS Quality, no Frame Gen, Low-Commit Safe Compile', () => {
  const r = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 3060', vramGb: 12, ramGb: 16, logicalCores: 12, displayHz: 60, dxrTier: 1.1 });
  assert.equal(r.arch, 'ampere');
  assert.equal(r.upscalerMode, 'DLSS SR Quality');
  assert.equal(r.frameGenEnabled, false);
  assert.equal(r.presentMode, 'flip-discard-vsync');
  assert.equal(r.targetFps, 60);
  assert.equal(r.vramShieldEnabled, false);
  assert.equal(r.lowCommitSafeCompile, true);
  assert.equal(r.commitReserveGb, 6);
  assert.equal(r.sparseUmaEnabled, true);
  assert.equal(r.compileWorkersCap, 4); // min(4, 12/2)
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
  assert.equal(r.targetFps, 90);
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
  assert.equal(r.targetFps, 120);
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
  assert.equal(r.targetFps, 120);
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
  assert.equal(b.targetFps, 240);
  const a = recommendHardwareProfile({ vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4060', vramGb: 8, ramGb: 32, logicalCores: 12, displayHz: 60, dxrTier: 1.1 });
  assert.equal(a.arch, 'ada');
  assert.equal(a.frameGenEnabled, false);
  assert.equal(a.vramShieldEnabled, true);
  assert.match(a.reason, /below 100 Hz/);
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
  assert.equal(low.compileWorkersCap, 4); // min(4, 32/2)
  assert.equal(low.sparseUmaEnabled, true);
  assert.equal(mid.lowCommitSafeCompile, false);
  assert.equal(high.lowCommitSafeCompile, false);
  assert.equal(high.compileWorkersCap, 12); // clamp(16, 2, 12)
  assert.equal(high.sparseUmaEnabled, false);
  const tiny = recommendHardwareProfile({ ...base, ramGb: 8 });
  assert.equal(tiny.lowCommitSafeCompile, true);
});

test('CPU clamps: 4 cores -> 2 compile / 5 subrender (the Runtime takes 5-8); 2 cores low RAM -> 1 compile; 64 cores -> 12 / 8', () => {
  const gpu = { vendor: 'amd', gpuName: 'AMD Radeon RX 7600', vramGb: 8, displayHz: 60, dxrTier: 1.1 };
  const four = recommendHardwareProfile({ ...gpu, ramGb: 32, logicalCores: 4 });
  assert.equal(four.compileWorkersCap, 2);
  assert.equal(four.subrenderWorkers, 5);
  const fourLow = recommendHardwareProfile({ ...gpu, ramGb: 16, logicalCores: 4 });
  assert.equal(fourLow.compileWorkersCap, 2); // min(4, 4/2)
  const two = recommendHardwareProfile({ ...gpu, ramGb: 8, logicalCores: 2 });
  assert.equal(two.compileWorkersCap, 1);
  assert.equal(two.subrenderWorkers, 5);
  const big = recommendHardwareProfile({ ...gpu, ramGb: 128, logicalCores: 64 });
  assert.equal(big.compileWorkersCap, 12);
  assert.equal(big.subrenderWorkers, 8);
  const odd = recommendHardwareProfile({ ...gpu, ramGb: 32, logicalCores: 6 });
  assert.equal(odd.compileWorkersCap, 3);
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
    assert.equal(r.targetFps, 30);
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
  let n = 0;
  for (const [vendor, gpuName] of gpus)
    for (const vramGb of [8, 10, 12, 16, 24, 32])
      for (const ramGb of [8, 16, 24, 32, 64])
        for (const logicalCores of [2, 4, 6, 8, 12, 16, 24, 32])
          for (const displayHz of [60, 75, 100, 120, 144, 165, 240]) {
            const r = recommendHardwareProfile({ vendor, gpuName, vramGb, ramGb, logicalCores, displayHz, dxrTier: 1.1 });
            n++;
            if (vendor !== 'nvidia') noDlss(r);
            const fgAllowed = vendor === 'nvidia' && (r.arch === 'ada' || r.arch === 'blackwell') && displayHz >= 100;
            assert.equal(r.frameGenEnabled, fgAllowed);
            assert.equal(r.vramShieldEnabled, vramGb <= 10);
            assert.equal(r.lowCommitSafeCompile, ramGb <= 16);
            assert.equal(r.sparseUmaEnabled, ramGb <= 16);
            assert.ok(r.compileWorkersCap >= 1 && r.compileWorkersCap <= 12);
            if (ramGb <= 16) assert.ok(r.compileWorkersCap <= 4);
            assert.ok(r.subrenderWorkers >= 5 && r.subrenderWorkers <= 8);
            assert.ok(r.targetFps > 0 && r.targetFps <= displayHz);
          }
  assert.equal(n, 9 * 6 * 5 * 8 * 7);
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
  assert.equal(r.targetFps, 60);              // unknown refresh -> assume 60 Hz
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

test('display rate: 99.5 Hz is below the Frame Gen line; junk rates under 24 Hz fall back to 60 Hz', () => {
  const base = { vendor: 'nvidia', gpuName: 'NVIDIA GeForce RTX 4070', vramGb: 12, ramGb: 32, logicalCores: 16, dxrTier: 1.1 };
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 99.5 }).frameGenEnabled, false);
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 0.4 }).targetFps, 60);
  assert.equal(recommendHardwareProfile({ ...base, displayHz: 143.98 }).targetFps, 144);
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
  assert.equal(r.compileWorkersCap, 6);
  assert.match(r.reason, /12 logical cores: 6 subrender workers/);
  assert.match(r.reason, /6 compile workers/);
  assert.match(r.reason, /RDNA 2 \(RX 6000\) with 16 GB VRAM: AMD FSR 3\.1 Quality/);
  assert.match(r.reason, /unified 2M/);
  assert.match(r.reason, /Target 120 fps/);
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
