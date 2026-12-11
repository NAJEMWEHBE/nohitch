import { describe, expect, it } from 'vitest';
import { hardwareFingerprint, type FingerprintProbe } from '../src/contracts/settingOrigins';
import { fingerprintToSave, hardwareChanged } from '../src/contracts/setupSheet';

const real: FingerprintProbe = {
  adapter_name: 'Example GeForce RTX 4070',
  vendor_id: 0x10de,
  dedicated_vram_mb: 12 * 1024,
  cpu_logical_cores: 16,
  display_refresh_hz: 144,
  total_ram_mb: 32 * 1024,
  probe_mode: 'real_dxgi',
};
// What the backend sends when DXGI could not be read (dxgi_probe.rs fallback_probe).
const fallback: FingerprintProbe = {
  adapter_name: 'Unknown GPU Adapter',
  vendor_id: 0,
  dedicated_vram_mb: 0,
  cpu_logical_cores: 16,
  display_refresh_hz: 60,
  total_ram_mb: 32 * 1024,
  probe_mode: 'fallback',
};

describe('a fallback probe is never compared or saved as this PC\'s hardware', () => {
  it('a fallback probe today does not report that the hardware changed', () => {
    expect(hardwareChanged(hardwareFingerprint(real), fallback)).toBe(false);
  });

  it('a fallback probe is not saved; a real one is', () => {
    expect(fingerprintToSave(fallback)).toBeNull();
    expect(fingerprintToSave(real)).toBe(hardwareFingerprint(real));
    expect(fingerprintToSave({ ...real, probe_mode: undefined })).toBe(hardwareFingerprint(real));
  });

  it('a real probe still reports a real change', () => {
    expect(hardwareChanged(hardwareFingerprint(real), { ...real, dedicated_vram_mb: 16 * 1024 })).toBe(true);
  });
});
