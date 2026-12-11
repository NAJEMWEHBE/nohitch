/**
 * Performance overlay: the shared layout and its launch settings.
 *
 * The Runtime's in-game overlay mirrors this file: the item ids, their order, the labels it
 * draws, the FPS colour rule and the LARP_OVERLAY* values. Change both sides together, with
 * tests/fixtures/overlay-env-cases.json (read by the Deck's tests and by launcher.rs tests).
 *
 * `planOverlayEnv` mirrors `overlay_env` in src-tauri/src/launcher.rs (the one that really
 * decides). The Runtime's defaults are never sent, and a variable the user set outside the
 * Deck is left alone, as LARP_RESOLUTION_MAX is.
 */

/** Every item the overlay can draw, in the order the Runtime draws them. Stable ids. */
export const OVERLAY_ITEM_IDS = [
  'fps',
  'frametime',
  'low1',
  'shaders',
  'graph',
  'cpu',
  'gpu',
  'draws',
  'pipelines',
  'stall',
  'vram',
  'upscaler',
  'framegen',
  'cost',
] as const;
export type OverlayItemId = (typeof OVERLAY_ITEM_IDS)[number];

export interface OverlayItem {
  id: OverlayItemId;
  /** The label the Runtime draws in game. */
  label: string;
  /**
   * The Runtime draws the line only part of the time. The Deck's own text (the tick-list name
   * `overlay.item.<id>` and the note `overlay.item.<id>.onlyWhile`) lives in strings/overlay.ts.
   */
  onlyWhile?: true;
}

export const OVERLAY_ITEMS: readonly OverlayItem[] = [
  { id: 'fps', label: 'FPS' },
  { id: 'frametime', label: 'Frame time' },
  { id: 'low1', label: '1% low' },
  { id: 'shaders', label: 'Building shaders', onlyWhile: true },
  { id: 'graph', label: 'Frame time graph' },
  { id: 'cpu', label: 'CPU' },
  { id: 'gpu', label: 'GPU' },
  { id: 'draws', label: 'Draws' },
  { id: 'pipelines', label: 'Pipelines' },
  { id: 'stall', label: 'Last stall' },
  { id: 'vram', label: 'Video memory' },
  { id: 'upscaler', label: 'Upscaler' },
  { id: 'framegen', label: 'Frame generation' },
  { id: 'cost', label: 'Overlay cost' },
];

export const OVERLAY_LEVELS = ['off', 'fps', 'simple', 'detailed', 'custom'] as const;
export type OverlayLevel = (typeof OVERLAY_LEVELS)[number];

/** The items each fixed level draws. */
export const OVERLAY_LEVEL_ITEMS: Readonly<Record<'off' | 'fps' | 'simple' | 'detailed', readonly OverlayItemId[]>> = {
  off: [],
  fps: ['fps'],
  simple: ['fps', 'frametime', 'low1', 'shaders'],
  detailed: OVERLAY_ITEM_IDS,
};

export const OVERLAY_POSITIONS = ['top-left', 'top-right', 'bottom-left', 'bottom-right'] as const;
export type OverlayPosition = (typeof OVERLAY_POSITIONS)[number];

/** Panel size in percent; `auto` lets the Runtime pick by output height. */
export const OVERLAY_SCALES = ['auto', '100', '125', '150', '200'] as const;
export type OverlayScale = (typeof OVERLAY_SCALES)[number];

/** The user's overlay choice, as saved and as sent over IPC (`OverlayChoice` in launcher.rs). */
export interface OverlayChoice {
  level: OverlayLevel;
  /** The Custom level's items; kept while another level is picked. */
  items: OverlayItemId[];
  position: OverlayPosition;
  scale: OverlayScale;
}

/** The Runtime's own defaults: a choice equal to these sends nothing. */
export const OVERLAY_DEFAULTS: OverlayChoice = {
  level: 'fps',
  items: [...OVERLAY_LEVEL_ITEMS.simple],
  position: 'top-left',
  scale: 'auto',
};

/** The variables a launch may send. LARP_OVERLAY_KEYS is never sent: the Runtime keeps its keys. */
export const OVERLAY_VARS = ['LARP_OVERLAY', 'LARP_OVERLAY_POS', 'LARP_OVERLAY_SCALE'] as const;
export const OVERLAY_KEYS_VAR = 'LARP_OVERLAY_KEYS';

