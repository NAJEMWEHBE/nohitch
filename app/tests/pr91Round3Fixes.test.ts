import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { planOverlayKeysEnv, trimOverlayKeys, validateOverlayKeys } from '../src/contracts/launch';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { translateBackendMessage } from '../src/i18n/backendMessages';
import { SUPPORTED_LOCALES } from '../src/i18n/index';

const LS = ' ';
const PS = ' ';
const NON_ENGLISH = SUPPORTED_LOCALES.map((l) => l.code).filter((c) => c !== 'en');

function panelHtml(overrides: Record<string, string>): string {
  return renderToStaticMarkup(
    createElement(ProfilesPanel, {
      activeProfile: { ...STOCK_PROFILES[1] },
      hardwareTier: 'nvidia-rtx',
      overrides,
      overlay: OVERLAY_DEFAULTS,
      onChangeOverlay: () => {},
      onChangeOverrides: () => {},
      onSelectHardwareTier: () => {},
      onChangeProfile: () => {},
      onRevertStock: () => {},
      onCacheReset: () => {},
      cacheResetMessage: null,
    })
  );
}

/** The hotkey row's markup: from its row start to the next row. */
function hotkeyRow(html: string): string {
  const rows = html.split('<div class="kd-pro-row ');
  const row = rows.find((r) => r.includes('kd-pro-hotkey-input'));
  if (!row) throw new Error('hotkey row not rendered');
  return row;
}

function hotkeyRowState(value: string): { badge: 'custom' | 'auto'; resetEnabled: boolean } {
  const row = hotkeyRow(panelHtml({ 'overlay-keys': value }));
  const badge = row.includes('kd-pro-badge is-custom') ? 'custom' : 'auto';
  const reset = row.match(/<button[^>]*kd-pro-reset-btn[^>]*>/);
  if (!reset) throw new Error('hotkey Reset button not rendered');
  return { badge, resetEnabled: !/\sdisabled=""/.test(reset[0]) };
}

/** The pre-fix trimOverlayKeys (regex), kept as the parity reference. */
const OLD_WS = '\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000';
const OLD_TRIM_RE = new RegExp(`^[${OLD_WS}]+|[${OLD_WS}]+$`, 'g');
const oldTrim = (value: string): string => value.replace(OLD_TRIM_RE, '');

