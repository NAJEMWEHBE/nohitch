import { recommendForHost, type AutoDetectProbe, type AutoDetectResult } from './autoDetect';
import { getQuickGuideControlsCard } from './controlsStrings';
import { DECK_CHOICES_STORAGE_KEY } from './deckChoices';
import type { LaunchSettingId, SettingsState } from './settingOrigins';
import {
  applyTicked,
  buildSetupSheet,
  defaultTicks,
  vrrChangesTarget,
  type ApplyResult,
  type SheetRow,
} from './setupSheet';
import type { HardwareVendor, UpscalerMode } from './telemetry';
import type { HostProbeReport } from '../services/tauriBridge';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';

export const QUICK_GUIDE_SEEN_KEY = 'nohitch.quick-guide.seen.v1';
export const QUICK_GUIDE_TITLE_EXE_KEY = 'nohitch.titleExe';

export interface GuideStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export type QuickGuideStepId = 'folder' | 'gpu' | 'title' | 'preflight' | 'modes' | 'controls';

export interface QuickGuideStep {
  id: QuickGuideStepId;
  stepNumber: number;
  title: string;
  headline: string;
  summary: string;
  bullets: readonly string[];
}

export interface QuickGuideFix {
  id: string;
  title: string;
  symptom: string;
  fix: string;
}

export interface FolderStatusView {
  state: 'preview' | 'safe' | 'warning';
  path: string | null;
  headline: string;
  detail: string;
}

export interface QuickGuideDeferredRow {
  id: LaunchSettingId;
  label: string;
  now: string;
  recommended: string;
  userSet: boolean;
}

export interface QuickGuideRecommendationBundle {
  rec: AutoDetectResult;
  rows: SheetRow[];
  ticked: LaunchSettingId[];
  tickedRows: SheetRow[];
  deferredRows: QuickGuideDeferredRow[];
  vrrMatters: boolean;
  targetFpsWaitingOnVrr: boolean;
  allRowsMatch: boolean;
  apply: () => ApplyResult;
}

const UPSCALER_LABELS: Record<UpscalerMode, string> = {
  dlss_sr: 'DLSS Super Resolution',
  dlss_rr: 'DLSS Ray Reconstruction',
  fsr: 'AMD FSR',
  native: 'Native',
  xess: 'XeSS',
  unknown: 'Unknown',
};

/** Maps internal upscaler ids (`dlss_sr`, `fsr`, etc.) to plain human-readable labels. */
export function formatUpscalerLabel(mode: UpscalerMode | string, t: TranslateFn = defaultTranslate): string {
  if (mode === 'native') return t('quickGuide.upscaler.native');
  if (mode === 'dlss_sr') return t('quickGuide.upscaler.dlss_sr');
  if (mode === 'dlss_rr') return t('quickGuide.upscaler.dlss_rr');
  if (mode === 'fsr') return t('quickGuide.upscaler.fsr');
  if (mode === 'xess') return t('quickGuide.upscaler.xess');
  if (mode === 'unknown') return t('quickGuide.upscaler.unknown');
  return Object.hasOwn(UPSCALER_LABELS, mode) ? UPSCALER_LABELS[mode as UpscalerMode] : mode;
}

/** Formats a setup-sheet row value for Card 2 without ever showing raw internal ids. */
export function formatQuickGuideRowValue(
  row: SheetRow,
  which: 'now' | 'recommended',
  t: TranslateFn = defaultTranslate
): string {
  if (row.id === 'upscaler') {
    return formatUpscalerLabel(which === 'now' ? row.nowValue : row.recValue, t);
  }
  return which === 'now' ? row.now : row.recommended;
}

/**
 * Returns true ONLY on a brand-new install: no seen flag, no saved Deck choices,
 * and no saved title executable. Returning users never get interrupted by the modal.
 */
export function shouldAutoOpenQuickGuide(storage: GuideStorage): boolean {
  try {
    const seen = storage.getItem(QUICK_GUIDE_SEEN_KEY)?.trim() ?? '';
    const choices = storage.getItem(DECK_CHOICES_STORAGE_KEY)?.trim() ?? '';
    const titleExe = storage.getItem(QUICK_GUIDE_TITLE_EXE_KEY)?.trim() ?? '';
    return seen.length === 0 && choices.length === 0 && titleExe.length === 0;
  } catch {
    return false;
  }
}

export function markQuickGuideSeen(storage: GuideStorage): void {
  try {
    storage.setItem(QUICK_GUIDE_SEEN_KEY, '1');
  } catch {
    // Storage blocked or full: dismissal still applies to the active session.
  }
}

