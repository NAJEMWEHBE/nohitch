import test from 'node:test';
import assert from 'node:assert/strict';

import {
  BROWSER_PREVIEW_BADGE,
  FALLBACK_PROBE_BADGE,
  PCI_VENDOR_IDS,
  arePathsIsolated,
  detectHardwareVendor,
  evaluateHostProbe,
  formatHardwareBadge,
} from './hostProbeAdapter.mjs';

function makeNvidiaReport(overrides = {}) {
  return {
    schema: 'nohitch.host_probe.v1',
    os: 'windows',
    arch: 'x86_64',
    cpu_logical_cores: 12,
    state_dir: 'C:\\NoHitchState',
    state_dir_writable: true,
    cache_dir: 'C:\\NoHitchState\\shader-cache',
    save_dir: 'C:\\NoHitchState\\saves',
    cache_save_isolated: true,
    cache_save_isolation_reason: null,
    adapter_name: 'Example Discrete RTX GPU',
    vendor_id: PCI_VENDOR_IDS.NVIDIA,
    vendor_tier: 'nvidia-rtx',
    vendor_profile: 'nvidia-rtx',
    dedicated_vram_mb: 8100,
    vram_tier: 'mid',
    d3d12_resource_binding_tier: 3,
    dxr_tier: '1.1',
    shader_model: '6.8',
    display_refresh_hz: 59.0,
    free_disk_gb: 320.0,
    disk_space_status: 'sufficient',
    probe_mode: 'real_dxgi',
    ...overrides,
  };
}

test('1. browser preview (null) returns exact preview badge and never overclaims GPU/DXR pass', () => {
  const result = evaluateHostProbe(null);

  assert.equal(result.isBrowserPreview, true);
  assert.equal(result.isNativeDxgi, false);
  assert.equal(result.probeMode, 'browser_preview');
  assert.equal(result.hardwareBadge, BROWSER_PREVIEW_BADGE);
  assert.equal(
    result.hardwareBadge,
    'Browser preview — attach Tauri shell for live GPU probe',
  );
  assert.equal(result.detectedVendor, null);
  assert.equal(result.overallStatus, 'warn');
  assert.equal(result.preflightBlocked, false);

  for (const check of result.checkList) {
    assert.notEqual(check.status, 'pass', `${check.id} must never claim pass in browser preview`);
    assert.equal(check.status, 'warn');
    assert.equal(check.verified, false);
  }
});

test('2. synthetic discrete-GPU real_dxgi probe fixture passes Tier 3 + DXR 1.1 + disk + isolation and auto-selects nvidia-rtx', () => {
  const result = evaluateHostProbe(makeNvidiaReport());

  assert.equal(result.isBrowserPreview, false);
  assert.equal(result.isNativeDxgi, true);
  assert.equal(result.probeMode, 'real_dxgi');
  assert.equal(result.detectedVendor, 'nvidia-rtx');
  assert.equal(result.overallStatus, 'pass');
  assert.equal(result.preflightBlocked, false);

  assert.equal(result.checks.gpuD3d12Tier3.status, 'pass');
  assert.equal(result.checks.gpuD3d12Tier3.verified, true);
  assert.equal(result.checks.dxr11.status, 'pass');
  assert.equal(result.checks.dxr11.verified, true);
  assert.equal(result.checks.freeDiskSpace.status, 'pass');
  assert.equal(result.checks.cacheSaveIsolation.status, 'pass');

  assert.match(result.hardwareBadge, /Example Discrete RTX GPU/);
  assert.match(result.hardwareBadge, /7\.9 GB VRAM/);
  assert.match(result.hardwareBadge, /D3D12 Tier 3/);
  assert.match(result.hardwareBadge, /DXR 1\.1/);
});

test('3. real AMD RDNA real_dxgi probe auto-selects amd-rdna and passes Preflight', () => {
  const amdReport = makeNvidiaReport({
    adapter_name: 'AMD Radeon RX 7800 XT',
    vendor_id: PCI_VENDOR_IDS.AMD,
    vendor_tier: 'amd-rdna',
    vendor_profile: 'amd-rdna',
    dedicated_vram_mb: 16304,
    vram_tier: 'ultra',
    d3d12_resource_binding_tier: 3,
    dxr_tier: '1.1',
    free_disk_gb: 84.5,
  });

  const result = evaluateHostProbe(amdReport);

  assert.equal(result.detectedVendor, 'amd-rdna');
  assert.equal(result.overallStatus, 'pass');
  assert.equal(result.preflightBlocked, false);
  assert.match(result.hardwareBadge, /AMD Radeon RX 7800 XT/);
  assert.match(result.hardwareBadge, /15\.9 GB VRAM/);
  assert.match(result.hardwareBadge, /D3D12 Tier 3/);
  assert.match(result.hardwareBadge, /DXR 1\.1/);
});

