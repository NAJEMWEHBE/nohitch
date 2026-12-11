import { describe, expect, it } from 'vitest';
import {
  adaptRuntimeInput,
  describeDeviceBadge,
  shouldPollDeviceBadge,
  unwrapRuntimeInput,
  type InputDevices,
} from '../src/contracts/inputDevice';
import { adaptRuntimeTelemetry } from '../src/contracts/runtimeFeed';
// Golden files written by the Runtime's own writer (crates/larp-core/tests/runtime_fixtures.rs).
import inputNoFrames from './fixtures/runtime/telemetry-input-no-frames.json';
import inputWithFrames from './fixtures/runtime/telemetry-input-with-frames.json';
import legacyWithFrames from './fixtures/runtime/telemetry-frame-with-warnings.json';
import legacyNoFrames from './fixtures/runtime/telemetry-no-frames-yet.json';
// The backend's `list_input_devices` sample (src-tauri/tests/ipc_fixtures.rs).
import probeSample from './fixtures/ipc/InputDevices.json';

const envelope = (payload: unknown, fresh = true) => ({ connected: fresh, fresh, payload });

describe('Runtime input fields -> Control Deck', () => {
  it('reads the input fields, even from a report with no frames yet', () => {
    expect(adaptRuntimeInput(inputNoFrames)).toEqual({
      activeFamily: 'playstation',
      mode: 'auto',
      promptProfile: 'auto',
      pads: [
        { family: 'playstation', name: 'DualSense Wireless Controller' },
        { family: 'xbox', name: 'Xbox Series X Controller' },
      ],
      sdlTypes: 'ok',
    });
    // The frame adapter still finds no frame in it, as before.
    expect(adaptRuntimeTelemetry(inputNoFrames)).toBeNull();
  });

  it('reads input beside frames, and the frame reader is unchanged by the new fields', () => {
    const input = adaptRuntimeInput(inputWithFrames)!;
    expect(input.activeFamily).toBe('pc');
    expect(input.mode).toBe('controller');
    expect(input.promptProfile).toBe('playstation');
    expect(input.sdlTypes).toBe('missing');
    expect(adaptRuntimeTelemetry(inputWithFrames)).toEqual(adaptRuntimeTelemetry(legacyWithFrames));
  });

  it('older reports without input fields still parse, with no input', () => {
    expect(adaptRuntimeInput(legacyWithFrames)).toBeNull();
    expect(adaptRuntimeInput(legacyNoFrames)).toBeNull();
    expect(adaptRuntimeTelemetry(legacyWithFrames)).not.toBeNull();
  });

  it('drops unknown values instead of trusting them', () => {
    const odd = {
      schema: 'nohitch.telemetry.v1',
      input: { active_family: 'gamecube', mode: 7, prompt_profile: 'auto', pads: 'x', sdl_types: 'new' },
    };
    expect(adaptRuntimeInput(odd)).toEqual({
      activeFamily: 'xbox',
      mode: 'auto',
      promptProfile: 'auto',
      pads: [],
      sdlTypes: 'missing',
    });
    expect(adaptRuntimeInput({ schema: 'other', input: {} })).toBeNull();
  });

  it('uses input only from a fresh, connected envelope', () => {
    expect(unwrapRuntimeInput(envelope(inputNoFrames))?.activeFamily).toBe('playstation');
    expect(unwrapRuntimeInput(envelope(inputNoFrames, false))).toBeNull();
    expect(unwrapRuntimeInput(null)).toBeNull();
  });
});

