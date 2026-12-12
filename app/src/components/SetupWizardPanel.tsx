import { useState } from 'react';
import {
  SETUP_STEPS,
  setupStepStatus,
  type HostProbeRunState,
  type SetupStep,
} from '../contracts/setupWizard';
import { useI18n } from '../i18n/context';
import type { TranslationKey } from '../i18n/types';
import { NO_REPLACEMENT_SHADERS_LABEL } from '../contracts/telemetry';

interface SetupWizardPanelProps {
  shaderCount: number;
  hardwareLabel: string;
  hostProbeSummary: string | null;
  onRunHostProbe: () => void;
  onComplete: () => void;
}

const STEP_TITLE_KEYS: Readonly<Record<string, TranslationKey>> = {
  probe: 'setup.step.probe.title',
  bootstrap: 'setup.step.bootstrap.title',
  shaders: 'setup.step.shaders.title',
};

const STEP_DETAIL_KEYS: Readonly<Record<string, TranslationKey>> = {
  probe: 'setup.step.probe.detail',
  bootstrap: 'setup.step.bootstrap.detail',
  shaders: 'setup.step.shaders.detail',
};

export function SetupWizardPanel({
  shaderCount,
  hardwareLabel,
  hostProbeSummary,
  onRunHostProbe,
  onComplete,
}: SetupWizardPanelProps) {
  const { t } = useI18n();
  // Only the real host probe runs; there is no timer and no simulated progress.
  const [probeRun, setProbeRun] = useState<HostProbeRunState>('not-run');
  const [recoveryPreview, setRecoveryPreview] = useState<'checksum' | 'crash' | null>(null);

  const performedSteps = SETUP_STEPS.filter((s) => s.performed);
  const previewSteps = SETUP_STEPS.filter((s) => !s.performed);
  const notBuiltLabel = t('setup.notBuiltLabel');

  const runProbe = () => {
    setRecoveryPreview(null);
    setProbeRun('requested');
    onRunHostProbe();
  };

  const localizeStepStatus = (step: SetupStep): { text: string; checked: boolean } => {
    const raw = setupStepStatus(step, probeRun, hostProbeSummary);
    if (raw === 'Preview') return { text: t('setup.status.preview'), checked: false };
    if (raw === 'Checked') return { text: t('setup.status.checked'), checked: true };
    if (raw === 'Not run yet') return { text: t('setup.status.notRunYet'), checked: false };
    return { text: t('setup.status.desktopOnly'), checked: false };
  };

  const stepRow = (step: SetupStep) => {
    const { text: statusText, checked } = localizeStepStatus(step);
    const title = Object.hasOwn(STEP_TITLE_KEYS, step.id) ? t(STEP_TITLE_KEYS[step.id]) : step.title;
    const detail = Object.hasOwn(STEP_DETAIL_KEYS, step.id) ? t(STEP_DETAIL_KEYS[step.id]) : step.detail;
    return (
      <div key={step.id} className="kd-check-row">
        <span className={`kd-lamp ${step.performed && hostProbeSummary ? 'is-live' : ''}`} />
        <strong style={{ fontWeight: 600 }}>{title}</strong>
        <span style={{ color: 'var(--kd-text-mid)' }}>{detail}</span>
        <span style={{ color: checked ? 'var(--kd-text-hi)' : 'var(--kd-text-low)', fontWeight: 600 }}>
          {statusText}
        </span>
      </div>
    );
  };

  const recoveryPreviewText =
    recoveryPreview === 'checksum'
      ? t('setup.checksumPreviewText')
      : recoveryPreview === 'crash'
        ? t('setup.crashRollbackPreviewText')
        : null;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">{t('setup.panelTitle')}</h2>
            <div className="kd-subtitle">{t('setup.cleanRoomPromise')}</div>
          </div>
          <div className="kd-row-actions">
            <button type="button" className="kd-key" onClick={runProbe}>
              {probeRun === 'requested' ? t('setup.runProbeAgain') : t('setup.runProbe')}
            </button>
            <button type="button" className="kd-key is-muted" onClick={onComplete}>
              {t('setup.continueToCompact')}
            </button>
          </div>
        </div>

        <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
          <span className="kd-label">
            {hostProbeSummary
              ? t('setup.measuredHost', { summary: hostProbeSummary })
              : t('setup.selectedProfilePreview', { hardwareLabel })}{' '}
            · {shaderCount === 0 ? NO_REPLACEMENT_SHADERS_LABEL : t('setup.bundledShadersCount', { count: shaderCount })}
          </span>

          <div style={{ border: 'var(--kd-rule)' }}>{performedSteps.map(stepRow)}</div>

          <div className="kd-label">{t('setup.previewBanner')}</div>
          <div style={{ border: 'var(--kd-rule)', opacity: 0.75 }}>{previewSteps.map(stepRow)}</div>
        </div>
      </div>

      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">{t('setup.recoveryTitle')}</h2>
            <div className="kd-subtitle">{t('setup.recoverySubtitle', { notBuiltLabel })}</div>
          </div>
          <div className="kd-row-actions">
            <button
              type="button"
              className="kd-key is-muted"
              onClick={() => setRecoveryPreview('checksum')}
            >
              {t('setup.previewChecksumBtn', { notBuiltLabel })}
            </button>
            <button
              type="button"
              className="kd-key is-muted"
              onClick={() => setRecoveryPreview('crash')}
            >
              {t('setup.previewCrashBtn', { notBuiltLabel })}
            </button>
          </div>
        </div>
        <div className="kd-panel-body">
          {recoveryPreviewText ? (
            <div style={{ borderInlineStart: '3px solid var(--kd-kerosene)', paddingInlineStart: 14 }}>
              <div style={{ fontWeight: 600 }}>{recoveryPreviewText}</div>
            </div>
          ) : (
            <div className="kd-subtitle">{t('setup.portableModeNote', { notBuiltLabel })}</div>
          )}
        </div>
      </div>
    </div>
  );
}
