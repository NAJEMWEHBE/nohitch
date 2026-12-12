import {
  barWidthPercent,
  type CommitFields,
  type CommitReadout,
  type RuntimeProcessStatus,
  type RuntimeStatusDisplayOptions,
} from '../contracts/launch';
import type { VramReadout } from '../contracts/runtimeFeed';
import type {
  HardwareVendor,
  StallCategory,
  StallDiagnostic,
  TelemetryFrame,
  TuningProfile,
  UpscalerMode,
} from '../contracts/telemetry';
import { translate } from './index';
import type { TranslationKey, TranslationParams } from './types';

export type TranslateFn = (key: TranslationKey, params?: TranslationParams) => string;

export const defaultTranslate: TranslateFn = (key, params) => translate('en', key, params);

const STOCK_NAME_KEYS: Readonly<Record<string, TranslationKey>> = {
  'stock-baseline': 'profiles.stock.stock-baseline.name',
  '60-fps-locked': 'profiles.stock.60-fps-locked.name',
  '120-fps-high-refresh': 'profiles.stock.120-fps-high-refresh.name',
  'low-commit-safe': 'profiles.stock.low-commit-safe.name',
  'auto-detected': 'profiles.stock.auto-detected.name',
};

const STOCK_PURPOSE_KEYS: Readonly<Record<string, TranslationKey>> = {
  'stock-baseline': 'profiles.stock.stock-baseline.purpose',
  '60-fps-locked': 'profiles.stock.60-fps-locked.purpose',
  '120-fps-high-refresh': 'profiles.stock.120-fps-high-refresh.purpose',
  'low-commit-safe': 'profiles.stock.low-commit-safe.purpose',
};

const UPSCALER_DESC_KEYS: Readonly<Record<UpscalerMode, TranslationKey>> = {
  native: 'profiles.desc.upscaler.native',
  dlss_sr: 'profiles.desc.upscaler.dlss_sr',
  fsr: 'profiles.desc.upscaler.fsr',
  xess: 'profiles.desc.upscaler.xess',
  dlss_rr: 'profiles.desc.upscaler.dlss_rr',
  unknown: 'profiles.desc.upscaler.unknown',
};

export function formatProfileName(profile: Pick<TuningProfile, 'id' | 'name'>, t: TranslateFn): string {
  return Object.hasOwn(STOCK_NAME_KEYS, profile.id) ? t(STOCK_NAME_KEYS[profile.id]) : profile.name;
}

export function formatProfileDescription(profile: TuningProfile, t: TranslateFn): string {
  const autoPrefix = 'Recommended for this PC: ';
  if (profile.id === 'auto-detected' && profile.description.startsWith(autoPrefix)) {
    const hardwareSummary = profile.description.slice(autoPrefix.length).replace(/\.$/, '');
    return t('profiles.stock.auto-detected.description', { hardwareSummary });
  }
  const upscaling = profile.upscalerMode === 'dlss_sr' || profile.upscalerMode === 'fsr';
  const upscalerText = Object.hasOwn(UPSCALER_DESC_KEYS, profile.upscalerMode)
    ? t(UPSCALER_DESC_KEYS[profile.upscalerMode])
    : profile.upscalerMode;
  const parts = [
    upscalerText,
    ...(profile.presentMode === 'frame_gen_dlss_g' && upscaling ? [t('profiles.desc.frameGen')] : []),
    ...(profile.presentMode === 'frame_gen_fsr' && upscaling ? [t('profiles.desc.frameGenFsr')] : []),
    t('profiles.desc.targetFps', { fps: profile.targetFps }),
    t('profiles.desc.compileWorkers', { count: profile.compileWorkersCap }),
    t('profiles.desc.commitReserve', { gb: profile.commitReserveGb }),
    t('profiles.desc.subrenderWorkers', { count: profile.subrenderWorkers }),
  ];
  const body = parts.join(t('common.listSeparator'));
  if (Object.hasOwn(STOCK_PURPOSE_KEYS, profile.id)) {
    return t('profiles.desc.withPurpose', { purpose: t(STOCK_PURPOSE_KEYS[profile.id]), body });
  }
  return `${body.charAt(0).toUpperCase()}${body.slice(1)}.`;
}

