#!/usr/bin/env node
/**
 * NoHitch All-Settings Profile & Hardware-Clamping CLI
 * Pure Node.js ESM built-ins only (node:fs, node:os, node:path, node:url).
 *
 * On-disk format: the Control Deck's TuningProfile (app/src/contracts/telemetry.ts),
 * the same flat camelCase JSON the Deck saves through `save_tuning_profile` to
 * `<state>/profiles/<name>.json`. Every file this CLI writes is in that format.
 * Older files in the snake_case `nohitch.profile.v1` format (the built-in presets
 * below, and files written by earlier versions of this CLI) are still read and
 * converted to the Deck format before anything is written.
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

/** Legacy snake_case preset schema: read-only for files, still used by the built-in presets. */
export const SCHEMA_VERSION = "nohitch.profile.v1";
export const LEGACY_SCHEMA_VERSION = SCHEMA_VERSION;

/** Optional tag a Deck profile may carry (TUNING_PROFILE_SCHEMA_VERSION in app/src-tauri/src/lib.rs). */
export const TUNING_PROFILE_SCHEMA_VERSION = "nohitch.tuning_profile.v1";

/** Fields of TuningProfile in app/src/contracts/telemetry.ts, in the Deck's order. */
export const DECK_PROFILE_FIELDS = Object.freeze([
  "id",
  "name",
  "description",
  "targetFps",
  "targetFrameMs",
  "upscalerMode",
  "presentMode",
  "commitReserveGb",
  "compileWorkersCap",
  "subrenderWorkers",
  "precisionGuardStrict",
  "vramShieldEnabled",
  "telemetryPauseWhenHidden",
]);

/** UpscalerMode union in app/src/contracts/telemetry.ts. */
export const DECK_UPSCALER_MODES = Object.freeze(["native", "dlss_sr", "dlss_rr", "fsr", "xess", "unknown"]);

/** PresentMode union in app/src/contracts/telemetry.ts. */
export const DECK_PRESENT_MODES = Object.freeze([
  "vsync",
  "tearing_vrr",
  "frame_gen_dlss_g",
  "frame_gen_fsr",
  "mailbox",
  "immediate",
  "unknown",
]);

/**
 * Numeric ranges: the Deck's own editors (app/src/components/ProfilesPanel.tsx), which are
 * the ranges the Runtime takes (planRuntimeEnv in app/src/contracts/launch.ts): compile
 * workers 1..24, commit reserve 1..32 GB, Target FPS 1..1000 (so 1 to 1000 ms a frame),
 * sub-render workers 5..8.
 */
export const DECK_RANGES = Object.freeze({
  targetFps: Object.freeze({ min: 1, max: 1000, integer: false }),
  targetFrameMs: Object.freeze({ min: 1, max: 1000, integer: false }),
  commitReserveGb: Object.freeze({ min: 1, max: 32, integer: true }),
  compileWorkersCap: Object.freeze({ min: 1, max: 24, integer: true }),
  subrenderWorkers: Object.freeze({ min: 5, max: 8, integer: true }),
});

const DECK_BOOLEAN_FIELDS = Object.freeze(["precisionGuardStrict", "vramShieldEnabled", "telemetryPauseWhenHidden"]);

/** Deck values used when an old snake_case file has no equivalent field (STOCK_PROFILES 'stock-baseline'). */
const DECK_LEGACY_DEFAULTS = Object.freeze({
  targetFps: 60,
  commitReserveGb: 4,
  subrenderWorkers: 5,
  precisionGuardStrict: true,
  vramShieldEnabled: true,
  telemetryPauseWhenHidden: true,
});

const LEGACY_UPSCALER_TO_DECK = Object.freeze({ dlss: "dlss_sr", fsr3: "fsr", xess: "xess", native: "native" });
const LEGACY_PRESENT_TO_DECK = Object.freeze({
  "vrr-tearing": "tearing_vrr",
  fifo: "vsync",
  "fifo-relaxed": "vsync",
  mailbox: "mailbox",
});

export const VALID_VENDORS = Object.freeze(["nvidia", "amd", "intel"]);
export const VALID_UPSCALERS = Object.freeze(["dlss", "fsr3", "xess", "native"]);
export const VALID_UPSCALER_QUALITIES = Object.freeze([
  "native",
  "quality",
  "balanced",
  "performance",
  "ultra-performance",
]);
export const VALID_FRAME_GENS = Object.freeze(["none", "dlss-fg", "fsr3-fg", "xess-fg"]);
export const VALID_PRESENT_MODES = Object.freeze(["vrr-tearing", "fifo-relaxed", "fifo", "mailbox"]);
export const VALID_UMA_POLICIES = Object.freeze(["aggressive", "balanced", "clean-only"]);
export const VALID_LOW_LATENCY_MODES = Object.freeze(["off", "on", "boost"]);
export const VALID_PREWARM_MODES = Object.freeze(["smart", "full", "on_demand"]);

const ALLOWED_TOP_KEYS = new Set([
  "schema",
  "id",
  "name",
  "description",
  "target_vendors",
  "min_vram_gb",
  "min_ram_gb",
  "settings",
]);

const ALLOWED_SETTING_KEYS = new Set([
  "upscaler",
  "upscaler_quality",
  "frame_gen",
  "present_mode",
  "vrr_tearing",
  "frame_cap_hz",
  "max_frame_latency",
  "catch_up_frames",
  "pso_workers",
  "pso_cache_budget_mb",
  "vram_headroom_mb",
  "uma_eviction_policy",
  "shader_prewarm",
  "prewarm_mode",
  "commit_reserve_gb",
  "async_compute",
  "low_latency_mode",
  "stream_budget_mb",
]);

/** Settings added in v1.2.0: present in all built-in presets, optional when reading older files. */
const OPTIONAL_SETTING_KEYS = new Set(["prewarm_mode", "commit_reserve_gb"]);

