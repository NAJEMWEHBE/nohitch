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
 * picks the size from the height the game is shown at: the window's height on the screen, or the
 * game's own output height where that is less (100 up to 1080 lines, 150 up to 1440, 200 above;
 * the Runtime owns that table, `auto_scale` in its hud.rs). A 4K game shown in a 1440p window is
 * drawn at 150, not 200. The Runtime draws its font in whole pixels only, so 125 is drawn the
 * same size as 150.
 * Every panel is as wide as its widest row, with the same margin all round; the FPS level is the
 * number and "fps" only, never narrower than "00 fps".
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

/** Panel size in percent; `auto` lets the Runtime pick by the height the game is shown at. */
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

/*
 * The panel as the Runtime lays it out (`panel` and `fit` in its hud.rs), for the preview: rows of
 * text on a grid of characters. The head row draws the rate at twice the size (two columns a
 * digit), at least OVERLAY_RATE_DIGITS wide with a lone digit at the right of them, "fps" a column
 * after it, and the frame time at the right. A label sits at the left and its value at the right;
 * where the two do not fit on one row of the level's widest (OVERLAY_SIMPLE_COLUMNS or
 * OVERLAY_DETAILED_COLUMNS), the value goes on a row of its own under the label. Then the panel
 * is made as wide as its widest row and no wider (a graph row needs OVERLAY_GRAPH_COLUMNS), and
 * the values set at the right move to the new edge. Shared cases with the Runtime's tests:
 * tests/fixtures/overlay-panel-cases.txt.
 */

/** The widest the Simple level is laid out, in characters (hud.rs `SIMPLE_COLUMNS`). */
export const OVERLAY_SIMPLE_COLUMNS = 21;
/** The widest Detailed and Custom are laid out (hud.rs `DETAILED_COLUMNS`). */
export const OVERLAY_DETAILED_COLUMNS = 32;
/** The frame-time graph's width where no row of text is wider (hud.rs `GRAPH_COLUMNS`). */
export const OVERLAY_GRAPH_COLUMNS = 20;
/** The least digits the rate is drawn as wide as, "00 fps" (hud.rs `RATE_DIGITS`). */
export const OVERLAY_RATE_DIGITS = 2;

/** A span's colour: the FPS rule's, a value's, or the Runtime's label, dim, heading, frame generation and text tones. */
export type OverlaySpanTone = OverlayTone | 'label' | 'dim' | 'heading' | 'generated' | 'text';

export interface OverlaySpan {
  /** Its first column on the grid. */
  column: number;
  text: string;
  tone: OverlaySpanTone;
}

export interface OverlayPanelRow {
  /** title: the level's name for a second; head: the rate, large; graph: the frame-time graph. */
  band: 'title' | 'head' | 'plain' | 'graph';
  spans: OverlaySpan[];
  /** The item the row draws (its label's row, where the value wraps), for the preview's notes. */
  item?: OverlayItemId;
}

export interface OverlayPanel {
  /** Its width in characters: its widest row's. */
  columns: number;
  rows: OverlayPanelRow[];
}

/** What the panel shows: the Runtime's figures (hud.rs `Figures`). */
export interface OverlayPanelFigures {
  /** The title's own frames a second. */
  fps?: number;
  /** Frame time, milliseconds. */
  frameMs?: number;
  /** The frame-rate target the colours are against. */
  target: number;
  /** 1% low, frames a second. */
  low?: number;
  /** Pipelines left to make and made a second, while shaders build. */
  shaders?: readonly [left: number, perSecond: number];
  /** Frame generation: the generator's name, the rate shown and the multiple. */
  generation?: readonly [name: string, shown: number, multiple: number];
  /** The submitting thread's preparing and waiting for the card, milliseconds a frame (hud.rs `Figures::cpu`). */
  cpu?: readonly [prep: number, wait: number];
  /** Top-3 frame-timeline buckets sub-row under CPU when timeline instrumentation is on (hud.rs `Figures::cpu_top3`). */
  cpuTop3?: string;
  /** The level whose name shows (a change in the last second). */
  flash?: OverlayLevel;
  /** The other items' values as the Runtime writes them (CPU, GPU, ...), and a row under one (the upscaler's sizes). */
  values?: Partial<Record<OverlayItemId, { value: string; tone: OverlaySpanTone; sub?: string }>>;
}