export function formatVerdict(verdict: 'READY' | 'CHECK' | 'BLOCKED', t: TranslateFn): string {
  if (verdict === 'BLOCKED') return t('preflight.verdictBlocked');
  if (verdict === 'CHECK') return t('preflight.verdictCheck');
  return t('preflight.verdictReady');
}

export function formatCommit(f: CommitFields, t: TranslateFn): CommitReadout {
  const gib = (mb: number) => (mb / 1024).toFixed(1);
  if (f.commit_budget_mb > 0 && Number.isFinite(f.commit_used_mb)) {
    const barPercent = barWidthPercent(f.commit_used_mb, f.commit_budget_mb);
    return {
      value: t('launch.commitValue', { used: gib(f.commit_used_mb) }),
      foot: t('launch.commitFootCap', { budget: gib(f.commit_budget_mb) }),
      barPercent,
      red: barPercent >= 88,
    };
  }
  if (typeof f.commit_available_mb === 'number' && Number.isFinite(f.commit_available_mb) && f.commit_available_mb > 0) {
    return {
      value: t('launch.commitFreeValue', { available: gib(f.commit_available_mb) }),
      foot: t('launch.commitFreeFoot'),
      barPercent: 0,
      red: false,
    };
  }
  return {
    value: t('launch.commitNotReported'),
    foot: t('launch.commitNotReportedFoot'),
    barPercent: 0,
    red: false,
  };
}

export function formatRuntimeStatus(
  status: RuntimeProcessStatus | null,
  t: TranslateFn,
  opts: RuntimeStatusDisplayOptions = {}
): string {
  if (!status || status.pid === null) return t('launch.statusNotStarted');
  if (status.running) return t('launch.statusRunning', { pid: status.pid });
  if (opts.stoppedByUser) return t('launch.statusStoppedByUser');
  const code = status.exit_code;
  const last = [...status.log_tail].reverse().find((l) => l.trim().length > 0);
  const lastText = last ? ` ${t('launch.statusLastOutput', { line: last.trim() })}` : '';
  if (code === 0) return `${t('launch.statusEndedZero')}${lastText}`;
  const base =
    code === null ? t('launch.statusStoppedNoCode') : t('launch.statusStoppedCode', { code });
  return `${base}${lastText}`;
}

export function formatMetricMsLocalized(
  ms: number | null | undefined,
  digits: number,
  t: TranslateFn
): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms <= 0) return '—';
  return `${ms.toFixed(digits)} ${t('deck.unitMs')}`;
}

export function formatVram(
  frame: Pick<TelemetryFrame, 'vram_used_mb' | 'vram_budget_mb'> | null | undefined,
  t: TranslateFn
): VramReadout {
  if (!frame) {
    return {
      primary: t('deck.vramNotAvailable'),
      unit: '',
      foot: t('deck.vramWaitingFoot'),
      barPercent: 0,
      overTarget: false,
    };
  }
  const used = Number.isFinite(frame.vram_used_mb) ? frame.vram_used_mb : 0;
  const budget = Number.isFinite(frame.vram_budget_mb) ? frame.vram_budget_mb : 0;
  if (used <= 0 && budget <= 0) {
    return {
      primary: t('deck.vramNotAvailable'),
      unit: '',
      foot: t('deck.vramNotReportedFoot'),
      barPercent: 0,
      overTarget: false,
    };
  }
  if (budget <= 0) {
    return {
      primary: (used / 1024).toFixed(1),
      unit: t('deck.vramUsedUnit'),
      foot: t('deck.vramBudgetNotReportedFoot'),
      barPercent: 0,
      overTarget: false,
    };
  }
  const pct = Math.max(0, Math.min(100, (used / budget) * 100));
  return {
    primary: (used / 1024).toFixed(1),
    unit: t('deck.vramBudgetUnit', { budget: (budget / 1024).toFixed(1) }),
    foot: '',
    barPercent: pct,
    overTarget: pct > 85,
  };
}

