/**
 * NoHitch Control Deck — Host Probe Evaluator & Auto-Vendor Detector.
 *
 * Pure ES module (TypeScript-compatible via JSDoc typedefs) that consumes a
 * `HostProbeReport` from the Tauri v2 `probe_host_environment` IPC command
 * (or `null` in browser preview mode) and produces honest hardware badges,
 * Preflight check statuses, and safe vendor auto-detection.
 *
 * Hard invariant:
 * Never claim GPU/DXR hardware checks passed or auto-select a hardware vendor
 * unless `probe_mode === "real_dxgi"` came back from the native DXGI probe.
 */

/**
 * @typedef {'nvidia-rtx' | 'amd-rdna' | 'intel-arc'} HardwareVendor
 * @typedef {'pass' | 'warn' | 'fail'} PreflightStatus
 * @typedef {'browser_preview' | 'real_dxgi' | 'fallback'} ProbeMode
 *
 * @typedef {Object} HardwareProbePayload
 * @property {string} [adapter_name]
 * @property {number} [vendor_id]
 * @property {string} [vendor_tier]
 * @property {string} [vendor_profile]
 * @property {number} [dedicated_vram_mb]
 * @property {string} [vram_tier]
 * @property {number} [d3d12_resource_binding_tier]
 * @property {string} [dxr_tier]
 * @property {string} [shader_model]
 * @property {number} [display_refresh_hz]
 * @property {number} [free_disk_gb]
 * @property {string} [disk_space_status]
 * @property {string} [state_dir]
 * @property {string} [probe_mode]
 *
 * @typedef {HardwareProbePayload & {
 *   schema?: string,
 *   os?: string,
 *   arch?: string,
 *   cpu_logical_cores?: number,
 *   state_dir_writable?: boolean,
 *   cache_dir?: string,
 *   save_dir?: string,
 *   cache_save_isolated?: boolean,
 *   cache_save_isolation_reason?: string | null,
 *   hardware?: HardwareProbePayload | null,
 * }} HostProbeReport
 *
 * @typedef {Object} PreflightCheckResult
 * @property {'gpuD3d12Tier3' | 'dxr11' | 'freeDiskSpace' | 'cacheSaveIsolation'} id
 * @property {string} label
 * @property {PreflightStatus} status
 * @property {boolean} verified
 * @property {string} detail
 *
 * @typedef {Object} HostProbeEvaluation
 * @property {boolean} isBrowserPreview
 * @property {boolean} isNativeDxgi
 * @property {ProbeMode} probeMode
 * @property {string} hardwareBadge
 * @property {HardwareVendor | null} detectedVendor
 * @property {PreflightStatus} overallStatus
 * @property {boolean} preflightBlocked
 * @property {{
 *   gpuD3d12Tier3: PreflightCheckResult,
 *   dxr11: PreflightCheckResult,
 *   freeDiskSpace: PreflightCheckResult,
 *   cacheSaveIsolation: PreflightCheckResult,
 * }} checks
 * @property {PreflightCheckResult[]} checkList
 */

export const BROWSER_PREVIEW_BADGE =
  'Browser preview — attach Tauri shell for live GPU probe';

export const FALLBACK_PROBE_BADGE =
  'Fallback host probe — needs native DXGI probe for live GPU/DXR status';

// These two equal DISK_BLOCK_GIB / DISK_WARN_GIB in runtime-contract.mjs.
// They are copied, not imported, so this file stays free of imports;
// runtime-contract.test.mjs fails if any tool drifts from 2 / 5 GiB.
// The judgement uses free_disk_gb, not the probe's disk_space_status.

/** Free disk below 2 GiB blocks Preflight (`fail`). */
export const DISK_BLOCK_THRESHOLD_GIB = 2.0;

/** Free disk >= 5 GiB passes Preflight cleanly (`pass`); 2..5 GiB warns. */
export const DISK_RECOMMENDED_THRESHOLD_GIB = 5.0;

export const PCI_VENDOR_IDS = Object.freeze({
  NVIDIA: 0x10de,
  AMD: 0x1002,
  INTEL: 0x8086,
});

const CANONICAL_VENDORS = new Set(['nvidia-rtx', 'amd-rdna', 'intel-arc']);

/**
 * Normalizes a flat or nested (`report.hardware`) `HostProbeReport` into one
 * consistent view without mutating the input object.
 *
 * @param {HostProbeReport | null | undefined} report
 * @returns {HostProbeReport | null}
 */
