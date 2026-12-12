import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import {
  LAUNCHER_EXTRAS,
  launcherExtrasFor,
  launchSettingsFor,
  planOverlayKeysEnv,
  planRuntimeEnv,
  validateOverlayKeys,
} from '../src/contracts/launch';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { translateBackendMessage } from '../src/i18n/backendMessages';
import { I18nProvider } from '../src/i18n/context';
import { SUPPORTED_LOCALES } from '../src/i18n/index';

function panelHtml(overrides: Record<string, string>, locale?: string): string {
  const panel = createElement(ProfilesPanel, {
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
  });
  const tree = locale
    ? createElement(I18nProvider, { initialLocale: locale as never, storage: null }, panel)
    : panel;
  return renderToStaticMarkup(tree);
}

describe('PR #91 round-2 review fixes', () => {
  describe('panel validates the same trimmed overlay hotkeys that Launch sends', () => {
    const typed = 'rshift+f12,rshift+f11\t';

    it('Launch sends the trimmed value with no warning', () => {
      const sent = launchSettingsFor({ ...STOCK_PROFILES[1] }, true, { 'overlay-keys': typed }).overlayKeys;
      expect(sent).toBe('rshift+f12,rshift+f11');
      expect(planOverlayKeysEnv(sent)).toEqual({ set: [['LARP_OVERLAY_KEYS', 'rshift+f12,rshift+f11']], warnings: [] });
    });

    it('the panel shows no inline error and no "not sent" warning for a trailing tab', () => {
      const html = panelHtml({ 'overlay-keys': typed });
      expect(html).not.toContain('cannot contain tabs');
      expect(html).not.toContain('LARP_OVERLAY_KEYS not sent');
      expect(html).toContain('LARP_OVERLAY_KEYS=rshift+f12,rshift+f11 ');
    });

    it('the panel still flags a tab inside the value, which Launch also refuses', () => {
      const html = panelHtml({ 'overlay-keys': 'rshift+f12,\trshift+f11' });
      expect(html).toContain('cannot contain tabs');
      expect(html).toContain('LARP_OVERLAY_KEYS not sent');
    });
  });

  describe('"Sent at launch" preview leaves out LARP_RESOLUTION_MAX when a resolution is picked', () => {
    it('launcherExtrasFor mirrors launcher.rs: an explicit LARP_RESOLUTION skips the display cap', () => {
      const explicit = planRuntimeEnv(launchSettingsFor({ ...STOCK_PROFILES[1] }, true, { 'output-resolution': '2560x1440' }));
      expect(explicit.set).toContainEqual(['LARP_RESOLUTION', '2560x1440']);
      const names = launcherExtrasFor(explicit.set).map((l) => l.split('=')[0]);
      expect(names).not.toContain('LARP_RESOLUTION_MAX');
      expect(names).toEqual(LAUNCHER_EXTRAS.map((l) => l.split('=')[0]).filter((n) => n !== 'LARP_RESOLUTION_MAX'));

      const auto = planRuntimeEnv(launchSettingsFor({ ...STOCK_PROFILES[1] }, true, { 'output-resolution': 'Auto' }));
      expect(launcherExtrasFor(auto.set)).toEqual([...LAUNCHER_EXTRAS]);
    });

    it('the panel preview omits LARP_RESOLUTION_MAX for 2560x1440 and keeps it on Auto', () => {
      expect(panelHtml({ 'output-resolution': '2560x1440' })).not.toContain('LARP_RESOLUTION_MAX=');
      expect(panelHtml({ 'output-resolution': '2560x1440' })).toContain('LARP_RESOLUTION=2560x1440');
      expect(panelHtml({ 'output-resolution': 'Auto' })).toContain('LARP_RESOLUTION_MAX=');
      expect(panelHtml({})).toContain('LARP_RESOLUTION_MAX=');
    });
  });

  describe('an empty modifier ("+f12") is localized', () => {
    const raw = '"" is not a valid modifier.';

    it('the validator produces the empty-quoted modifier error for a leading plus', () => {
      expect(validateOverlayKeys('+f12,rshift+f11')).toBe(raw);
    });

    it('every non-English locale translates the bare error and the refused warning', () => {
      const warning = planOverlayKeysEnv('+f12,rshift+f11').warnings[0];
      expect(warning).toContain(raw);
      for (const meta of SUPPORTED_LOCALES) {
        if (meta.code === 'en') {
          expect(translateBackendMessage('en', raw)).toBe(raw);
          continue;
        }
        const bare = translateBackendMessage(meta.code, raw);
        expect(bare, `${meta.code} leaves "${raw}" in English`).not.toBe(raw);
        const wrapped = translateBackendMessage(meta.code, warning);
        expect(wrapped, `${meta.code} leaves the refused warning in English`).not.toContain('is not a valid modifier');
        expect(wrapped).not.toContain('refused');
      }
      expect(translateBackendMessage('ar', raw)).toMatch(/[؀-ۿ]/);
      expect(translateBackendMessage('de', raw)).toContain('Zusatztaste');
      expect(translateBackendMessage('ja', raw)).toContain('修飾キー');
    });

    it('the Arabic, German and Japanese panels show the translated error, not raw English', () => {
      for (const locale of ['ar', 'de', 'ja']) {
        const html = panelHtml({ 'overlay-keys': '+f12,rshift+f11' }, locale);
        expect(html, locale).not.toContain('is not a valid modifier');
      }
    });

    it('sibling hotkey errors with an empty or line-separator token are localized too', () => {
      const lineSep = validateOverlayKeys('rshift+f12,rshift x+f11');
      expect(lineSep).toBe('"rshift x" is not a valid modifier.');
      const samples = [
        '"" is not a recognised key.',
        lineSep!,
        'r x is not here', // control: an unknown message stays as it is
        ...planOverlayKeysEnv('rshift+f12,rshift x+f11').warnings,
      ];
      for (const sample of samples) {
        for (const meta of SUPPORTED_LOCALES) {
          if (meta.code === 'en') continue;
          const out = translateBackendMessage(meta.code, sample);
          if (sample.startsWith('r x')) {
            expect(out).toBe(sample);
          } else {
            expect(out, `${meta.code}: ${sample}`).not.toBe(sample);
            expect(out, `${meta.code}: ${sample}`).not.toContain('is not a');
          }
        }
      }
    });
  });

  describe('hotkey validation follows the Rust launcher byte for byte', () => {
    it('a byte-order mark inside the value is refused, as in Rust (JS trim would drop it)', () => {
      expect(validateOverlayKeys('rshift+f12,﻿rshift+f11')).not.toBeNull();
      expect(validateOverlayKeys('﻿rshift+f12,rshift+f11')).not.toBeNull();
      expect(planOverlayKeysEnv('rshift+f12,﻿rshift+f11').set).toEqual([]);
    });

    it('the Kelvin sign is not lowercased to k, as in Rust (ASCII lowercasing only)', () => {
      expect(validateOverlayKeys('rshift+K,rshift+f11')).not.toBeNull();
      expect(validateOverlayKeys('rshift+K,rshift+f11')).toBeNull();
      expect(planOverlayKeysEnv('rshift+K,rshift+f11').set).toEqual([]);
    });

    it('C1 control characters are refused as control characters, as in Rust', () => {
      expect(validateOverlayKeys('rshift+f12,rshift+f11\u0085')).toBe(
        'Overlay hotkeys cannot contain tabs or control characters.'
      );
    });

    it('Launch keeps a leading byte-order mark so the panel and the Runtime refuse the same value', () => {
      const sent = launchSettingsFor({ ...STOCK_PROFILES[1] }, true, { 'overlay-keys': '﻿rshift+f12,rshift+f11' })
        .overlayKeys;
      expect(sent).toBe('﻿rshift+f12,rshift+f11');
      expect(planOverlayKeysEnv(sent).set).toEqual([]);
    });
  });
});