export function formatPrimaryControlLabels(
  input: {
    launchState: 'standby' | 'launching' | 'hidden-gaming';
    runtimeRunning: boolean;
    preflightVerdict: 'READY' | 'CHECK' | 'BLOCKED';
  },
  t: TranslateFn
): { topbarLabel: string; compactLabel: string } {
  const { launchState, runtimeRunning, preflightVerdict } = input;
  const topbarLabel =
    launchState === 'launching'
      ? t('topbar.launchStarting')
      : launchState === 'hidden-gaming'
        ? t('launch.resumeDeck')
        : runtimeRunning
          ? t('topbar.launchStopRuntime')
          : preflightVerdict === 'BLOCKED'
            ? t('topbar.launchInspectBlock')
            : t('topbar.launchStartRuntime');
  const compactLabel =
    preflightVerdict === 'BLOCKED'
      ? t('deck.fixPreflightBlock')
      : launchState === 'launching'
        ? t('topbar.launchStarting')
        : runtimeRunning
          ? t('topbar.launchStopRuntime')
          : t('deck.launchRuntimeCleanly');
  return { topbarLabel, compactLabel };
}

const UNWIRED_FIELD_KEYS: Partial<Record<keyof TuningProfile, TranslationKey>> = {
  commitReserveGb: 'launch.unwired.commitReserveGb',
  precisionGuardStrict: 'launch.unwired.precisionGuardStrict',
  vramShieldEnabled: 'launch.unwired.vramShieldEnabled',
  telemetryPauseWhenHidden: 'launch.unwired.telemetryPauseWhenHidden',
};

export function formatUnwiredProfileFieldLabel(
  field: keyof TuningProfile,
  fallback: string,
  t: TranslateFn
): string {
  const key = UNWIRED_FIELD_KEYS[field];
  return key ? t(key) : fallback;
}

const SETTINGS_GROUP_KEYS: Readonly<Record<string, TranslationKey>> = {
  All: 'settings.group.all',
  'Display & Ultrawide/HDR': 'settings.group.display',
  'Upscaling & Frame Generation': 'settings.group.upscalingFg',
  'Upscaling & Pacing': 'settings.group.upscalingPacing',
  'Graphics & Ray Tracing': 'settings.group.graphics',
  'Performance & Commit Budget': 'settings.group.performance',
  'Audio & Input': 'settings.group.audioInput',
  'Storage & Diagnostics': 'settings.group.storage',
};

export function formatSettingsGroupLabel(
  group: string,
  vendor: HardwareVendor,
  t: TranslateFn
): string {
  const resolved = group === 'Upscaling & Frame Generation' && vendor !== 'nvidia-rtx'
    ? 'Upscaling & Pacing'
    : group;
  return Object.hasOwn(SETTINGS_GROUP_KEYS, resolved) ? t(SETTINGS_GROUP_KEYS[resolved]) : resolved;
}

const RUNTIME_REMEDIATION_EXACT: Readonly<Record<string, TranslationKey>> = {
  'Update the graphics driver and close other programs using the GPU, then relaunch the Runtime.':
    'stalls.runtimeRemediation.gpu_hang',
  'Let shaders finish compiling once; lower compile workers if the PC stays busy.':
    'stalls.runtimeRemediation.shader_compile_saturation',
  'The game window closed or slept; relaunch the Runtime.':
    'stalls.runtimeRemediation.dead_hwnd_sleep',
  'Close other programs or raise the Windows page file size, then relaunch.':
    'stalls.runtimeRemediation.commit_budget_exhaustion',
  'Check the audio output device and relaunch the Runtime.':
    'stalls.runtimeRemediation.audio_hle_stall',
  'One long frame; if it repeats, note what was on screen and attach the runtime log.':
    'stalls.runtimeRemediation.unclassified',
  'Capture DRED breadcrumbs and inspect active Ray Structure View updates.':
    'stalls.simRemediation.gpu_hang',
  'Runtime pauses render & compile queues and checks window visibility before resuming.':
    'stalls.simRemediation.dead_hwnd_sleep',
  'Cap compile workers below core count and keep bounded blob queue active.':
    'stalls.simRemediation.shader_compile_saturation',
  'Check subrender worker count and audio/HLE thread placement.':
    'stalls.simRemediation.audio_hle_stall',
};

const STALL_SUMMARY_EXACT: Readonly<Record<string, TranslationKey>> = {
  'Long frame with no single cause named by the Runtime.': 'stalls.unclassifiedSummary',
  'GPU execution exceeded frame stall threshold.': 'stalls.simSummary.gpu_hang',
  'Presentation paused because display entered sleep or window became occluded.': 'stalls.simSummary.dead_hwnd_sleep',
  'Windows virtual commit charge crossed 92% of safe Commit Budget during compile load.':
    'stalls.simSummary.commit_budget_exhaustion',
  'Host CPU / HLE worker blocked submission thread while GPU waited idle.': 'stalls.simSummary.audio_hle_stall',
};