export function normalizeHostProbeReport(report) {
  if (!report || typeof report !== 'object') {
    return null;
  }

  const hw =
    report.hardware && typeof report.hardware === 'object'
      ? report.hardware
      : {};

  return {
    ...hw,
    ...report,
    adapter_name: firstString(report.adapter_name, hw.adapter_name),
    vendor_id: firstFiniteNumber(report.vendor_id, hw.vendor_id),
    vendor_tier: firstString(
      report.vendor_tier,
      report.vendor_profile,
      hw.vendor_tier,
      hw.vendor_profile,
    ),
    vendor_profile: firstString(
      report.vendor_profile,
      hw.vendor_profile,
      report.vendor_tier,
      hw.vendor_tier,
    ),
    dedicated_vram_mb: firstFiniteNumber(
      report.dedicated_vram_mb,
      hw.dedicated_vram_mb,
    ),
    d3d12_resource_binding_tier: firstFiniteNumber(
      report.d3d12_resource_binding_tier,
      hw.d3d12_resource_binding_tier,
    ),
    dxr_tier: firstString(report.dxr_tier, hw.dxr_tier),
    shader_model: firstString(report.shader_model, hw.shader_model),
    display_refresh_hz: firstFiniteNumber(
      report.display_refresh_hz,
      hw.display_refresh_hz,
    ),
    free_disk_gb: firstFiniteNumber(report.free_disk_gb, hw.free_disk_gb),
    disk_space_status: firstString(
      report.disk_space_status,
      hw.disk_space_status,
    ),
    probe_mode: firstString(report.probe_mode, hw.probe_mode) ?? 'fallback',
  };
}

/**
 * Formats dedicated VRAM (in MiB) into a concise GiB/GB display string.
 *
 * @param {number | undefined} dedicatedVramMb
 * @returns {string}
 */
export function formatVramGb(dedicatedVramMb) {
  if (
    typeof dedicatedVramMb !== 'number' ||
    !Number.isFinite(dedicatedVramMb) ||
    dedicatedVramMb <= 0
  ) {
    return 'Unknown VRAM';
  }
  const gb = dedicatedVramMb / 1024;
  return `${gb.toFixed(1)} GB VRAM`;
}

/**
 * Builds an honest single-line hardware badge string for the Control Deck UI.
 *
 * @param {HostProbeReport | null | undefined} report
 * @returns {string}
 */
export function formatHardwareBadge(report) {
  const normalized = normalizeHostProbeReport(report);
  if (!normalized) {
    return BROWSER_PREVIEW_BADGE;
  }

  if (normalized.probe_mode !== 'real_dxgi') {
    return FALLBACK_PROBE_BADGE;
  }

  const gpuName = normalized.adapter_name?.trim() || 'Unknown GPU Adapter';
  const vramLabel = formatVramGb(normalized.dedicated_vram_mb);
  const tierNum = normalized.d3d12_resource_binding_tier;
  const d3d12Label =
    typeof tierNum === 'number' && Number.isFinite(tierNum) && tierNum >= 1
      ? `D3D12 Tier ${Math.trunc(tierNum)}`
      : 'D3D12 Unverified';
  const dxrRaw = normalized.dxr_tier?.trim();
  const dxrLabel =
    dxrRaw && dxrRaw.toLowerCase() !== 'none' ? `DXR ${dxrRaw}` : 'DXR None';

  return `${gpuName} · ${vramLabel} · ${d3d12Label} · ${dxrLabel}`;
}

/**
 * Auto-detects the canonical `HardwareVendor` ONLY when `probe_mode === 'real_dxgi'`.
 * Returns `null` for browser preview, fallback probes, or unrecognized vendors.
 *
 * @param {HostProbeReport | null | undefined} report
 * @returns {HardwareVendor | null}
 */
export function detectHardwareVendor(report) {
  const normalized = normalizeHostProbeReport(report);
  if (!normalized || normalized.probe_mode !== 'real_dxgi') {
    return null;
  }

  if (typeof normalized.vendor_id === 'number' && Number.isFinite(normalized.vendor_id)) {
    switch (Math.trunc(normalized.vendor_id)) {
      case PCI_VENDOR_IDS.NVIDIA:
        return 'nvidia-rtx';
      case PCI_VENDOR_IDS.AMD:
        return 'amd-rdna';
      case PCI_VENDOR_IDS.INTEL:
        return 'intel-arc';
      default:
        break;
    }
  }

  const candidate = (normalized.vendor_tier || normalized.vendor_profile || '')
    .trim()
    .toLowerCase();
  if (CANONICAL_VENDORS.has(candidate)) {
    return /** @type {HardwareVendor} */ (candidate);
  }

  return null;
}