/** A rate as the Runtime writes it: whole, 0 to 999. */
const rateText = (fps: number) => Math.min(999, Math.max(0, fps)).toFixed(0);

const LEVEL_NAMES: Record<OverlayLevel, string> = { off: 'Off', fps: 'FPS', simple: 'Simple', detailed: 'Detailed', custom: 'Custom' };

const spanWidth = (row: OverlayPanelRow, n: number) => row.spans[n].text.length * (row.band === 'head' && n === 0 ? 2 : 1);

/** A span set against the right edge of a grid `columns` wide. */
const rightSpan = (columns: number, text: string, tone: OverlaySpanTone): OverlaySpan => ({
  column: Math.max(0, columns - text.length),
  text,
  tone,
});

/** An item's rows: label at the left, value at the right, or the value on a row of its own (hud.rs `item`). */
function pushItem(rows: OverlayPanelRow[], columns: number, id: OverlayItemId, value: string, tone: OverlaySpanTone) {
  const label = OVERLAY_ITEMS.find((i) => i.id === id)!.label;
  const labelTone: OverlaySpanTone = tone === 'warn' ? 'warn' : 'label';
  if (label.length + 1 + value.length <= columns) {
    rows.push({ band: 'plain', item: id, spans: [{ column: 0, text: label, tone: labelTone }, rightSpan(columns, value, tone)] });
  } else {
    rows.push({ band: 'plain', item: id, spans: [{ column: 0, text: label, tone: labelTone }] });
    rows.push({ band: 'plain', spans: [rightSpan(columns, value, tone)] });
  }
}

/** The head row (hud.rs `head`). */
function headRow(columns: number, f: OverlayPanelFigures, frameTime: boolean): OverlayPanelRow {
  const shown = f.generation ? f.generation[1] : f.fps;
  const text = shown === undefined ? '-' : rateText(shown);
  const tone: OverlaySpanTone = shown === undefined ? 'dim' : f.fps === undefined ? 'plain' : fpsTone(f.fps, f.target);
  const wide = Math.max(text.length, OVERLAY_RATE_DIGITS);
  const spans: OverlaySpan[] = [
    { column: (wide - text.length) * 2, text, tone },
    { column: wide * 2 + 1, text: 'fps', tone: shown === undefined ? 'dim' : 'label' },
  ];
  if (frameTime && f.frameMs !== undefined) spans.push(rightSpan(columns, `${f.frameMs.toFixed(1)} ms`, 'plain'));
  return { band: 'head', item: 'fps', spans };
}

/** With frame generation: the title's own rate and the multiple ("72 base ×2 FG"). */
function baseText(f: OverlayPanelFigures): string | undefined {
  return f.generation && f.fps !== undefined ? `${rateText(f.fps)} base ×${f.generation[2]} FG` : undefined;
}

/** Of a row laid out `laid` wide, the index of its span set at the right edge (hud.rs `right_span`). */
function rightIndex(row: OverlayPanelRow, laid: number): number | undefined {
  const n = row.spans.length - 1;
  if (n < 0) return undefined;
  const atEdge = row.spans[n].column + spanWidth(row, n) === laid;
  return atEdge && (n > 0 || row.spans[n].column > 0) ? n : undefined;
}

/** The columns a row needs (hud.rs `row_needs`). */
function rowNeeds(row: OverlayPanelRow, laid: number): number {
  if (row.band === 'graph') return OVERLAY_GRAPH_COLUMNS;
  const right = rightIndex(row, laid);
  const lefts = row.spans.map((s, n) => (n === right ? -1 : s.column + spanWidth(row, n))).filter((e) => e >= 0);
  if (right === undefined) return Math.max(0, ...lefts);
  return lefts.length > 0 ? Math.max(...lefts) + 1 + spanWidth(row, right) : spanWidth(row, right);
}