const CONTROLS_GUIDE_CARD = getQuickGuideControlsCard('en');

export const QUICK_GUIDE_CONTROLS_CTA = CONTROLS_GUIDE_CARD.cta;

export const QUICK_GUIDE_STEPS: readonly QuickGuideStep[] = [
  {
    id: 'folder',
    stepNumber: 1,
    title: 'Safe folder',
    headline: 'Keep NoHitch in a plain local folder',
    summary:
      'Extract NoHitch to a short local path like C:\\Games\\NoHitch. Stay outside OneDrive and Program Files so cloud sync and Windows permissions never block cache writes.',
    bullets: [
      'Recommended folder: C:\\Games\\NoHitch on a local drive.',
      'Avoid OneDrive folders — cloud sync can lock shader cache files during play.',
      'Avoid Program Files — Windows write restrictions can block logs and updates.',
    ],
  },
  {
    id: 'gpu',
    stepNumber: 2,
    title: 'Detect your GPU',
    headline: 'Match launch settings to your hardware',
    summary:
      'Run live hardware detection to inspect your graphics card, VRAM, system RAM, and monitor refresh rate, then apply balanced settings in one click.',
    bullets: [
      'Reads GPU vendor, VRAM, CPU cores, RAM, and display refresh rate via DXGI.',
      'One-click apply runs the balanced Auto-Detect setup sheet for your PC.',
      'Open All Settings anytime to review or override individual launch values.',
    ],
  },
  {
    id: 'title',
    stepNumber: 3,
    title: 'Pick your game .exe',
    headline: 'Point NoHitch at your own legal title',
    summary:
      'NoHitch is strictly clean-room: no account login, and no game files or keys are included. Select your own legal title executable such as C:\\Games\\MyTitle\\title.exe.',
    bullets: [
      'Local-only workflow — zero sign-ins and zero bundled game assets.',
      'Your selected path is stored locally on this PC for quick relaunches.',
      'Switch executables anytime from the top Runtime launcher bar.',
    ],
  },
  {
    id: 'preflight',
    stepNumber: 4,
    title: 'Preflight lights',
    headline: 'Read launch readiness in one glance',
    summary:
      'Preflight verifies folder safety, shader precision guards, GPU vendor match, and cache isolation before the Runtime starts.',
    bullets: [
      'Green READY: every check is clear and launch is ready.',
      'Amber CHECK: launch works, with an advisory worth reviewing.',
      'Red BLOCKED: launch pauses until the highlighted issue is resolved.',
    ],
  },
  {
    id: 'modes',
    stepNumber: 5,
    title: 'Play vs Tune',
    headline: 'Switch cleanly between gaming and pit-wall tuning',
    summary:
      'Use Compact Play (Ctrl+1) for everyday launches, or open Pit-Wall Bay (Ctrl+2) for live frametime telemetry and stall diagnostics. Animations pause while hidden or gaming.',
    bullets: [
      'Compact Play (Ctrl+1): streamlined launcher, quick profile switches, and preflight status.',
      'Pit-Wall Bay (Ctrl+2): live oscilloscope, 1% / 0.1% lows, VRAM, and commit budget.',
      'Hit a snag on Windows? Expand Stuck? Quick fixes below.',
    ],
  },
  {
    id: CONTROLS_GUIDE_CARD.id,
    stepNumber: 6,
    title: CONTROLS_GUIDE_CARD.title,
    headline: CONTROLS_GUIDE_CARD.headline,
    summary: CONTROLS_GUIDE_CARD.summary,
    bullets: CONTROLS_GUIDE_CARD.highlights,
  },
];

export const QUICK_GUIDE_FIXES: readonly QuickGuideFix[] = [
  {
    id: 'smartscreen',
    title: 'Windows SmartScreen pop-up',
    symptom: '"Windows protected your PC" blocks the first launch.',
    fix: 'Click More info, confirm the build came from the official NoHitch release, then choose Run anyway.',
  },
  {
    id: 'folder-access',
    title: 'OneDrive or Program Files access denied',
    symptom: 'Settings fail to save or shader cache writes report permission errors.',
    fix: 'Close NoHitch and move the full folder out of OneDrive or Program Files into C:\\Games\\NoHitch.',
  },
  {
    id: 'vcruntime',
    title: 'Missing VCRUNTIME140.dll',
    symptom: 'Windows reports VCRUNTIME140.dll or MSVCP140.dll was not found.',
    fix: 'Install the official Microsoft Visual C++ 2015-2022 Redistributable (x64) and relaunch NoHitch.',
  },
  {
    id: 'blocked-zip',
    title: 'Blocked ZIP files after download',
    symptom: 'Extracted executables or DLLs fail to start or silently close.',
    fix: 'Right-click the downloaded .zip file, open Properties, tick Unblock, click Apply, and extract again into C:\\Games\\NoHitch.',
  },
  {
    id: 'overlay-conflicts',
    title: 'Extra overlay conflicts',
    symptom: 'Unexpected frame spikes, black screen, or hook clashes at startup.',
    fix: 'Temporarily turn off third-party FPS counters, capture overlays, or tuning hooks while testing NoHitch.',
  },
];