const WINDOWS_RESERVED_RE = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?$/i;
const PRESET_ID_RE = /^[a-z0-9][a-z0-9-]{0,63}$/;
const ILLEGAL_SEGMENT_CHARS_RE = /[<>:"|?*\x00-\x1f]/;

function deepFreeze(obj) {
  if (obj && typeof obj === "object" && !Object.isFrozen(obj)) {
    Object.freeze(obj);
    for (const value of Object.values(obj)) deepFreeze(value);
  }
  return obj;
}

function cloneJson(value) {
  return JSON.parse(JSON.stringify(value));
}

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

const DEFAULT_SETTINGS = {
  upscaler: "fsr3",
  upscaler_quality: "quality",
  frame_gen: "none",
  present_mode: "vrr-tearing",
  vrr_tearing: true,
  frame_cap_hz: 144,
  max_frame_latency: 2,
  catch_up_frames: 1,
  pso_workers: 4,
  pso_cache_budget_mb: 1024,
  vram_headroom_mb: 768,
  uma_eviction_policy: "balanced",
  shader_prewarm: true,
  prewarm_mode: "smart",
  commit_reserve_gb: 4,
  async_compute: true,
  low_latency_mode: "on",
  stream_budget_mb: 4096,
};

function makePreset(id, name, description, target_vendors, min_vram_gb, min_ram_gb, overrides) {
  return {
    schema: SCHEMA_VERSION,
    id,
    name,
    description,
    target_vendors,
    min_vram_gb,
    min_ram_gb,
    settings: { ...DEFAULT_SETTINGS, ...overrides },
  };
}

export const BUILTIN_PRESETS = deepFreeze({
  "nvidia-rtx-flagship": makePreset(
    "nvidia-rtx-flagship",
    "NVIDIA RTX Flagship (16-32 GB)",
    "High-headroom profile for 16-32 GB RTX 4080/4090/5080/5090 GPUs with DLSS Quality, DLSS Frame Generation, full PSO parallelism, and VRR tearing.",
    ["nvidia"],
    16,
    32,
    {
      upscaler: "dlss",
      frame_gen: "dlss-fg",
      frame_cap_hz: 240,
      pso_workers: 8,
      pso_cache_budget_mb: 2048,
      vram_headroom_mb: 512,
      stream_budget_mb: 8192,
    }
  ),
  "nvidia-rtx-balanced": makePreset(
    "nvidia-rtx-balanced",
    "NVIDIA RTX Balanced (10-12 GB)",
    "Balanced frame-pacing profile for 10-12 GB RTX 3080/4070/4070 Ti GPUs with DLSS Quality, guarded VRAM headroom, and VRR tearing.",
    ["nvidia"],
    10,
    16,
    { upscaler: "dlss", frame_gen: "none", frame_cap_hz: 144, vram_headroom_mb: 768, stream_budget_mb: 4096 }
  ),
  "nvidia-rtx-8gb-safe": makePreset(
    "nvidia-rtx-8gb-safe",
    "NVIDIA RTX 8 GB Safe",
    "VRAM-protected profile for 8 GB RTX 3060 Ti/4060 GPUs with DLSS Balanced, 1024 MiB VRAM headroom, clean-only UMA eviction, and no Frame Generation.",
    ["nvidia"],
    8,
    16,
    {
      upscaler: "dlss",
      upscaler_quality: "balanced",
      frame_gen: "none",
      frame_cap_hz: 120,
      pso_cache_budget_mb: 512,
      vram_headroom_mb: 1024,
      uma_eviction_policy: "clean-only",
      stream_budget_mb: 2048,
    }
  ),
  "amd-radeon-rdna": makePreset(
    "amd-radeon-rdna",
    "AMD Radeon RDNA (RX 6000/7000/9000)",
    "Native RDNA profile for AMD RX 6000/7000/9000 GPUs with FSR 3 upscaling, VRR tearing, and zero NVIDIA DLSS or Frame Generation.",
    ["amd"],
    8,
    16,
    { upscaler: "fsr3", frame_gen: "none", frame_cap_hz: 144, vram_headroom_mb: 768, stream_budget_mb: 4096 }
  ),
  "intel-arc-xess": makePreset(
    "intel-arc-xess",
    "Intel Arc XeSS (Arc A/B Series)",
    "Intel Arc A/B profile with XeSS upscaling, VRR tearing, guarded VRAM headroom, and zero NVIDIA DLSS or Frame Generation.",
    ["intel"],
    8,
    16,
    {
      upscaler: "xess",
      frame_gen: "none",
      frame_cap_hz: 120,
      pso_cache_budget_mb: 768,
      vram_headroom_mb: 768,
      uma_eviction_policy: "clean-only",
      stream_budget_mb: 3072,
    }
  ),
  "low-ram-16gb-safe": makePreset(
    "low-ram-16gb-safe",
    "Low RAM 16 GB Commit-Safe",
    "Commit-budget safe mode for 16 GB system RAM rigs with conservative PSO workers, 512 MiB VRAM headroom, and clean-only UMA eviction.",
    ["nvidia", "amd", "intel"],
    8,
    16,
    {
      upscaler: "fsr3",
      upscaler_quality: "balanced",
      frame_gen: "none",
      frame_cap_hz: 120,
      pso_workers: 2,
      commit_reserve_gb: 6,
      pso_cache_budget_mb: 256,
      vram_headroom_mb: 512,
      uma_eviction_policy: "clean-only",
      async_compute: false,
      stream_budget_mb: 1536,
    }
  ),
  "competitive-low-latency": makePreset(
    "competitive-low-latency",
    "Competitive Low-Latency",
    "Minimum queue depth, zero catch-up frames, VRR tearing, boosted low-latency mode, and no Frame Generation.",
    ["nvidia", "amd", "intel"],
    8,
    16,
    {
      upscaler: "fsr3",
      upscaler_quality: "performance",
      frame_gen: "none",
      frame_cap_hz: 240,
      max_frame_latency: 1,
      catch_up_frames: 0,
      pso_cache_budget_mb: 512,
      vram_headroom_mb: 512,
      low_latency_mode: "boost",
      stream_budget_mb: 2048,
    }
  ),
});

export function getBuiltinPreset(presetId) {
  assertSafeIdentifier(presetId, "preset");
  return BUILTIN_PRESETS[presetId] ? cloneJson(BUILTIN_PRESETS[presetId]) : null;
}

export function listBuiltinPresets() {
  return Object.values(BUILTIN_PRESETS).map((preset) => cloneJson(preset));
}

export function assertSafeIdentifier(value, label = "identifier") {
  if (typeof value !== "string" || value.trim().length === 0) {
    throw new Error(`Invalid ${label}: must be a non-empty string`);
  }
  if (value.includes("\0")) throw new Error(`Invalid ${label}: contains NUL byte`);
  if (value.includes("/") || value.includes("\\") || value.includes("..")) {
    throw new Error(`Invalid ${label}: path traversal or separator is not allowed`);
  }
  if (WINDOWS_RESERVED_RE.test(value)) {
    throw new Error(`Invalid ${label}: reserved Windows device name "${value}" is not allowed`);
  }
  if (!PRESET_ID_RE.test(value)) {
    throw new Error(`Invalid ${label}: "${value}" must match ${PRESET_ID_RE}`);
  }
  return value;
}

export function assertSafePath(rawPath, label = "path") {
  if (typeof rawPath !== "string" || rawPath.trim().length === 0) {
    throw new Error(`Invalid ${label}: must be a non-empty string`);
  }
  if (rawPath.includes("\0")) throw new Error(`Invalid ${label}: contains NUL byte`);

  const rawSegments = rawPath.split(/[\\/]+/);
  for (let i = 0; i < rawSegments.length; i += 1) {
    const seg = rawSegments[i];
    if (seg === "") continue;
    if (seg === "..") throw new Error(`Invalid ${label}: path traversal ("..") is not allowed`);
    if (i === 0 && /^[a-zA-Z]:$/.test(seg)) continue;
    if (WINDOWS_RESERVED_RE.test(seg)) {
      throw new Error(`Invalid ${label}: reserved Windows device name "${seg}" is not allowed`);
    }
    if (ILLEGAL_SEGMENT_CHARS_RE.test(seg)) {
      throw new Error(`Invalid ${label}: segment "${seg}" contains illegal characters`);
    }
    if (seg.endsWith(" ") || (seg.endsWith(".") && seg !== ".")) {
      throw new Error(`Invalid ${label}: segment "${seg}" has a trailing space or dot`);
    }
  }
  return path.resolve(rawPath);
}

function checkIntRange(errors, obj, key, min, max, prefix = "") {
  const val = obj[key];
  const fullKey = prefix ? `${prefix}.${key}` : key;
  if (typeof val !== "number" || !Number.isFinite(val) || !Number.isInteger(val)) {
    errors.push(`${fullKey} must be a finite integer`);
  } else if (val < min || val > max) {
    errors.push(`${fullKey} must be between ${min} and ${max} (got ${val})`);
  }
}

function checkEnum(errors, obj, key, allowed, prefix = "settings") {
  const val = obj[key];
  if (typeof val !== "string" || !allowed.includes(val)) {
    errors.push(`${prefix}.${key} must be one of ${allowed.join(", ")}`);
  }
}

export function validateProfile(profile) {
  const errors = [];
  if (!isPlainObject(profile)) {
    return { valid: false, errors: ["profile must be a plain JSON object"] };
  }

  for (const key of Object.keys(profile)) {
    if (!ALLOWED_TOP_KEYS.has(key)) errors.push(`unknown top-level property "${key}"`);
  }
  if (profile.schema !== SCHEMA_VERSION) {
    errors.push(`schema must be "${SCHEMA_VERSION}" (got ${JSON.stringify(profile.schema)})`);
  }
  if (typeof profile.id !== "string" || !PRESET_ID_RE.test(profile.id)) {
    errors.push(`id must match ${PRESET_ID_RE}`);
  } else if (WINDOWS_RESERVED_RE.test(profile.id)) {
    errors.push(`id must not be a reserved Windows device name ("${profile.id}")`);
  }
  if (typeof profile.name !== "string" || profile.name.trim().length === 0 || profile.name.length > 120) {
    errors.push("name must be a non-empty string up to 120 characters");
  }
  if (typeof profile.description !== "string" || profile.description.trim().length === 0 || profile.description.length > 500) {
    errors.push("description must be a non-empty string up to 500 characters");
  }

  if (!Array.isArray(profile.target_vendors) || profile.target_vendors.length === 0) {
    errors.push("target_vendors must be a non-empty array");
  } else {
    const seen = new Set();
    for (const v of profile.target_vendors) {
      if (typeof v !== "string" || !VALID_VENDORS.includes(v)) {
        errors.push(`target_vendors contains invalid vendor ${JSON.stringify(v)}`);
      } else if (seen.has(v)) {
        errors.push(`target_vendors contains duplicate vendor "${v}"`);
      } else {
        seen.add(v);
      }
    }
  }

  checkIntRange(errors, profile, "min_vram_gb", 2, 128);
  checkIntRange(errors, profile, "min_ram_gb", 8, 512);

  if (!isPlainObject(profile.settings)) {
    errors.push("settings must be a plain object");
    return { valid: false, errors };
  }

  const s = profile.settings;
  for (const key of Object.keys(s)) {
    if (!ALLOWED_SETTING_KEYS.has(key)) errors.push(`unknown setting "${key}"`);
  }
  for (const req of ALLOWED_SETTING_KEYS) {
    if (!OPTIONAL_SETTING_KEYS.has(req) && !(req in s)) errors.push(`missing required setting "settings.${req}"`);
  }

  checkEnum(errors, s, "upscaler", VALID_UPSCALERS);
  checkEnum(errors, s, "upscaler_quality", VALID_UPSCALER_QUALITIES);
  checkEnum(errors, s, "frame_gen", VALID_FRAME_GENS);
  checkEnum(errors, s, "present_mode", VALID_PRESENT_MODES);
  checkEnum(errors, s, "uma_eviction_policy", VALID_UMA_POLICIES);
  checkEnum(errors, s, "low_latency_mode", VALID_LOW_LATENCY_MODES);
  if ("prewarm_mode" in s) checkEnum(errors, s, "prewarm_mode", VALID_PREWARM_MODES);

  for (const boolKey of ["vrr_tearing", "shader_prewarm", "async_compute"]) {
    if (typeof s[boolKey] !== "boolean") errors.push(`settings.${boolKey} must be a boolean`);
  }

  if (typeof s.frame_cap_hz !== "number" || !Number.isFinite(s.frame_cap_hz)) {
    errors.push("settings.frame_cap_hz must be a finite number");
  } else if (s.frame_cap_hz !== 0 && (s.frame_cap_hz < 30 || s.frame_cap_hz > 1000)) {
    errors.push(`settings.frame_cap_hz must be 0 (uncapped) or between 30 and 1000 (got ${s.frame_cap_hz})`);
  }

  checkIntRange(errors, s, "max_frame_latency", 1, 4, "settings");
  checkIntRange(errors, s, "catch_up_frames", 0, 3, "settings");
  checkIntRange(errors, s, "pso_workers", 1, 32, "settings");
  if ("commit_reserve_gb" in s) checkIntRange(errors, s, "commit_reserve_gb", 1, 32, "settings");
  checkIntRange(errors, s, "pso_cache_budget_mb", 64, 4096, "settings");
  checkIntRange(errors, s, "vram_headroom_mb", 256, 8192, "settings");
  checkIntRange(errors, s, "stream_budget_mb", 256, 16384, "settings");

  if (Array.isArray(profile.target_vendors)) {
    const hasNonNvidia = profile.target_vendors.some((v) => v === "amd" || v === "intel");
    const hasNonIntel = profile.target_vendors.some((v) => v === "nvidia" || v === "amd");
    if (hasNonNvidia && s.upscaler === "dlss") {
      errors.push('vendor-upscaler conflict: "dlss" is only valid for NVIDIA-only profiles');
    }
    if (hasNonNvidia && s.frame_gen === "dlss-fg") {
      errors.push('vendor-frame_gen conflict: "dlss-fg" is only valid for NVIDIA-only profiles');
    }
    if (hasNonIntel && s.frame_gen === "xess-fg") {
      errors.push('vendor-frame_gen conflict: "xess-fg" is only valid for Intel-only profiles');
    }
  }

  if (typeof s.present_mode === "string" && typeof s.vrr_tearing === "boolean") {
    if (s.present_mode === "vrr-tearing" && !s.vrr_tearing) {
      errors.push('settings.present_mode "vrr-tearing" requires settings.vrr_tearing to be true');
    }
    if (s.vrr_tearing && s.present_mode !== "vrr-tearing") {
      errors.push('settings.vrr_tearing true requires settings.present_mode to be "vrr-tearing"');
    }
  }

  if (s.upscaler === "native" && s.upscaler_quality !== "native") {
    errors.push('settings.upscaler "native" requires settings.upscaler_quality to be "native"');
  }

  if (typeof profile.min_vram_gb === "number" && profile.min_vram_gb <= 12 && typeof s.vram_headroom_mb === "number" && s.vram_headroom_mb < 512) {
    errors.push("profiles targeting <= 12 GB VRAM must set settings.vram_headroom_mb >= 512");
  }

  return { valid: errors.length === 0, errors };
}

/** Rounds to a whole Hz when within 0.01 of one, else to 2 decimals, within min..1000 (a display's refresh: 30). */
function normalizeRefreshHz(hz, min = 30) {
  const clamped = Math.max(min, Math.min(1000, hz));
  const nearestInt = Math.round(clamped);
  if (Math.abs(clamped - nearestInt) <= 0.01) return nearestInt;
  return Math.round(clamped * 100) / 100;
}

function round2(value) {
  return Math.round(value * 100) / 100;
}

/** Checks the hardware hints shared by both clamp functions; returns the lower-cased vendor. */
function normalizeHardware(hardware) {
  const { vendor, vramGb, ramGb, refreshHz } = hardware;
  let normalizedVendor;

  if (vendor !== undefined && vendor !== null) {
    if (typeof vendor !== "string") throw new RangeError("vendor must be a string (nvidia, amd, or intel)");
    normalizedVendor = vendor.trim().toLowerCase();
    if (!VALID_VENDORS.includes(normalizedVendor)) {
      throw new RangeError(`Unsupported vendor "${vendor}". Expected one of: ${VALID_VENDORS.join(", ")}`);
    }
  }
  if (vramGb !== undefined && vramGb !== null && (typeof vramGb !== "number" || !Number.isFinite(vramGb) || vramGb <= 0)) {
    throw new RangeError(`vramGb must be a positive finite number (got ${vramGb})`);
  }
  if (ramGb !== undefined && ramGb !== null && (typeof ramGb !== "number" || !Number.isFinite(ramGb) || ramGb <= 0)) {
    throw new RangeError(`ramGb must be a positive finite number (got ${ramGb})`);
  }
  if (refreshHz !== undefined && refreshHz !== null && (typeof refreshHz !== "number" || !Number.isFinite(refreshHz) || refreshHz < 30 || refreshHz > 1000)) {
    throw new RangeError(`refreshHz must be a finite number between 30 and 1000 (got ${refreshHz})`);
  }
  return normalizedVendor;
}

export function clampProfileForVendor(profile, hardware = {}) {
  if (!isPlainObject(profile) || !isPlainObject(profile.settings)) {
    throw new TypeError("clampProfileForVendor requires a profile object with a settings map");
  }

  const { vramGb, ramGb, refreshHz, vrr } = hardware;
  const normalizedVendor = normalizeHardware(hardware);

  const next = cloneJson(profile);
  const changes = [];
  const applyClamp = (target, prop, key, after, reason) => {
    const before = target[prop];
    if (JSON.stringify(before) !== JSON.stringify(after)) {
      target[prop] = after;
      changes.push({ key, before, after, reason });
      return true;
    }
    return false;
  };

  let strippedDlss = false;
  if (normalizedVendor === "amd") {
    applyClamp(next, "target_vendors", "target_vendors", ["amd"], "Scoped target_vendors to AMD Radeon");
    if (next.settings.upscaler === "dlss") {
      strippedDlss = applyClamp(next.settings, "upscaler", "settings.upscaler", "fsr3", "NVIDIA DLSS is unsupported on AMD Radeon; clamped upscaler to FSR 3") || strippedDlss;
    }
    if (next.settings.frame_gen === "dlss-fg") {
      strippedDlss = applyClamp(next.settings, "frame_gen", "settings.frame_gen", "none", "NVIDIA DLSS Frame Generation is unsupported on AMD Radeon; disabled frame generation") || strippedDlss;
    } else if (next.settings.frame_gen === "xess-fg") {
      applyClamp(next.settings, "frame_gen", "settings.frame_gen", "none", "Intel XeSS Frame Generation is unsupported on AMD Radeon; disabled frame generation");
    }
  } else if (normalizedVendor === "intel") {
    applyClamp(next, "target_vendors", "target_vendors", ["intel"], "Scoped target_vendors to Intel Arc");
    if (next.settings.upscaler === "dlss") {
      strippedDlss = applyClamp(next.settings, "upscaler", "settings.upscaler", "xess", "NVIDIA DLSS is unsupported on Intel Arc; clamped upscaler to XeSS") || strippedDlss;
    }
    if (next.settings.frame_gen === "dlss-fg") {
      strippedDlss = applyClamp(next.settings, "frame_gen", "settings.frame_gen", "none", "NVIDIA DLSS Frame Generation is unsupported on Intel Arc; disabled frame generation") || strippedDlss;
    }
  } else if (normalizedVendor === "nvidia") {
    if (!Array.isArray(next.target_vendors) || !next.target_vendors.includes("nvidia")) {
      applyClamp(next, "target_vendors", "target_vendors", ["nvidia"], "Scoped target_vendors to NVIDIA");
    }
    if (next.settings.frame_gen === "xess-fg") {
      applyClamp(next.settings, "frame_gen", "settings.frame_gen", "none", "Intel XeSS Frame Generation is unsupported on NVIDIA; disabled frame generation");
    }
  }

  if (strippedDlss) {
    applyClamp(next.settings, "present_mode", "settings.present_mode", "vrr-tearing", "Enforced VRR tearing present mode after stripping unsupported DLSS/DLSS-FG");
    applyClamp(next.settings, "vrr_tearing", "settings.vrr_tearing", true, "Enabled VRR tearing after stripping unsupported DLSS/DLSS-FG");
  }

  if (vramGb !== undefined && vramGb !== null) {
    if (vramGb <= 12 && next.settings.vram_headroom_mb < 512) {
      applyClamp(next.settings, "vram_headroom_mb", "settings.vram_headroom_mb", 512, `GPUs with <= 12 GB VRAM (${vramGb} GB detected) require at least 512 MiB VRAM headroom`);
    }
    if (vramGb <= 8) {
      if (next.settings.frame_gen === "dlss-fg") {
        applyClamp(next.settings, "frame_gen", "settings.frame_gen", "none", `Disabled DLSS Frame Generation on <= 8 GB VRAM (${vramGb} GB detected) to prevent VRAM overflow`);
      }
      if (next.settings.stream_budget_mb > 2048) {
        applyClamp(next.settings, "stream_budget_mb", "settings.stream_budget_mb", 2048, `Clamped streaming budget to 2048 MiB for <= 8 GB VRAM (${vramGb} GB detected)`);
      }
    } else if (vramGb <= 12 && next.settings.stream_budget_mb > 4096) {
      applyClamp(next.settings, "stream_budget_mb", "settings.stream_budget_mb", 4096, `Clamped streaming budget to 4096 MiB for <= 12 GB VRAM (${vramGb} GB detected)`);
    }
  }

  if (ramGb !== undefined && ramGb !== null) {
    if (ramGb <= 16) {
      if (next.settings.pso_workers > 2) {
        applyClamp(next.settings, "pso_workers", "settings.pso_workers", 2, `16 GB RAM commit-budget guard (${ramGb} GB detected): clamped pso_workers to 2`);
      }
      if (next.settings.pso_cache_budget_mb > 512) {
        applyClamp(next.settings, "pso_cache_budget_mb", "settings.pso_cache_budget_mb", 512, `16 GB RAM commit-budget guard (${ramGb} GB detected): clamped pso_cache_budget_mb to 512 MiB`);
      }
      if (next.settings.uma_eviction_policy !== "clean-only") {
        applyClamp(next.settings, "uma_eviction_policy", "settings.uma_eviction_policy", "clean-only", `16 GB RAM commit-budget guard (${ramGb} GB detected): enforced clean-only UMA eviction`);
      }
      if (next.settings.vram_headroom_mb < 512) {
        applyClamp(next.settings, "vram_headroom_mb", "settings.vram_headroom_mb", 512, `16 GB RAM commit-budget guard (${ramGb} GB detected): enforced >= 512 MiB VRAM headroom`);
      }
      if (typeof next.settings.commit_reserve_gb !== "number" || next.settings.commit_reserve_gb < 6) {
        applyClamp(next.settings, "commit_reserve_gb", "settings.commit_reserve_gb", 6, `16 GB RAM commit-budget guard (${ramGb} GB detected): raised commit_reserve_gb to 6 GiB`);
      }
    } else if (ramGb <= 24 && next.settings.pso_workers > 4) {
      applyClamp(next.settings, "pso_workers", "settings.pso_workers", 4, `<= 24 GB RAM guard (${ramGb} GB detected): clamped pso_workers to 4`);
    }
  }

  if (typeof next.settings.frame_cap_hz === "number" && Number.isFinite(next.settings.frame_cap_hz)) {
    const rawCap = next.settings.frame_cap_hz;
    let safeCap = rawCap;
    if (rawCap <= 0) safeCap = 0;
    else safeCap = normalizeRefreshHz(rawCap);
    applyClamp(next.settings, "frame_cap_hz", "settings.frame_cap_hz", safeCap, "Clamped frame_cap_hz to valid rational refresh range (0 or 30-1000 Hz)");
  }

  if (refreshHz !== undefined && refreshHz !== null) {
    const monitorCeilingHz = normalizeRefreshHz(refreshHz);
    if (next.settings.frame_cap_hz > monitorCeilingHz) {
      applyClamp(next.settings, "frame_cap_hz", "settings.frame_cap_hz", monitorCeilingHz, `Clamped frame_cap_hz to monitor refresh ceiling (${monitorCeilingHz} Hz from ${refreshHz} Hz)`);
    }
  }

  if (typeof vrr === "boolean") {
    if (vrr) {
      applyClamp(next.settings, "vrr_tearing", "settings.vrr_tearing", true, "Enabled VRR tearing per --vrr on");
      applyClamp(next.settings, "present_mode", "settings.present_mode", "vrr-tearing", "Switched present_mode to vrr-tearing per --vrr on");
    } else {
      applyClamp(next.settings, "vrr_tearing", "settings.vrr_tearing", false, "Disabled VRR tearing per --vrr off");
      applyClamp(next.settings, "present_mode", "settings.present_mode", "fifo", "Switched present_mode to fixed-Hz fifo per --vrr off");
    }
  }

  return { profile: next, clamped: changes.length > 0, changes };
}

// ---------------------------------------------------------------------------
// Control Deck TuningProfile schema (the on-disk format)
// ---------------------------------------------------------------------------

/** Validates a profile in the Control Deck's TuningProfile format. */
export function validateDeckProfile(profile) {
  const errors = [];
  if (!isPlainObject(profile)) {
    return { valid: false, errors: ["profile must be a plain JSON object"] };
  }

  const allowed = new Set([...DECK_PROFILE_FIELDS, "schema"]);
  for (const key of Object.keys(profile)) {
    if (!allowed.has(key)) errors.push(`unknown property "${key}"`);
  }
  if ("schema" in profile && profile.schema !== TUNING_PROFILE_SCHEMA_VERSION) {
    errors.push(`schema, when present, must be "${TUNING_PROFILE_SCHEMA_VERSION}" (got ${JSON.stringify(profile.schema)})`);
  }
  for (const field of DECK_PROFILE_FIELDS) {
    if (!(field in profile)) errors.push(`missing required field "${field}"`);
  }

  if (typeof profile.id !== "string" || !PRESET_ID_RE.test(profile.id)) {
    errors.push(`id must match ${PRESET_ID_RE}`);
  } else if (WINDOWS_RESERVED_RE.test(profile.id)) {
    errors.push(`id must not be a reserved Windows device name ("${profile.id}")`);
  }
  if (typeof profile.name !== "string" || profile.name.trim().length === 0 || profile.name.length > 120) {
    errors.push("name must be a non-empty string up to 120 characters");
  }
  if (typeof profile.description !== "string" || profile.description.length > 500) {
    errors.push("description must be a string up to 500 characters");
  }

  if (!DECK_UPSCALER_MODES.includes(profile.upscalerMode)) {
    errors.push(`upscalerMode must be one of ${DECK_UPSCALER_MODES.join(", ")} (got ${JSON.stringify(profile.upscalerMode)})`);
  }
  if (!DECK_PRESENT_MODES.includes(profile.presentMode)) {
    errors.push(`presentMode must be one of ${DECK_PRESENT_MODES.join(", ")} (got ${JSON.stringify(profile.presentMode)})`);
  }

  for (const [field, range] of Object.entries(DECK_RANGES)) {
    const val = profile[field];
    if (typeof val !== "number" || !Number.isFinite(val) || (range.integer && !Number.isInteger(val))) {
      errors.push(`${field} must be a finite ${range.integer ? "integer" : "number"}`);
    } else if (val < range.min || val > range.max) {
      errors.push(`${field} must be between ${range.min} and ${range.max} (got ${val})`);
    }
  }

  for (const field of DECK_BOOLEAN_FIELDS) {
    if (typeof profile[field] !== "boolean") errors.push(`${field} must be a boolean`);
  }

  return { valid: errors.length === 0, errors };
}

/** True for the old snake_case `nohitch.profile.v1` shape (built-in presets, older CLI files). */
export function isLegacyProfile(profile) {
  return isPlainObject(profile) && (profile.schema === LEGACY_SCHEMA_VERSION || isPlainObject(profile.settings));
}

/**
 * Converts an old snake_case profile to the Deck format. Fields with no Deck
 * equivalent are listed in droppedFields; Deck fields with no old equivalent get
 * the Deck's stock-baseline value and are listed in defaultedFields.
 */
export function legacyToDeckProfile(legacy) {
  const validation = validateProfile(legacy);
  if (!validation.valid) {
    throw new Error(`Invalid ${LEGACY_SCHEMA_VERSION} profile: ${validation.errors.join("; ")}`);
  }
  const s = legacy.settings;
  const droppedFields = [];
  const defaultedFields = ["subrenderWorkers", "precisionGuardStrict", "vramShieldEnabled", "telemetryPauseWhenHidden"];

  const mapped = new Set(["id", "name", "description", "settings.upscaler", "settings.present_mode", "settings.frame_cap_hz", "settings.pso_workers"]);

  const reserveRange = DECK_RANGES.commitReserveGb;
  let commitReserveGb = DECK_LEGACY_DEFAULTS.commitReserveGb;
  if ("commit_reserve_gb" in s && typeof s.commit_reserve_gb === "number" && Number.isInteger(s.commit_reserve_gb)) {
    commitReserveGb = Math.max(reserveRange.min, Math.min(reserveRange.max, s.commit_reserve_gb));
    mapped.add("settings.commit_reserve_gb");
  } else {
    defaultedFields.unshift("commitReserveGb");
  }

  let targetFps = s.frame_cap_hz;
  if (!(targetFps > 0)) {
    targetFps = DECK_LEGACY_DEFAULTS.targetFps;
    defaultedFields.unshift("targetFps");
  }
  targetFps = normalizeRefreshHz(targetFps);

  let presentMode = LEGACY_PRESENT_TO_DECK[s.present_mode];
  if (s.frame_gen === "dlss-fg") {
    presentMode = "frame_gen_dlss_g";
    mapped.add("settings.frame_gen");
  }

  const range = DECK_RANGES.compileWorkersCap;
  const profile = {
    id: legacy.id,
    name: legacy.name,
    description: legacy.description,
    targetFps,
    targetFrameMs: round2(1000 / targetFps),
    upscalerMode: LEGACY_UPSCALER_TO_DECK[s.upscaler],
    presentMode,
    commitReserveGb,
    compileWorkersCap: Math.max(range.min, Math.min(range.max, s.pso_workers)),
    subrenderWorkers: DECK_LEGACY_DEFAULTS.subrenderWorkers,
    precisionGuardStrict: DECK_LEGACY_DEFAULTS.precisionGuardStrict,
    vramShieldEnabled: DECK_LEGACY_DEFAULTS.vramShieldEnabled,
    telemetryPauseWhenHidden: DECK_LEGACY_DEFAULTS.telemetryPauseWhenHidden,
  };

  for (const key of Object.keys(legacy)) {
    if (key !== "settings" && !mapped.has(key)) droppedFields.push(key);
  }
  for (const key of Object.keys(s)) {
    if (!mapped.has(`settings.${key}`)) droppedFields.push(`settings.${key}`);
  }

  return { profile, droppedFields, defaultedFields };
}

/**
 * Returns any supported profile in the Deck format, fields in the Deck's order.
 * format is "deck" or "legacy". A Deck profile's optional schema tag is not written back,
 * because the Deck itself saves the bare TuningProfile object.
 */
export function toDeckProfile(input) {
  if (!isPlainObject(input)) throw new TypeError("profile must be a plain JSON object");
  if (isLegacyProfile(input)) {
    return { format: "legacy", ...legacyToDeckProfile(input) };
  }
  // The tag is dropped below, so an unsupported one must be refused first;
  // otherwise apply would write a profile that validate rejects.
  if ("schema" in input && input.schema !== TUNING_PROFILE_SCHEMA_VERSION) {
    throw new TypeError(
      `schema, when present, must be "${TUNING_PROFILE_SCHEMA_VERSION}" (got ${JSON.stringify(input.schema)})`
    );
  }
  const profile = {};
  for (const field of DECK_PROFILE_FIELDS) {
    if (field in input) profile[field] = cloneJson(input[field]);
  }
  for (const key of Object.keys(input)) {
    if (key !== "schema" && !(key in profile)) profile[key] = cloneJson(input[key]);
  }
  return { format: "deck", profile, droppedFields: [], defaultedFields: [] };
}

/** Validates either format: the Deck format, or an old snake_case file. */
export function validateAnyProfile(profile) {
  if (isLegacyProfile(profile)) return { format: "legacy", ...validateProfile(profile) };
  return { format: "deck", ...validateDeckProfile(profile) };
}

/**
 * Hardware clamps on a Deck-format profile, using Deck values. Mirrors
 * clampProfileForHardware in app/src/contracts/telemetry.ts for vendors, and this
 * CLI's RAM, VRAM, refresh and VRR guards where a Deck field exists for them.
 */
export function clampDeckProfileForHardware(profile, hardware = {}) {
  if (!isPlainObject(profile)) {
    throw new TypeError("clampDeckProfileForHardware requires a Deck profile object");
  }
  const { vramGb, ramGb, refreshHz, vrr } = hardware;
  const vendor = normalizeHardware(hardware);

  const next = cloneJson(profile);
  const changes = [];
  const applyClamp = (key, after, reason) => {
    const before = next[key];
    if (JSON.stringify(before) === JSON.stringify(after)) return false;
    next[key] = after;
    changes.push({ key, before, after, reason });
    return true;
  };

  if (vendor === "amd" || vendor === "intel") {
    const label = vendor === "amd" ? "AMD Radeon" : "Intel Arc";
    // FSR on both: the Runtime takes FSR on any vendor and has no XeSS (matches the Deck).
    const replacement = "fsr";
    if (next.upscalerMode === "dlss_sr" || next.upscalerMode === "dlss_rr") {
      applyClamp("upscalerMode", replacement, `NVIDIA DLSS is unsupported on ${label}; clamped upscalerMode to ${replacement}`);
    }
    if (next.presentMode === "frame_gen_dlss_g") {
      applyClamp("presentMode", "tearing_vrr", `NVIDIA DLSS Frame Generation is unsupported on ${label}; switched presentMode to tearing_vrr`);
    }
  }

  if (vramGb !== undefined && vramGb !== null) {
    if (vramGb <= 12) {
      applyClamp("vramShieldEnabled", true, `GPUs with <= 12 GB VRAM (${vramGb} GB detected) keep the VRAM Budget Shield on`);
    }
    if (vramGb <= 8 && next.presentMode === "frame_gen_dlss_g") {
      applyClamp("presentMode", "tearing_vrr", `Disabled DLSS Frame Generation on <= 8 GB VRAM (${vramGb} GB detected) to prevent VRAM overflow`);
    }
  }

  if (ramGb !== undefined && ramGb !== null) {
    if (ramGb <= 16 && next.compileWorkersCap > 2) {
      applyClamp("compileWorkersCap", 2, `16 GB RAM commit-budget guard (${ramGb} GB detected): clamped compileWorkersCap to 2`);
    } else if (ramGb > 16 && ramGb <= 24 && next.compileWorkersCap > 4) {
      applyClamp("compileWorkersCap", 4, `<= 24 GB RAM guard (${ramGb} GB detected): clamped compileWorkersCap to 4`);
    }
  }

  const fpsBefore = next.targetFps;
  if (typeof next.targetFps === "number" && Number.isFinite(next.targetFps)) {
    const fpsRange = DECK_RANGES.targetFps;
    applyClamp(
      "targetFps",
      normalizeRefreshHz(Math.max(fpsRange.min, Math.min(fpsRange.max, next.targetFps)), fpsRange.min),
      `Clamped targetFps to the Deck's range (${fpsRange.min}-${fpsRange.max} FPS)`
    );
    if (refreshHz !== undefined && refreshHz !== null) {
      const ceiling = normalizeRefreshHz(refreshHz);
      if (next.targetFps > ceiling) {
        applyClamp("targetFps", ceiling, `Clamped targetFps to monitor refresh ceiling (${ceiling} Hz from ${refreshHz} Hz)`);
      }
    }
    if (next.targetFps !== fpsBefore) {
      applyClamp("targetFrameMs", round2(1000 / next.targetFps), "Recomputed targetFrameMs from the clamped targetFps");
    }
  }

  if (typeof vrr === "boolean") {
    if (vrr && ["vsync", "mailbox", "immediate", "unknown"].includes(next.presentMode)) {
      applyClamp("presentMode", "tearing_vrr", "Switched presentMode to tearing_vrr per --vrr on");
    } else if (!vrr && next.presentMode === "tearing_vrr") {
      applyClamp("presentMode", "vsync", "Switched presentMode to fixed-Hz vsync per --vrr off");
    }
  }

  return { profile: next, clamped: changes.length > 0, changes };
}

/**
 * The Deck's state folder, resolved the same way as state_dir() in
 * app/src-tauri/src/dxgi_probe.rs: NOHITCH_STATE_DIR, then %LOCALAPPDATA%\NoHitch on
 * Windows ($XDG_STATE_HOME/nohitch or ~/.local/state/nohitch elsewhere), then
 * <temp>/NoHitch. The legacy KEROSENE_STATE_DIR is not read: the Runtime never writes there.
 */
export function resolveDeckStateDir(env = process.env, platform = process.platform, tmpDir = os.tmpdir()) {
  const pick = (value) => (typeof value === "string" && value.trim().length > 0 ? value.trim() : null);
  const explicit = pick(env.NOHITCH_STATE_DIR);
  if (explicit) return explicit;
  if (platform === "win32") {
    const base = pick(env.LOCALAPPDATA);
    if (base) return path.win32.join(base, "NoHitch");
  } else {
    const xdg = pick(env.XDG_STATE_HOME);
    if (xdg) return path.posix.join(xdg, "nohitch");
    const home = pick(env.HOME);
    if (home) return path.posix.join(home, ".local/state/nohitch");
  }
  return path.join(tmpDir, "NoHitch");
}

function flattenForDiff(obj, prefix = "", out = new Map()) {
  if (!isPlainObject(obj)) {
    out.set(prefix, obj);
    return out;
  }
  const keys = Object.keys(obj).sort();
  if (keys.length === 0 && prefix) {
    out.set(prefix, {});
    return out;
  }
  for (const key of keys) {
    const nextKey = prefix ? `${prefix}.${key}` : key;
    if (isPlainObject(obj[key])) flattenForDiff(obj[key], nextKey, out);
    else out.set(nextKey, obj[key]);
  }
  return out;
}

export function diffProfiles(before, after) {
  if (!isPlainObject(before) || !isPlainObject(after)) {
    throw new TypeError("diffProfiles requires two plain objects");
  }
  const left = flattenForDiff(before);
  const right = flattenForDiff(after);
  const allKeys = Array.from(new Set([...left.keys(), ...right.keys()])).sort();
  const diffs = [];

  for (const key of allKeys) {
    const leftVal = left.has(key) ? left.get(key) : undefined;
    const rightVal = right.has(key) ? right.get(key) : undefined;
    if (JSON.stringify(leftVal) !== JSON.stringify(rightVal)) {
      diffs.push({
        key,
        before: leftVal === undefined ? undefined : cloneJson(leftVal),
        after: rightVal === undefined ? undefined : cloneJson(rightVal),
      });
    }
  }
  return diffs;
}

function writeJsonAtomic(targetPath, payload) {
  fs.mkdirSync(path.dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.tmp.${process.pid}.${Date.now()}.${Math.random().toString(36).slice(2, 10)}`;
  const serialized = `${JSON.stringify(payload, null, 2)}\n`;

  let fd = null;
  try {
    fd = fs.openSync(tmpPath, "wx", 0o600);
    fs.writeSync(fd, serialized, 0, "utf8");
    fs.fsyncSync(fd);
    fs.closeSync(fd);
    fd = null;
    fs.renameSync(tmpPath, targetPath);
  } catch (err) {
    if (fd !== null) {
      try { fs.closeSync(fd); } catch {}
    }
    try { fs.rmSync(tmpPath, { force: true }); } catch {}
    throw err;
  }
}

function resolveProfilePaths(stateDir) {
  const resolvedStateDir = assertSafePath(stateDir, "stateDir");
  const profilesDir = path.join(resolvedStateDir, "profiles");
  if (path.relative(resolvedStateDir, profilesDir) !== "profiles") {
    throw new Error("Invalid stateDir: profiles directory escaped state root");
  }
  return {
    activePath: path.join(profilesDir, "active.json"),
    previousPath: path.join(profilesDir, "previous.json"),
  };
}

/** Converts to a valid Deck profile or throws with every validation error. */
function requireDeckProfile(profile, label) {
  let converted;
  try {
    converted = toDeckProfile(profile);
  } catch (err) {
    throw new Error(`${label}: ${err instanceof Error ? err.message : String(err)}`);
  }
  const validation = validateDeckProfile(converted.profile);
  if (!validation.valid) {
    throw new Error(`${label}: ${validation.errors.join("; ")}`);
  }
  return converted.profile;
}

/** A stored file in the Deck format when it can be converted, otherwise unchanged. */
function deckOrRaw(stored) {
  try {
    const converted = toDeckProfile(stored);
    return validateDeckProfile(converted.profile).valid ? converted.profile : stored;
  } catch {
    return stored;
  }
}

/**
 * Writes `profile` (Deck format, or an old snake_case profile converted to it) to
 * `<stateDir>/profiles/active.json`, the file the Deck loads by default, and keeps
 * the old active profile as `previous.json`, also in the Deck format when it can be
 * converted (a file in an unknown shape is kept as it was rather than lost).
 */
export function applyProfileAtomic(stateDir, profile) {
  const { activePath, previousPath } = resolveProfilePaths(stateDir);
  const applied = requireDeckProfile(profile, "Invalid profile");

  let previous = null;
  if (fs.existsSync(activePath)) {
    previous = deckOrRaw(JSON.parse(fs.readFileSync(activePath, "utf8")));
    writeJsonAtomic(previousPath, previous);
  }

  writeJsonAtomic(activePath, applied);

  return {
    activePath,
    previousPath: previous ? previousPath : null,
    applied,
    previous,
    diff: diffIfObjects(previous, applied),
  };
}

/** A field diff when both sides are objects; an unknown stored value (such as []) has none. */
function diffIfObjects(before, after) {
  return isPlainObject(before) && isPlainObject(after) ? diffProfiles(before, after) : [];
}

export function revertProfileAtomic(stateDir) {
  const { activePath, previousPath } = resolveProfilePaths(stateDir);
  if (!fs.existsSync(previousPath)) {
    throw new Error(`No previous profile found at ${previousPath}`);
  }

  const restored = requireDeckProfile(
    JSON.parse(fs.readFileSync(previousPath, "utf8")),
    "Stored previous profile is invalid"
  );

  const revertedFrom = fs.existsSync(activePath) ? deckOrRaw(JSON.parse(fs.readFileSync(activePath, "utf8"))) : null;
  writeJsonAtomic(activePath, restored);
  fs.rmSync(previousPath, { force: true });

  return {
    activePath,
    restored,
    revertedFrom,
    diff: diffIfObjects(revertedFrom, restored),
  };
}

function loadProfileFromFile(filePath) {
  const safePath = assertSafePath(filePath, "file");
  if (!fs.existsSync(safePath)) throw new Error(`Profile file not found: ${safePath}`);
  return JSON.parse(fs.readFileSync(safePath, "utf8"));
}

function loadProfileFromPresetOrFile(specifier) {
  if (typeof specifier !== "string" || specifier.trim().length === 0) {
    throw new Error("Profile preset name or file path is required");
  }
  if (Object.prototype.hasOwnProperty.call(BUILTIN_PRESETS, specifier)) {
    return cloneJson(BUILTIN_PRESETS[specifier]);
  }
  if (specifier.endsWith(".json")) return loadProfileFromFile(specifier);
  assertSafeIdentifier(specifier, "preset");
  throw new Error(`Unknown preset "${specifier}". Run "list" to see available presets.`);
}

function parseNumericFlag(value, flagName) {
  if (value === undefined || value === null || value === "") throw new Error(`Missing value for ${flagName}`);
  const num = Number(value);
  if (!Number.isFinite(num)) throw new Error(`Invalid numeric value for ${flagName}: "${value}"`);
  return num;
}

export function parseCliArgs(argv) {
  const positionals = [];
  const flags = { json: false, help: false, stateDir: undefined, vendor: undefined, vramGb: undefined, ramGb: undefined, refreshHz: undefined, vrr: undefined };

  const readVal = (i, token, name) => {
    if (token.startsWith(`${name}=`)) return { val: token.slice(name.length + 1), next: i };
    const val = argv[i + 1];
    // Another option is a missing value, never a directory named "--json";
    // `${name}=--odd` above still takes any value.
    if (!val || val.startsWith("--") || val === "-h") throw new Error(`Missing value for ${name}`);
    return { val, next: i + 1 };
  };

  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (token === "--json") flags.json = true;
    else if (token === "--help" || token === "-h") flags.help = true;
    else if (token === "--state-dir" || token.startsWith("--state-dir=")) {
      const r = readVal(i, token, "--state-dir"); flags.stateDir = r.val; i = r.next;
    } else if (token === "--vendor" || token.startsWith("--vendor=")) {
      const r = readVal(i, token, "--vendor"); flags.vendor = r.val; i = r.next;
    } else if (token === "--vram-gb" || token.startsWith("--vram-gb=")) {
      const r = readVal(i, token, "--vram-gb"); flags.vramGb = parseNumericFlag(r.val, "--vram-gb"); i = r.next;
    } else if (token === "--ram-gb" || token.startsWith("--ram-gb=")) {
      const r = readVal(i, token, "--ram-gb"); flags.ramGb = parseNumericFlag(r.val, "--ram-gb"); i = r.next;
    } else if (token === "--refresh-hz" || token.startsWith("--refresh-hz=")) {
      const r = readVal(i, token, "--refresh-hz"); flags.refreshHz = parseNumericFlag(r.val, "--refresh-hz"); i = r.next;
    } else if (token === "--vrr" || token.startsWith("--vrr=")) {
      const r = readVal(i, token, "--vrr");
      const norm = String(r.val).trim().toLowerCase();
      if (norm === "on" || norm === "true" || norm === "1") flags.vrr = true;
      else if (norm === "off" || norm === "false" || norm === "0") flags.vrr = false;
      else throw new Error(`Invalid --vrr value "${r.val}": expected on or off`);
      i = r.next;
    } else if (token.startsWith("-")) {
      throw new Error(`Unknown option: ${token}`);
    } else {
      positionals.push(token);
    }
  }
  return { command: positionals[0], args: positionals.slice(1), flags };
}

const USAGE_TEXT = [
  "NoHitch Profile & Hardware-Clamping CLI",
  "",
  "Usage:",
  "  profile-cli list [--json]",
  "  profile-cli show <preset> [--json]",
  "  profile-cli apply <preset|file.json> [--state-dir <dir>] [--vendor nvidia|amd|intel] [--vram-gb N] [--ram-gb N] [--refresh-hz N] [--vrr on|off] [--json]",
  "  profile-cli revert [--state-dir <dir>] [--json]",
  "  profile-cli validate <file> [--json]",
  "  profile-cli diff <fileA|presetA> <fileB|presetB> [--json]",
  "",
  "Files are written in the Control Deck's TuningProfile format to <state-dir>/profiles/active.json",
  "(previous.json keeps the one before). Without --state-dir the Deck's own state folder is used:",
  "NOHITCH_STATE_DIR, then %LOCALAPPDATA%\\NoHitch.",
  "Old snake_case (nohitch.profile.v1) files are still read and converted.",
].join("\n");

export function runCli(argv, io = { stdout: process.stdout, stderr: process.stderr }) {
  let jsonMode = argv.includes("--json");
  const writeOut = (text) => io.stdout.write(`${text}\n`);
  const writeErr = (text) => io.stderr.write(`${text}\n`);

  try {
    const { command, args, flags } = parseCliArgs(argv);
    jsonMode = flags.json;

    if (flags.help || !command) {
      writeOut(jsonMode ? JSON.stringify({ ok: true, usage: USAGE_TEXT }, null, 2) : USAGE_TEXT);
      return 0;
    }

    if (command === "list") {
      const presets = listBuiltinPresets();
      if (jsonMode) {
        writeOut(JSON.stringify({
          ok: true,
          count: presets.length,
          presets: presets.map((p) => ({
            id: p.id,
            name: p.name,
            target_vendors: p.target_vendors,
            min_vram_gb: p.min_vram_gb,
            min_ram_gb: p.min_ram_gb,
            upscaler: p.settings.upscaler,
            frame_gen: p.settings.frame_gen,
            present_mode: p.settings.present_mode,
          })),
        }, null, 2));
      } else {
        for (const p of presets) {
          writeOut(`${p.id.padEnd(26)} ${p.name} [${p.settings.upscaler} / fg:${p.settings.frame_gen} / ${p.settings.present_mode}]`);
        }
      }
      return 0;
    }

    if (command === "show") {
      if (args.length < 1) throw new Error("show requires a <preset> argument");
      const preset = getBuiltinPreset(args[0]);
      if (!preset) throw new Error(`Unknown preset "${args[0]}"`);
      if (jsonMode) writeOut(JSON.stringify({ ok: true, profile: preset, deckProfile: toDeckProfile(preset).profile }, null, 2));
      else writeOut(`${preset.name} (${preset.id})\n${preset.description}\n${JSON.stringify(preset.settings, null, 2)}`);
      return 0;
    }

    if (command === "apply") {
      if (args.length < 1) throw new Error("apply requires a <preset> argument");
      const stateDir = flags.stateDir ?? resolveDeckStateDir();

      const converted = toDeckProfile(loadProfileFromPresetOrFile(args[0]));
      const needsClamp = flags.vendor !== undefined || flags.vramGb !== undefined || flags.ramGb !== undefined || flags.refreshHz !== undefined || flags.vrr !== undefined;
      const clampResult = needsClamp
        ? clampDeckProfileForHardware(converted.profile, { vendor: flags.vendor, vramGb: flags.vramGb, ramGb: flags.ramGb, refreshHz: flags.refreshHz, vrr: flags.vrr })
        : { profile: converted.profile, clamped: false, changes: [] };

      const applyResult = applyProfileAtomic(stateDir, clampResult.profile);
      const output = {
        ok: true,
        preset: clampResult.profile.id,
        sourceFormat: converted.format,
        droppedFields: converted.droppedFields,
        defaultedFields: converted.defaultedFields,
        clamped: clampResult.clamped,
        changes: clampResult.changes,
        activePath: applyResult.activePath,
        previousPath: applyResult.previousPath,
        diff: applyResult.diff,
        profile: applyResult.applied,
      };
      if (jsonMode) {
        writeOut(JSON.stringify(output, null, 2));
      } else {
        writeOut(`Applied profile "${output.preset}" to ${output.activePath}`);
        for (const ch of output.changes) {
          writeOut(`  - ${ch.key}: ${JSON.stringify(ch.before)} -> ${JSON.stringify(ch.after)} (${ch.reason})`);
        }
      }
      return 0;
    }

    if (command === "revert") {
      const result = revertProfileAtomic(flags.stateDir ?? resolveDeckStateDir());
      const output = { ok: true, activePath: result.activePath, restored: result.restored, revertedFrom: result.revertedFrom, diff: result.diff };
      writeOut(jsonMode ? JSON.stringify(output, null, 2) : `Reverted active profile to "${result.restored.id}" at ${result.activePath}`);
      return 0;
    }

    if (command === "validate") {
      if (args.length < 1) throw new Error("validate requires a <file> argument");
      const loaded = loadProfileFromFile(args[0]);
      const result = validateAnyProfile(loaded);
      if (jsonMode) {
        writeOut(JSON.stringify({ ok: result.valid, ...result }, null, 2));
      } else if (result.valid) {
        writeOut(`VALID (${result.format} format): ${args[0]} (${loaded.id})`);
      } else {
        writeErr(`INVALID (${result.format} format): ${args[0]}\n${result.errors.map((e) => `  - ${e}`).join("\n")}`);
      }
      return result.valid ? 0 : 1;
    }

    if (command === "diff") {
      if (args.length < 2) throw new Error("diff requires <fileA> and <fileB> arguments");
      const changes = diffProfiles(
        toDeckProfile(loadProfileFromPresetOrFile(args[0])).profile,
        toDeckProfile(loadProfileFromPresetOrFile(args[1])).profile
      );
      if (jsonMode) {
        writeOut(JSON.stringify({ ok: true, count: changes.length, changes }, null, 2));
      } else if (changes.length === 0) {
        writeOut("No differences.");
      } else {
        for (const ch of changes) writeOut(`${ch.key}: ${JSON.stringify(ch.before)} -> ${JSON.stringify(ch.after)}`);
      }
      return 0;
    }

    throw new Error(`Unknown command "${command}". Run with --help for usage.`);
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    writeErr(jsonMode ? JSON.stringify({ ok: false, error: message }, null, 2) : `Error: ${message}`);
    return 1;
  }
}

const isDirectRun =
  typeof process.argv[1] === "string" &&
  import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isDirectRun) {
  process.exitCode = runCli(process.argv.slice(2));
}
