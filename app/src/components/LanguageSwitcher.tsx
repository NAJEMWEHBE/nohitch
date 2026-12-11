import { useEffect, useRef, useState } from 'react';
import { SUPPORTED_LOCALES, type LocaleCode } from '../i18n/index';
import { useI18n } from '../i18n/context';
import { IconGlobe } from './Icons';

export interface LanguageSwitcherProps {
  variant: 'topbar' | 'settings';
}

export function LanguageSwitcher({ variant }: LanguageSwitcherProps) {
  const { locale, meta, setLocale, t } = useI18n();
  const [open, setOpen] = useState(false);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!open || variant !== 'topbar') return;

    const handlePointerDown = (event: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };

    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [open, variant]);

  const selectLocale = (code: LocaleCode) => {
    setLocale(code);
    setOpen(false);
  };

  if (variant === 'settings') {
    return (
      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">{t('language.label')}</h2>
            <div className="kd-subtitle">{t('language.switcherHint')}</div>
          </div>
          <span className="kd-status-value is-amber">
            <bdi dir={meta.dir}>{meta.nativeName}</bdi> ({meta.shortCode})
          </span>
        </div>
        <div className="kd-panel-body">
          <div className="kd-lang-grid" role="group" aria-label={t('language.ariaLabel')}>
            {SUPPORTED_LOCALES.map((item) => {
              const active = item.code === locale;
              return (
                <button
                  key={item.code}
                  type="button"
                  lang={item.code}
                  aria-pressed={active}
                  className={`kd-lang-tile ${active ? 'is-active' : ''}`}
                  onClick={() => selectLocale(item.code)}
                >
                  <span className={`kd-lamp ${active ? 'is-live' : ''}`} />
                  <bdi dir={item.dir}>{item.nativeName}</bdi>
                  <span style={{ fontSize: 11, opacity: 0.75 }}>{item.shortCode}</span>
                </button>
              );
            })}
          </div>
        </div>
      </div>
    );
  }

  return (
    <div ref={containerRef} className="kd-lang-switcher">
      <button
        ref={triggerRef}
        type="button"
        className="kd-lang-trigger"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={t('language.ariaLabel')}
        title={`${t('language.label')}: ${meta.nativeName}`}
        onClick={() => setOpen((prev) => !prev)}
      >
        <IconGlobe size={15} />
        <span className="kd-lang-code">{meta.shortCode}</span>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" style={{ opacity: 0.75 }}>
          <polyline
            points={open ? '2,6.5 5,3.5 8,6.5' : '2,3.5 5,6.5 8,3.5'}
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="square"
          />
        </svg>
      </button>

      <div
        role="listbox"
        aria-label={t('language.ariaLabel')}
        className="kd-lang-menu"
        hidden={!open}
      >
        {SUPPORTED_LOCALES.map((item) => {
          const active = item.code === locale;
          return (
            <button
              key={item.code}
              type="button"
              role="option"
              aria-selected={active}
              lang={item.code}
              className={`kd-lang-option ${active ? 'is-active' : ''}`}
              onClick={() => selectLocale(item.code)}
            >
              <bdi dir={item.dir}>{item.nativeName}</bdi>
              <span className="kd-lang-option-meta">
                <span>{item.shortCode}</span>
                <span className={`kd-lamp ${active ? 'is-live' : ''}`} />
              </span>
            </button>
          );
        })}
      </div>
    </div>
  );
}
