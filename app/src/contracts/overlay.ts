/**
 * Performance overlay: the shared layout and its launch settings.
 *
 * This file and the Runtime's in-game overlay share the item ids, their order, the labels it
 * draws, the FPS colour rule and the LARP_OVERLAY* values; where they differ, the Runtime's
 * behaviour is the reference. Change both sides together, with
 * tests/fixtures/overlay-env-cases.json (read by the Deck's tests and by launcher.rs tests).
 *
 * `planOverlayEnv` mirrors `overlay_env` in src-tauri/src/launcher.rs (the one that really
 * decides). The Runtime's defaults are never sent, and a variable the user set outside the
 * Deck is left alone, as LARP_RESOLUTION_MAX is.
 */

/*
 * LARP_OVERLAY* ENV CONTRACT (Control Deck -> Runtime)
 *
 * What the Deck sends and what the Runtime's in-game overlay does with it. The Runtime is the
 * reference for behaviour. Change this block together with the Runtime's overlay settings,
 * tests/fixtures/overlay-env-cases.json and overlay_env in launcher.rs.
 *
 * The Deck sends a strict subset of what the Runtime accepts. Grammar of the values the Deck
 * sends (ABNF style; every literal is exact):
 *
 *   LARP_OVERLAY       = "off" | "fps" | "simple" | "detailed" | "custom:" ITEMS
 *   ITEMS              = ITEM *( "," ITEM )
 *   ITEM               = "fps" | "frametime" | "low1" | "shaders" | "graph" | "cpu" | "gpu" | "draws" | "pipelines" | "stall" | "vram" | "upscaler" | "framegen" | "cost"
 *   LARP_OVERLAY_POS   = "top-left" | "top-right" | "bottom-left" | "bottom-right"
 *   LARP_OVERLAY_SCALE = "auto" | "100" | "125" | "150" | "200"
 *
 * ITEMS as the Deck sends them: lower case, comma-separated, in the Runtime item order, no spaces.
 * That is: in the order of ITEM above (the Runtime's draw order, top to bottom),
 * each id at most once, at least one id. Example: LARP_OVERLAY=custom:fps,low1,vram
 *
 * The Runtime also accepts looser forms (a value set by hand; the Deck never sends them):
 * - any case, and spaces around the value and around each id;
 * - LARP_OVERLAY aliases: 0, false and none mean off; 1, on and true mean fps;
 * - ITEMS in any order, an id more than once, and empty entries between commas;
 * - LARP_OVERLAY_SCALE with a percent sign after the number, such as 150%;
 * - LARP_OVERLAY_POS with no hyphen or with an underscore, such as topleft or top_left.
 *
 * Rules for values the Runtime cannot use:
 * - An unknown id inside custom: is skipped with one warning in the Runtime log, and the other ids are kept.
 *   This keeps a list forward-compatible: an older Runtime still draws the ids it knows.
 * - A custom: list with no known id, and any other value the Runtime cannot read, falls back to
 *   that variable's default, with one warning in the Runtime log.
 *
 * Levels and the lines they draw (ids in ITEM order):
 *   off      nothing (the panel is hidden at start)
 *   fps      fps
 *   simple   fps, frametime, low1, shaders
 *   detailed every ITEM
 *   custom   exactly the ids listed after "custom:"
 * The shaders line is drawn only while shaders build.
 *
 * LARP_OVERLAY_POS: the screen corner the panel sits in.
 * LARP_OVERLAY_SCALE: the panel size in percent of its base size; "auto" means the Runtime
 * picks the size from the output height (the Runtime owns that table). The Runtime draws its
 * font in whole pixels only, so 125 is drawn the same size as 150.
 *
 * Defaults (what an unset, empty or spaces only variable means):
 *   LARP_OVERLAY default: fps
 *   LARP_OVERLAY_POS default: top-left
 *   LARP_OVERLAY_SCALE default: auto
 *
 * What the Deck sends:
 * - Only a value that differs from the default. A default is never sent, so the variable is
 *   then absent.
 * - Never over a value the user set (not empty, not spaces only) in the Deck's own environment:
 *   that value reaches the Runtime unchanged, and the Deck shows a warning.
 * - Never removes a LARP_OVERLAY* variable from the Runtime's environment.
 * - Only values from the grammar above; an invalid choice is dropped with a warning, not sent.
 *
 * LARP_OVERLAY_KEYS = <toggle>,<cycle> (the Runtime's format), default: rshift+f12,rshift+f11
 * Each key is [modifier+]key, such as rshift+f12.
 * The Deck never sends LARP_OVERLAY_KEYS and never removes it.
 *
 * Hotkeys (the Runtime's defaults; "Right Shift" is the right Shift key only):
 * - Right Shift+F12: hide the panel, or show it again at the level it had.
 *   At any level but Off, it hides the panel (Off).
 *   At Off, Right Shift+F12 brings back the last level that was not Off: the start level, or the
 *   level last picked in game. That is FPS only when the game started Off and no level was picked since.
 * - Right Shift+F11: the next level in the cycle Off -> FPS -> Simple -> Detailed -> Custom -> Off.
 *   Custom is in the cycle only when it was the start level (LARP_OVERLAY set one). Else the
 *   cycle is Off -> FPS -> Simple -> Detailed -> Off.
 * - A level picked in game lasts for that session only; the next launch starts on LARP_OVERLAY.
 *
 * END OF LARP_OVERLAY* ENV CONTRACT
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

/**
 * The preview's zoom for a size, as the Runtime draws it: its font has whole pixels only
 * (`pixel_size` in the Runtime's hud.rs: 100 is 2 pixels, 125 and 150 are 3, 200 is 4), so 125
 * is drawn as 150. Auto is shown at 100.
 */