const isItem = (v: unknown): v is OverlayItemId => OVERLAY_ITEM_IDS.includes(v as OverlayItemId);

/** Known items, each once, in the Runtime order. */
export function orderItems(items: readonly unknown[]): OverlayItemId[] {
  return OVERLAY_ITEM_IDS.filter((id) => items.includes(id));
}

/** Custom: ticks or unticks one line, in the Runtime order. The last ticked line stays ticked. */
export function toggleOverlayItem(choice: OverlayChoice, id: OverlayItemId): OverlayChoice {
  const on = choice.items.includes(id);
  if (on && choice.items.length <= 1) return choice;
  return { ...choice, items: orderItems(on ? choice.items.filter((i) => i !== id) : [...choice.items, id]) };
}

/** The items a choice draws, in order. */
export function overlayItemsFor(choice: OverlayChoice): OverlayItemId[] {
  return choice.level === 'custom' ? orderItems(choice.items) : [...OVERLAY_LEVEL_ITEMS[choice.level]];
}

/** The LARP_OVERLAY value for a choice: a level name, or `custom:<ids in order>`. */
export function overlayLevelValue(choice: OverlayChoice): string {
  return choice.level === 'custom' ? `custom:${orderItems(choice.items).join(',')}` : choice.level;
}

export interface OverlayEnvPlan {
  set: Array<[string, string]>;
  warnings: string[];
}

/**
 * The LARP_OVERLAY* variables a launch sends for `choice`, and a line for every value left
 * out. `userValue` reads the PC's own environment (a non-empty value there wins).
 * Same rules, order and warnings as `overlay_env` in launcher.rs.
 */
export function planOverlayEnv(
  choice: OverlayChoice | null | undefined,
  userValue: (name: string) => string | undefined = () => undefined
): OverlayEnvPlan {
  const set: Array<[string, string]> = [];
  const warnings: string[] = [];
  if (!choice) return { set, warnings };

  const want: Array<[string, string]> = [];
  // A missing field means the Runtime's default, as in launcher.rs.
  const level = choice.level ?? OVERLAY_DEFAULTS.level;
  const chosen: readonly unknown[] = choice.items ?? [];
  const position = choice.position ?? OVERLAY_DEFAULTS.position;
  const scale = choice.scale ?? OVERLAY_DEFAULTS.scale;

  if (!OVERLAY_LEVELS.includes(level)) {
    warnings.push(
      `Overlay level ${level} is not one the Runtime takes (off, fps, simple, detailed or custom); LARP_OVERLAY not sent.`
    );
  } else if (level === 'custom') {
    for (const item of chosen) {
      if (!isItem(item)) warnings.push(`Overlay item ${String(item)} is not one the Runtime draws; left out of LARP_OVERLAY.`);
    }
    const items = orderItems(chosen);
    if (items.length === 0) {
      warnings.push('A custom overlay needs at least one item; LARP_OVERLAY not sent.');
    } else {
      want.push(['LARP_OVERLAY', `custom:${items.join(',')}`]);
    }
  } else if (level !== OVERLAY_DEFAULTS.level) {
    want.push(['LARP_OVERLAY', level]);
  }

  if (!OVERLAY_POSITIONS.includes(position)) {
    warnings.push(`Overlay corner ${position} is not one the Runtime takes; LARP_OVERLAY_POS not sent.`);
  } else if (position !== OVERLAY_DEFAULTS.position) {
    want.push(['LARP_OVERLAY_POS', position]);
  }

  if (!OVERLAY_SCALES.includes(scale)) {
    warnings.push(`Overlay size ${scale} is not one the Runtime takes (100, 125, 150 or 200); LARP_OVERLAY_SCALE not sent.`);
  } else if (scale !== OVERLAY_DEFAULTS.scale) {
    want.push(['LARP_OVERLAY_SCALE', scale]);
  }

  for (const [k, v] of want) {
    const own = userValue(k);
    if (own !== undefined && own !== '') {
      warnings.push(`${k} is already set on this PC, so the Runtime uses that value; the Deck's choice (${v}) is not sent.`);
    } else {
      set.push([k, v]);
    }
  }
  return { set, warnings };
}