const DXGI_MEANING_EXACT: Readonly<Record<string, TranslationKey>> = {
  'DXGI_ERROR_INVALID_CALL — application provided invalid parameter data (NOT device removal)':
    'stalls.dxgi.0X887A0001',
  'DXGI_ERROR_DEVICE_REMOVED — video card physically removed or driver upgrade occurred':
    'stalls.dxgi.0X887A0005',
  'DXGI_ERROR_DEVICE_HUNG — application device failed due to badly formed commands':
    'stalls.dxgi.0X887A0006',
  'DXGI_ERROR_DEVICE_RESET — device failed due to a badly formed command and was reset':
    'stalls.dxgi.0X887A0007',
  'DXGI_ERROR_DRIVER_INTERNAL_ERROR — graphics driver encountered an internal error':
    'stalls.dxgi.0X887A0020',
  'DXGI_STATUS_OCCLUDED — window content not visible (non-flip legacy status)':
    'stalls.dxgi.0X087A0001',
  'Unclassified DXGI status code': 'stalls.dxgi.unknown',
};

export const STALL_CATEGORY_KEYS: Readonly<Record<StallCategory, TranslationKey>> = {
  gpu_hang: 'stalls.category.gpu_hang',
  shader_compile_saturation: 'stalls.category.shader_compile_saturation',
  dead_hwnd_sleep: 'stalls.category.dead_hwnd_sleep',
  commit_budget_exhaustion: 'stalls.category.commit_budget_exhaustion',
  audio_hle_stall: 'stalls.category.audio_hle_stall',
  unclassified: 'stalls.category.unclassified',
};

export function localizeStall(
  stall: StallDiagnostic,
  t: TranslateFn
): { summary: string; remediation: string; dxgiMeaning: string | null } {
  let summary = stall.summary;
  if (Object.hasOwn(STALL_SUMMARY_EXACT, summary)) {
    summary = t(STALL_SUMMARY_EXACT[summary]);
  } else {
    const shaderQueueMatch = summary.match(/^Shader pipeline queue backed up \((\d+) jobs\) and stalled submission\.$/);
    if (shaderQueueMatch) {
      summary = t('stalls.simSummary.shader_compile_saturation', { depth: shaderQueueMatch[1] });
    }
  }

  const remediation = Object.hasOwn(RUNTIME_REMEDIATION_EXACT, stall.remediation)
    ? t(RUNTIME_REMEDIATION_EXACT[stall.remediation])
    : stall.remediation;

  const dxgiMeaning =
    stall.dxgi_meaning && Object.hasOwn(DXGI_MEANING_EXACT, stall.dxgi_meaning)
      ? t(DXGI_MEANING_EXACT[stall.dxgi_meaning])
      : stall.dxgi_meaning;

  return { summary, remediation, dxgiMeaning };
}

const UPDATE_ERROR_EXACT: Readonly<Record<string, TranslationKey>> = {
  'Update check is not available here.': 'nav.updateErrUnavailable',
  'Update check timed out. You may be offline.': 'nav.updateErrTimeout',
  'Offline: could not reach GitHub.': 'nav.updateErrOffline',
  'GitHub rate limit reached. Try again later.': 'nav.updateErrRateLimit',
  'No published release found yet.': 'nav.updateErrNoRelease',
  'Release data could not be read.': 'nav.updateErrUnreadable',
  'Update check failed. Try again later.': 'nav.updateErrGeneric',
  'Release data was not an object.': 'nav.updateErrNotObject',
  'Latest release is a draft.': 'nav.updateErrDraft',
  'Release has no version tag.': 'nav.updateErrNoTag',
  'Release link does not point to the NoHitch releases page.': 'nav.updateErrUntrustedUrl',
};

export function formatUpdateError(message: string, t: TranslateFn): string {
  if (Object.hasOwn(UPDATE_ERROR_EXACT, message)) {
    return t(UPDATE_ERROR_EXACT[message]);
  }
  const httpMatch = message.match(/^GitHub answered with HTTP (\d+)\. Try again later\.$/);
  if (httpMatch) return t('nav.updateErrHttp', { status: httpMatch[1] });
  const badTagMatch = message.match(/^Release tag (.+) is not a version\.$/);
  if (badTagMatch) return t('nav.updateErrBadTag', { tag: badTagMatch[1] });
  return message;
}
