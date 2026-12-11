import type { StallDiagnostic, TelemetryFrame, TuningProfile } from '../contracts/telemetry';

interface TauriInternals {
  invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: TauriInternals;
  }
}

export interface HostProbeReport {
  os: string;
  arch: string;
  logical_cores: number;
  state_dir: string;
  cache_dir: string;
  state_dir_writable: boolean;
  cache_dir_writable: boolean;
  live_telemetry_fresh: boolean;
}

export function isTauriDesktop(): boolean {
  return typeof window !== 'undefined' && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
}

export async function probeHostEnvironment(): Promise<HostProbeReport | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<HostProbeReport>('probe_host_environment');
  } catch {
    return null;
  }
}

export async function readLiveTelemetrySnapshot(): Promise<TelemetryFrame | null> {
  if (!isTauriDesktop()) return null;
  try {
    const raw = await window.__TAURI_INTERNALS__!.invoke<string | null>('read_telemetry_snapshot');
    if (!raw) return null;
    const parsed = JSON.parse(raw) as TelemetryFrame;
    return parsed.schema === 'nohitch.telemetry.v1' || parsed.schema === 'kerosene.telemetry.v1'
      ? parsed
      : null;
  } catch {
    return null;
  }
}

export async function readLiveStallSnapshot(): Promise<StallDiagnostic | null> {
  if (!isTauriDesktop()) return null;
  try {
    const raw = await window.__TAURI_INTERNALS__!.invoke<string | null>('read_stall_snapshot');
    if (!raw) return null;
    const parsed = JSON.parse(raw) as StallDiagnostic;
    return parsed.schema === 'nohitch.stall.v1' || parsed.schema === 'kerosene.stall.v1'
      ? parsed
      : null;
  } catch {
    return null;
  }
}

export async function clearDerivedShaderCache(): Promise<string> {
  if (!isTauriDesktop()) {
    return 'Preview mode — no local files were modified (under Tauri desktop, clears derived shader cache only).';
  }
  try {
    return await window.__TAURI_INTERNALS__!.invoke<string>('clear_derived_shader_cache');
  } catch (err) {
    return `Cache clear failed: ${String(err)}`;
  }
}

export async function persistTuningProfile(profile: TuningProfile): Promise<string | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<string>('save_tuning_profile', {
      profileId: profile.id,
      payloadJson: JSON.stringify(profile, null, 2),
    });
  } catch {
    return null;
  }
}