/** The launch preview's lines for the overlay (the backend skips any the user set himself). */
export function overlayLaunchLines(choice: OverlayChoice): string[] {
  return planOverlayEnv(choice).set.map(([k, v]) => `${k}=${v} <unless you set ${k} yourself>`);
}

/** The FPS colour: good at or above target, warn below it, bad under half of it. */
export type OverlayTone = 'good' | 'warn' | 'bad' | 'plain';
export function fpsTone(fps: number, targetFps: number): OverlayTone {
  if (fps >= targetFps) return 'good';
  if (fps >= targetFps / 2) return 'warn';
  return 'bad';
}

export interface OverlayLine {
  id: OverlayItemId;
  label: string;
  /** Sample figure for the preview (the Runtime draws its live one). Empty for the graph. */
  value: string;
  tone: OverlayTone;
  /** Drawn only part of the time (the Deck's note: `overlay.item.<id>.onlyWhile`). */
  onlyWhile?: true;
}

/** Sample frame times (ms) for the preview's graph, relative to the target frame time. */
export const OVERLAY_SAMPLE_GRAPH = [1, 0.97, 1.02, 0.99, 1.04, 0.98, 1.01, 1.36, 1.05, 0.98, 1, 0.97, 1.03, 0.99, 1, 1.02];

/** The FPS line's text: with frame generation on, the shown and the base FPS. */
export function fpsLineValue(shownFps: number, frameGen: boolean): string {
  return frameGen ? `${shownFps} · ${Math.round(shownFps / 2)} base ×2 FG` : String(shownFps);
}

/**
 * The preview's lines for a choice: the Runtime's order, labels and colours, with sample
 * figures built from the target FPS (the FPS line sits at target, so it shows green).
 * `frameGen`: the launch turns frame generation on (the FPS line then shows the base FPS too).
 */
export function overlayPreviewLines(
  choice: OverlayChoice,
  targetFps: number,
  { frameGen = false }: { frameGen?: boolean } = {}
): OverlayLine[] {
  const fps = targetFps;
  const frameMs = 1000 / targetFps;
  const sample: Record<OverlayItemId, string> = {
    fps: fpsLineValue(fps, frameGen),
    frametime: `${frameMs.toFixed(1)} ms`,
    low1: String(Math.round(fps * 0.88)),
    shaders: '312 left · 46/s',
    graph: '',
    cpu: `prepare ${(frameMs * 0.25).toFixed(1)} ms · submit ${(frameMs * 0.15).toFixed(1)} ms`,
    gpu: `${(frameMs * 0.82).toFixed(1)} ms`,
    draws: '4,812 per frame',
    pipelines: '1,204 made · 3 waiting · 0 dropped',
    stall: '41 ms · shader build',
    vram: '6.2 / 9.8 GB',
    upscaler: 'DLSS Quality · 1707×960 → 2560×1440',
    framegen: `DLSS · ${Math.round(fps / 2)} → ${fps} fps`,
    cost: '0.08 ms',
  };
  return overlayItemsFor(choice).map((id) => {
    const item = OVERLAY_ITEMS.find((i) => i.id === id)!;
    return {
      id,
      label: item.label,
      value: sample[id],
      tone: id === 'fps' ? fpsTone(fps, targetFps) : 'plain',
      ...(item.onlyWhile ? { onlyWhile: true as const } : {}),
    };
  });
}

/** Validates a stored choice; anything unusable falls back to the Runtime defaults. */
export function restoreOverlayChoice(raw: unknown): OverlayChoice {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return { ...OVERLAY_DEFAULTS, items: [...OVERLAY_DEFAULTS.items] };
  const r = raw as Record<string, unknown>;
  const items = Array.isArray(r.items) ? orderItems(r.items) : [];
  return {
    level: OVERLAY_LEVELS.includes(r.level as OverlayLevel) ? (r.level as OverlayLevel) : OVERLAY_DEFAULTS.level,
    items: items.length > 0 ? items : [...OVERLAY_DEFAULTS.items],
    position: OVERLAY_POSITIONS.includes(r.position as OverlayPosition) ? (r.position as OverlayPosition) : OVERLAY_DEFAULTS.position,
    scale: OVERLAY_SCALES.includes(r.scale as OverlayScale) ? (r.scale as OverlayScale) : OVERLAY_DEFAULTS.scale,
  };
}
