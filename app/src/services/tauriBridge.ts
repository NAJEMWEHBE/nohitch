import type { StallDiagnostic, TelemetryFrame, TuningProfile } from '../contracts/telemetry';
import type { RuntimeLaunchRequest, RuntimeProcessStatus } from '../contracts/launch';
import { unwrapStallEnvelope, unwrapTelemetryEnvelope } from '../contracts/runtimeFeed';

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
    const env = await window.__TAURI_INTERNALS__!.invoke<unknown>('read_live_telemetry');
    return unwrapTelemetryEnvelope(env);
  } catch {
    return null;
  }
}

export async function readLiveStallSnapshot(): Promise<StallDiagnostic | null> {
  if (!isTauriDesktop()) return null;
  try {
    const env = await window.__TAURI_INTERNALS__!.invoke<unknown>('read_stall_report');
    return unwrapStallEnvelope(env);
  } catch {
    return null;
  }
}

/** Opens the desktop file dialog; returns the picked title .exe or null. */
export async function pickTitleExe(): Promise<string | null> {
  if (!isTauriDesktop()) return null;
  try {
    return (await window.__TAURI_INTERNALS__!.invoke<string | null>('pick_title_exe')) ?? null;
  } catch {
    return null;
  }
}

/** Starts the real Runtime. Throws the backend's plain-English reason on failure. */
export async function launchRuntime(req: RuntimeLaunchRequest): Promise<RuntimeProcessStatus> {
  if (!isTauriDesktop()) throw new Error('Launching works only in the NoHitch Control Deck desktop app.');
  try {
    return await window.__TAURI_INTERNALS__!.invoke<RuntimeProcessStatus>('launch_runtime', {
      titleExe: req.titleExe,
      pipelineWorkers: req.pipelineWorkers,
      telemetry: req.telemetry,
    });
  } catch (err) {
    throw new Error(String(err));
  }
}

export async function getRuntimeStatus(): Promise<RuntimeProcessStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<RuntimeProcessStatus>('runtime_status');
  } catch {
    return null;
  }
}

export async function stopRuntime(): Promise<RuntimeProcessStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<RuntimeProcessStatus>('stop_runtime');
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