export function overlayPreviewZoom(scale: OverlayScale): number {
  if (scale === 'auto') return 1;
  const pixels = Math.max(1, Math.floor((Number(scale) * 2 + 50) / 100));
  return pixels / 2;
}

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
 * out. `userValue` reads the PC's own environment (a value there that is not empty or spaces
 * only wins).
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
    warnings.push(`Overlay size ${scale} is not one the Runtime takes (auto, 100, 125, 150 or 200); LARP_OVERLAY_SCALE not sent.`);
  } else if (scale !== OVERLAY_DEFAULTS.scale) {
    want.push(['LARP_OVERLAY_SCALE', scale]);
  }

  for (const [k, v] of want) {
    const own = userValue(k);
    // As the Runtime reads it: an empty or spaces-only value counts as not set.
    if (own !== undefined && own.trim() !== '') {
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
  /** A second row under the line, as the Runtime draws the upscaler's sizes. */
  sub?: string;
  /** Drawn only part of the time (the Deck's note: `overlay.item.<id>.onlyWhile`). */
  onlyWhile?: true;
}

/** Sample frame times (ms) for the preview's graph, relative to the target frame time. */
export const OVERLAY_SAMPLE_GRAPH = [1, 0.97, 1.02, 0.99, 1.04, 0.98, 1.01, 1.36, 1.05, 0.98, 1, 0.97, 1.03, 0.99, 1, 1.02];

/** The FPS line's text: with `base`, the shown FPS and the base FPS (the Runtime's "72 base ×2 FG"). */
export function fpsLineValue(shownFps: number, base: boolean): string {
  return base ? `${shownFps} · ${Math.round(shownFps / 2)} base ×2 FG` : String(shownFps);
}

/** What the launch sends that the preview's upscaler and frame generation lines show. */
export interface OverlayPreviewOptions {
  /**
   * The frame generator the launch turns on (`LARP_FRAME_GENERATOR`: `dlss` or `fsr`), or false.
   * Its own line then names it, and the FPS line shows the base FPS too unless the frame
   * generation line is drawn (as in game).
   */
  frameGen?: 'dlss' | 'fsr' | false;
  /** The upscaler the launch sends (`LARP_UPSCALER`); `off` is the title's own. Default: DLSS. */
  upscaler?: 'dlss' | 'fsr' | 'off';
  /** The render scale the launch sends (`LARP_UPSCALER_SCALE`). Default: 2/3 (quality). */
  upscalerScale?: number;
}

/** The preview's options from a launch's variables (`planRuntimeEnv(...).set`). */
export function overlayPreviewOptions(set: ReadonlyArray<readonly [string, string]>): OverlayPreviewOptions {
  const sent = new Map(set);
  const options: OverlayPreviewOptions = {};
  const upscaler = sent.get('LARP_UPSCALER');
  if (upscaler === 'dlss' || upscaler === 'fsr' || upscaler === 'off') options.upscaler = upscaler;
  const scale = Number(sent.get('LARP_UPSCALER_SCALE'));
  if (sent.has('LARP_UPSCALER_SCALE') && scale > 0 && scale <= 1) options.upscalerScale = scale;
  const generator = sent.has('LARP_FRAME_GENERATION') ? sent.get('LARP_FRAME_GENERATOR') : undefined;
  options.frameGen = generator === 'dlss' || generator === 'fsr' ? generator : false;
  return options;
}

/** The preview's output size; the render size follows the scale. */
const PREVIEW_OUTPUT = [2560, 1440] as const;

/**
 * The upscaler line as the Runtime draws it (`overlay_figures` in its dlss.rs): DLSS's preset and
 * mode (`perf_quality`, `preset_for`, `mode_name`), FSR's version and mode by the output's width
 * over the render's (`fsr_mode`), and the render size to the nearest multiple of 16 pixels.
 * The FSR version is a sample: the Runtime shows the one the card runs.
 */
function previewUpscaler(upscaler: 'dlss' | 'fsr', scale: number): { value: string; sub: string } {
  const [w, h] = PREVIEW_OUTPUT;
  const render = [w, h].map((side) => Math.max(16, Math.round((side * scale) / 16) * 16));
  const sub = `${render[0]}×${render[1]} → ${w}×${h}`;
  if (upscaler === 'fsr') {
    const ratio = w / render[0];
    const mode =
      ratio < 1.15 ? 'Native AA' : ratio < 1.6 ? 'Quality' : ratio < 1.85 ? 'Balanced' : ratio < 2.5 ? 'Perf' : 'Ultra Perf';
    return { value: `FSR 4.0 · ${mode}`, sub };
  }
  const [mode, preset] =
    scale >= 0.98 ? ['DLAA', 'K'] : scale >= 0.65 ? ['Quality', 'K'] : scale >= 0.57 ? ['Balanced', 'K'] : scale >= 0.49 ? ['Perf', 'M'] : ['Ultra Perf', 'L'];
  return { value: `DLSS ${preset} · ${mode}`, sub };
}

/**
 * The preview's lines for a choice: the Runtime's order, labels and colours, with sample
 * figures built from the target FPS (the FPS line sits at target, so it shows green). Each
 * value has the format the Runtime's panel draws (`panel` in its hud.rs). The upscaler and
 * frame generation lines name what the launch sends ([`OverlayPreviewOptions`]), as in game.
 */
export function overlayPreviewLines(
  choice: OverlayChoice,
  targetFps: number,
  { frameGen = false, upscaler = 'dlss', upscalerScale = 2 / 3 }: OverlayPreviewOptions = {}
): OverlayLine[] {
  const fps = targetFps;
  const frameMs = 1000 / targetFps;
  const low = Math.round(fps * 0.88);
  const ids = overlayItemsFor(choice);
  const upscaling = upscaler === 'off' ? null : previewUpscaler(upscaler, upscalerScale);
  const sample: Record<OverlayItemId, string> = {
    fps: fpsLineValue(fps, frameGen !== false && !ids.includes('framegen')),
    frametime: `${frameMs.toFixed(1)} ms`,
    low1: `${low} fps · 10 s`,
    shaders: '312 left · 46/s',
    graph: '',
    cpu: `prep ${(frameMs * 0.25).toFixed(1)} · wait ${(frameMs * 0.15).toFixed(1)} ms`,
    gpu: `${(frameMs * 0.82).toFixed(1)} ms · 82%`,
    draws: '4812 per frame',
    pipelines: '1204 made · 0 wait · 0 drop',
    stall: '41 ms · shader wait · 12 s ago',
    vram: '6.2 / 9.8 GB',
    upscaler: upscaling ? upscaling.value : "the game's own",
    // The generator's name as the Runtime gives it (`Generator::name` in its dlssfg.rs).
    framegen: frameGen ? `${frameGen === 'fsr' ? 'FSR' : 'DLSS'} · ${Math.round(fps / 2)} → ${fps} fps` : 'off',
    cost: '0.08 ms · GPU 0.05',
  };
  // The Runtime's colours where the preview has them: the FPS rule for FPS and the 1% low,
  // amber for shader building and the last stall.
  const tone: Partial<Record<OverlayItemId, OverlayTone>> = {
    fps: fpsTone(fps, targetFps),
    low1: fpsTone(low, targetFps),
    shaders: 'warn',
    stall: 'warn',
  };
  return ids.map((id) => {
    const item = OVERLAY_ITEMS.find((i) => i.id === id)!;
    return {
      id,
      label: item.label,
      value: sample[id],
      tone: tone[id] ?? 'plain',
      ...(id === 'upscaler' && upscaling ? { sub: upscaling.sub } : {}),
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
