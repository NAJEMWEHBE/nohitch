import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import cases from './fixtures/overlay-env-cases.json';
import launcher from '../src-tauri/src/launcher.rs?raw';
import { OverlayPreview, OverlaySection } from '../src/components/OverlaySection';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import {
  OVERLAY_DEFAULTS,
  OVERLAY_ITEMS,
  OVERLAY_ITEM_IDS,
  OVERLAY_VARS,
  fpsTone,
  overlayLaunchLines,
  overlayLevelValue,
  overlayPreviewLines,
  planOverlayEnv,
  type OverlayChoice,
} from '../src/contracts/overlay';
import { buildRuntimeLaunchRequest } from '../src/contracts/launch';
import { DECK_CHOICES_STORAGE_KEY, loadDeckChoices, restoreDeckChoices, saveDeckChoices } from '../src/contracts/deckChoices';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { launchRuntime } from '../src/services/tauriBridge';

const TITLE = 'D:\\Titles\\title.exe';
const choice = (over: Partial<OverlayChoice>): OverlayChoice => ({ ...OVERLAY_DEFAULTS, ...over });
const text = (html: string) =>
  html
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#x27;/g, "'")
    .replace(/&amp;/g, '&')
    .replace(/\s+/g, ' ');

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('overlay choice -> LARP_OVERLAY* (shared cases with the Rust launcher)', () => {
  for (const c of cases.cases) {
    it(c.name, () => {
      const user = c.userSet as Record<string, string>;
      const plan = planOverlayEnv(c.overlay as OverlayChoice | null, (k) => user[k]);
      expect(plan.set).toEqual(c.env);
      expect(plan.warnings).toHaveLength(c.warnings.length);
      for (const w of c.warnings) {
        expect(plan.warnings.filter((x) => x.includes(w)), `${w} in ${plan.warnings.join(' | ')}`).toHaveLength(1);
      }
    });
  }
});

describe('level and items -> the LARP_OVERLAY value', () => {
  it('names each level the way the Runtime reads it', () => {
    expect(overlayLevelValue(choice({ level: 'off' }))).toBe('off');
    expect(overlayLevelValue(choice({ level: 'fps' }))).toBe('fps');
    expect(overlayLevelValue(choice({ level: 'simple' }))).toBe('simple');
    expect(overlayLevelValue(choice({ level: 'detailed' }))).toBe('detailed');
  });

  it('lists custom items in the Runtime order, whatever order they were ticked in', () => {
    expect(overlayLevelValue(choice({ level: 'custom', items: ['stall', 'fps', 'graph'] }))).toBe('custom:fps,graph,stall');
    expect(overlayLevelValue(choice({ level: 'custom', items: [...OVERLAY_ITEM_IDS].reverse() }))).toBe(
      `custom:${OVERLAY_ITEM_IDS.join(',')}`
    );
  });

  it('keeps the item ids stable: these are the names the Runtime parses', () => {
    expect(OVERLAY_ITEM_IDS).toEqual([
      'fps', 'frametime', 'low1', 'shaders', 'graph', 'cpu', 'gpu', 'draws', 'pipelines', 'stall', 'vram', 'upscaler', 'framegen', 'cost',
    ]);
    expect(OVERLAY_ITEMS.map((i) => i.id)).toEqual(OVERLAY_ITEM_IDS);
  });
});

describe('the Runtime defaults send nothing', () => {
  it('default level, corner, size and keys add no variable', () => {
    expect(OVERLAY_DEFAULTS).toMatchObject({ level: 'fps', position: 'top-left', scale: 'auto' });
    expect(planOverlayEnv(OVERLAY_DEFAULTS)).toEqual({ set: [], warnings: [] });
    expect(overlayLaunchLines(OVERLAY_DEFAULTS)).toEqual([]);
  });

  it('never sends the hotkeys: the Runtime keeps its own (Right Shift + F12 / F11)', () => {
    for (const level of ['off', 'fps', 'simple', 'detailed', 'custom'] as const) {
      const plan = planOverlayEnv(choice({ level, items: ['fps'], position: 'bottom-right', scale: '200' }));
      expect(plan.set.map(([k]) => k)).not.toContain('LARP_OVERLAY_KEYS');
    }
  });
});