test('4. real Intel Arc real_dxgi probe auto-selects intel-arc', () => {
  const intelReport = makeNvidiaReport({
    adapter_name: 'Intel(R) Arc(TM) A770 Graphics',
    vendor_id: PCI_VENDOR_IDS.INTEL,
    vendor_tier: 'intel-arc',
    vendor_profile: 'intel-arc',
    dedicated_vram_mb: 16128,
  });

  assert.equal(detectHardwareVendor(intelReport), 'intel-arc');
  const result = evaluateHostProbe(intelReport);
  assert.equal(result.detectedVendor, 'intel-arc');
  assert.equal(result.overallStatus, 'pass');
});

test('5. low free disk space (< 2 GiB) blocks Preflight with fail status', () => {
  const lowDiskReport = makeNvidiaReport({
    free_disk_gb: 1.45,
    disk_space_status: 'low',
  });

  const result = evaluateHostProbe(lowDiskReport);

  assert.equal(result.checks.freeDiskSpace.status, 'fail');
  assert.equal(result.checks.freeDiskSpace.verified, true);
  assert.equal(result.overallStatus, 'fail');
  assert.equal(result.preflightBlocked, true);
});

test('6. moderate free disk space (2.0..4.99 GiB) warns without blocking Preflight', () => {
  const warnDiskReport = makeNvidiaReport({
    free_disk_gb: 3.75,
    disk_space_status: 'low',
  });

  const result = evaluateHostProbe(warnDiskReport);

  assert.equal(result.checks.freeDiskSpace.status, 'warn');
  assert.equal(result.checks.freeDiskSpace.verified, true);
  assert.equal(result.overallStatus, 'warn');
  assert.equal(result.preflightBlocked, false);
});

test('7. fallback probe honestly downgrades GPU & DXR checks to warn ("needs native DXGI probe") and refuses auto-vendor', () => {
  // Even if spoofed/cached GPU fields are present, non-real_dxgi must never claim pass or auto-select vendor.
  const fallbackReport = makeNvidiaReport({
    probe_mode: 'fallback',
    free_disk_gb: 120.0,
    disk_space_status: 'sufficient',
  });

  const result = evaluateHostProbe(fallbackReport);

  assert.equal(result.isBrowserPreview, false);
  assert.equal(result.isNativeDxgi, false);
  assert.equal(result.probeMode, 'fallback');
  assert.equal(result.hardwareBadge, FALLBACK_PROBE_BADGE);
  assert.match(result.hardwareBadge, /needs native DXGI probe/i);
  assert.equal(result.detectedVendor, null);

  assert.equal(result.checks.gpuD3d12Tier3.status, 'warn');
  assert.equal(result.checks.gpuD3d12Tier3.verified, false);
  assert.match(result.checks.gpuD3d12Tier3.detail, /needs native DXGI probe/i);

  assert.equal(result.checks.dxr11.status, 'warn');
  assert.equal(result.checks.dxr11.verified, false);
  assert.match(result.checks.dxr11.detail, /needs native DXGI probe/i);

  assert.equal(result.overallStatus, 'warn');
  assert.equal(result.preflightBlocked, false);
});

test('8. overlapping or nested cache/save directories block Preflight even if boolean flag is omitted', () => {
  const nestedReport = makeNvidiaReport({
    cache_dir: 'C:\\NoHitchState\\Data',
    save_dir: 'C:\\NoHitchState\\data\\saves',
    cache_save_isolated: undefined,
    cache_save_isolation_reason: null,
  });

  const result = evaluateHostProbe(nestedReport);

  assert.equal(result.checks.cacheSaveIsolation.status, 'fail');
  assert.equal(result.overallStatus, 'fail');
  assert.equal(result.preflightBlocked, true);
});

