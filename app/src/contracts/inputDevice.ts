/**
 * The device badge on the main Control Deck: which device NoHitch sees and which Prompt
 * Profile it uses.
 *
 * Two sources, best first:
 *  1. The Runtime's own report (`telemetry.v1.json`, optional `input` fields written by
 *     `larp-core` `InputTelemetry::to_json`): the device touched last in the game, even
 *     during loading screens (the Runtime writes them with no frame).
 *  2. The Deck's local probe (`list_input_devices`: Raw Input + XInput, no device opened),
 *     before a launch and while the Runtime runs with telemetry off (no fresh report).
 *
 * All text sits in this file so the i18n work can move it into dictionaries in one place.
 */

export type InputFamily = 'playstation' | 'xbox' | 'pc';
export type InputModeSetting = 'auto' | 'controller' | 'kbm';
export type PromptProfileSetting = 'auto' | InputFamily;
export type SdlTypes = 'ok' | 'missing' | 'old';

export interface InputPad {
  family: Exclude<InputFamily, 'pc'>;
  name: string;
}

/** The Runtime's `input` fields, as the Deck reads them. */
export interface RuntimeInput {
  activeFamily: InputFamily;
  mode: InputModeSetting;
  promptProfile: PromptProfileSetting;
  pads: InputPad[];
  sdlTypes: SdlTypes;
}

/** What `list_input_devices` returns (Rust `input_probe::InputDevices`). */
export interface InputDevices {
  pads: { family: string; name: string }[];
  keyboard: boolean;
  mouse: boolean;
  remote_desktop: boolean;
  likely_family: string;
  source: string;
}

type Json = Record<string, unknown>;

const FAMILIES: readonly InputFamily[] = ['playstation', 'xbox', 'pc'];
const MODES: readonly InputModeSetting[] = ['auto', 'controller', 'kbm'];
const PROFILES: readonly PromptProfileSetting[] = ['auto', 'playstation', 'xbox', 'pc'];
const SDL_TYPES: readonly SdlTypes[] = ['ok', 'missing', 'old'];

function oneOf<T extends string>(allowed: readonly T[], value: unknown, fallback: T): T {
  return typeof value === 'string' && (allowed as readonly string[]).includes(value) ? (value as T) : fallback;
}

function padsOf(value: unknown): InputPad[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((p): InputPad[] => {
    if (!p || typeof p !== 'object') return [];
    const pad = p as Json;
    const family = pad.family === 'playstation' ? 'playstation' : 'xbox';
    return [{ family, name: typeof pad.name === 'string' ? pad.name : '' }];
  });
}

/**
 * The `input` fields of a `nohitch.telemetry.v1` report; null for an older report without
 * them. Unknown values fall back (a pad of an unknown family gets the Xbox prompts, as the
 * Runtime gives them).
 */
export function adaptRuntimeInput(raw: unknown): RuntimeInput | null {
  if (!raw || typeof raw !== 'object') return null;
  const snap = raw as Json;
  if (snap.schema !== 'nohitch.telemetry.v1') return null;
  const input = snap.input;
  if (!input || typeof input !== 'object') return null;
  const i = input as Json;
  return {
    activeFamily: oneOf(FAMILIES, i.active_family, 'xbox'),
    mode: oneOf(MODES, i.mode, 'auto'),
    promptProfile: oneOf(PROFILES, i.prompt_profile, 'auto'),
    pads: padsOf(i.pads),
    sdlTypes: oneOf(SDL_TYPES, i.sdl_types, 'missing'),
  };
}

/** The input fields of `read_live_telemetry`'s envelope, only when connected and fresh. */
export function unwrapRuntimeInput(env: unknown): RuntimeInput | null {
  if (!env || typeof env !== 'object') return null;
  const e = env as Json;
  if (e.connected !== true || e.fresh !== true) return null;
  return adaptRuntimeInput(e.payload);
}

export interface DeviceBadgeView {
  /** `PS5 / PlayStation · Auto`, `Xbox · Auto`, `PC Keyboard & Mouse · Locked`. */
  text: string;
  family: InputFamily | null;
  source: 'runtime' | 'probe' | 'none';
  /** Where the device comes from, for the line under the badge. */
  detail: string;
  /** Something to fix (SDL3.dll missing or old, Remote Desktop), or null. */
  notice: string | null;
  /** How the device plays, or null. */
  hint: string | null;
}

const FAMILY_LABEL: Record<InputFamily, string> = {
  playstation: 'PlayStation',
  xbox: 'Xbox',
  pc: 'PC Keyboard & Mouse',
};

