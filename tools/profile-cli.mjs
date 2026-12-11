#!/usr/bin/env node
/**
 * NoHitch All-Settings Profile & Hardware-Clamping CLI
 * Pure Node.js ESM built-ins only (node:fs, node:path, node:url).
 */

import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const SCHEMA_VERSION = "nohitch.profile.v1";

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
  "async_compute",
  "low_latency_mode",
  "stream_budget_mb",
]);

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
    if (!(req in s)) errors.push(`missing required setting "settings.${req}"`);
  }

  checkEnum(errors, s, "upscaler", VALID_UPSCALERS);
  checkEnum(errors, s, "upscaler_quality", VALID_UPSCALER_QUALITIES);
  checkEnum(errors, s, "frame_gen", VALID_FRAME_GENS);
  checkEnum(errors, s, "present_mode", VALID_PRESENT_MODES);
  checkEnum(errors, s, "uma_eviction_policy", VALID_UMA_POLICIES);
  checkEnum(errors, s, "low_latency_mode", VALID_LOW_LATENCY_MODES);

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

export function clampProfileForVendor(profile, hardware = {}) {
  if (!isPlainObject(profile) || !isPlainObject(profile.settings)) {
    throw new TypeError("clampProfileForVendor requires a profile object with a settings map");
  }

  const { vendor, vramGb, ramGb, refreshHz, vrr } = hardware;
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
    } else if (ramGb <= 24 && next.settings.pso_workers > 4) {
      applyClamp(next.settings, "pso_workers", "settings.pso_workers", 4, `<= 24 GB RAM guard (${ramGb} GB detected): clamped pso_workers to 4`);
    }
  }

  const normalizeRefreshHz = (hz) => {
    const clamped = Math.max(30, Math.min(1000, hz));
    const nearestInt = Math.round(clamped);
    if (Math.abs(clamped - nearestInt) <= 0.01) return nearestInt;
    return Math.round(clamped * 100) / 100;
  };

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

export function applyProfileAtomic(stateDir, profile) {
  const { activePath, previousPath } = resolveProfilePaths(stateDir);
  const validation = validateProfile(profile);
  if (!validation.valid) {
    throw new Error(`Invalid profile: ${validation.errors.join("; ")}`);
  }

  let previous = null;
  if (fs.existsSync(activePath)) {
    previous = JSON.parse(fs.readFileSync(activePath, "utf8"));
    writeJsonAtomic(previousPath, previous);
  }

  const applied = cloneJson(profile);
  writeJsonAtomic(activePath, applied);

  return {
    activePath,
    previousPath: previous ? previousPath : null,
    applied,
    previous,
    diff: previous ? diffProfiles(previous, applied) : [],
  };
}

export function revertProfileAtomic(stateDir) {
  const { activePath, previousPath } = resolveProfilePaths(stateDir);
  if (!fs.existsSync(previousPath)) {
    throw new Error(`No previous profile found at ${previousPath}`);
  }

  const restored = JSON.parse(fs.readFileSync(previousPath, "utf8"));
  const validation = validateProfile(restored);
  if (!validation.valid) {
    throw new Error(`Stored previous profile is invalid: ${validation.errors.join("; ")}`);
  }

  const revertedFrom = fs.existsSync(activePath) ? JSON.parse(fs.readFileSync(activePath, "utf8")) : null;
  writeJsonAtomic(activePath, restored);
  fs.rmSync(previousPath, { force: true });

  return {
    activePath,
    restored,
    revertedFrom,
    diff: revertedFrom ? diffProfiles(revertedFrom, restored) : [],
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
    if (!val) throw new Error(`Missing value for ${name}`);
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
  "  profile-cli apply <preset|file.json> --state-dir <dir> [--vendor nvidia|amd|intel] [--vram-gb N] [--ram-gb N] [--refresh-hz N] [--vrr on|off] [--json]",
  "  profile-cli revert --state-dir <dir> [--json]",
  "  profile-cli validate <file> [--json]",
  "  profile-cli diff <fileA|presetA> <fileB|presetB> [--json]",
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
      if (jsonMode) writeOut(JSON.stringify({ ok: true, profile: preset }, null, 2));
      else writeOut(`${preset.name} (${preset.id})\n${preset.description}\n${JSON.stringify(preset.settings, null, 2)}`);
      return 0;
    }

    if (command === "apply") {
      if (args.length < 1) throw new Error("apply requires a <preset> argument");
      if (!flags.stateDir) throw new Error("apply requires --state-dir <dir>");

      const baseProfile = loadProfileFromPresetOrFile(args[0]);
      const needsClamp = flags.vendor !== undefined || flags.vramGb !== undefined || flags.ramGb !== undefined || flags.refreshHz !== undefined || flags.vrr !== undefined;
      const clampResult = needsClamp
        ? clampProfileForVendor(baseProfile, { vendor: flags.vendor, vramGb: flags.vramGb, ramGb: flags.ramGb, refreshHz: flags.refreshHz, vrr: flags.vrr })
        : { profile: baseProfile, clamped: false, changes: [] };

      const applyResult = applyProfileAtomic(flags.stateDir, clampResult.profile);
      const output = {
        ok: true,
        preset: clampResult.profile.id,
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
      if (!flags.stateDir) throw new Error("revert requires --state-dir <dir>");
      const result = revertProfileAtomic(flags.stateDir);
      const output = { ok: true, activePath: result.activePath, restored: result.restored, revertedFrom: result.revertedFrom, diff: result.diff };
      writeOut(jsonMode ? JSON.stringify(output, null, 2) : `Reverted active profile to "${result.restored.id}" at ${result.activePath}`);
      return 0;
    }

    if (command === "validate") {
      if (args.length < 1) throw new Error("validate requires a <file> argument");
      const loaded = loadProfileFromFile(args[0]);
      const result = validateProfile(loaded);
      if (jsonMode) {
        writeOut(JSON.stringify({ ok: result.valid, ...result }, null, 2));
      } else if (result.valid) {
        writeOut(`VALID: ${args[0]} (${loaded.id})`);
      } else {
        writeErr(`INVALID: ${args[0]}\n${result.errors.map((e) => `  - ${e}`).join("\n")}`);
      }
      return result.valid ? 0 : 1;
    }

    if (command === "diff") {
      if (args.length < 2) throw new Error("diff requires <fileA> and <fileB> arguments");
      const changes = diffProfiles(loadProfileFromPresetOrFile(args[0]), loadProfileFromPresetOrFile(args[1]));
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