test('9. real DXGI probe with Tier 2 + DXR 1.0 warns, while Tier 1 or DXR None fails Preflight', () => {
  const warnCaps = evaluateHostProbe(
    makeNvidiaReport({
      d3d12_resource_binding_tier: 2,
      dxr_tier: '1.0',
    }),
  );
  assert.equal(warnCaps.checks.gpuD3d12Tier3.status, 'warn');
  assert.equal(warnCaps.checks.dxr11.status, 'warn');
  assert.equal(warnCaps.overallStatus, 'warn');
  assert.equal(warnCaps.preflightBlocked, false);

  const failCaps = evaluateHostProbe(
    makeNvidiaReport({
      d3d12_resource_binding_tier: 1,
      dxr_tier: 'None',
    }),
  );
  assert.equal(failCaps.checks.gpuD3d12Tier3.status, 'fail');
  assert.equal(failCaps.checks.dxr11.status, 'fail');
  assert.equal(failCaps.overallStatus, 'fail');
  assert.equal(failCaps.preflightBlocked, true);
  assert.match(failCaps.hardwareBadge, /DXR None/);
});

test('10. nested report.hardware payload (matching dxgi_probe::HardwareProbe) evaluates identically', () => {
  const nestedHardwareReport = {
    schema: 'nohitch.host_probe.v1',
    os: 'windows',
    cache_dir: 'C:\\NoHitch\\shader-cache',
    save_dir: 'C:\\NoHitch\\saves',
    cache_save_isolated: true,
    hardware: {
      adapter_name: 'Example Discrete RTX GPU',
      vendor_id: PCI_VENDOR_IDS.NVIDIA,
      vendor_profile: 'nvidia-rtx',
      dedicated_vram_mb: 8100,
      d3d12_resource_binding_tier: 3,
      dxr_tier: '1.1',
      shader_model: '6.8',
      display_refresh_hz: 60.0,
      free_disk_gb: 250.0,
      disk_space_status: 'sufficient',
      probe_mode: 'real_dxgi',
    },
  };

  const result = evaluateHostProbe(nestedHardwareReport);
  assert.equal(result.isNativeDxgi, true);
  assert.equal(result.detectedVendor, 'nvidia-rtx');
  assert.equal(result.overallStatus, 'pass');
  assert.equal(
    formatHardwareBadge(nestedHardwareReport),
    'Example Discrete RTX GPU · 7.9 GB VRAM · D3D12 Tier 3 · DXR 1.1',
  );
});

test('11. unknown PCI vendor under real_dxgi returns null instead of guessing', () => {
  const unknownVendor = makeNvidiaReport({
    adapter_name: 'Custom PCIe Accelerator',
    vendor_id: 0x1414,
    vendor_tier: 'unknown',
    vendor_profile: 'unknown',
  });

  assert.equal(detectHardwareVendor(unknownVendor), null);
});

test('12. arePathsIsolated handles Windows casing, slashes, nesting, and sibling prefixes without false positives', () => {
  assert.equal(
    arePathsIsolated('C:\\NoHitch\\shader-cache', 'C:\\NoHitch\\saves'),
    true,
  );
  // Sibling prefix must remain isolated (no naive startsWith bug).
  assert.equal(
    arePathsIsolated('C:\\NoHitch\\save', 'C:\\NoHitch\\saves'),
    true,
  );
  assert.equal(
    arePathsIsolated('C:\\NoHitch\\Shader-Cache\\', 'c:/nohitch/shader-cache'),
    false,
  );
  assert.equal(
    arePathsIsolated('C:\\NoHitch\\Shader-Cache', 'C:\\NoHitch\\shader-cache\\nested\\saves'),
    false,
  );
  assert.equal(
    arePathsIsolated('C:\\NoHitch\\saves\\..\\shader-cache', 'C:\\NoHitch\\saves'),
    true,
  );
});

test('12b. UNC paths: both slash forms are one folder, and .. never climbs above \\\\server\\share', () => {
  // Same folder written two ways: not isolated.
  assert.equal(arePathsIsolated('\\\\nas\\games\\saves', '//NAS/games/saves'), false);
  assert.equal(arePathsIsolated('//nas/games/saves', '\\\\nas\\games\\saves\\cache'), false);
  // .. at the share root stays at the root (Windows keeps \\server\share).
  assert.equal(arePathsIsolated('\\\\nas\\games\\..\\saves', '\\\\nas\\games\\saves'), false);
  assert.equal(arePathsIsolated('\\\\nas\\games\\child\\..\\saves', '\\\\nas\\games\\saves'), false);
  // Different shares and sibling folders stay isolated.
  assert.equal(arePathsIsolated('\\\\nas\\games\\saves', '\\\\nas\\other\\saves'), true);
  assert.equal(arePathsIsolated('\\\\nas\\games\\save', '//nas/games/saves'), true);
  // Drive and POSIX roots have the same floor.
  assert.equal(arePathsIsolated('C:\\..\\saves', 'C:\\saves'), false);
  assert.equal(arePathsIsolated('/../srv/saves', '/srv/saves'), false);
});
