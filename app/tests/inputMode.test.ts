import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import inputModeFixture from './fixtures/ipc/InputModeState.json';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { readInputMode, writeInputMode } from '../src/services/tauriBridge';
import {
  DECK_CHOICES_STORAGE_KEY,
  extractLegacyInputMode,
  loadDeckChoices,
  restoreDeckChoices,
  saveDeckChoices,
} from '../src/contracts/deckChoices';
import {
  INPUT_MODE_DEFAULT,
  INPUT_MODE_OPTIONS,
  LAUNCHER_EXTRAS,
  RUNTIME_WIRED_CATALOG_IDS,
  inputModeLabel,
  parseInputModeLabel,
} from '../src/contracts/launch';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
import { STOCK_PROFILES } from '../src/contracts/telemetry';

function memoryStorage(seed: Record<string, string> = {}) {
  const data = new Map(Object.entries(seed));
  return {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
    data,
  };
}

describe('Input Mode contract and legacy migration', () => {
  it('marks input-mode as wired to the Runtime and updates LAUNCHER_EXTRAS to per-user Keymap', () => {
    expect(RUNTIME_WIRED_CATALOG_IDS).toContain('input-mode');
    const mnkExtra = LAUNCHER_EXTRAS.find((line) => line.startsWith('LARP_MNK_BINDINGS='));
    expect(mnkExtra).toBeDefined();
    expect(mnkExtra).toMatch(/state folder|per-user/i);
    expect(mnkExtra).not.toMatch(/next to nohitch-runtime\.exe/i);
  });

  it('offers the three real Runtime options and maps labels to canonical tokens', () => {
    expect(INPUT_MODE_DEFAULT).toBe('auto');
    expect(INPUT_MODE_OPTIONS).toEqual([
      { value: 'auto', label: 'Auto' },
      { value: 'controller', label: 'Controller Only' },
      { value: 'kbm', label: 'Keyboard & Mouse Only' },
    ]);
    expect(inputModeLabel('auto')).toBe('Auto');
    expect(inputModeLabel('controller')).toBe('Controller Only');
    expect(inputModeLabel('kbm')).toBe('Keyboard & Mouse Only');
    expect(parseInputModeLabel('Auto')).toBe('auto');
    expect(parseInputModeLabel('Controller Only')).toBe('controller');
    expect(parseInputModeLabel('Keyboard & Mouse Only')).toBe('kbm');
    expect(parseInputModeLabel('Controller Priority')).toBe('auto');
  });

  it('migrates all three legacy input-mode values in nohitch.deck-choices.v1 to auto and drops input-mode from Deck storage', () => {
    for (const legacy of ['Auto (KBM + Gamepad)', 'Controller Priority', 'Raw Mouse Priority']) {
      const saved = {
        version: 1,
        hardwareTier: 'nvidia-rtx',
        profile: { ...STOCK_PROFILES[1] },
        overrides: { 'input-mode': legacy, 'upscaler-quality': 'Balanced' },
        touched: [],
        hardwareFingerprint: null,
      };
      const store = memoryStorage({ [DECK_CHOICES_STORAGE_KEY]: JSON.stringify(saved) });

      expect(extractLegacyInputMode(store)).toEqual({
        legacyValue: legacy,
        migratedMode: 'auto',
      });

      const restored = loadDeckChoices(store)!;
      expect(restored.overrides['input-mode']).toBeUndefined();
      expect(restored.overrides['upscaler-quality']).toBe('Balanced');
      expect(restored.overlay).toEqual(OVERLAY_DEFAULTS);

      // Once saved back, the legacy key is gone so migration never fires again.
      saveDeckChoices(restored, store);
      expect(extractLegacyInputMode(store)).toBeNull();
    }

    // Even direct restoreDeckChoices strips input-mode so Keymap remains the single owner.
    const direct = restoreDeckChoices({
      version: 1,
      hardwareTier: 'nvidia-rtx',
      profile: { ...STOCK_PROFILES[1] },
      overrides: { 'input-mode': 'Controller Only' },
      touched: [],
      hardwareFingerprint: null,
    })!;
    expect(direct.overrides['input-mode']).toBeUndefined();
  });

  it('renders the Input Mode row in ProfilesPanel with the three real options and Keymap wiring label', () => {
    const html = renderToStaticMarkup(
      createElement(ProfilesPanel, {
        activeProfile: { ...STOCK_PROFILES[1] },
        hardwareTier: 'nvidia-rtx',
        overrides: {},
        inputMode: 'controller',
        onChangeInputMode: () => {},
        onChangeOverrides: () => {},
        onSelectHardwareTier: () => {},
        onChangeProfile: () => {},
        onRevertStock: () => {},
        onCacheReset: () => {},
        cacheResetMessage: null,
      })
    );
    expect(html).toContain('Auto');
    expect(html).toContain('Controller Only');
    expect(html).toContain('Keyboard &amp; Mouse Only');
    expect(html).not.toContain('Controller Priority');
    expect(html).not.toContain('Raw Mouse Priority');
    expect(html).not.toContain('Auto (KBM + Gamepad)');
    expect(html).toContain('InputMode');
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('reads and writes Input Mode through the Tauri desktop bridge with the exact backend shape', async () => {
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'read_input_mode') return inputModeFixture;
      if (cmd === 'write_input_mode') return { ...inputModeFixture, mode: String(args?.mode ?? 'auto'), error: null };
      throw new Error(`unexpected cmd ${cmd}`);
    });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });

    const initial = await readInputMode();
    expect(invoke).toHaveBeenCalledWith('read_input_mode');
    expect(initial?.mode).toBe('auto');

    const updated = await writeInputMode('controller');
    expect(invoke).toHaveBeenCalledWith('write_input_mode', { mode: 'controller' });
    expect(updated?.mode).toBe('controller');
  });
});