describe('device badge text', () => {
  it('names the PlayStation model from the Runtime pad name, in Auto', () => {
    const badge = describeDeviceBadge({ runtime: adaptRuntimeInput(inputNoFrames) });
    expect(badge.text).toBe('PS5 / PlayStation · Auto');
    expect(badge.family).toBe('playstation');
    expect(badge.source).toBe('runtime');
    expect(badge.notice).toBeNull();
  });

  it('shows Xbox and keyboard and mouse in Auto', () => {
    const base = adaptRuntimeInput(inputNoFrames)!;
    expect(describeDeviceBadge({ runtime: { ...base, activeFamily: 'xbox' } }).text).toBe('Xbox · Auto');
    expect(describeDeviceBadge({ runtime: { ...base, activeFamily: 'pc' } }).text).toBe('PC Keyboard & Mouse · Auto');
  });

  it('shows a locked Prompt Profile as locked, whatever was touched last', () => {
    const badge = describeDeviceBadge({ runtime: adaptRuntimeInput(inputWithFrames) });
    expect(badge.text).toBe('PlayStation · Locked');
    expect(badge.family).toBe('playstation');
  });

  it('names a DualShock 4 as PS4 and an unnamed PlayStation pad by family', () => {
    const base = adaptRuntimeInput(inputNoFrames)!;
    const ps4 = { ...base, pads: [{ family: 'playstation' as const, name: 'PS4 Controller' }] };
    expect(describeDeviceBadge({ runtime: ps4 }).text).toBe('PS4 / PlayStation · Auto');
    const plain = { ...base, pads: [{ family: 'playstation' as const, name: 'Controller' }] };
    expect(describeDeviceBadge({ runtime: plain }).text).toBe('PlayStation · Auto');
  });

  it('says when SDL3.dll is missing or too old', () => {
    const base = adaptRuntimeInput(inputNoFrames)!;
    const missing = describeDeviceBadge({ runtime: { ...base, activeFamily: 'xbox', sdlTypes: 'missing' } });
    // Migrated from the old Controls list: PlayStation pads need SDL3.dll beside the Runtime.
    expect(missing.notice).toMatch(/PlayStation controller needs SDL3\.dll next to nohitch-runtime\.exe/);
    // An SDL too old to tell types: the Runtime reports every pad, and the active one, as Xbox.
    const allXbox = base.pads.map((p) => ({ ...p, family: 'xbox' as const }));
    const old = describeDeviceBadge({ runtime: { ...base, activeFamily: 'xbox', pads: allXbox, sdlTypes: 'old' } });
    expect(old.notice).toMatch(/SDL3\.dll next to nohitch-runtime\.exe is too old/);
    expect(old.text).toBe('Xbox · Auto');
  });

  it('falls back to the local probe (telemetry off or no Runtime) and names a family only', () => {
    const badge = describeDeviceBadge({ runtime: null, probe: probeSample as InputDevices });
    expect(badge.text).toBe('PlayStation · Auto');
    expect(badge.source).toBe('probe');
    const none = describeDeviceBadge({
      probe: { ...(probeSample as InputDevices), pads: [], likely_family: 'pc' },
    });
    expect(none.text).toBe('PC Keyboard & Mouse · Auto');
  });

  it('says devices are not visible over Remote Desktop', () => {
    const badge = describeDeviceBadge({
      probe: { ...(probeSample as InputDevices), pads: [], keyboard: false, mouse: false, remote_desktop: true, likely_family: 'pc' },
    });
    expect(badge.notice).toMatch(/not visible over Remote Desktop/);
  });

  it('says so when nothing is known yet', () => {
    const badge = describeDeviceBadge({});
    expect(badge.source).toBe('none');
    expect(badge.text).toBe('Looking for devices…');
  });

  it('explains keyboard and mouse through the per-user Keymap', () => {
    const badge = describeDeviceBadge({ probe: { ...(probeSample as InputDevices), pads: [], likely_family: 'pc' } });
    // Migrated from the old Controls list (true since the per-user Keymap): the shipped
    // bindings.ini next to the Runtime seeds the player's own Keymap.
    expect(badge.hint).toMatch(/keyboard and mouse play as an Xbox controller/i);
    expect(badge.hint).toMatch(/bindings\.ini next to nohitch-runtime\.exe/);
  });
});

describe('device badge polling (ADR 0003)', () => {
  it('polls only while the Deck is visible and the title is not in front', () => {
    expect(shouldPollDeviceBadge({ documentHidden: false, launchState: 'standby' })).toBe(true);
    expect(shouldPollDeviceBadge({ documentHidden: true, launchState: 'standby' })).toBe(false);
    expect(shouldPollDeviceBadge({ documentHidden: false, launchState: 'hidden-gaming' })).toBe(false);
  });
});
