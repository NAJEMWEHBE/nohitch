import type { StallDiagnostic, TelemetryFrame, TuningProfile } from '../contracts/telemetry';
import type { RuntimeLaunchRequest, RuntimeProcessStatus } from '../contracts/launch';
import {
  unwrapStallEnvelope,
  unwrapTelemetryEnvelope,
  type StallEnvelope,
  type TelemetryEnvelope,
} from '../contracts/runtimeFeed';

interface TauriInternals {
  invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: TauriInternals;
  }
}

/**
 * What `probe_host_environment` returns (Rust `HostProbeReport` in `src-tauri/src/lib.rs`).
 * Only the fields the UI reads; `tests/ipcContract.test.ts` checks each one against the backend.
 * Live Runtime telemetry freshness is not part of the probe: it comes from `read_live_telemetry`.
 */
export interface HostProbeReport {
  os: string;
  arch: string;
  cpu_logical_cores: number;
  state_dir: string;
  /** The backend wrote and removed a probe file in the state folder. */
  state_dir_writable: boolean;
  cache_dir: string;
  save_dir: string;
  /** Shader cache and save folders are different and neither sits inside the other. */
  cache_save_isolated: boolean;
  /** Why they are not isolated, when they are not. */
  cache_save_isolation_reason: string | null;
}

/** What `clear_derived_shader_cache` returns (Rust `ClearCacheResult`). */
export interface ClearCacheResult {
  cache_dir: string;
  save_dir: string;
  removed_files: number;
  skipped_files: number;
  reclaimed_bytes: number;
}

/** What `save_tuning_profile` returns (Rust `SaveProfileResult`). */
export interface SaveProfileResult {
  profile_name: string;
  path: string;
  bytes_written: number;
  atomic: boolean;
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** One plain sentence for the cache-clear result. */
export function describeCacheClear(result: ClearCacheResult): string {
  if (result.removed_files === 0) return 'No shader cache files to clear. Saves were not touched.';
  const mb = (result.reclaimed_bytes / (1024 * 1024)).toFixed(1);
  const kept = result.skipped_files > 0 ? `; ${plural(result.skipped_files, 'other file')} left as they were` : '';
  return `Cleared ${plural(result.removed_files, 'shader cache file')} (${mb} MB). Saves were not touched${kept}.`;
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
    const env = await window.__TAURI_INTERNALS__!.invoke<TelemetryEnvelope>('read_live_telemetry');
    return unwrapTelemetryEnvelope(env);
  } catch {
    return null;
  }
}

export async function readLiveStallSnapshot(): Promise<StallDiagnostic | null> {
  if (!isTauriDesktop()) return null;
  try {
    const env = await window.__TAURI_INTERNALS__!.invoke<StallEnvelope>('read_stall_report');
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
    const result = await window.__TAURI_INTERNALS__!.invoke<ClearCacheResult>('clear_derived_shader_cache');
    return describeCacheClear(result);
  } catch (err) {
    return `Cache clear failed: ${String(err)}`;
  }
}

/** Saves the profile to `<state folder>/profiles/<id>.json`; returns that path, or null on failure. */
export async function persistTuningProfile(profile: TuningProfile): Promise<string | null> {
  if (!isTauriDesktop()) return null;
  try {
    const result = await window.__TAURI_INTERNALS__!.invoke<SaveProfileResult>('save_tuning_profile', {
      profileName: profile.id,
      profile,
    });
    return result.path;
  } catch {
    return null;
  }
}