export function getQuickGuideSteps(t: TranslateFn = defaultTranslate): QuickGuideStep[] {
  return [
    {
      id: 'folder',
      stepNumber: 1,
      title: t('quickGuide.step.folder.title'),
      headline: t('quickGuide.step.folder.headline'),
      summary: t('quickGuide.step.folder.summary'),
      bullets: [
        t('quickGuide.step.folder.bullet1'),
        t('quickGuide.step.folder.bullet2'),
        t('quickGuide.step.folder.bullet3'),
      ],
    },
    {
      id: 'gpu',
      stepNumber: 2,
      title: t('quickGuide.step.gpu.title'),
      headline: t('quickGuide.step.gpu.headline'),
      summary: t('quickGuide.step.gpu.summary'),
      bullets: [
        t('quickGuide.step.gpu.bullet1'),
        t('quickGuide.step.gpu.bullet2'),
        t('quickGuide.step.gpu.bullet3'),
      ],
    },
    {
      id: 'title',
      stepNumber: 3,
      title: t('quickGuide.step.title.title'),
      headline: t('quickGuide.step.title.headline'),
      summary: t('quickGuide.step.title.summary'),
      bullets: [
        t('quickGuide.step.title.bullet1'),
        t('quickGuide.step.title.bullet2'),
        t('quickGuide.step.title.bullet3'),
      ],
    },
    {
      id: 'preflight',
      stepNumber: 4,
      title: t('quickGuide.step.preflight.title'),
      headline: t('quickGuide.step.preflight.headline'),
      summary: t('quickGuide.step.preflight.summary'),
      bullets: [
        t('quickGuide.step.preflight.bullet1'),
        t('quickGuide.step.preflight.bullet2'),
        t('quickGuide.step.preflight.bullet3'),
      ],
    },
    {
      id: 'modes',
      stepNumber: 5,
      title: t('quickGuide.step.modes.title'),
      headline: t('quickGuide.step.modes.headline'),
      summary: t('quickGuide.step.modes.summary'),
      bullets: [
        t('quickGuide.step.modes.bullet1'),
        t('quickGuide.step.modes.bullet2'),
        t('quickGuide.step.modes.bullet3'),
      ],
    },
    {
      id: 'controls',
      stepNumber: 6,
      title: t('quickGuide.controls.title'),
      headline: t('quickGuide.controls.headline'),
      summary: t('quickGuide.controls.summary'),
      bullets: [
        t('quickGuide.controls.highlight1'),
        t('quickGuide.controls.highlight2'),
        t('quickGuide.controls.highlight3'),
      ],
    },
  ];
}

export function getQuickGuideFixes(t: TranslateFn = defaultTranslate): QuickGuideFix[] {
  return [
    {
      id: 'smartscreen',
      title: t('quickGuide.fix.smartscreen.title'),
      symptom: t('quickGuide.fix.smartscreen.symptom'),
      fix: t('quickGuide.fix.smartscreen.fix'),
    },
    {
      id: 'folder-access',
      title: t('quickGuide.fix.folder-access.title'),
      symptom: t('quickGuide.fix.folder-access.symptom'),
      fix: t('quickGuide.fix.folder-access.fix'),
    },
    {
      id: 'vcruntime',
      title: t('quickGuide.fix.vcruntime.title'),
      symptom: t('quickGuide.fix.vcruntime.symptom'),
      fix: t('quickGuide.fix.vcruntime.fix'),
    },
    {
      id: 'blocked-zip',
      title: t('quickGuide.fix.blocked-zip.title'),
      symptom: t('quickGuide.fix.blocked-zip.symptom'),
      fix: t('quickGuide.fix.blocked-zip.fix'),
    },
    {
      id: 'overlay-conflicts',
      title: t('quickGuide.fix.overlay-conflicts.title'),
      symptom: t('quickGuide.fix.overlay-conflicts.symptom'),
      fix: t('quickGuide.fix.overlay-conflicts.fix'),
    },
  ];
}

