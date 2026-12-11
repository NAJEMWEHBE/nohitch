import type { StallDiagnostic, TelemetryFrame, TuningProfile } from '../contracts/telemetry';
import type { KeymapState, PromptProfileValue } from '../contracts/controls';
import type { KeymapPatchInput } from '../contracts/keymapEditor';
import type {
  InputModeValue,
  RuntimeLaunchRequest,
  RuntimeLaunchResult,
  RuntimeProcessStatus,
} from '../contracts/launch';
import {
  unwrapStallEnvelope,
  unwrapTelemetryEnvelope,
  type StallEnvelope,
  type TelemetryEnvelope,
} from '../contracts/runtimeFeed';
import { describeClearCacheResult, type ClearCacheResult } from '../contracts/cacheClear';
import { unwrapRuntimeInput, type InputDevices, type RuntimeInput } from '../contracts/inputDevice';
import type { InputTestStatus } from '../contracts/inputTest';
import type { NvidiaFilesStatus } from '../contracts/nvidiaFiles';
import { parsePrewarmStatus, type PrewarmStatus } from '../contracts/prewarm';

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
  /** Parent folder of the Control Deck executable (empty if unavailable). */
  install_dir: string;
  /** True when the install folder is outside OneDrive, Program Files, and Windows system folders. */
  install_dir_safe: boolean;
  /** Plain-English warning when `install_dir_safe` is false. */
  install_dir_warning: string | null;
  /** The graphics card and display Auto-Detect reads (DXGI). */
  adapter_name: string;
  vendor_id: number;
  vendor_profile: string;
  dedicated_vram_mb: number;
  /** "None" | "1.0" | "1.1" */
  dxr_tier: string;
  display_refresh_hz: number;
  /** Physical system RAM in MB; 0 when unknown. */
  total_ram_mb: number;
}

export type { ClearCacheResult } from '../contracts/cacheClear';

/** What `save_tuning_profile` returns (Rust `SaveProfileResult`). */
export interface SaveProfileResult {
  profile_name: string;
  path: string;
  bytes_written: number;
  atomic: boolean;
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

/** The Runtime's input fields from a fresh, connected report (written even with no frame), or null. */
export async function readLiveInputSnapshot(): Promise<RuntimeInput | null> {
  if (!isTauriDesktop()) return null;
  try {
    const env = await window.__TAURI_INTERNALS__!.invoke<TelemetryEnvelope>('read_live_telemetry');
    return unwrapRuntimeInput(env);
  } catch {
    return null;
  }
}

/** The connected input devices from the backend's non-locking Raw Input + XInput probe, or null. */
export async function listInputDevices(): Promise<InputDevices | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<InputDevices>('list_input_devices');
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
export async function launchRuntime(req: RuntimeLaunchRequest): Promise<RuntimeLaunchResult> {
  if (!isTauriDesktop()) throw new Error('Launching works only in the NoHitch Control Deck desktop app.');
  try {
    // Rust `LaunchOutcome`: the process status (flattened) plus warnings and sent_env, always present.
    const out = await window.__TAURI_INTERNALS__!.invoke<RuntimeLaunchResult>('launch_runtime', {
      titleExe: req.titleExe,
      settings: req.settings,
    });
    // An older backend sends the status alone; treat missing lists as empty.
    return { ...out, warnings: out.warnings ?? [], sent_env: out.sent_env ?? [] };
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

/** Optional folder overrides; the backend defaults to the Runtime's own shader cache and data folders. */
export interface ClearCacheDirs {
  cacheDir?: string;
  saveDir?: string;
}

/**
 * Clears the Runtime's derived shader cache. Resolves to a readable sentence (never the
 * backend's result object, which React cannot render as a child).
 */
export async function clearDerivedShaderCache(dirs: ClearCacheDirs = {}): Promise<string> {
  if (!isTauriDesktop()) {
    return 'Preview mode — no local files were modified (the desktop app clears only the Runtime shader cache).';
  }
  // Keys match the Rust command's `cache_dir` / `save_dir` parameters (Tauri maps them to camelCase).
  // An empty or missing folder is sent as undefined, which JSON drops, so the backend uses its default.
  try {
    const result = await window.__TAURI_INTERNALS__!.invoke<ClearCacheResult>('clear_derived_shader_cache', {
      cacheDir: dirs.cacheDir?.trim() ? dirs.cacheDir : undefined,
      saveDir: dirs.saveDir?.trim() ? dirs.saveDir : undefined,
    });
    return describeClearCacheResult(result);
  } catch (err) {
    return `Cache clear refused: ${String(err)}`;
  }
}

/** What `read_input_mode` / `write_input_mode` return (Rust `InputModeState`). */
export interface InputModeState {
  mode: string;
  keymap_path: string;
  read_only: boolean;
  error: string | null;
}

/** Reads the active Input Mode from the per-user Keymap (or player-set LARP_MNK_BINDINGS). */
export async function readInputMode(): Promise<InputModeState | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<InputModeState>('read_input_mode');
  } catch {
    return null;
  }
}

/** Writes `mode` (`auto` | `controller` | `kbm`) into the per-user Keymap via the locked atomic writer. */
export async function writeInputMode(mode: InputModeValue): Promise<InputModeState | null> {
  if (!isTauriDesktop()) return null;
  return await window.__TAURI_INTERNALS__!.invoke<InputModeState>('write_input_mode', { mode });
}

export type { ActionBindingSlots, KeymapState } from '../contracts/controls';

/** Reads the active Keymap bindings, Prompt Profile, settings, and any broken-line diagnostic. */
export async function readKeymapState(): Promise<KeymapState | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<KeymapState>('read_keymap_state');
  } catch {
    return null;
  }
}