/** The panel of `rows` laid out `laid` wide, made as wide as its widest row (hud.rs `fit`). */
function fitPanel(rows: OverlayPanelRow[], laid: number): OverlayPanel {
  const columns = Math.max(1, ...rows.map((r) => rowNeeds(r, laid)));
  return {
    columns,
    rows: rows.map((row) => {
      const n = rightIndex(row, laid);
      if (n === undefined) return row;
      const spans = row.spans.map((s, i) => (i === n ? { ...s, column: columns - spanWidth(row, i) } : s));
      return { ...row, spans };
    }),
  };
}

/**
 * The panel the Runtime draws for `level` (Custom's items `custom`) from the figures `f`, laid out
 * as its hud.rs `panel` does; null when off.
 */
export function overlayPanel(level: OverlayLevel, custom: readonly OverlayItemId[], f: OverlayPanelFigures): OverlayPanel | null {
  if (level === 'off') return null;
  const rows: OverlayPanelRow[] = [];
  if (f.flash) rows.push({ band: 'title', spans: [{ column: 0, text: LEVEL_NAMES[f.flash], tone: 'heading' }] });
  const base = baseText(f);
  if (level === 'fps') {
    rows.push(headRow(OVERLAY_DETAILED_COLUMNS, f, false));
    if (base) rows.push({ band: 'plain', spans: [{ column: 0, text: base, tone: 'generated' }] });
    return fitPanel(rows, OVERLAY_DETAILED_COLUMNS);
  }
  const items: readonly OverlayItemId[] = level === 'custom' ? orderItems(custom) : OVERLAY_LEVEL_ITEMS[level];
  const has = (id: OverlayItemId) => items.includes(id);
  const columns = level === 'simple' ? OVERLAY_SIMPLE_COLUMNS : OVERLAY_DETAILED_COLUMNS;
  for (const id of items) {
    if (id === 'fps') {
      rows.push(headRow(columns, f, has('frametime')));
      if (!has('framegen') && base) rows.push({ band: 'plain', spans: [rightSpan(columns, base, 'generated')] });
    } else if (id === 'frametime') {
      if (!has('fps')) pushItem(rows, columns, id, f.frameMs === undefined ? '-' : `${f.frameMs.toFixed(1)} ms`, 'plain');
    } else if (id === 'low1') {
      if (f.low === undefined) pushItem(rows, columns, id, '- · 10 s', 'dim');
      else pushItem(rows, columns, id, `${rateText(f.low)} fps · 10 s`, fpsTone(f.low, f.target));
    } else if (id === 'shaders') {
      if (f.shaders) pushItem(rows, columns, id, `${f.shaders[0]} left · ${f.shaders[1].toFixed(0)}/s`, 'warn');
    } else if (id === 'graph') {
      rows.push({ band: 'graph', item: id, spans: [] });
    } else if (id === 'cpu' && !f.values?.cpu) {
      const value = f.cpu ? `prep ${f.cpu[0].toFixed(1)} · wait ${f.cpu[1].toFixed(1)} ms` : '-';
      pushItem(rows, columns, id, value, f.cpu ? 'plain' : 'dim');
      if (f.cpuTop3) rows.push({ band: 'plain', spans: [rightSpan(columns, f.cpuTop3, 'text')] });
    } else {
      const v = f.values?.[id] ?? { value: '-', tone: 'dim' as const };
      pushItem(rows, columns, id, v.value, v.tone);
      const sub = v.sub ?? (id === 'cpu' ? f.cpuTop3 : undefined);
      if (sub) rows.push({ band: 'plain', spans: [rightSpan(columns, sub, 'text')] });
    }
  }
  return fitPanel(rows, columns);
}

/** The FPS line's text: with `base`, the shown FPS and the base FPS (the Runtime's "72 base ×2 FG"). */
export function fpsLineValue(shownFps: number, base: boolean, multiplier = 2): string {
  return base ? `${shownFps} · ${Math.round(shownFps / multiplier)} base ×${multiplier} FG` : String(shownFps);
}

