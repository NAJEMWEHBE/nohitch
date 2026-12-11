import { afterEach, describe, expect, it, vi } from 'vitest';
import clearCacheFixture from './fixtures/ipc/ClearCacheResult.json';
import saveProfileFixture from './fixtures/ipc/SaveProfileResult.json';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import {
  clearDerivedShaderCache,
  getPrewarmStatus,
  persistTuningProfile,
  startPrewarm,
  stopPrewarm,
} from '../src/services/tauriBridge';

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

  describe('pre-compile calls', () => {
    const status = {
      state: 'running',
      total: 100,
      warm: 40,
      remaining: 60,
      compute_remaining: 5,
      done: 10,
      rate_per_sec: 2.5,
      stage: 'compute',
      compiled: 10,
      failed: 0,
      elapsed_ms: 4000,
      message: null,
    };

    it('reads the status with get_prewarm_status', async () => {
      const invoke: InvokeMock = vi.fn(async () => status);
      desktopWith(invoke);
      expect(await getPrewarmStatus()).toEqual(status);
      expect(invoke).toHaveBeenCalledWith('get_prewarm_status');
    });

    it('returns null in the browser preview, on a refusal, and on an unreadable answer', async () => {
      vi.stubGlobal('window', {});
      expect(await getPrewarmStatus()).toBeNull();
      expect(await stopPrewarm()).toBeNull();
      desktopWith(vi.fn(async () => ({ state: 'bogus' })));
      expect(await getPrewarmStatus()).toBeNull();
      desktopWith(vi.fn(async () => Promise.reject('no')));
      expect(await getPrewarmStatus()).toBeNull();
    });

    it('starts with the compile worker cap and commit reserve under the names the backend takes', async () => {
      const invoke: InvokeMock = vi.fn(async () => status);
      desktopWith(invoke);
      const result = await startPrewarm(6, 4);
      expect(invoke).toHaveBeenCalledWith('start_prewarm', { compileWorkersCap: 6, commitReserveGb: 4 });
      expect(result.state).toBe('running');
    });

    it('says honestly that starting needs the desktop app in the browser preview', async () => {
      vi.stubGlobal('window', {});
      await expect(startPrewarm(6, 4)).rejects.toThrow(/desktop app/);
    });

    it("passes the backend's refusal to start through in plain words", async () => {
      desktopWith(vi.fn(async () => Promise.reject('the game is running')));
      await expect(startPrewarm(6, 4)).rejects.toThrow('the game is running');
    });

    it('rejects a start that answers with something unreadable', async () => {
      desktopWith(vi.fn(async () => ({ nonsense: true })));
      await expect(startPrewarm(6, 4)).rejects.toThrow(/unreadable/);
    });

    it('stops with stop_prewarm and returns the new status', async () => {
      const invoke: InvokeMock = vi.fn(async () => ({ ...status, state: 'stopping' }));
      desktopWith(invoke);
      expect((await stopPrewarm())?.state).toBe('stopping');
      expect(invoke).toHaveBeenCalledWith('stop_prewarm');
    });

    it('returns null when stopping fails', async () => {
      desktopWith(vi.fn(async () => Promise.reject('gone')));
      expect(await stopPrewarm()).toBeNull();
    });
  });

  it("passes the backend's refusal through in plain words", async () => {
    desktopWith(vi.fn(async () => Promise.reject('refusing operation: save_dir is nested inside cache_dir')));
    expect(await clearDerivedShaderCache()).toBe(
      'Cache clear refused: refusing operation: save_dir is nested inside cache_dir'
    );
  });
});