export const DEVICE_BADGE_TEXT = {
  lookingFor: 'Looking for devices…',
  auto: 'Auto',
  locked: 'Locked',
  fromRuntime: 'Last used in the game',
  fromProbe: 'Connected now',
  sdlMissing:
    'A PlayStation controller needs SDL3.dll next to nohitch-runtime.exe (the release zip has it); without it only Xbox pads work.',
  sdlOld:
    'SDL3.dll next to nohitch-runtime.exe is too old to tell pad types apart: every pad shows Xbox prompts. The release zip has a newer one.',
  remoteDesktop: 'Input devices are not visible over Remote Desktop: plug them into this PC and sit at it.',
  kbmHint:
    'Keyboard and mouse play as an Xbox controller through your own Keymap, first copied from the bindings.ini next to nohitch-runtime.exe.',
  openControls: 'Open the Controls tab',
} as const;

/** The PlayStation model a pad's name gives (SDL names them), or null. */
function playStationModel(name: string): string | null {
  if (/dualsense|\bps5\b/i.test(name)) return 'PS5';
  if (/dualshock\s*4|\bps4\b/i.test(name)) return 'PS4';
  if (/dualshock\s*3|\bps3\b/i.test(name)) return 'PS3';
  return null;
}

function label(family: InputFamily, pads: InputPad[]): string {
  if (family !== 'playstation') return FAMILY_LABEL[family];
  const model = pads.filter((p) => p.family === 'playstation').map((p) => playStationModel(p.name)).find(Boolean);
  return model ? `${model} / ${FAMILY_LABEL.playstation}` : FAMILY_LABEL.playstation;
}

/**
 * The live detected input family (independent of any locked PromptProfile),
 * preferring the Runtime's last-touched device and falling back to the local probe.
 */
export function resolveDetectedInputFamily(from: {
  runtime?: RuntimeInput | null;
  probe?: InputDevices | null;
}): InputFamily | null {
  if (from.runtime) return from.runtime.activeFamily;
  if (from.probe) return oneOf(FAMILIES, from.probe.likely_family, 'pc');
  return null;
}

/** The badge from what is known: the Runtime's report first, else the local probe. */
export function describeDeviceBadge(from: {
  runtime?: RuntimeInput | null;
  probe?: InputDevices | null;
}): DeviceBadgeView {
  const { runtime, probe } = from;
  if (runtime) {
    const locked = runtime.promptProfile !== 'auto';
    const family: InputFamily = locked ? (runtime.promptProfile as InputFamily) : runtime.activeFamily;
    const notice =
      runtime.sdlTypes === 'missing'
        ? DEVICE_BADGE_TEXT.sdlMissing
        : runtime.sdlTypes === 'old'
          ? DEVICE_BADGE_TEXT.sdlOld
          : null;
    return {
      text: `${label(family, runtime.pads)} · ${locked ? DEVICE_BADGE_TEXT.locked : DEVICE_BADGE_TEXT.auto}`,
      family,
      source: 'runtime',
      detail: DEVICE_BADGE_TEXT.fromRuntime,
      notice,
      hint: family === 'pc' ? DEVICE_BADGE_TEXT.kbmHint : null,
    };
  }
  if (probe) {
    const family = oneOf(FAMILIES, probe.likely_family, 'pc');
    const nothing = probe.pads.length === 0 && !probe.keyboard && !probe.mouse;
    return {
      // The probe names a family only: no model without the Runtime's pad names.
      text: `${FAMILY_LABEL[family]} · ${DEVICE_BADGE_TEXT.auto}`,
      family,
      source: 'probe',
      detail: DEVICE_BADGE_TEXT.fromProbe,
      notice: probe.remote_desktop && (nothing || probe.pads.length === 0) ? DEVICE_BADGE_TEXT.remoteDesktop : null,
      hint: family === 'pc' ? DEVICE_BADGE_TEXT.kbmHint : null,
    };
  }
  return {
    text: DEVICE_BADGE_TEXT.lookingFor,
    family: null,
    source: 'none',
    detail: '',
    notice: null,
    hint: null,
  };
}

/**
 * ADR 0003: the badge polls only while the Deck is visible and the title is not in front;
 * otherwise it stops (0 Hz).
 */
export function shouldPollDeviceBadge(state: { documentHidden: boolean; launchState: string }): boolean {
  return !state.documentHidden && state.launchState !== 'hidden-gaming';
}

/** How often the badge reads while it polls. */
export const DEVICE_BADGE_POLL_MS = 1000;
