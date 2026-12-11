import { afterEach, describe, expect, it, vi } from 'vitest';
import clearCacheFixture from './fixtures/ipc/ClearCacheResult.json';
import saveProfileFixture from './fixtures/ipc/SaveProfileResult.json';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { clearDerivedShaderCache, persistTuningProfile } from '../src/services/tauriBridge';

type InvokeMock = ReturnType<typeof vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>>;

function desktopWith(invoke: InvokeMock) {
  vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('Tauri bridge calls the backend with its real arguments and reads its real results', () => {
  it('saves a tuning profile as { profileName, profile } and returns the saved path', async () => {
    const invoke: InvokeMock = vi.fn(async () => saveProfileFixture);
    desktopWith(invoke);
    const profile = STOCK_PROFILES[0];

    const path = await persistTuningProfile(profile);

    expect(invoke).toHaveBeenCalledWith('save_tuning_profile', { profileName: profile.id, profile });
    expect(path).toBe(saveProfileFixture.path);
  });

  it('returns null when the backend refuses the profile', async () => {
    desktopWith(vi.fn(async () => Promise.reject('profile_name uses a reserved system name')));
    expect(await persistTuningProfile(STOCK_PROFILES[0])).toBeNull();
  });

  it('turns the cache-clear result into a plain sentence', async () => {
    const invoke: InvokeMock = vi.fn(async () => clearCacheFixture);
    desktopWith(invoke);

    const message = await clearDerivedShaderCache();

    // No folder given: both are left out, so the backend uses the Runtime's own folders.
    expect(invoke).toHaveBeenCalledWith('clear_derived_shader_cache', { cacheDir: undefined, saveDir: undefined });
    expect(JSON.stringify(invoke.mock.calls[0][1])).toBe('{}');
    expect(typeof message).toBe('string');
    expect(message).toContain('12 shader cache files');
    expect(message).toContain('3.0 MB');
    expect(message).toMatch(/not touched/);
    expect(message).toContain('2 other files');
  });

  it('says when there was nothing to clear', async () => {
    desktopWith(vi.fn(async () => ({ ...clearCacheFixture, removed_files: 0, skipped_files: 0, reclaimed_bytes: 0 })));
    const message = await clearDerivedShaderCache();
    expect(message).toMatch(/nothing to clear/);
    expect(message).toMatch(/not touched/);
  });

  it("passes the backend's refusal through in plain words", async () => {
    desktopWith(vi.fn(async () => Promise.reject('refusing operation: save_dir is nested inside cache_dir')));
    expect(await clearDerivedShaderCache()).toBe(
      'Cache clear refused: refusing operation: save_dir is nested inside cache_dir'
    );
  });
});