describe('PR #91 round-3 review fixes', () => {
  describe('the "already set on this PC" warning is localized when the value holds U+2028/U+2029', () => {
    it('the line-separator value is valid, and its warning names it', () => {
      expect(validateOverlayKeys(`f12,${LS}f11`)).toBeNull();
      const plan = planOverlayKeysEnv(`f12,${LS}f11`, (n) => (n === 'LARP_OVERLAY_KEYS' ? 'rshift+f1' : undefined));
      expect(plan.set).toEqual([]);
      expect(plan.warnings).toHaveLength(1);
      expect(plan.warnings[0]).toContain(`(f12,${LS}f11)`);
    });

    it('every non-English locale translates it, with LS, PS, or neither in the value', () => {
      for (const value of [`f12,${LS}f11`, `f12,${PS}f11`, 'f12,f11']) {
        const warning = planOverlayKeysEnv(value, () => 'rshift+f1').warnings[0];
        for (const locale of NON_ENGLISH) {
          const out = translateBackendMessage(locale, warning);
          expect(out, `${locale}: ${JSON.stringify(value)}`).not.toBe(warning);
          expect(out, `${locale}: ${JSON.stringify(value)}`).not.toContain('is already set on this PC');
          expect(out).toContain(value);
        }
      }
    });

    it('every other free-text pattern also matches a value holding U+2028/U+2029', () => {
      const V = `a${LS}b${PS}c`;
      const samples = [
        `Title not found: ${V}`,
        `${V} not found next to the Control Deck (${V}).`,
        `Present mode ${V} is not one the Deck knows; nothing sent for it.`,
        `Upscaler mode ${V} is not one the Runtime takes (native, DLSS or FSR); LARP_UPSCALER not sent.`,
        `Upscaler quality ${V} has no Runtime scale; LARP_UPSCALER_SCALE not sent.`,
        `Compile workers ${V}: the Runtime takes 1 to 16, held to 16.`,
        `Compile workers ${V} is not a whole number; LARP_PIPELINE_WORKERS not sent.`,
        `Target FPS ${V} is not a whole number from 1 to 1000; LARP_FRAME_RATE not sent.`,
        `Pre-warm mode ${V} is not one the Runtime takes (smart, full or on_demand); LARP_PREWARM_MODE not sent.`,
        `Commit reserve ${V} GiB: the Runtime takes 1 to 64 GiB, held to 64.`,
        `Commit reserve ${V} is not a whole number; LARP_COMMIT_RESERVE_GB not sent.`,
        `FSR Frame Generation supports 2x only (${V} needs DLSS); LARP_FRAME_GENERATION held to 2x.`,
        `Frame generation multiplier ${V} is not one the Runtime takes (2x, 3x or 4x); LARP_FRAME_GENERATION held to 2x.`,
        `Window mode ${V} is not one the Runtime takes (borderless or windowed); LARP_BORDERLESS not sent.`,
        `Output resolution ${V} is not one the Runtime takes (auto, 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160); LARP_RESOLUTION not sent.`,
        `DPI awareness ${V} is not one the Runtime takes (off or on); LARP_EDGE_DPI_AWARE not sent.`,
        `Edge scaling ${V} is not one the Runtime takes (stretch or none); LARP_EDGE_SCALING not sent.`,
        `NVIDIA Reflex ${V} is not one the Runtime takes (off, on or boost); LARP_REFLEX not sent.`,
        `Upscaler sharpening ${V} is not one the Runtime takes (off or 0.1 to 1.0); LARP_SHARPENING not sent.`,
        `Anisotropic filtering ${V} is not one the Runtime takes (auto, 4, 8 or 16); LARP_ANISOTROPY not sent.`,
        `Sampler mip bias ${V} is not one the Runtime takes (auto, off, -0.5, -1.0 or -1.5); LARP_SAMPLER_MIP_BIAS not sent.`,
        `Texture detail ${V} is not one the Runtime takes (full, 0, 1 or 2); LARP_TEXTURE_DETAIL not sent.`,
        `DLSS preset ${V} is not one the Runtime takes (auto, E, F, J, K, L or M); LARP_DLSS_PRESET not sent.`,
        `VRAM alias sharing ${V} is not one the Runtime takes (auto, 1 or 0); LARP_ALIAS_SHARE not sent.`,
        `Pipeline cache cap ${V} GiB: the Runtime takes 1 to 64 GiB, held to 64.`,
        `Pipeline cache cap ${V} is not a whole number; LARP_PIPELINE_CACHE_CAP_GB not sent.`,
        `DirectStorage cache ${V} is not one the Runtime takes (auto, 2, 4, 8 or 16); LARP_DSTORAGE_CACHE_GB not sent.`,
        `CPU core placement ${V} is not one the Runtime takes (fast, fast-shared, title or free); LARP_CORES not sent.`,
        `Stall timeout ${V} is not a whole number from 0 to 600; LARP_STALL_S not sent.`,
        `Cannot find the Control Deck exe: ${V}`,
        `Cannot create state folder: ${V}`,
        `Cannot create launch log: ${V}`,
        `Cannot open launch log: ${V}`,
        `Could not set up Runtime tracking: ${V}`,
        `Could not start the Runtime: ${V}`,
        `Could not track the Runtime process: ${V}`,
        `Could not open file picker: ${V}`,
        `Could not read Runtime status: ${V}`,
        `Could not stop Runtime: ${V}`,
        `Cache clear refused: ${V}`,
        `${V} (the Runtime's data folder, LARP_DATA_DIR)`,
        `${V} (the Control Deck's state folder)`,
        `The shader cache had nothing to clear (${V}). Save data was not touched.`,
        `The shader cache had nothing to clear (${V}). 2 other files left alone. Save data was not touched.`,
        `Removed 3 shader cache files (${V}) from ${V}. Save data was not touched; the Runtime rebuilds shaders on the next launch.`,
      ];
      for (const sample of samples) {
        // Control: the plain-text form is a known message, so a miss below is the separator alone.
        const plain = sample.split(V).join('ab');
        expect(translateBackendMessage('de', plain), `plain: ${plain}`).not.toBe(plain);
        for (const locale of NON_ENGLISH) {
          const out = translateBackendMessage(locale, sample);
          expect(out, `${locale}: ${JSON.stringify(sample)}`).not.toBe(sample);
          expect(out, `${locale}: ${JSON.stringify(sample)}`).toContain(V);
        }
      }
    });
  });

  describe('the hotkey row badge and Reset follow the same Rust trim that Launch uses', () => {
    it('a lone byte-order mark (refused by Launch) shows custom with Reset enabled', () => {
      const err = validateOverlayKeys('﻿');
      expect(err).toBe('Enter two keys split by a comma (toggle,cycle), for example rshift+f12,rshift+f11.');
      expect(hotkeyRow(panelHtml({ 'overlay-keys': '﻿' }))).toContain('Enter two keys split by a comma');
      expect(hotkeyRowState('﻿')).toEqual({ badge: 'custom', resetEnabled: true });
    });

    it('a lone U+0085 (sends nothing) shows auto with Reset disabled', () => {
      expect(hotkeyRowState('\u0085')).toEqual({ badge: 'auto', resetEnabled: false });
    });

    it('controls: empty and spaces are auto, a real value is custom', () => {
      expect(hotkeyRowState('')).toEqual({ badge: 'auto', resetEnabled: false });
      expect(hotkeyRowState('   ')).toEqual({ badge: 'auto', resetEnabled: false });
      expect(hotkeyRowState('rshift+f12,rshift+f11')).toEqual({ badge: 'custom', resetEnabled: true });
    });
  });

  describe('trimOverlayKeys runs in linear time with the same results', () => {
    it('matches the old regex trim on edge cases and a seeded fuzz set', () => {
      const alphabet = [
        ...'\t\n\v\f\r \u0085         　',
        '﻿', '​', '᠎', '\u0000', '\u001c', 'a', 'Z', ',', '+', '_', '-',
        '\ud83d', '\ude00', '😀', 'K', 'é',
      ];
      const cases = ['', ' ', '\u0085', '﻿', ' ﻿ ', 'a', ' a ', `${LS}a${PS}`, 'a b', '  a  b  '];
      let seed = 0x9e3779b9;
      const rand = (n: number) => {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        return (seed >>> 0) % n;
      };
      for (let i = 0; i < 20000; i++) {
        let s = '';
        const len = rand(24);
        for (let j = 0; j < len; j++) s += alphabet[rand(alphabet.length)];
        cases.push(s);
      }
      for (const s of cases) {
        expect(trimOverlayKeys(s), JSON.stringify(s)).toBe(oldTrim(s));
      }
    });

    it('trims a 200k-space run between two keys well under 200 ms', () => {
      const long = `a${' '.repeat(200_000)}b`;
      const padded = `${' '.repeat(200_000)}${long}${'　'.repeat(200_000)}`;
      const start = performance.now();
      expect(trimOverlayKeys(long)).toBe(long);
      expect(trimOverlayKeys(padded)).toBe(long);
      expect(performance.now() - start).toBeLessThan(200);
    });

    it('the panel renders a 200k-space hotkey value in well under 3 s', () => {
      panelHtml({}); // warm-up, so the timing covers the value alone
      const start = performance.now();
      const html = panelHtml({ 'overlay-keys': `a${' '.repeat(200_000)}b` });
      expect(performance.now() - start).toBeLessThan(3000);
      expect(hotkeyRow(html)).toContain('kd-pro-badge is-custom');
    });
  });
});