/**
 * Checks whether two filesystem directory paths are strictly isolated (not equal
 * and neither nested inside the other), handling Windows case-insensitivity,
 * mixed slashes, `..` traversal segments, and sibling prefix names safely.
 *
 * @param {string} cacheDir
 * @param {string} saveDir
 * @returns {boolean}
 */
export function arePathsIsolated(cacheDir, saveDir) {
  if (typeof cacheDir !== 'string' || typeof saveDir !== 'string') {
    return false;
  }
  const cacheSegs = normalizePathSegments(cacheDir);
  const saveSegs = normalizePathSegments(saveDir);
  if (cacheSegs.length === 0 || saveSegs.length === 0) {
    return false;
  }

  const minLen = Math.min(cacheSegs.length, saveSegs.length);
  for (let i = 0; i < minLen; i += 1) {
    if (cacheSegs[i] !== saveSegs[i]) {
      return true;
    }
  }
  return false;
}

/**
 * Evaluates a `HostProbeReport` (or `null` in browser preview) into the complete
 * Control Deck UI integration contract.
 *
 * @param {HostProbeReport | null | undefined} report
 * @returns {HostProbeEvaluation}
 */
export function evaluateHostProbe(report) {
  const normalized = normalizeHostProbeReport(report);

  if (!normalized) {
    const checks = {
      gpuD3d12Tier3: {
        id: 'gpuD3d12Tier3',
        label: 'GPU D3D12 Resource Binding Tier 3',
        status: /** @type {PreflightStatus} */ ('warn'),
        verified: false,
        detail: BROWSER_PREVIEW_BADGE,
      },
      dxr11: {
        id: 'dxr11',
        label: 'DirectX Raytracing (DXR 1.1)',
        status: /** @type {PreflightStatus} */ ('warn'),
        verified: false,
        detail: BROWSER_PREVIEW_BADGE,
      },
      freeDiskSpace: {
        id: 'freeDiskSpace',
        label: 'Free Disk Space (>= 5 GiB)',
        status: /** @type {PreflightStatus} */ ('warn'),
        verified: false,
        detail: 'Browser preview — local storage free space not probed',
      },
      cacheSaveIsolation: {
        id: 'cacheSaveIsolation',
        label: 'Shader Cache & Save Isolation',
        status: /** @type {PreflightStatus} */ ('warn'),
        verified: false,
        detail: 'Browser preview — local cache/save isolation not probed',
      },
    };

    const checkList = [
      checks.gpuD3d12Tier3,
      checks.dxr11,
      checks.freeDiskSpace,
      checks.cacheSaveIsolation,
    ];

    return {
      isBrowserPreview: true,
      isNativeDxgi: false,
      probeMode: 'browser_preview',
      hardwareBadge: BROWSER_PREVIEW_BADGE,
      detectedVendor: null,
      overallStatus: 'warn',
      preflightBlocked: false,
      checks,
      checkList,
    };
  }

  const isNativeDxgi = normalized.probe_mode === 'real_dxgi';
  const probeMode = /** @type {ProbeMode} */ (
    isNativeDxgi ? 'real_dxgi' : 'fallback'
  );

  const checks = {
    gpuD3d12Tier3: evaluateD3d12Tier3(normalized, isNativeDxgi),
    dxr11: evaluateDxr11(normalized, isNativeDxgi),
    freeDiskSpace: evaluateFreeDiskSpace(normalized, isNativeDxgi),
    cacheSaveIsolation: evaluateCacheSaveIsolation(normalized),
  };

  const checkList = [
    checks.gpuD3d12Tier3,
    checks.dxr11,
    checks.freeDiskSpace,
    checks.cacheSaveIsolation,
  ];

  const overallStatus = aggregatePreflightStatus(checkList);

  return {
    isBrowserPreview: false,
    isNativeDxgi,
    probeMode,
    hardwareBadge: formatHardwareBadge(normalized),
    detectedVendor: detectHardwareVendor(normalized),
    overallStatus,
    preflightBlocked: overallStatus === 'fail',
    checks,
    checkList,
  };
}

/**
 * @param {HostProbeReport} report
 * @param {boolean} isNativeDxgi
 * @returns {PreflightCheckResult}
 */
