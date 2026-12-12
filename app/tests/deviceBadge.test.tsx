/// <reference types="vite/client" />
import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { DeviceBadge } from '../src/components/DeviceBadge';
import { adaptRuntimeInput, describeDeviceBadge, type InputDevices } from '../src/contracts/inputDevice';
import appSource from '../src/App.tsx?raw';
import inputNoFrames from './fixtures/runtime/telemetry-input-no-frames.json';
import probeSample from './fixtures/ipc/InputDevices.json';

const text = (markup: string) =>
  markup
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#x27;/g, "'")
    .replace(/&amp;/g, '&')
    .replace(/\s+/g, ' ');

const runtime = adaptRuntimeInput(inputNoFrames)!;

describe('the device badge on the main Deck', () => {
  it('shows the device the Runtime saw last and its Prompt Profile', () => {
    const html = renderToStaticMarkup(<DeviceBadge badge={describeDeviceBadge({ runtime })} />);
    expect(text(html)).toContain('PS5 / PlayStation · Auto');
    expect(text(html)).toContain('Last used in the game');
  });

  it('shows the local probe when the Runtime says nothing', () => {
    const html = renderToStaticMarkup(
      <DeviceBadge badge={describeDeviceBadge({ probe: probeSample as InputDevices })} />
    );
    expect(text(html)).toContain('PlayStation · Auto');
    expect(text(html)).toContain('Connected now');
  });

  // Migrated from the old Controls list: PlayStation pads need SDL3.dll beside the Runtime.
  it('ties PlayStation pads to SDL3.dll beside the Runtime when it is missing', () => {
    const badge = describeDeviceBadge({ runtime: { ...runtime, activeFamily: 'xbox', sdlTypes: 'missing' } });
    const html = renderToStaticMarkup(<DeviceBadge badge={badge} />);
    expect(text(html)).toMatch(/PlayStation controller needs SDL3\.dll next to nohitch-runtime\.exe/);
    expect(html).toContain('role="status"');
  });

  // Migrated from the old Controls list, made true for the per-user Keymap (Ticket 01).
  it('ties keyboard and mouse to the bindings.ini beside the Runtime, through the player Keymap', () => {
    const badge = describeDeviceBadge({ runtime: { ...runtime, activeFamily: 'pc' } });
    const html = renderToStaticMarkup(<DeviceBadge badge={badge} />);
    expect(text(html)).toMatch(/keyboard and mouse play as an Xbox controller/i);
    expect(text(html)).toMatch(/your own Keymap/);
  });

  it('opens the Controls tab when the Deck gives it a way to', () => {
    const linked = renderToStaticMarkup(<DeviceBadge badge={describeDeviceBadge({ runtime })} onOpenControls={() => {}} />);
    expect(linked).toMatch(/<button[^>]*aria-label="Input device: PS5 \/ PlayStation · Auto. Open the Controls tab"/);
    // Until the Controls tab exists the badge is plain text, not a dead button.
    const plain = renderToStaticMarkup(<DeviceBadge badge={describeDeviceBadge({ runtime })} />);
    expect(plain).not.toContain('<button');
  });

  // Migrated from the old Controls list's "release layout" claim: the read-only list of the
  // release's keys is gone from the main Deck; the badge stands in its place.
  it('replaces the old read-only Controls list on the main Deck', () => {
    const oldList = import.meta.glob('../src/components/ControlsList.tsx');
    expect(Object.keys(oldList)).toEqual([]);
    expect(appSource).not.toContain('ControlsList');
    expect(appSource).toContain('<DeviceBadge');
  });
});
