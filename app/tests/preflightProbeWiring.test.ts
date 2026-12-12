/**
 * Verifies Item 4: QuickGuidePanel's onRunProbe routes through the exact same probe path
 * as runRealHostProbe (probeHostEnvironmentResult), clearing probeError on a later success,
 * preserving an existing valid hostProbe on failure, and never labeling desktop failures as
 * "(browser preview)".
 */
import type { ReactElement, ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PreflightPanel } from '../src/components/PreflightPanel';
import { QuickGuidePanel } from '../src/components/QuickGuidePanel';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import {
  probeHostEnvironment,
  probeHostEnvironmentResult,
  type HostProbeReport,
} from '../src/services/tauriBridge';
import hostProbeFixture from './fixtures/ipc/HostProbeReport.json';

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
    getRuntimeStatusResult: vi.fn(async () => ({ status: null, error: null })),
    getPrewarmStatus: vi.fn(async () => null),
    probeHostEnvironment: vi.fn(async () => null),
    probeHostEnvironmentResult: vi.fn(async () => ({ report: null, error: null })),
    readTelemetryFeed: vi.fn(async () => ({ status: 'empty' as const, frame: null, ageMs: null, error: null })),
    readStallFeed: vi.fn(async () => ({ status: 'empty' as const, stall: null, ageMs: null, error: null })),
    persistTuningProfile: vi.fn(async () => null),
    readLiveInputSnapshot: vi.fn(async () => null),
    listInputDevices: vi.fn(async () => null),
    readInputMode: vi.fn(async () => null),
    readKeymap: vi.fn(async () => null),
  };
});

const validProbe: HostProbeReport = {
  ...hostProbeFixture,
  state_dir_writable: true,
  cache_save_isolated: true,
  cache_save_isolation_reason: null,
  install_dir: 'C:\\Games\\NoHitch',
  install_dir_safe: true,
  install_dir_warning: null,
  adapter_name: 'Example Discrete GPU 12G',
  vendor_profile: 'nvidia-rtx',
  dedicated_vram_mb: 12_288,
  dxr_tier: '1.1',
  probe_mode: 'real_dxgi',
  runtime_exe_found: true,
  streamline_dlls_present: true,
  dlss_dll_present: true,
  fsr_dll_present: true,
  shader_replace_dir_count: 85,
};

type Element = ReactElement<Record<string, unknown>>;
const isElement = (n: unknown): n is Element => typeof n === 'object' && n !== null && 'type' in n && 'props' in n;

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

let App: (props: Record<string, never>) => ReactNode;

function render(): Element[] {
  hooks.next = 0;
  hooks.effects = [];
  return elements(App({}));
}

function runEffects() {
  for (const fn of hooks.effects) {
    try {
      fn();
    } catch {
      // Ignore DOM-only effects in unit harness.
    }
  }
}

beforeEach(async () => {
  hooks.slots = [];
  const data = new Map<string, string>();
  vi.stubGlobal('window', {
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    localStorage: {
      getItem: (k: string) => data.get(k) ?? null,
      setItem: (k: string, v: string) => void data.set(k, v),
    },
    setInterval: () => 1,
    clearInterval: () => {},
    setTimeout: () => 1,
    clearTimeout: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
  });
  vi.stubGlobal('document', {
    title: '',
    hidden: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  });
  vi.mocked(probeHostEnvironment).mockReset();
  vi.mocked(probeHostEnvironmentResult).mockReset();
  ({ App } = await import('../src/App'));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('Item 4: Single desktop host probe path across QuickGuide and Preflight', () => {
  it('QuickGuide onRunProbe clears prior probeError on success, keeps valid hostProbe on error, and never labels desktop failure as browser preview', async () => {
    // 1. Startup probe fails -> Preflight becomes BLOCKED due to probeError.
    vi.mocked(probeHostEnvironmentResult).mockResolvedValueOnce({
      report: null,
      error: 'DXGI probe timed out',
    });

    render();
    runEffects();
    await Promise.resolve();
    await Promise.resolve();

    let tree = render();
    let quickGuide = tree.find((e) => e.type === QuickGuidePanel)!;
    expect(quickGuide).toBeDefined();
    expect(quickGuide.props.preflightVerdict).toBe('BLOCKED');
    // One probe function, not two.
    expect(quickGuide.props.onRunProbe).toBe(quickGuide.props.onRunPreflight);

    // 2. User runs QuickGuide probe and it succeeds -> probeError clears and verdict becomes READY.
    vi.mocked(probeHostEnvironmentResult).mockResolvedValueOnce({
      report: validProbe,
      error: null,
    });
    const onRunProbe = quickGuide.props.onRunProbe as () => Promise<HostProbeReport | null>;
    const okReport = await onRunProbe();
    expect(okReport).toEqual(validProbe);
    expect(probeHostEnvironment).not.toHaveBeenCalled();

    tree = render();
    quickGuide = tree.find((e) => e.type === QuickGuidePanel)!;
    expect(quickGuide.props.hostProbe).toEqual(validProbe);
    expect(quickGuide.props.preflightVerdict).toBe('READY');

    // 3. A subsequent probe error preserves the valid hostProbe and records the real error (not browser preview).
    vi.mocked(probeHostEnvironmentResult).mockResolvedValueOnce({
      report: null,
      error: 'IPC channel busy',
    });
    const failedReport = await (quickGuide.props.onRunProbe as () => Promise<HostProbeReport | null>)();
    expect(failedReport).toBeNull();

    // Switch to Preflight tab to read lastCheckedLabel passed to PreflightPanel.
    const preflightNavBtn = render().find(
      (e) => e.type === 'button' && textOf(e.props.children as ReactNode) === 'Preflight Health'
    )!;
    (preflightNavBtn.props.onClick as () => void)();

    tree = render();
    const preflightPanel = tree.find((e) => e.type === PreflightPanel)!;
    expect(preflightPanel).toBeDefined();
    expect(preflightPanel.props.verdict).toBe('BLOCKED');
    expect(String(preflightPanel.props.lastCheckedLabel)).toContain('IPC channel busy');
    expect(String(preflightPanel.props.lastCheckedLabel)).not.toContain('browser preview');
    // Valid hostProbe from step 2 must NOT have been wiped to null.
    const guideAfterFail = tree.find((e) => e.type === QuickGuidePanel)!;
    expect(guideAfterFail.props.hostProbe).toEqual(validProbe);
    void STOCK_PROFILES;
  });
});