/** What the launch sends that the preview's upscaler and frame generation lines show. */
export interface OverlayPreviewOptions {
  /**
   * The frame generator the launch turns on (`LARP_FRAME_GENERATOR`: `dlss` or `fsr`), or false.
   * Its own line then names it, and the FPS line shows the base FPS too unless the frame
   * generation line is drawn (as in game).
   */
  frameGen?: 'dlss' | 'fsr' | false;
  /** Frame generation multiple (`2`, `3`, or `4`; default `2`). */
  frameGenMultiplier?: number;
  /** The upscaler the launch sends (`LARP_UPSCALER`); `off` is the title's own. Default: DLSS. */
  upscaler?: 'dlss' | 'fsr' | 'off';
  /** The render scale the launch sends (`LARP_UPSCALER_SCALE`). Default: 2/3 (quality). */
  upscalerScale?: number;
  /** Whether frame-timeline instrumentation is on (`LARP_FRAME_TIMELINE=1` or `LARP_CARD_TIMES=1`), adding the top-3 CPU sub-row. */
  frameTimeline?: boolean;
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
  const fgRaw = sent.get('LARP_FRAME_GENERATION');
  if (fgRaw === '3x') options.frameGenMultiplier = 3;
  else if (fgRaw === '4x') options.frameGenMultiplier = 4;
  const flagOn = (k: string) => {
    const v = sent.get(k);
    return v !== undefined && v !== '' && v !== '0';
  };
  if (flagOn('LARP_FRAME_TIMELINE') || flagOn('LARP_CARD_TIMES')) options.frameTimeline = true;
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
  { frameGen = false, frameGenMultiplier = 2, upscaler = 'dlss', upscalerScale = 2 / 3, frameTimeline = false }: OverlayPreviewOptions = {}
): OverlayLine[] {
  const fps = targetFps;
  const frameMs = 1000 / targetFps;
  const low = Math.round(fps * 0.88);
  const ids = overlayItemsFor(choice);
  const upscaling = upscaler === 'off' ? null : previewUpscaler(upscaler, upscalerScale);
  const cpuTop3 = frameTimeline
    ? `sub ${(frameMs * 0.25).toFixed(1)} · rec ${(frameMs * 0.17).toFixed(1)} · xlat ${(frameMs * 0.08).toFixed(1)}`
    : undefined;
  const sample: Record<OverlayItemId, string> = {
    fps: fpsLineValue(fps, frameGen !== false && !ids.includes('framegen'), frameGenMultiplier),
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
    framegen: frameGen ? `${frameGen === 'fsr' ? 'FSR' : 'DLSS'} · ${Math.round(fps / frameGenMultiplier)} → ${fps} fps` : 'off',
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
      ...(id === 'cpu' && cpuTop3 ? { sub: cpuTop3 } : {}),
      ...(id === 'upscaler' && upscaling ? { sub: upscaling.sub } : {}),
      ...(item.onlyWhile ? { onlyWhile: true as const } : {}),
    };
  });
}

/**
 * The preview's panel: the sample figures of `overlayPreviewLines` laid out as the Runtime lays
 * out its panel (`overlayPanel`), in the Runtime's colours. With frame generation the title's own
 * rate is half the rate shown, as in the sample lines.
 */
export function overlayPreviewPanel(
  choice: OverlayChoice,
  targetFps: number,
  options: OverlayPreviewOptions = {}
): OverlayPanel | null {
  const frameGen = options.frameGen ?? false;
  const mult = options.frameGenMultiplier ?? 2;
  const values: NonNullable<OverlayPanelFigures['values']> = {};
  for (const line of overlayPreviewLines(choice, targetFps, options)) {
    const quiet = (line.id === 'upscaler' && !line.sub) || (line.id === 'framegen' && !frameGen) || line.id === 'cost';
    const tone: OverlaySpanTone = quiet ? 'dim' : line.id === 'framegen' ? 'generated' : line.tone;
    values[line.id] = { value: line.value, tone, ...(line.sub ? { sub: line.sub } : {}) };
  }
  return overlayPanel(choice.level, choice.items, {
    fps: frameGen ? Math.round(targetFps / mult) : targetFps,
    frameMs: 1000 / targetFps,
    target: targetFps,
    low: Math.round(targetFps * 0.88),
    shaders: [312, 46],
    ...(frameGen ? { generation: [frameGen === 'fsr' ? 'FSR' : 'DLSS', targetFps, mult] as const } : {}),
    values,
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
