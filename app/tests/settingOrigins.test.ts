import { describe, expect, it } from 'vitest';
import {
  LAUNCH_SETTING_IDS,
  changedSettings,
  hardwareFingerprint,
  markTouched,
  type SettingsState,
} from '../src/contracts/settingOrigins';
import { restoreDeckChoices } from '../src/contracts/deckChoices';
import { STOCK_PROFILES } from '../src/contracts/telemetry';

const base: SettingsState = { profile: { ...STOCK_PROFILES[1] }, overrides: {} };

describe('which launch settings the user set by hand', () => {
  it('covers exactly the thirteen Auto-Detect launch settings the Runtime reads', () => {
    expect([...LAUNCH_SETTING_IDS].sort()).toEqual(
      [
        'anisotropy',
        'commit-reserve',
        'compile-workers',
        'cores',
        'dred',
        'frame-generation',
        'prewarm-mode',
        'reflex',
        'subrender-workers',
        'target-fps',
        'texture-detail',
        'upscaler',
        'upscaler-quality',
      ].sort()
    );
  });

  it('names each launch setting that changed, and nothing else', () => {
    const after: SettingsState = {
      profile: { ...base.profile, compileWorkersCap: 11, targetFps: 75, commitReserveGb: 7, vramShieldEnabled: false },
      overrides: { 'upscaler-quality': 'Balanced', 'shader-prewarm': 'Full Pre-warm', 'hdr-mode': 'On' },
    };
    expect(changedSettings(base, after).sort()).toEqual([
      'commit-reserve',
      'compile-workers',
      'prewarm-mode',
      'target-fps',
      'upscaler-quality',
    ]);
  });

  it('frame generation counts as one setting, on or off', () => {
    const on: SettingsState = { ...base, profile: { ...base.profile, presentMode: 'frame_gen_dlss_g' } };
    expect(changedSettings(base, on)).toEqual(['frame-generation']);
    // Between two present modes that send nothing, Frame Generation stays off: no change.
    const vsync: SettingsState = { ...base, profile: { ...base.profile, presentMode: 'vsync' } };
    expect(changedSettings(base, vsync)).toEqual([]);
  });

  it('a dial edit on the same profile marks the setting as set by hand', () => {
    const after: SettingsState = { ...base, profile: { ...base.profile, subrenderWorkers: 8 } };
    expect(markTouched([], base, after)).toEqual(['subrender-workers']);
    expect(markTouched(['subrender-workers'], base, after)).toEqual(['subrender-workers']);
  });

  it('a catalog choice (upscaler quality, pre-warm mode, DRED) marks its setting', () => {
    const after: SettingsState = { ...base, overrides: { 'dred-mode': 'Always On (Diag)', 'shader-prewarm': 'On-Demand' } };
    expect(markTouched(['target-fps'], base, after).sort()).toEqual(['dred', 'prewarm-mode', 'target-fps']);
  });

  it('picking another preset is not setting each value by hand', () => {
    const preset: SettingsState = { ...base, profile: { ...STOCK_PROFILES[3] } };
    expect(markTouched(['upscaler'], base, preset)).toEqual(['upscaler']);
  });
});

describe('hardware fingerprint', () => {
  const probe = {
    adapter_name: 'Example GPU 12GB',
    vendor_id: 0x10de,
    dedicated_vram_mb: 12282,
    cpu_logical_cores: 16,
    display_refresh_hz: 143.998,
    total_ram_mb: 32_000,
  };

  it('is stable for the same PC and ignores tiny refresh-rate jitter', () => {
    expect(hardwareFingerprint(probe)).toBe(hardwareFingerprint({ ...probe, display_refresh_hz: 144.001 }));
  });

  it('a refresh rate that could not be read (0) matches the 60 Hz older probes assumed', () => {
    expect(hardwareFingerprint({ ...probe, display_refresh_hz: 0 })).toBe(hardwareFingerprint({ ...probe, display_refresh_hz: 60 }));
  });

  it('changes when the GPU, its memory, the cores, the refresh rate or the RAM change', () => {
    const fp = hardwareFingerprint(probe);
    for (const changed of [
      { adapter_name: 'Another GPU' },
      { dedicated_vram_mb: 16_000 },
      { cpu_logical_cores: 24 },
      { display_refresh_hz: 240 },
      { total_ram_mb: 64_000 },
    ]) {
      expect(hardwareFingerprint({ ...probe, ...changed })).not.toBe(fp);
    }
  });
});

describe('saved origins', () => {
  it('keeps known hand-set ids and the fingerprint, drops the rest', () => {
    const out = restoreDeckChoices({
      version: 1,
      hardwareTier: 'nvidia-rtx',
      profile: { ...STOCK_PROFILES[1] },
      overrides: {},
      touched: ['target-fps', 'warp-drive', 7, 'target-fps'],
      hardwareFingerprint: 'gpu|12|16|144|32',
    })!;
    expect(out.touched).toEqual(['target-fps']);
    expect(out.hardwareFingerprint).toBe('gpu|12|16|144|32');
  });

  it('older saved choices without origins read as nothing set by hand', () => {
    const out = restoreDeckChoices({ version: 1, hardwareTier: 'nvidia-rtx', profile: { ...STOCK_PROFILES[1] }, overrides: {} })!;
    expect(out.touched).toEqual([]);
    expect(out.hardwareFingerprint).toBeNull();
  });
});