/** Writes `PromptProfile` (`auto` | `playstation` | `xbox` | `pc`) to the per-user Keymap atomically. */
export async function writePromptProfile(profile: PromptProfileValue): Promise<KeymapState | null> {
  if (!isTauriDesktop()) return null;
  return await window.__TAURI_INTERNALS__!.invoke<KeymapState>('write_prompt_profile', { profile });
}

/** Reads the active Keymap (`read_keymap` canonical command). */
export async function readKeymap(): Promise<KeymapState | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<KeymapState>('read_keymap');
  } catch {
    return null;
  }
}

/** Applies validated action-slot and setting patches atomically under `LockFileEx`. */
export async function writeKeymapLines(
  patches: KeymapPatchInput[],
  options?: { diagnosticsBuild?: boolean; autoSwap?: boolean }
): Promise<KeymapState | null> {
  if (!isTauriDesktop()) return null;
  if (options && (options.diagnosticsBuild !== undefined || options.autoSwap !== undefined)) {
    return await window.__TAURI_INTERNALS__!.invoke<KeymapState>('write_keymap_lines', {
      patches,
      diagnosticsBuild: options.diagnosticsBuild,
      autoSwap: options.autoSwap,
    });
  }
  return await window.__TAURI_INTERNALS__!.invoke<KeymapState>('write_keymap_lines', {
    patches,
  });
}

/** Restores the per-user Keymap to shipped defaults atomically under lock. */
export async function resetKeymap(): Promise<KeymapState | null> {
  if (!isTauriDesktop()) return null;
  return await window.__TAURI_INTERNALS__!.invoke<KeymapState>('reset_keymap');
}

/**
 * The Controls tab's live test strip (ADR 0007). `start` opens pads only when no Runtime
 * runs (else it reports the paused state); `poll` reads what is down; `stop` closes every
 * pad and quits SDL's gamepads. Null outside the desktop app or on a failed call.
 */
export async function startInputTest(): Promise<InputTestStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<InputTestStatus>('start_input_test');
  } catch {
    return null;
  }
}

export async function pollInputTest(): Promise<InputTestStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<InputTestStatus>('poll_input_test');
  } catch {
    return null;
  }
}

export async function stopInputTest(): Promise<InputTestStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<InputTestStatus>('stop_input_test');
  } catch {
    return null;
  }
}

/** Whether NVIDIA's frame generation files are in place; null outside the desktop app or on failure. */
export async function getNvidiaFrameGenStatus(): Promise<NvidiaFilesStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return await window.__TAURI_INTERNALS__!.invoke<NvidiaFilesStatus>('nvidia_frame_gen_status');
  } catch {
    return null;
  }
}

/**
 * Downloads NVIDIA's frame generation files from NVIDIA's own release, checks the pinned
 * SHA-256 and places them where the Runtime looks. Call only on the user's click, after
 * showing the size. Throws the backend's plain-English reason on failure.
 */
export async function getNvidiaFrameGenFiles(): Promise<NvidiaFilesStatus> {
  if (!isTauriDesktop()) throw new Error('Downloading works only in the NoHitch Control Deck desktop app.');
  try {
    return await window.__TAURI_INTERNALS__!.invoke<NvidiaFilesStatus>('get_nvidia_frame_gen_files');
  } catch (err) {
    throw new Error(String(err));
  }
}

/** The shader pre-compile's state; null outside the desktop app, on a refusal or an unreadable answer. */
export async function getPrewarmStatus(): Promise<PrewarmStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return parsePrewarmStatus(await window.__TAURI_INTERNALS__!.invoke<PrewarmStatus>('get_prewarm_status'));
  } catch {
    return null;
  }
}

/**
 * Starts compiling the shaders that are not compiled yet, using the user's compile worker cap
 * and commit reserve. Call only on the user's click. Throws the backend's plain-English reason
 * when it refuses (for example, the game is running).
 */
export async function startPrewarm(compileWorkersCap: number, commitReserveGb: number): Promise<PrewarmStatus> {
  if (!isTauriDesktop()) throw new Error('Pre-compiling shaders works only in the NoHitch Control Deck desktop app.');
  let raw: PrewarmStatus;
  try {
    raw = await window.__TAURI_INTERNALS__!.invoke<PrewarmStatus>('start_prewarm', { compileWorkersCap, commitReserveGb });
  } catch (err) {
    throw new Error(String(err));
  }
  const status = parsePrewarmStatus(raw);
  if (!status) throw new Error('The backend sent an unreadable pre-compile status.');
  return status;
}

/** Asks the pre-compile to stop. Finished shaders stay saved. Null outside the desktop app or on failure. */
export async function stopPrewarm(): Promise<PrewarmStatus | null> {
  if (!isTauriDesktop()) return null;
  try {
    return parsePrewarmStatus(await window.__TAURI_INTERNALS__!.invoke<PrewarmStatus>('stop_prewarm'));
  } catch {
    return null;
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
