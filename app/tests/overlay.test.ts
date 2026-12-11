import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import cases from './fixtures/overlay-env-cases.json';
import launcher from '../src-tauri/src/launcher.rs?raw';
import overlaySource from '../src/contracts/overlay.ts?raw';import { OverlayPreview, OverlayQuickPicker, OverlaySection } from '../src/components/OverlaySection';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import {
  OVERLAY_DEFAULTS,
  OVERLAY_ITEMS,
  OVERLAY_ITEM_IDS,
  OVERLAY_POSITIONS,
  OVERLAY_SCALES,
  OVERLAY_VARS,
  fpsTone,
  overlayLaunchLines,
  overlayLevelValue,
  overlayPreviewLines,
  overlayPreviewZoom,
  planOverlayEnv,
  toggleOverlayItem,
  type OverlayChoice,
} from '../src/contracts/overlay';
import { OVERLAY_STRINGS, overlayText } from '../src/strings/overlay';
import { buildRuntimeLaunchRequest } from '../src/contracts/launch';
import { DECK_CHOICES_STORAGE_KEY, loadDeckChoices, restoreDeckChoices, saveDeckChoices } from '../src/contracts/deckChoices';
import { STOCK_PROFILES, type TuningProfile } from '../src/contracts/telemetry';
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

  it("Detailed: every value in the Runtime's own format (hud.rs panel), sample figures at target 60", () => {
    const lines = overlayPreviewLines(choice({ level: 'detailed' }), 60);
    const v = Object.fromEntries(lines.map((l) => [l.id, l.sub ? `${l.value} | ${l.sub}` : l.value]));
    expect(v).toEqual({
      fps: '60',
      frametime: '16.7 ms',
      low1: '53 fps · 10 s',
      shaders: '312 left · 46/s',
      graph: '',
      cpu: 'prep 4.2 · wait 2.5 ms',
      gpu: '13.7 ms · 82%',
      draws: '4812 per frame',
      pipelines: '1204 made · 0 wait · 0 drop',
      stall: '41 ms · shader wait · 12 s ago',
      vram: '6.2 / 9.8 GB',
      upscaler: 'DLSS K · Quality | 1707x960 → 2560x1440',
      framegen: 'off',
      cost: '0.08 ms · GPU 0.05',
    });
  });

  it("colours as the Runtime does: the 1% low by the FPS rule, shader building and the last stall amber", () => {
    const tone = Object.fromEntries(overlayPreviewLines(choice({ level: 'detailed' }), 60).map((l) => [l.id, l.tone]));
    expect(tone.fps).toBe('good');
    expect(tone.low1).toBe('warn');
    expect(tone.shaders).toBe('warn');
    expect(tone.stall).toBe('warn');
  });

  it('with frame generation, its own line names it; the base rate sits under FPS only when that line is not drawn', () => {
    const detailed = overlayPreviewLines(choice({ level: 'detailed' }), 60, { frameGen: true });
    expect(detailed.find((l) => l.id === 'framegen')!.value).toBe('DLSS · 30 → 60 fps');
    expect(detailed.find((l) => l.id === 'fps')!.value).toBe('60');
    expect(overlayPreviewLines(choice({ level: 'simple' }), 60, { frameGen: true })[0].value).toBe('60 · 30 base ×2 FG');
  });

  it('the upscaler sizes are drawn on a row of their own, as in game', () => {
    const html = renderToStaticMarkup(createElement(OverlayPreview, { choice: choice({ level: 'detailed' }), targetFps: 60 }));
    expect(html).toMatch(/<div class="kd-ov-line kd-ov-sub"><span class="kd-ov-value">1707x960 → 2560x1440<\/span><\/div>/);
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

describe('All settings: the preview follows frame generation', () => {
  const panel = (profile: TuningProfile) =>
    text(
      renderToStaticMarkup(
        createElement(ProfilesPanel, {
          activeProfile: profile,
          hardwareTier: 'nvidia-rtx',
          overrides: {},
          overlay: choice({ level: 'fps' }),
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

  it('with LARP_FRAME_GENERATION=2x sent, the FPS line shows the base FPS too', () => {
    const fg: TuningProfile = { ...STOCK_PROFILES[1], upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 120 };
    const shown = panel(fg);
    expect(shown).toContain('LARP_FRAME_GENERATION=2x');
    expect(shown).toContain('120 · 60 base ×2 FG');
  });

  it('without frame generation, the FPS line is one number', () => {
    const plain: TuningProfile = { ...STOCK_PROFILES[1], upscalerMode: 'dlss_sr', presentMode: 'tearing_vrr', targetFps: 120 };
    const shown = panel(plain);
    expect(shown).not.toContain('LARP_FRAME_GENERATION=');
    expect(shown).not.toContain('base ×2 FG');
  });
});

describe('Custom: the last ticked line cannot be unticked', () => {
  const custom = (items: OverlayChoice['items']) => choice({ level: 'custom', items });
  const boxes = (c: OverlayChoice) =>
    renderToStaticMarkup(createElement(OverlaySection, { choice: c, targetFps: 60, onChange: () => {} })).match(
      /<input[^>]*type="checkbox"[^>]*>/g
    )!;

  it('the one ticked box is disabled, and says why', () => {
    const html = renderToStaticMarkup(createElement(OverlaySection, { choice: custom(['vram']), targetFps: 60, onChange: () => {} }));
    const all = boxes(custom(['vram']));
    const vram = all[OVERLAY_ITEM_IDS.indexOf('vram')];
    expect(vram).toContain('checked=""');
    expect(vram).toContain('disabled=""');
    // The reason is tied to the box for screen readers.
    const describedBy = /aria-describedby="([^"]+)"/.exec(vram)?.[1];
    expect(describedBy).toBeTruthy();
    const reason = new RegExp(`id="${describedBy}"[^>]*>([^<]*)<`).exec(html)?.[1];
    expect(reason).toBe(overlayText('overlay.itemsHint'));
    // Every other box stays usable.
    expect(all.filter((b) => b.includes('disabled=""'))).toHaveLength(1);
  });

  it('with two ticked, both can be unticked', () => {
    expect(boxes(custom(['fps', 'vram'])).filter((b) => b.includes('disabled=""'))).toHaveLength(0);
  });

  it('unticking the last line changes nothing; ticking and unticking others keeps the Runtime order', () => {
    const one = custom(['vram']);
    expect(toggleOverlayItem(one, 'vram')).toBe(one);
    expect(toggleOverlayItem(one, 'fps').items).toEqual(['fps', 'vram']);
    expect(toggleOverlayItem(custom(['fps', 'vram']), 'fps').items).toEqual(['vram']);
  });
});

describe('the Deck text for the overlay lives in strings/overlay.ts', () => {
  const strings = OVERLAY_STRINGS as Record<string, string>;
  /** Swaps a string for the length of `run`, as a translation would. */
  const withText = (key: string, value: string, run: () => void) => {
    const was = strings[key];
    strings[key] = value;
    try {
      run();
    } finally {
      strings[key] = was;
    }
  };

  it('every Custom line has its name there as overlay.item.<id>, and the contract carries no Deck text', () => {
    for (const id of OVERLAY_ITEM_IDS) expect(typeof strings[`overlay.item.${id}`]).toBe('string');
    expect(strings['overlay.item.shaders.onlyWhile']).toBe('shown only while shaders build');
    for (const item of OVERLAY_ITEMS) {
      expect(Object.keys(item).sort()).toEqual(item.id === 'shaders' ? ['id', 'label', 'onlyWhile'] : ['id', 'label']);
      if (item.onlyWhile !== undefined) expect(item.onlyWhile).toBe(true);
    }
  });

  it('the tick list and the preview note show the text from the strings file', () => {
    withText('overlay.item.vram', 'VRAM (translated)', () =>
      withText('overlay.item.shaders.onlyWhile', 'only while building (translated)', () => {
        const html = renderToStaticMarkup(
          createElement(OverlaySection, { choice: choice({ level: 'custom', items: ['shaders', 'vram'] }), targetFps: 60, onChange: () => {} })
        );
        expect(text(html)).toContain('VRAM (translated)');
        expect(text(html)).not.toContain('Video memory used and budget');
        expect(text(html)).toContain('only while building (translated)');
      })
    );
  });

  it("'Sent at launch' fills {vars} with the values, so a translation can move them", () => {
    withText('overlay.sent', '{vars} ← sent at launch', () => {
      const t = text(
        renderToStaticMarkup(
          createElement(OverlayQuickPicker, { choice: choice({ level: 'detailed' }), onChange: () => {}, onOpenAll: () => {} })
        )
      );
      expect(t).toContain('LARP_OVERLAY=detailed ← sent at launch');
    });
  });
});

describe('the overlay section reads well with a screen reader', () => {
  const html = (c: OverlayChoice) =>
    renderToStaticMarkup(createElement(OverlaySection, { choice: c, targetFps: 60, onChange: () => {} }));

  it('the preview screen is a labelled group', () => {
    const screen = /<div[^>]*class="kd-ov-screen"[^>]*>/.exec(html(choice({ level: 'simple' })))![0];
    expect(screen).toContain('role="group"');
    expect(screen).toContain(`aria-label="${overlayText('overlay.preview')}"`);
  });

  it('"shown only while shaders build" is real text tied to the line, not a tooltip only', () => {
    const out = html(choice({ level: 'simple' }));
    const line = /<div[^>]*class="kd-ov-line[^"]*"[^>]*>\s*<span class="kd-ov-label">Building shaders</.exec(out)![0];
    const describedBy = /aria-describedby="([^"]+)"/.exec(line)?.[1];
    expect(describedBy).toBeTruthy();
    const note = new RegExp(`id="${describedBy}"[^>]*>([^<]*)<`).exec(out)?.[1] ?? '';
    expect(note).toContain(overlayText('overlay.item.shaders.onlyWhile'));
    // The note is not hidden from sight.
    expect(new RegExp(`<[^>]*id="${describedBy}"[^>]*>`).exec(out)![0]).not.toMatch(/hidden|sr-only/);
  });
});

describe('the LARP_OVERLAY* contract block (what the Deck sends, what the Runtime does with it)', () => {
  const start = overlaySource.indexOf('LARP_OVERLAY* ENV CONTRACT');
  const end = overlaySource.indexOf('END OF LARP_OVERLAY* ENV CONTRACT');
  const block = start >= 0 && end > start ? overlaySource.slice(start, end).replace(/\r\n/g, '\n') : '';

  it('exists in contracts/overlay.ts', () => {
    expect(block.length).toBeGreaterThan(0);
  });

  it('gives the LARP_OVERLAY grammar with every item id, in the Runtime order', () => {
    expect(block).toContain('LARP_OVERLAY       = "off" | "fps" | "simple" | "detailed" | "custom:" ITEMS');
    expect(block).toContain('ITEMS              = ITEM *( "," ITEM )');
    const ids = /ITEM\s+= (.+)/.exec(block)![1].match(/"([a-z0-9]+)"/g)!.map((q) => q.slice(1, -1));
    expect(ids).toEqual([...OVERLAY_ITEM_IDS]);
    for (const rule of ['no spaces', 'lower case', 'each id at most once', 'in the order of ITEM']) expect(block).toContain(rule);
  });

  it('lists the corners and sizes the launch sends, and gives LARP_OVERLAY_KEYS in the Runtime format, never sent', () => {
    expect(block).toContain(`LARP_OVERLAY_POS   = ${OVERLAY_POSITIONS.map((p) => `"${p}"`).join(' | ')}`);
    expect(block).toContain(`LARP_OVERLAY_SCALE = ${OVERLAY_SCALES.map((s) => `"${s}"`).join(' | ')}`);
    expect(block).toContain('LARP_OVERLAY_KEYS = <toggle>,<cycle>');
    expect(block).toContain('default: rshift+f12,rshift+f11');
    expect(block).toMatch(/The Deck never sends LARP_OVERLAY_KEYS and never removes it/);
    expect(block).not.toMatch(/format to be set by the Runtime/);
  });

  it('is a description, not a copy the Runtime keeps word for word', () => {
    expect(block).not.toMatch(/word for word/);
  });

  it('says the Deck sends a strict subset, and names the looser forms the Runtime also accepts', () => {
    expect(block).toMatch(/strict subset/);
    expect(block).toMatch(/lower case, comma-separated, in the Runtime item order, no spaces/);
    for (const loose of ['any case', 'spaces', '0, false and none', '1, on and true', '150%', 'topleft', 'top_left']) {
      expect(block, loose).toContain(loose);
    }
  });

  it('states the forward-compatible rule for an unknown id inside custom:', () => {
    expect(block).toMatch(/an unknown id inside custom: is skipped with one warning in the Runtime log, and the other ids are kept/i);
    expect(block).not.toMatch(/Proposed for the Runtime/);
  });

  it('says a value of spaces only counts as unset, as the Runtime reads it', () => {
    expect(block).toMatch(/unset, empty or spaces only/);
  });

  it('states the defaults, which the Deck never sends', () => {
    expect(block).toContain(`LARP_OVERLAY default: ${OVERLAY_DEFAULTS.level}`);
    expect(block).toContain(`LARP_OVERLAY_POS default: ${OVERLAY_DEFAULTS.position}`);
    expect(block).toContain(`LARP_OVERLAY_SCALE default: ${OVERLAY_DEFAULTS.scale}`);
  });

  it('names the hotkeys and the F11 cycle as the Runtime runs it: Custom joins when it was the start level', () => {
    expect(block).toContain('Right Shift+F12');
    expect(block).toContain('Right Shift+F11');
    expect(block).toContain('Off -> FPS -> Simple -> Detailed -> Off');
    expect(block).toContain('Off -> FPS -> Simple -> Detailed -> Custom -> Off');
    expect(block).toMatch(/Custom is in the cycle only when it was the start level/);
    expect(block).not.toMatch(/start level only/);
  });

  it('says what F12 does at Off: the last level that was not Off, FPS only after an Off start with nothing picked', () => {
    expect(block).toMatch(/At Off, Right Shift\+F12 brings back the last level that was not Off/);
    expect(block).toMatch(/FPS only when the game started Off and no level was picked since/);
    expect(block).not.toMatch(/At Off it shows FPS/);
  });
});

describe('the Deck says what F11 does from Custom (the Runtime keeps Custom in the cycle)', () => {
  it('the Custom level hint names the cycle with Custom in it', () => {
    expect(overlayText('overlay.levelHint.custom')).toContain(
      'Right Shift + F11 then steps Off, FPS, Simple, Detailed, Custom'
    );
  });
});

describe('the preview size follows the Runtime, which draws whole pixels only (hud.rs pixel_size)', () => {
  const zoomOf = (scale: OverlayChoice['scale']) => {
    const html = renderToStaticMarkup(
      createElement(OverlayPreview, { choice: choice({ level: 'simple', scale }), targetFps: 60 })
    );
    return Number(/class="kd-ov-panel" style="transform:scale\(([\d.]+)\)"/.exec(html)?.[1]);
  };

  it('draws 125 as 150, and every other size as itself (auto at 100)', () => {
    expect(overlayPreviewZoom('auto')).toBe(1);
    expect(overlayPreviewZoom('100')).toBe(1);
    expect(overlayPreviewZoom('125')).toBe(1.5);
    expect(overlayPreviewZoom('150')).toBe(1.5);
    expect(overlayPreviewZoom('200')).toBe(2);
  });

  it('the rendered preview panel is scaled the same way', () => {
    expect(zoomOf('100')).toBe(1);
    expect(zoomOf('125')).toBe(1.5);
    expect(zoomOf('150')).toBe(1.5);
    expect(zoomOf('200')).toBe(2);
  });

  it('the size hint says 125% is drawn as 150%', () => {
    expect(overlayText('overlay.sizeHint')).toContain('125% is drawn as 150%');
    const t = text(renderToStaticMarkup(createElement(OverlaySection, { choice: OVERLAY_DEFAULTS, targetFps: 60, onChange: () => {} })));
    expect(t).toContain('125% is drawn as 150%');
  });
});

describe('a size the Runtime does not take', () => {
  it('the warning lists every size, auto included (Deck and launcher.rs)', () => {
    const w = planOverlayEnv(choice({ scale: '300' as never })).warnings;
    expect(w).toHaveLength(1);
    expect(w[0]).toContain('(auto, 100, 125, 150 or 200)');
    expect(launcher).toContain('Overlay size {scale} is not one the Runtime takes (auto, 100, 125, 150 or 200)');
  });
});
