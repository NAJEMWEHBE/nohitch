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

import { defaultTranslate, type TranslateFn } from '../i18n/formatters';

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
  /** Localized prefix label (`Input device`). */
  label?: string;
  /** `PS5 / PlayStation · Auto`, `Xbox · Auto`, `PC Keyboard & Mouse · Locked`. */
  text: string;
  /** Localized button aria-label (`Input device: … Open the Controls tab`). */
  openControlsAria?: string;
  family: InputFamily | null;
  source: 'runtime' | 'probe' | 'none';
  /** Where the device comes from, for the line under the badge. */
  detail: string;
  /** Something to fix (SDL3.dll missing or old, Remote Desktop), or null. */
  notice: string | null;
  /** How the device plays, or null. */
  hint: string | null;
}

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

function familyLabel(family: InputFamily, t: TranslateFn): string {
  if (family === 'playstation') return t('controls.profile.playstation');
  if (family === 'xbox') return t('controls.profile.xbox');
  return t('controls.profile.pc');
}

function label(family: InputFamily, pads: InputPad[], t: TranslateFn): string {
  const base = familyLabel(family, t);
  if (family !== 'playstation') return base;
  const model = pads.filter((p) => p.family === 'playstation').map((p) => playStationModel(p.name)).find(Boolean);
  return model ? t('deviceBadge.psModelFormat', { model, family: base }) : base;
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
export function describeDeviceBadge(
  from: {
    runtime?: RuntimeInput | null;
    probe?: InputDevices | null;
  },
  t: TranslateFn = defaultTranslate
): DeviceBadgeView {
  const { runtime, probe } = from;
  const badgeLabel = t('deviceBadge.label');
  if (runtime) {
    const locked = runtime.promptProfile !== 'auto';
    const family: InputFamily = locked ? (runtime.promptProfile as InputFamily) : runtime.activeFamily;
    const notice =
      runtime.sdlTypes === 'missing'
        ? t('deviceBadge.sdlMissing')
        : runtime.sdlTypes === 'old'
          ? t('deviceBadge.sdlOld')
          : null;
    const text = t('deviceBadge.statusFormat', {
      device: label(family, runtime.pads, t),
      mode: locked ? t('deviceBadge.locked') : t('deviceBadge.auto'),
    });
    return {
      label: badgeLabel,
      text,
      openControlsAria: t('deviceBadge.openControlsAria', { device: text }),
      family,
      source: 'runtime',
      detail: t('deviceBadge.fromRuntime'),
      notice,
      hint: family === 'pc' ? t('deviceBadge.kbmHint') : null,
    };
  }
  if (probe) {
    const family = oneOf(FAMILIES, probe.likely_family, 'pc');
    const nothing = probe.pads.length === 0 && !probe.keyboard && !probe.mouse;
    const text = t('deviceBadge.statusFormat', {
      device: familyLabel(family, t),
      mode: t('deviceBadge.auto'),
    });
    return {
      // The probe names a family only: no model without the Runtime's pad names.
      label: badgeLabel,
      text,
      openControlsAria: t('deviceBadge.openControlsAria', { device: text }),
      family,
      source: 'probe',
      detail: t('deviceBadge.fromProbe'),
      notice: probe.remote_desktop && (nothing || probe.pads.length === 0) ? t('deviceBadge.remoteDesktop') : null,
      hint: family === 'pc' ? t('deviceBadge.kbmHint') : null,
    };
  }
  const text = t('deviceBadge.lookingFor');
  return {
    label: badgeLabel,
    text,
    openControlsAria: t('deviceBadge.openControlsAria', { device: text }),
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
