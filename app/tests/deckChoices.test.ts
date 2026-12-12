import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import {
  DECK_CHOICES_STORAGE_KEY,
  loadDeckChoices,
  restoreDeckChoices,
  saveDeckChoices,
  type DeckChoices,
} from '../src/contracts/deckChoices';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
import { STOCK_PROFILES } from '../src/contracts/telemetry';

const custom: DeckChoices = {
  version: 1,
  hardwareTier: 'amd-rdna',
  profile: {
    ...STOCK_PROFILES[1],
    upscalerMode: 'fsr',
    presentMode: 'vsync',
    targetFps: 75,
    targetFrameMs: 13.33,
    compileWorkersCap: 10,
    commitReserveGb: 12,
    subrenderWorkers: 7,
  },
  overrides: { 'upscaler-quality': 'Balanced', 'shader-prewarm': 'Full Pre-warm', 'dred-mode': 'Always On (Diag)' },
  touched: ['target-fps'],
  hardwareFingerprint: 'example-gpu|4318|24|16|144|32',
  overlay: { level: 'detailed', items: ['fps', 'gpu'], position: 'bottom-right', scale: '125' },
};

function memoryStorage(seed: Record<string, string> = {}) {
  const data = new Map(Object.entries(seed));
  return {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
    data,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('the user\'s own settings survive a restart', () => {
  it('round-trips every choice through storage', () => {
    const store = memoryStorage();
    saveDeckChoices(custom, store);
    expect(loadDeckChoices(store)).toEqual(custom);
  });

  it('nothing saved, unreadable JSON or another version gives null, so the Deck starts on its defaults', () => {
    expect(loadDeckChoices(memoryStorage())).toBeNull();
    expect(loadDeckChoices(memoryStorage({ [DECK_CHOICES_STORAGE_KEY]: '{not json' }))).toBeNull();
    expect(restoreDeckChoices({ ...custom, version: 99 })).toBeNull();
    expect(restoreDeckChoices('hello')).toBeNull();
    expect(loadDeckChoices({ getItem: () => { throw new Error('blocked'); }, setItem() {} })).toBeNull();
  });

  it('pulls a hand-edited value back into the range the Runtime takes', () => {
    const out = restoreDeckChoices({
      ...custom,
      profile: { ...custom.profile, targetFps: 5000, compileWorkersCap: 0, commitReserveGb: 99, subrenderWorkers: 3 },
    })!;
    expect(out.profile.targetFps).toBe(1000);
    expect(out.profile.targetFrameMs).toBe(1);
    expect(out.profile.compileWorkersCap).toBe(1);
    expect(out.profile.commitReserveGb).toBe(32);
    expect(out.profile.subrenderWorkers).toBe(5);
    const lowCommit = restoreDeckChoices({
      ...custom,
      profile: { ...custom.profile, commitReserveGb: 0 },
    })!;
    expect(lowCommit.profile.commitReserveGb).toBe(1);
  });

  it('a saved value the launch cannot send (an unknown upscaler quality, pre-warm mode or DRED mode) is dropped', () => {
    const out = restoreDeckChoices({
      ...custom,
      overrides: {
        'upscaler-quality': 'Hyper Turbo',
        'shader-prewarm': 'Pre-warm + Strict',
        'dred-mode': 'Sometimes',
        'hdr-mode': 'On',
      },
    })!;
    expect(out.overrides).toEqual({ 'hdr-mode': 'On' });
    const kept = restoreDeckChoices({
      ...custom,
      overrides: { 'upscaler-quality': 'Ultra Performance', 'shader-prewarm': 'On-Demand', 'dred-mode': 'Off' },
    })!;
    expect(kept.overrides).toEqual({
      'upscaler-quality': 'Ultra Performance',
      'shader-prewarm': 'On-Demand',
      'dred-mode': 'Off',
    });
  });

  it('a broken field falls back to the stock value of that profile, the rest is kept', () => {
    const out = restoreDeckChoices({
      ...custom,
      hardwareTier: 'quantum',
      profile: { ...custom.profile, upscalerMode: 'warp', targetFps: 'fast', subrenderWorkers: 6.5 },
      overrides: { 'upscaler-quality': 'Balanced', 'dred-mode': 7, junk: 'x' },
    })!;
    expect(out.hardwareTier).toBe('nvidia-rtx');
    expect(out.profile.upscalerMode).toBe(STOCK_PROFILES[1].upscalerMode);
    expect(out.profile.targetFps).toBe(STOCK_PROFILES[1].targetFps);
    expect(out.profile.subrenderWorkers).toBe(STOCK_PROFILES[1].subrenderWorkers);
    expect(out.profile.compileWorkersCap).toBe(10);
    expect(out.overrides).toEqual({ 'upscaler-quality': 'Balanced' });
  });

  it('the Deck opens on the saved choices', async () => {
    const store = memoryStorage();
    saveDeckChoices(custom, store);
    vi.stubGlobal('window', {
      matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
      localStorage: store,
    });
    const { App } = await import('../src/App');
    const html = renderToStaticMarkup(createElement(App)).replace(/<[^>]+>/g, ' ');
    expect(html).toMatch(/75\s+FPS/);
    expect(html).toContain('AMD');
    // Compact Play's overlay picker opens on the saved overlay (detailed, bottom right, 125%).
    expect(html).toContain('LARP_OVERLAY=detailed');
    expect(html).toContain('LARP_OVERLAY_POS=bottom-right');
    expect(html).toContain('LARP_OVERLAY_SCALE=125');
  });

  it('a saved DLSS profile restored on an AMD card is switched to FSR, like any other change', async () => {
    const store = memoryStorage();
    saveDeckChoices({ ...custom, profile: { ...custom.profile, upscalerMode: 'dlss_sr' } }, store);
    vi.stubGlobal('window', {
      matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
      localStorage: store,
    });
    const { App } = await import('../src/App');
    const html = renderToStaticMarkup(createElement(App));
    // The active-upscaler line names exactly what a launch would send.
    expect(html).toContain('LARP_UPSCALER=fsr');
    expect(html).not.toContain('LARP_UPSCALER=dlss');
  });

  it('a write that the storage refuses does not throw', () => {
    expect(() => saveDeckChoices(custom, { getItem: () => null, setItem: () => { throw new Error('full'); } })).not.toThrow();
  });
});

describe('All Settings has an editor for every setting sent at launch', () => {
  const html = renderToStaticMarkup(
    createElement(ProfilesPanel, {
      activeProfile: { ...custom.profile },
      hardwareTier: 'nvidia-rtx',
      overrides: {},
      overlay: OVERLAY_DEFAULTS,
      onChangeOverlay: () => {},
      onChangeOverrides: () => {},
      onSelectHardwareTier: () => {},
      onChangeProfile: () => {},
      onRevertStock: () => {},
      onCacheReset: () => {},
      cacheResetMessage: null,
    })
  );

  it('target FPS: 1 to 1000, showing the current value', () => {
    const input = html.match(/<input[^>]*aria-label="Target FPS"[^>]*>/)?.[0] ?? '';
    expect(input).toMatch(/min="1"/);
    expect(input).toMatch(/max="1000"/);
    expect(input).toMatch(/value="75"/);
  });

  it('sub-render workers: 5 to 8, showing the current value', () => {
    const input = html.match(/<input[^>]*aria-label="Sub-render workers"[^>]*>/)?.[0] ?? '';
    expect(input).toMatch(/min="5"/);
    expect(input).toMatch(/max="8"/);
    expect(input).toMatch(/value="7"/);
  });

  it('compile workers: the full 1 to 24 the Runtime takes', () => {
    const input = html.match(/<input[^>]*aria-label="Compile workers"[^>]*>/)?.[0] ?? '';
    expect(input).toMatch(/min="1"/);
    expect(input).toMatch(/max="24"/);
    expect(input).toMatch(/value="10"/);
  });

  it('commit reserve: the full 1 to 32 GB the Runtime takes', () => {
    const input = html.match(/<input[^>]*aria-label="Commit reserve"[^>]*>/)?.[0] ?? '';
    expect(input).toMatch(/min="1"/);
    expect(input).toMatch(/max="32"/);
    expect(input).toMatch(/value="12"/);
  });
});