function evaluateD3d12Tier3(report, isNativeDxgi) {
  if (!isNativeDxgi) {
    return {
      id: 'gpuD3d12Tier3',
      label: 'GPU D3D12 Resource Binding Tier 3',
      status: 'warn',
      verified: false,
      detail: 'Fallback host probe — needs native DXGI probe to verify D3D12 Tier 3',
    };
  }

  const tier =
    typeof report.d3d12_resource_binding_tier === 'number' &&
    Number.isFinite(report.d3d12_resource_binding_tier)
      ? Math.trunc(report.d3d12_resource_binding_tier)
      : 0;

  if (tier >= 3) {
    return {
      id: 'gpuD3d12Tier3',
      label: 'GPU D3D12 Resource Binding Tier 3',
      status: 'pass',
      verified: true,
      detail: `D3D12 Resource Binding Tier ${tier} verified via native DXGI`,
    };
  }
  if (tier === 2) {
    return {
      id: 'gpuD3d12Tier3',
      label: 'GPU D3D12 Resource Binding Tier 3',
      status: 'warn',
      verified: true,
      detail: 'D3D12 Resource Binding Tier 2 detected (Tier 3 recommended)',
    };
  }
  return {
    id: 'gpuD3d12Tier3',
    label: 'GPU D3D12 Resource Binding Tier 3',
    status: 'fail',
    verified: true,
    detail:
      tier === 1
        ? 'D3D12 Resource Binding Tier 1 does not meet NoHitch minimum'
        : 'D3D12 feature probe failed or adapter lacks D3D12 support',
  };
}

/**
 * @param {HostProbeReport} report
 * @param {boolean} isNativeDxgi
 * @returns {PreflightCheckResult}
 */
function evaluateDxr11(report, isNativeDxgi) {
  if (!isNativeDxgi) {
    return {
      id: 'dxr11',
      label: 'DirectX Raytracing (DXR 1.1)',
      status: 'warn',
      verified: false,
      detail: 'Fallback host probe — needs native DXGI probe to verify DXR 1.1',
    };
  }

  const raw = (report.dxr_tier || '').trim();
  const parsed = Number.parseFloat(raw);

  if (raw === '1.1' || (Number.isFinite(parsed) && parsed >= 1.1)) {
    return {
      id: 'dxr11',
      label: 'DirectX Raytracing (DXR 1.1)',
      status: 'pass',
      verified: true,
      detail: `DXR ${raw} hardware raytracing verified via native DXGI`,
    };
  }
  if (raw === '1.0' || (Number.isFinite(parsed) && parsed >= 1.0)) {
    return {
      id: 'dxr11',
      label: 'DirectX Raytracing (DXR 1.1)',
      status: 'warn',
      verified: true,
      detail: 'DXR 1.0 detected (DXR 1.1 recommended for inline raytracing)',
    };
  }

  return {
    id: 'dxr11',
    label: 'DirectX Raytracing (DXR 1.1)',
    status: 'fail',
    verified: true,
    detail: 'Hardware DXR raytracing is not supported on the selected adapter',
  };
}

/**
 * @param {HostProbeReport} report
 * @param {boolean} isNativeDxgi
 * @returns {PreflightCheckResult}
 */
function evaluateFreeDiskSpace(report, isNativeDxgi) {
  const freeGb = report.free_disk_gb;
  const diskStatus = (report.disk_space_status || '').trim().toLowerCase();

  const diskUnknown =
    typeof freeGb !== 'number' ||
    !Number.isFinite(freeGb) ||
    freeGb < 0 ||
    diskStatus === 'unknown' ||
    (!isNativeDxgi && freeGb === 0 && diskStatus === '');

  if (diskUnknown) {
    return {
      id: 'freeDiskSpace',
      label: 'Free Disk Space (>= 5 GiB)',
      status: 'warn',
      verified: false,
      detail: 'Free disk space on the state volume could not be measured',
    };
  }

  if (freeGb < DISK_BLOCK_THRESHOLD_GIB) {
    return {
      id: 'freeDiskSpace',
      label: 'Free Disk Space (>= 5 GiB)',
      status: 'fail',
      verified: true,
      detail: `${freeGb.toFixed(2)} GiB free — below ${DISK_BLOCK_THRESHOLD_GIB.toFixed(1)} GiB minimum (blocks Preflight)`,
    };
  }

  if (freeGb < DISK_RECOMMENDED_THRESHOLD_GIB) {
    return {
      id: 'freeDiskSpace',
      label: 'Free Disk Space (>= 5 GiB)',
      status: 'warn',
      verified: true,
      detail: `${freeGb.toFixed(2)} GiB free — below ${DISK_RECOMMENDED_THRESHOLD_GIB.toFixed(1)} GiB recommended for shader cache growth`,
    };
  }

  return {
    id: 'freeDiskSpace',
    label: 'Free Disk Space (>= 5 GiB)',
    status: 'pass',
    verified: true,
    detail: `${freeGb.toFixed(2)} GiB free (>= ${DISK_RECOMMENDED_THRESHOLD_GIB.toFixed(1)} GiB recommended)`,
  };
}