describe('FPS colour', () => {
  it('is green at or above target, amber below, red under half', () => {
    expect(fpsTone(60, 60)).toBe('good');
    expect(fpsTone(144, 60)).toBe('good');
    expect(fpsTone(59.9, 60)).toBe('warn');
    expect(fpsTone(30, 60)).toBe('warn');
    expect(fpsTone(29.9, 60)).toBe('bad');
  });
});

describe('the live preview shows the right lines per level', () => {
  const ids = (c: OverlayChoice) => overlayPreviewLines(c, 120).map((l) => l.id);

  it('FPS: one number', () => {
    expect(ids(choice({ level: 'fps' }))).toEqual(['fps']);
  });

  it('Simple: FPS, frame time, 1% low and shader building', () => {
    expect(ids(choice({ level: 'simple' }))).toEqual(['fps', 'frametime', 'low1', 'shaders']);
  });

  it('Detailed: every item, in order', () => {
    expect(ids(choice({ level: 'detailed' }))).toEqual([...OVERLAY_ITEM_IDS]);
  });

  it('Custom: the ticked items, in the Runtime order', () => {
    expect(ids(choice({ level: 'custom', items: ['vram', 'fps', 'gpu'] }))).toEqual(['fps', 'gpu', 'vram']);
  });

  it('Off: nothing drawn', () => {
    expect(ids(choice({ level: 'off' }))).toEqual([]);
  });

  it('uses the contract labels and colours the FPS line by the target', () => {
    const lines = overlayPreviewLines(choice({ level: 'simple' }), 120);
    expect(lines.map((l) => l.label)).toEqual(['FPS', 'Frame time', '1% low', 'Building shaders']);
    expect(lines[0].tone).toBe('good');
    expect(lines[3].value).toMatch(/^\d+ left · \d+\/s$/);
  });

  it('with frame generation on, the FPS line shows the shown and the base FPS', () => {
    expect(overlayPreviewLines(choice({ level: 'fps' }), 144, { frameGen: true })[0].value).toBe('144 · 72 base ×2 FG');
    expect(overlayPreviewLines(choice({ level: 'fps' }), 144)[0].value).toBe('144');
  });

  it('draws the panel, labelled as a preview with sample figures, in the chosen corner', () => {
    const html = renderToStaticMarkup(
      createElement(OverlayPreview, { choice: choice({ level: 'simple', position: 'bottom-right' }), targetFps: 60 })
    );
    expect(text(html)).toMatch(/Preview · sample figures/);
    expect(html).toContain('data-corner="bottom-right"');
    const order = ['FPS', 'Frame time', '1% low', 'Building shaders'].map((l) => text(html).indexOf(l));
    expect(order.every((i) => i >= 0)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    expect(text(html)).not.toContain('Video memory');
  });

  it('says the overlay is off instead of drawing an empty panel', () => {
    const html = renderToStaticMarkup(createElement(OverlayPreview, { choice: choice({ level: 'off' }), targetFps: 60 }));
    expect(text(html)).toMatch(/Overlay off/);
  });
});

describe('the Performance overlay section', () => {
  const section = (c: OverlayChoice) =>
    renderToStaticMarkup(createElement(OverlaySection, { choice: c, targetFps: 60, onChange: () => {} }));

  it('shows the level, corner, size and the hotkeys in plain words', () => {
    const t = text(section(OVERLAY_DEFAULTS));
    expect(t).toContain('Performance overlay');
    for (const l of ['Off', 'FPS', 'Simple', 'Detailed', 'Custom']) expect(t).toContain(l);
    for (const l of ['Top left', 'Top right', 'Bottom left', 'Bottom right']) expect(t).toContain(l);
    for (const l of ['Auto', '100%', '125%', '150%', '200%']) expect(t).toContain(l);
    expect(t).toContain('Right Shift + F12: show or hide · Right Shift + F11: next level');
  });

  it('shows the tick list only for Custom, one box per item, ticked as chosen', () => {
    expect(section(choice({ level: 'detailed' }))).not.toContain('type="checkbox"');
    const html = section(choice({ level: 'custom', items: ['fps', 'vram'] }));
    expect(html.match(/type="checkbox"/g)).toHaveLength(OVERLAY_ITEM_IDS.length);
    expect(html.match(/checked=""/g)).toHaveLength(2);
  });
});

describe('overlay choices survive a reload', () => {
  const memory = () => {
    const data = new Map<string, string>();
    return { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => void data.set(k, v), data };
  };
  const base = {
    version: 1 as const,
    hardwareTier: 'nvidia-rtx' as const,
    profile: { ...STOCK_PROFILES[1] },
    overrides: {},
    touched: [],
    hardwareFingerprint: null,
  };

  it('round-trips a custom overlay through storage', () => {
    const store = memory();
    const saved = { ...base, overlay: choice({ level: 'custom', items: ['fps', 'gpu', 'vram'], position: 'bottom-left', scale: '150' }) };
    saveDeckChoices(saved, store);
    expect(loadDeckChoices(store)).toEqual(saved);
  });

  it('a save from before the overlay loads with the Runtime defaults', () => {
    const store = memory();
    store.setItem(DECK_CHOICES_STORAGE_KEY, JSON.stringify(base));
    expect(loadDeckChoices(store)?.overlay).toEqual(OVERLAY_DEFAULTS);
  });

  it('pulls a hand-edited overlay back to values the Runtime takes', () => {
    const out = restoreDeckChoices({
      ...base,
      overlay: { level: 'huge', items: ['fps', 'temperature', 'fps', 7], position: 'middle', scale: 300 },
    });
    expect(out?.overlay).toEqual({ ...OVERLAY_DEFAULTS, items: ['fps'] });
    const empty = restoreDeckChoices({ ...base, overlay: { level: 'custom', items: [] } });
    expect(empty?.overlay.level).toBe('custom');
    expect(empty?.overlay.items).toEqual(OVERLAY_DEFAULTS.items);
  });
});

describe('the launch carries the overlay lines', () => {
  const detailed = choice({ level: 'detailed', position: 'top-right' });

  it('the launch request sends the choice to the backend', async () => {
    const req = buildRuntimeLaunchRequest(STOCK_PROFILES[1], TITLE, true, {}, detailed);
    expect(req.settings.overlay).toEqual(detailed);
    const invoke = vi.fn().mockResolvedValue({ running: true, pid: 7, exit_code: null, log_tail: [], log_path: 'x' });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
    await launchRuntime(req);
    expect(invoke).toHaveBeenCalledWith('launch_runtime', { titleExe: TITLE, settings: expect.objectContaining({ overlay: detailed }) });
  });

  it('the launch preview in All settings lists the lines a launch sends', () => {
    const panel = (overlay: OverlayChoice) =>
      text(
        renderToStaticMarkup(
          createElement(ProfilesPanel, {
            activeProfile: { ...STOCK_PROFILES[1] },
            hardwareTier: 'nvidia-rtx',
            overrides: {},
            overlay,
            onChangeOverlay: () => {},
            onChangeOverrides: () => {},
            onSelectHardwareTier: () => {},
            onChangeProfile: () => {},
            onRevertStock: () => {},
            onCacheReset: () => {},
            cacheResetMessage: null,
          })
        )
      );
    const shown = panel(detailed);
    expect(shown).toContain('LARP_OVERLAY=detailed');
    expect(shown).toContain('LARP_OVERLAY_POS=top-right');
    expect(shown).not.toContain('LARP_OVERLAY_SCALE=');
    expect(panel(OVERLAY_DEFAULTS)).not.toMatch(/LARP_OVERLAY(_POS|_SCALE)?=/);
  });

  it('build_launch_plan pushes the overlay variables, skipping any the user set', () => {
    const plan = launcher.slice(launcher.indexOf('pub fn build_launch_plan('), launcher.indexOf('Ok(LaunchPlan {'));
    expect(plan).toMatch(/overlay_env\(settings\.overlay\.as_ref\(\), std::env::var_os\)/);
    expect(plan).toMatch(/env\.extend\(overlay\.set\)/);
    for (const v of OVERLAY_VARS) expect(launcher).toContain(`"${v}"`);
  });
});
