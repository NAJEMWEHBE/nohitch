/**
 * App's own wiring of the overlay: what it saves, what it sends at launch, and what Revert all
 * resets. The repo has no DOM test library, so App runs here as a plain function: React's hooks
 * are swapped for a small slot store (state kept across renders by call order), effects are
 * collected (again only when a listed dep changed, as in React) and run by hand, and the
 * returned element tree is searched for the controls App
 * wires (child components are not rendered; only their props are read).
 */
import type { ReactElement, ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { OverlayQuickPicker } from '../src/components/OverlaySection';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import {
  DECK_CHOICES_STORAGE_KEY,
  choicesToSave,
  openingOverlay,
  revertedChoices,
  saveDeckChoices,
  type DeckChoices,
} from '../src/contracts/deckChoices';
import { deckLaunchRequest, launchSettingsFor } from '../src/contracts/launch';
import { OVERLAY_DEFAULTS, planOverlayEnv, type OverlayChoice } from '../src/contracts/overlay';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { launchRuntime } from '../src/services/tauriBridge';

const hooks = vi.hoisted(() => ({
  slots: [] as Array<{ v: unknown }>,
  next: 0,
  effects: [] as Array<() => unknown>,
}));

vi.mock('react', async (importOriginal) => {
  const React = await importOriginal<typeof import('react')>();
  const contextDefaults = new WeakMap<object, unknown>();
  const slot = (init: () => unknown) => {
    const k = hooks.next++;
    if (!hooks.slots[k]) hooks.slots[k] = { v: init() };
    return hooks.slots[k];
  };
  return {
    ...React,
    createContext: <T,>(defaultValue: T) => {
      const ctx = React.createContext(defaultValue);
      contextDefaults.set(ctx as unknown as object, defaultValue);
      return ctx;
    },
    useContext: <T,>(ctx: import('react').Context<T>): T =>
      contextDefaults.get(ctx as unknown as object) as T,
    useState: (init: unknown) => {
      const s = slot(() => (typeof init === 'function' ? (init as () => unknown)() : init));
      const set = (next: unknown) => {
        s.v = typeof next === 'function' ? (next as (v: unknown) => unknown)(s.v) : next;
      };
      return [s.v, set];
    },
    useRef: (init: unknown) => slot(() => ({ current: init })).v,
    useMemo: (fn: () => unknown) => fn(),
    useCallback: (fn: unknown) => fn,
    // As React does: an effect runs after the first render, then again only when one of its
    // listed deps changed (Object.is); with no list it runs after every render. The deps kept
    // are the last render's, so a dep left out of the list never re-runs the effect.
    useEffect: (fn: () => unknown, deps?: readonly unknown[]) => {
      const s = slot(() => undefined) as { v: unknown; deps?: readonly unknown[] };
      const first = !('deps' in s);
      const changed =
        first || !deps || !s.deps || deps.length !== s.deps.length || deps.some((d, i) => !Object.is(d, s.deps![i]));
      s.deps = deps;
      if (changed) hooks.effects.push(fn);
    },
  };
});

vi.mock('../src/services/tauriBridge', async (importOriginal) => {
  const real = await importOriginal<typeof import('../src/services/tauriBridge')>();
  const never = () => new Promise<never>(() => {});
  return {
    ...real,
    isTauriDesktop: () => true,
    launchRuntime: vi.fn(() => never()),
    getRuntimeStatus: vi.fn(() => never()),
    probeHostEnvironment: vi.fn(() => never()),
    readLiveTelemetrySnapshot: vi.fn(() => never()),
    readLiveStallSnapshot: vi.fn(() => never()),
    readLiveInputSnapshot: vi.fn(() => never()),
    listInputDevices: vi.fn(() => never()),
    readInputMode: vi.fn(() => never()),
    readKeymap: vi.fn(() => never()),
    getPrewarmStatus: vi.fn(() => never()),
    persistTuningProfile: vi.fn(() => never()),
  };
});

const TITLE = 'D:\\Titles\\title.exe';
const SAVED_OVERLAY: OverlayChoice = { level: 'detailed', items: ['fps', 'gpu'], position: 'bottom-right', scale: '125' };
const saved: DeckChoices = {
  version: 1,
  hardwareTier: 'nvidia-rtx',
  profile: { ...STOCK_PROFILES[1] },
  overrides: {},
  touched: [],
  hardwareFingerprint: null,
  overlay: SAVED_OVERLAY,
};

function memoryStorage(seed: Record<string, string> = {}) {
  const data = new Map(Object.entries(seed));
  return {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
    data,
  };
}

type Element = ReactElement<Record<string, unknown>>;
const isElement = (n: unknown): n is Element => typeof n === 'object' && n !== null && 'type' in n && 'props' in n;

/** Every element in App's own tree (child components are not expanded). */
function elements(node: ReactNode, out: Element[] = []): Element[] {
  if (Array.isArray(node)) {
    for (const n of node) elements(n, out);
  } else if (isElement(node)) {
    out.push(node);
    elements(node.props.children as ReactNode, out);
  }
  return out;
}

const textOf = (node: ReactNode): string =>
  Array.isArray(node)
    ? node.map(textOf).join('')
    : isElement(node)
      ? textOf(node.props.children as ReactNode)
      : typeof node === 'string' || typeof node === 'number'
        ? String(node)
        : '';

let store: ReturnType<typeof memoryStorage>;
let App: (props: Record<string, never>) => ReactNode;

/** One render of App: a fresh effect list, state kept from earlier renders. */
function render(): Element[] {
  hooks.next = 0;
  hooks.effects = [];
  return elements(App({}));
}

/** Runs the effects of the last render (each alone: one that needs a real DOM just stops). */
function runEffects() {
  for (const fn of hooks.effects) {
    try {
      fn();
    } catch {
      // Needs a browser API this stub lacks; not one of the effects under test.
    }
  }
}

const byType = (tree: Element[], type: unknown) => {
  const found = tree.find((e) => e.type === type);
  if (!found) throw new Error('element not in the tree');
  return found;
};

beforeEach(async () => {
  hooks.slots = [];
  store = memoryStorage();
  saveDeckChoices(saved, store);
  store.setItem('nohitch.titleExe', TITLE);
  vi.stubGlobal('window', {
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    localStorage: store,
  });
  vi.mocked(launchRuntime).mockClear();
  ({ App } = await import('../src/App'));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('App keeps the overlay choice', () => {
  it('opens on the saved overlay', () => {
    const picker = byType(render(), OverlayQuickPicker);
    expect(picker.props.choice).toEqual(SAVED_OVERLAY);
  });

  it('saves a changed overlay for the next start', () => {
    const next: OverlayChoice = { level: 'custom', items: ['fps', 'vram'], position: 'top-right', scale: '150' };
    (byType(render(), OverlayQuickPicker).props.onChange as (c: OverlayChoice) => void)(next);
    render();
    runEffects();
    const kept = JSON.parse(store.getItem(DECK_CHOICES_STORAGE_KEY)!) as DeckChoices;
    expect(kept.overlay).toEqual(next);
  });

  it('saves again only when something it keeps changed (the effect lists its real deps)', () => {
    render();
    runEffects();
    store.data.delete(DECK_CHOICES_STORAGE_KEY);
    render();
    runEffects();
    expect(store.getItem(DECK_CHOICES_STORAGE_KEY)).toBeNull();
  });

  it('sends the overlay at launch', () => {
    const next: OverlayChoice = { level: 'simple', items: ['fps'], position: 'bottom-left', scale: '200' };
    (byType(render(), OverlayQuickPicker).props.onChange as (c: OverlayChoice) => void)(next);
    const launch = render().find((e) => e.type === 'button' && textOf(e.props.children as ReactNode) === 'Launch Runtime cleanly');
    expect(launch).toBeDefined();
    (launch!.props.onClick as () => void)();
    expect(launchRuntime).toHaveBeenCalledTimes(1);
    const request = vi.mocked(launchRuntime).mock.calls[0][0];
    expect(request.titleExe).toBe(TITLE);
    expect(request.settings.overlay).toEqual(next);
  });

  it('Revert all also resets the overlay to the Runtime defaults', () => {
    (byType(render(), OverlayQuickPicker).props.onOpenAll as () => void)();
    (byType(render(), ProfilesPanel).props.onRevertStock as () => void)();
    const panel = byType(render(), ProfilesPanel);
    expect(panel.props.overlay).toEqual(OVERLAY_DEFAULTS);
    expect(panel.props.overrides).toEqual({});
  });
});

describe('the pure helpers App calls', () => {
  const own = {
    hardwareTier: saved.hardwareTier,
    profile: saved.profile,
    overrides: { 'upscaler-quality': 'Balanced' },
    touched: saved.touched,
    hardwareFingerprint: 'fp',
    overlay: SAVED_OVERLAY,
  };

  it('choicesToSave keeps every own choice, the overlay included', () => {
    expect(choicesToSave(own)).toEqual({ version: 1, ...own });
  });

  it('openingOverlay takes the saved overlay, or the Runtime defaults when nothing is saved', () => {
    expect(openingOverlay(saved)).toEqual(SAVED_OVERLAY);
    expect(openingOverlay(null)).toEqual(OVERLAY_DEFAULTS);
    // A fresh copy: changing it never changes the shared defaults.
    expect(openingOverlay(null)).not.toBe(OVERLAY_DEFAULTS);
    expect(openingOverlay(null).items).not.toBe(OVERLAY_DEFAULTS.items);
  });

  it('revertedChoices puts the overlay back to the Runtime defaults with the rest', () => {
    const r = revertedChoices();
    expect(r.overlay).toEqual(OVERLAY_DEFAULTS);
    expect(r.overlay.items).not.toBe(OVERLAY_DEFAULTS.items);
    expect(r.overrides).toEqual({});
    expect(r.touched).toEqual([]);
    expect(r.profile.id).toBe(STOCK_PROFILES[0].id);
  });

  it('deckLaunchRequest sends the overlay with the profile and catalog choices', () => {
    const request = deckLaunchRequest(own, TITLE);
    expect(request.titleExe).toBe(TITLE);
    expect(request.settings.telemetry).toBe(true);
    expect(request.settings.overlay).toEqual(SAVED_OVERLAY);
    expect(planOverlayEnv(request.settings.overlay).set).toEqual([
      ['LARP_OVERLAY', 'detailed'],
      ['LARP_OVERLAY_POS', 'bottom-right'],
      ['LARP_OVERLAY_SCALE', '125'],
    ]);
    expect(request.settings).toEqual(launchSettingsFor(own.profile, true, own.overrides, own.overlay));
  });
});