/**
 * @param {HostProbeReport} report
 * @returns {PreflightCheckResult}
 */
function evaluateCacheSaveIsolation(report) {
  const hasExplicitFlag = typeof report.cache_save_isolated === 'boolean';
  const hasBothPaths =
    typeof report.cache_dir === 'string' &&
    report.cache_dir.trim().length > 0 &&
    typeof report.save_dir === 'string' &&
    report.save_dir.trim().length > 0;

  if (!hasExplicitFlag && !hasBothPaths) {
    return {
      id: 'cacheSaveIsolation',
      label: 'Shader Cache & Save Isolation',
      status: 'warn',
      verified: false,
      detail: 'Cache and save directory isolation was not reported by host probe',
    };
  }

  const pathsIsolated = hasBothPaths
    ? arePathsIsolated(report.cache_dir, report.save_dir)
    : true;
  const flagIsolated = hasExplicitFlag ? report.cache_save_isolated : true;

  if (!flagIsolated || !pathsIsolated) {
    return {
      id: 'cacheSaveIsolation',
      label: 'Shader Cache & Save Isolation',
      status: 'fail',
      verified: true,
      detail:
        report.cache_save_isolation_reason ||
        'Shader cache directory overlaps or nests with save directory',
    };
  }

  return {
    id: 'cacheSaveIsolation',
    label: 'Shader Cache & Save Isolation',
    status: 'pass',
    verified: true,
    detail: 'Derived shader cache directory is strictly isolated from saves',
  };
}

/**
 * @param {PreflightCheckResult[]} checks
 * @returns {PreflightStatus}
 */
function aggregatePreflightStatus(checks) {
  if (checks.some((c) => c.status === 'fail')) {
    return 'fail';
  }
  if (checks.some((c) => c.status === 'warn')) {
    return 'warn';
  }
  return 'pass';
}

/**
 * Normalizes Windows or POSIX paths into canonical comparison segments.
 *
 * @param {string} rawPath
 * @returns {string[]}
 */
function normalizePathSegments(rawPath) {
  let cleaned = rawPath.trim();
  if (!cleaned) {
    return [];
  }
  if (cleaned.startsWith('\\\\?\\UNC\\')) {
    cleaned = `\\\\${cleaned.slice(8)}`;
  } else if (cleaned.startsWith('\\\\?\\')) {
    cleaned = cleaned.slice(4);
  }

  const unified = cleaned.replace(/\\/g, '/');
  // \\server\share and //server/share are the same UNC path on Windows.
  const isUnc = /^\/\/[^/]/.test(unified);
  const isWindowsStyle = isUnc || /^[a-zA-Z]:[\\/]/.test(cleaned) || cleaned.includes('\\');
  const norm = (part) => (isWindowsStyle ? part.toLowerCase() : part);
  const parts = unified.split('/').filter((p) => p && p !== '.');

  /** @type {string[]} */
  const stack = [];
  // The root is the floor that `..` never pops: \\server\share, a drive, or /.
  if (isUnc) {
    stack.push(`//${norm(parts.shift() ?? '')}`);
    if (parts.length > 0) stack.push(norm(parts.shift()));
  } else if (/^[a-zA-Z]:$/.test(parts[0] ?? '') && /^[a-zA-Z]:\//.test(unified)) {
    stack.push(norm(parts.shift()));
  } else if (unified.startsWith('/')) {
    stack.push('/');
  }
  const floor = stack.length;

  for (const part of parts) {
    if (part === '..') {
      if (stack.length > floor) {
        stack.pop();
      }
      continue;
    }
    stack.push(norm(part));
  }

  return stack;
}

/**
 * @param {...unknown} values
 * @returns {string | undefined}
 */
function firstString(...values) {
  for (const v of values) {
    if (typeof v === 'string' && v.trim().length > 0) {
      return v;
    }
  }
  return undefined;
}

/**
 * @param {...unknown} values
 * @returns {number | undefined}
 */
function firstFiniteNumber(...values) {
  for (const v of values) {
    if (typeof v === 'number' && Number.isFinite(v)) {
      return v;
    }
  }
  return undefined;
}