export function assessFolderStatus(
  probe: Pick<HostProbeReport, 'install_dir' | 'install_dir_safe' | 'install_dir_warning'> | null,
  t: TranslateFn = defaultTranslate,
  tBackend: (raw: string) => string = (raw) => raw
): FolderStatusView {
  if (!probe) {
    return {
      state: 'preview',
      path: null,
      headline: t('quickGuide.folder.previewHeadline'),
      detail: t('quickGuide.folder.previewDetail'),
    };
  }
  const path = probe.install_dir?.trim() || null;
  if (probe.install_dir_safe) {
    return {
      state: 'safe',
      path,
      headline: t('quickGuide.folder.safeHeadline'),
      detail: path
        ? t('quickGuide.folder.safeDetailPath', { path })
        : t('quickGuide.folder.safeDetailGeneric'),
    };
  }
  return {
    state: 'warning',
    path,
    headline: t('quickGuide.folder.warningHeadline'),
    detail: probe.install_dir_warning
      ? tBackend(probe.install_dir_warning)
      : t('quickGuide.folder.warningDetailDefault'),
  };
}

export function formatHardwareSnapshot(
  probe: HostProbeReport,
  t: TranslateFn = defaultTranslate
): {
  gpu: string;
  vram: string;
  ram: string;
  display: string;
} {
  const gpu = probe.adapter_name?.trim() || t('quickGuide.gpu.notReported');
  const vram =
    probe.dedicated_vram_mb > 0
      ? t('quickGuide.gpu.vramValue', {
          gb: (probe.dedicated_vram_mb / 1024).toFixed(probe.dedicated_vram_mb % 1024 === 0 ? 0 : 1),
        })
      : t('quickGuide.gpu.vramUnknown');
  const ram =
    probe.total_ram_mb > 0
      ? t('quickGuide.gpu.ramValue', { gb: Math.round(probe.total_ram_mb / 1024) })
      : t('quickGuide.gpu.ramUnknown');
  const display =
    probe.display_refresh_hz > 0
      ? t('quickGuide.gpu.displayValue', { hz: Math.round(probe.display_refresh_hz) })
      : t('quickGuide.gpu.displayUnknown');
  return { gpu, vram, ram, display };
}

/**
 * Runs the real balanced Auto-Detect recommendation + setup sheet + apply pipeline
 * for Card 2's one-click Apply recommended settings action.
 * @param nvidiaFrameGenFiles NVIDIA's files are in place (the backend's `nvidia_frame_gen_status`):
 *   without them an RTX card is recommended the FSR upscaler, as in Auto-Detect.
 */
export function computeQuickGuideRecommendation(
  probe: AutoDetectProbe | null,
  current: SettingsState,
  touched: readonly LaunchSettingId[],
  vendor: HardwareVendor,
  nvidiaFrameGenFiles = false,
  t: TranslateFn = defaultTranslate
): QuickGuideRecommendationBundle {
  const rec = recommendForHost(probe, { bias: 'balanced', vrr: 'unsure', nvidiaFrameGenFiles, t });
  const rows = buildSetupSheet(current, rec, touched, vendor, t);
  const vrrMatters = vrrChangesTarget(probe, 'balanced');
  const vrrAnswered = !vrrMatters;
  const ticked = defaultTicks(rows, { vrrAnswered });
  const tickedRows = rows.filter((r) => ticked.includes(r.id));
  const deferredRows: QuickGuideDeferredRow[] = rows
    .filter((r) => !r.same && !ticked.includes(r.id))
    .map((r) => ({
      id: r.id,
      label: r.label,
      now: formatQuickGuideRowValue(r, 'now', t),
      recommended: formatQuickGuideRowValue(r, 'recommended', t),
      userSet: r.userSet,
    }));
  const targetFpsWaitingOnVrr =
    vrrMatters && deferredRows.some((r) => r.id === 'target-fps' && !r.userSet);
  const allRowsMatch = tickedRows.length === 0 && deferredRows.length === 0;
  return {
    rec,
    rows,
    ticked,
    tickedRows,
    deferredRows,
    vrrMatters,
    targetFpsWaitingOnVrr,
    allRowsMatch,
    apply: () => applyTicked(current, rec, ticked, touched, vendor, t),
  };
}
