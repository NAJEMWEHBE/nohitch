import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import {
  DISK_BLOCK_GIB,
  DISK_WARN_GIB,
  resolveCacheDir,
  shaderCacheLayout,
} from './runtime-contract.mjs';

export const TOOL_NAME = 'nohitch-setup-doctor';
export const TOOL_VERSION = '1.0.0';

export const STATUS = Object.freeze({
  PASS: 'PASS',
  FIX_NEEDED: 'FIX NEEDED',
  BLOCKED: 'BLOCKED',
});

export const EXIT_CODE = Object.freeze({
  [STATUS.PASS]: 0,
  [STATUS.FIX_NEEDED]: 1,
  [STATUS.BLOCKED]: 2,
});

const GIB = 1024 ** 3;
const KIB = 1024;
const MS_PER_DAY = 86_400_000;

const DEFAULT_THRESHOLDS = Object.freeze({
  minRecommendedCommitGiB: 24,
  minBlockingCommitGiB: 16,
  minFreeCommitGiB: 4,
  minFreeDiskBlockingGiB: DISK_BLOCK_GIB,
  minFreeDiskRecommendedGiB: DISK_WARN_GIB,
  maxDriverAgeDays: 180,
  criticalDriverAgeDays: 540,
  minSafeRtssVersion: '7.3.6',
  maxComfortableScalingPercent: 200,
});

const HOOK_DLL_PATTERNS = Object.freeze([
  { file: 'reshade64.dll', kind: 'ReShade' },
  { file: 'reshade32.dll', kind: 'ReShade' },
  { file: 'reshade.dll', kind: 'ReShade' },
  { file: 'reshade.ini', kind: 'ReShade' },
  { file: 'specialk64.dll', kind: 'Special K' },
  { file: 'specialk32.dll', kind: 'Special K' },
  { file: 'specialk.dll', kind: 'Special K' },
  { file: 'dxgi.dll', kind: 'DXGI proxy hook DLL' },
  { file: 'd3d12.dll', kind: 'D3D12 proxy hook DLL' },
  { file: 'd3d11.dll', kind: 'D3D11 proxy hook DLL' },
  { file: 'dinput8.dll', kind: 'DirectInput hook DLL' },
]);

const HOOK_DLL_MAP = new Map(HOOK_DLL_PATTERNS.map((item) => [item.file, item.kind]));

const VIRTUAL_OR_BASIC_GPU_RE =
  /microsoft basic display|microsoft remote display|hyper-v|parsec|virtual desktop|citrix|vmware|rdpdd|spacedesk|indirect display/i;
const DISCRETE_GPU_RE =
  /nvidia|geforce|rtx|gtx|quadro|radeon\s+rx|radeon\s+pro|radeon\s+vii|intel.*arc/i;
const INTEGRATED_GPU_RE =
  /intel.*(uhd|hd|iris|xe)|radeon\(tm\)\s+graphics|amd\s+radeon\s+graphics/i;

export function roundTo(value, decimals = 1) {
  if (typeof value !== 'number' || !Number.isFinite(value)) return null;
  const factor = 10 ** decimals;
  return Math.round(value * factor) / factor;
}

export function compareVersions(a, b) {
  const partsA = String(a ?? '')
    .split(/[^0-9]+/)
    .filter(Boolean)
    .map((n) => Number.parseInt(n, 10));
  const partsB = String(b ?? '')
    .split(/[^0-9]+/)
    .filter(Boolean)
    .map((n) => Number.parseInt(n, 10));
  if (partsA.length === 0 || partsB.length === 0) return null;
  const len = Math.max(partsA.length, partsB.length);
  for (let i = 0; i < len; i += 1) {
    const numA = partsA[i] ?? 0;
    const numB = partsB[i] ?? 0;
    if (numA !== numB) return numA > numB ? 1 : -1;
  }
  return 0;
}

export function parseDriverDate(raw) {
  if (raw == null) return null;
  if (raw instanceof Date) {
    return Number.isNaN(raw.getTime()) ? null : raw;
  }
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    const d = new Date(raw);
    return Number.isNaN(d.getTime()) ? null : d;
  }
  if (typeof raw === 'string') {
    const trimmed = raw.trim();
    if (!trimmed) return null;

    const dotnetMatch = /^\/Date\((-?\d+)(?:[+-]\d+)?\)\/$/.exec(trimmed);
    if (dotnetMatch) {
      const ms = Number.parseInt(dotnetMatch[1], 10);
      const d = new Date(ms);
      return Number.isNaN(d.getTime()) ? null : d;
    }

    const wmiMatch = /^(\d{4})(\d{2})(\d{2})/.exec(trimmed);
    if (wmiMatch && trimmed.length >= 14 && /^\d{14}/.test(trimmed)) {
      const year = Number.parseInt(wmiMatch[1], 10);
      const month = Number.parseInt(wmiMatch[2], 10) - 1;
      const day = Number.parseInt(wmiMatch[3], 10);
      const d = new Date(Date.UTC(year, month, day));
      return Number.isNaN(d.getTime()) ? null : d;
    }

    const parsed = new Date(trimmed);
    return Number.isNaN(parsed.getTime()) ? null : parsed;
  }
  return null;
}

export function classifyFolderIsolation(dirPath) {
  const normalized = path.resolve(String(dirPath || '.'));
  const parsed = path.parse(normalized);

  if (normalized === parsed.root) {
    return {
      isolated: false,
      reason: 'drive-root',
      message: 'Folder points directly to a drive root instead of a dedicated subfolder.',
    };
  }

  const lower = normalized.replace(/\//g, '\\').toLowerCase();
  const segments = lower.split('\\').filter(Boolean);

  const systemRoots = ['windows', 'program files', 'program files (x86)'];
  if (segments.length >= 2 && systemRoots.includes(segments[1])) {
    return {
      isolated: false,
      reason: 'protected-system-folder',
      message: 'Folder is inside a protected Windows system or Program Files directory.',
    };
  }

  const cloudMatch = segments.find(
    (seg) =>
      seg === 'onedrive' ||
      seg.startsWith('onedrive -') ||
      seg === 'dropbox' ||
      seg === 'google drive' ||
      seg === 'iclouddrive',
  );
  if (cloudMatch) {
    return {
      isolated: false,
      reason: 'cloud-synced-folder',
      message: 'Folder is inside a cloud-synced directory that can lock active shader cache files.',
    };
  }

  return { isolated: true, reason: null, message: null };
}

export function selectPrimaryGpu(adapters) {
  if (!Array.isArray(adapters) || adapters.length === 0) return null;

  const ranked = adapters
    .filter((a) => a && typeof a.name === 'string' && a.name.trim().length > 0)
    .map((adapter) => {
      const name = adapter.name.trim();
      const statusOk = !adapter.status || String(adapter.status).toUpperCase() === 'OK';
      const isBasic = VIRTUAL_OR_BASIC_GPU_RE.test(name);
      const isDiscrete = !isBasic && DISCRETE_GPU_RE.test(name);
      const isIntegrated = !isBasic && !isDiscrete && INTEGRATED_GPU_RE.test(name);

      let score = 0;
      if (isDiscrete) score += 100;
      else if (!isBasic && !isIntegrated) score += 60;
      else if (isIntegrated) score += 40;
      else score += 10;

      if (statusOk) score += 15;
      return { adapter: { ...adapter, name, isBasic, isDiscrete, isIntegrated }, score };
    })
    .sort((a, b) => b.score - a.score);

  return ranked[0]?.adapter ?? null;
}

function defaultSystem32Dir() {
  const sysRoot = process.env.SystemRoot || process.env.windir || 'C:\\Windows';
  return path.join(sysRoot, 'System32');
}

// The Runtime's real shader cache (runtime-contract.mjs): LARP_CACHE_DIR,
// else %LOCALAPPDATA%\larp\cache; null when the Runtime could not resolve one
// either (never a temp-folder stand-in).
function defaultCacheDir(env = process.env) {
  return resolveCacheDir(env);
}

function normalizeProcessName(name) {
  return String(name ?? '')
    .trim()
    .toLowerCase()
    .replace(/\.exe$/i, '');
}

function isSystem32Like(dirPath) {
  const lower = path.resolve(String(dirPath || '')).replace(/\//g, '\\').toLowerCase();
  return lower.endsWith('\\windows\\system32') || lower.endsWith('\\windows\\syswow64');
}

function runWindowsTelemetryBatch() {
  const psScript = [
    '$ErrorActionPreference = "SilentlyContinue"',
    '$osObj = Get-CimInstance -ClassName Win32_OperatingSystem | Select-Object -First 1 TotalVisibleMemorySize,TotalVirtualMemorySize,FreeVirtualMemory',
    '$gpuList = @(Get-CimInstance -ClassName Win32_VideoController | ForEach-Object {',
    '  $dMs = $null',
    '  if ($_.DriverDate) { try { $dMs = [int64](([DateTimeOffset]$_.DriverDate).ToUnixTimeMilliseconds()) } catch { $dMs = $null } }',
    '  [PSCustomObject]@{ name = $_.Name; driverVersion = $_.DriverVersion; driverDateMs = $dMs; status = $_.Status; pnpDeviceId = $_.PNPDeviceID }',
    '})',
    '$hagsVal = (Get-ItemProperty -Path "HKLM:\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers" -Name HwSchMode -ErrorAction SilentlyContinue).HwSchMode',
    '$dpiVal = (Get-ItemProperty -Path "HKCU:\\Control Panel\\Desktop\\WindowMetrics" -Name AppliedDPI -ErrorAction SilentlyContinue).AppliedDPI',
    'if ($null -eq $dpiVal) { $dpiVal = (Get-ItemProperty -Path "HKCU:\\Control Panel\\Desktop" -Name LogPixels -ErrorAction SilentlyContinue).LogPixels }',
    '$procRegex = "^(RTSS|RTSSHooksLoader64|RTSSHooksLoader|obs64|obs32|Overwolf|SpecialK64|SpecialK|MSIAfterburner)$"',
    '$procs = @(Get-Process | Where-Object { $_.ProcessName -match $procRegex } | ForEach-Object {',
    '  $ver = $null',
    '  try { $ver = $_.MainModule.FileVersionInfo.FileVersion } catch { $ver = $null }',
    '  [PSCustomObject]@{ name = $_.ProcessName; version = $ver }',
    '})',
    '$out = [PSCustomObject]@{',
    '  os = if ($osObj) { [PSCustomObject]@{ totalVisibleKiB = [int64]$osObj.TotalVisibleMemorySize; totalVirtualKiB = [int64]$osObj.TotalVirtualMemorySize; freeVirtualKiB = [int64]$osObj.FreeVirtualMemory } } else { $null }',
    '  gpus = $gpuList',
    '  hags = if ($null -ne $hagsVal) { [int]$hagsVal } else { $null }',
    '  dpi = if ($null -ne $dpiVal) { [int]$dpiVal } else { $null }',
    '  osBuild = [int][Environment]::OSVersion.Version.Build',
    '  processes = $procs',
    '}',
    '$out | ConvertTo-Json -Depth 4 -Compress',
  ].join('\n');

  const encoded = Buffer.from(psScript, 'utf16le').toString('base64');
  const stdout = execFileSync(
    'powershell.exe',
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', encoded],
    {
      windowsHide: true,
      encoding: 'utf8',
      timeout: 12000,
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  );

  const trimmed = stdout.trim();
  if (!trimmed) return null;
  return JSON.parse(trimmed);
}

// The folder itself when it exists, else its nearest existing parent: the
// Runtime creates the cache on first run, so a fresh PC has none yet.
function nearestExistingDir(resolved) {
  let current = resolved;
  while (!fs.existsSync(current)) {
    const parent = path.dirname(current);
    if (parent === current) return null;
    current = parent;
  }
  return current;
}

function probeFolderSafetyOnDisk(targetDir) {
  const resolved = path.resolve(targetDir);
  let writable = false;
  let freeBytes = null;
  let errorMessage = null;
  let probedPath = null;

  try {
    // Never creates a folder: probes the nearest one that exists.
    probedPath = nearestExistingDir(resolved);
    if (!probedPath) throw new Error('no existing parent folder');
    if (!fs.statSync(probedPath).isDirectory()) throw new Error('a file is in the way of the folder');

    const probeFile = path.join(
      probedPath,
      `.nohitch-write-probe-${process.pid}-${Date.now()}.tmp`,
    );
    try {
      fs.writeFileSync(probeFile, 'ok', 'utf8');
      writable = true;
    } finally {
      if (fs.existsSync(probeFile)) {
        fs.unlinkSync(probeFile);
      }
    }

    if (typeof fs.statfsSync === 'function') {
      const stats = fs.statfsSync(probedPath);
      if (stats && typeof stats.bavail === 'number' && typeof stats.bsize === 'number') {
        freeBytes = stats.bavail * stats.bsize;
      }
    }
  } catch (err) {
    errorMessage = err instanceof Error ? err.message : String(err);
  }

  return {
    path: resolved,
    probedPath,
    exists: probedPath === resolved,
    writable,
    freeBytes,
    error: errorMessage,
  };
}

// The GPU and process probes return null when the PowerShell batch failed or
// timed out, and a list (maybe empty) when it ran, so a failed probe is never
// read as "no GPU" or "no overlays".
export function createWindowsProbes({
  platform = process.platform,
  runBatch = runWindowsTelemetryBatch,
} = {}) {
  let cachedBatch = undefined;
  let batchFailed = false;

  function getBatch() {
    if (cachedBatch !== undefined) return cachedBatch;
    if (platform !== 'win32') {
      cachedBatch = null;
      return cachedBatch;
    }
    try {
      cachedBatch = runBatch();
      if (!cachedBatch || typeof cachedBatch !== 'object') {
        cachedBatch = null;
        batchFailed = true;
      }
    } catch {
      cachedBatch = null;
      batchFailed = true;
    }
    return cachedBatch;
  }

  return {
    fileExists(filePath) {
      try {
        return fs.existsSync(filePath);
      } catch {
        return false;
      }
    },

    listWorkingDirFiles(dirPath) {
      try {
        return fs.readdirSync(dirPath);
      } catch {
        return [];
      }
    },

    getMemoryCommit() {
      const batch = getBatch();
      const totalRamFallback = os.totalmem();
      if (batch?.os && typeof batch.os.totalVirtualKiB === 'number') {
        const totalRamBytes =
          typeof batch.os.totalVisibleKiB === 'number'
            ? batch.os.totalVisibleKiB * KIB
            : totalRamFallback;
        const commitLimitBytes = batch.os.totalVirtualKiB * KIB;
        const freeCommitBytes =
          typeof batch.os.freeVirtualKiB === 'number'
            ? batch.os.freeVirtualKiB * KIB
            : null;
        return {
          totalRamBytes,
          commitLimitBytes,
          freeCommitBytes,
          pagefileBytes: Math.max(0, commitLimitBytes - totalRamBytes),
        };
      }
      return {
        totalRamBytes: totalRamFallback,
        commitLimitBytes: null,
        freeCommitBytes: null,
        pagefileBytes: null,
      };
    },

    getRunningProcesses() {
      const batch = getBatch();
      if (batchFailed) return null;
      if (!batch?.processes) return [];
      const list = Array.isArray(batch.processes) ? batch.processes : [batch.processes];
      return list.filter((p) => p && typeof p.name === 'string');
    },

    getDisplayAndHags() {
      const batch = getBatch();
      return {
        hwSchMode: typeof batch?.hags === 'number' ? batch.hags : null,
        dpi: typeof batch?.dpi === 'number' ? batch.dpi : null,
        osBuild: typeof batch?.osBuild === 'number' ? batch.osBuild : null,
      };
    },

    checkFolderSafety(targetDir) {
      return probeFolderSafetyOnDisk(targetDir);
    },

    getGpuAdapters() {
      const batch = getBatch();
      if (batchFailed) return null;
      if (!batch?.gpus) return [];
      const list = Array.isArray(batch.gpus) ? batch.gpus : [batch.gpus];
      return list
        .filter((g) => g && typeof g.name === 'string')
        .map((g) => ({
          name: g.name,
          driverVersion: g.driverVersion ?? null,
          driverDate: g.driverDateMs ?? null,
          status: g.status ?? null,
          pnpDeviceId: g.pnpDeviceId ?? null,
        }));
    },
  };
}

export function checkVcppRedist(probes, options = {}) {
  const system32Dir = options.system32Dir || defaultSystem32Dir();
  const requiredDlls = ['vcruntime140_1.dll', 'vcruntime140.dll', 'msvcp140.dll'];
  const present = [];
  const missing = [];

  for (const dll of requiredDlls) {
    const fullPath = path.join(system32Dir, dll);
    if (probes.fileExists(fullPath)) present.push(dll);
    else missing.push(dll);
  }

  if (missing.includes('vcruntime140_1.dll') || missing.length > 0) {
    return {
      id: 'vcpp-redist',
      name: 'VC++ 2015-2022 Redistributable',
      status: STATUS.BLOCKED,
      summary: `Missing required VC++ runtime file(s): ${missing.join(', ')}.`,
      fix: 'Install the free Microsoft Visual C++ 2015-2022 Redistributable (x64) from Microsoft, then launch again.',
      details: { present, missing },
    };
  }

  return {
    id: 'vcpp-redist',
    name: 'VC++ 2015-2022 Redistributable',
    status: STATUS.PASS,
    summary: 'VC++ 2015-2022 x64 runtime (vcruntime140_1.dll) is installed.',
    fix: null,
    details: { present, missing },
  };
}

export function checkDirectX12Runtime(probes, options = {}) {
  const system32Dir = options.system32Dir || defaultSystem32Dir();
  const requiredDlls = ['d3d12.dll', 'dxgi.dll'];
  const present = [];
  const missing = [];

  for (const dll of requiredDlls) {
    const fullPath = path.join(system32Dir, dll);
    if (probes.fileExists(fullPath)) present.push(dll);
    else missing.push(dll);
  }

  if (missing.length > 0) {
    return {
      id: 'dx12-runtime',
      name: 'DirectX 12 & DXGI Runtime',
      status: STATUS.BLOCKED,
      summary: `Missing DirectX 12 system file(s): ${missing.join(', ')}.`,
      fix: 'Run Windows Update to restore DirectX 12 and DXGI system files, then restart your PC.',
      details: { present, missing },
    };
  }

  return {
    id: 'dx12-runtime',
    name: 'DirectX 12 & DXGI Runtime',
    status: STATUS.PASS,
    summary: 'DirectX 12 and DXGI system runtimes (d3d12.dll, dxgi.dll) are present.',
    fix: null,
    details: { present, missing },
  };
}

export function checkPagefileCommit(probes, options = {}) {
  const minRecommended =
    options.minRecommendedCommitGiB ?? DEFAULT_THRESHOLDS.minRecommendedCommitGiB;
  const minBlocking =
    options.minBlockingCommitGiB ?? DEFAULT_THRESHOLDS.minBlockingCommitGiB;
  const minFree = options.minFreeCommitGiB ?? DEFAULT_THRESHOLDS.minFreeCommitGiB;

  const mem = probes.getMemoryCommit() || {};
  const ramGiB = typeof mem.totalRamBytes === 'number' ? roundTo(mem.totalRamBytes / GIB, 1) : null;
  const commitLimitGiB =
    typeof mem.commitLimitBytes === 'number' ? roundTo(mem.commitLimitBytes / GIB, 1) : null;
  const freeCommitGiB =
    typeof mem.freeCommitBytes === 'number' ? roundTo(mem.freeCommitBytes / GIB, 1) : null;
  const pagefileGiB =
    typeof mem.pagefileBytes === 'number'
      ? roundTo(mem.pagefileBytes / GIB, 1)
      : ramGiB != null && commitLimitGiB != null
        ? roundTo(Math.max(0, commitLimitGiB - ramGiB), 1)
        : null;

  // Thresholds compare the unrounded figures (15.97 GiB is under 16); the
  // rounded ones are only for display.
  const commitLimitExactGiB =
    typeof mem.commitLimitBytes === 'number' ? mem.commitLimitBytes / GIB : null;
  const freeCommitExactGiB =
    typeof mem.freeCommitBytes === 'number' ? mem.freeCommitBytes / GIB : null;

  const isSixteenGbClass = ramGiB != null && ramGiB <= 18;
  const details = {
    ramGiB,
    pagefileGiB,
    commitLimitGiB,
    freeCommitGiB,
    isSixteenGbClass,
    minRecommendedCommitGiB: minRecommended,
  };

  if (commitLimitGiB == null) {
    return {
      id: 'pagefile-commit',
      name: 'Windows Pagefile & Commit Headroom',
      status: STATUS.FIX_NEEDED,
      summary: 'Could not read Windows virtual memory commit limit.',
      fix: 'Open Windows Settings > System > About > Advanced system settings > Performance Settings > Advanced > Virtual Memory and confirm your SSD pagefile is set to System Managed.',
      details,
    };
  }

  if (commitLimitExactGiB < minBlocking) {
    return {
      id: 'pagefile-commit',
      name: 'Windows Pagefile & Commit Headroom',
      status: STATUS.BLOCKED,
      summary: `Total commit headroom is only ${commitLimitGiB} GiB (${ramGiB ?? '?'} GiB RAM + ${pagefileGiB ?? 0} GiB pagefile), which will crash heavy shader compiles.`,
      fix: 'Open Windows Settings > System > About > Advanced system settings > Performance Settings > Advanced > Virtual Memory and enable a System Managed or 16384 MB pagefile on an SSD.',
      details,
    };
  }

  if (commitLimitExactGiB < minRecommended) {
    const ramNote = isSixteenGbClass
      ? `16 GB-class PC (${ramGiB} GiB RAM)`
      : `${ramGiB ?? '?'} GiB RAM PC`;
    return {
      id: 'pagefile-commit',
      name: 'Windows Pagefile & Commit Headroom',
      status: STATUS.FIX_NEEDED,
      summary: `${ramNote} has only ${commitLimitGiB} GiB total commit (below ${minRecommended} GiB needed for heavy shader compiles).`,
      fix: 'Open Windows Settings > System > About > Advanced system settings > Performance Settings > Advanced > Virtual Memory and set a System Managed or 16384-24576 MB pagefile on your SSD.',
      details,
    };
  }

  if (freeCommitExactGiB != null && freeCommitExactGiB < minFree) {
    return {
      id: 'pagefile-commit',
      name: 'Windows Pagefile & Commit Headroom',
      status: STATUS.FIX_NEEDED,
      summary: `Only ${freeCommitGiB} GiB of free commit headroom is left out of ${commitLimitGiB} GiB total.`,
      fix: 'Close heavy background apps like extra browser tabs or video editors before launching so shader compiles have enough free memory.',
      details,
    };
  }

  return {
    id: 'pagefile-commit',
    name: 'Windows Pagefile & Commit Headroom',
    status: STATUS.PASS,
    summary: `${commitLimitGiB} GiB total commit (${ramGiB ?? '?'} GiB RAM + ${pagefileGiB ?? 0} GiB pagefile) is ready for heavy shader compiles.`,
    fix: null,
    details,
  };
}

export function checkHookOverlayConflicts(probes, options = {}) {
  const workingDir = options.workingDir || process.cwd();
  const minRtssVersion = options.minSafeRtssVersion || DEFAULT_THRESHOLDS.minSafeRtssVersion;

  const hookFilesFound = [];
  if (!isSystem32Like(workingDir)) {
    const files = probes.listWorkingDirFiles(workingDir) || [];
    for (const fileName of files) {
      const lower = String(fileName).toLowerCase();
      const kind = HOOK_DLL_MAP.get(lower);
      if (kind) {
        hookFilesFound.push({ file: fileName, kind });
      }
    }
  }

  // null: the process probe failed, so "no overlay" is unknown, not proven.
  const processList = probes.getRunningProcesses();
  const processesUnread = processList === null;
  const processes = processList || [];
  const conflictingProcesses = [];
  const advisoryProcesses = [];

  for (const proc of processes) {
    const norm = normalizeProcessName(proc?.name);
    if (!norm) continue;

    if (norm === 'rtss' || norm === 'rtsshooksloader64' || norm === 'rtsshooksloader') {
      const version = proc.version ? String(proc.version).trim() : null;
      const cmp = version ? compareVersions(version, minRtssVersion) : null;
      if (cmp !== null && cmp < 0) {
        conflictingProcesses.push({
          name: proc.name,
          version,
          reason: `RivaTuner/RTSS ${version} is older than ${minRtssVersion} and can crash DirectX 12 hooks`,
        });
      } else if (cmp === null) {
        advisoryProcesses.push({
          name: proc.name,
          version: null,
          reason: 'RivaTuner/RTSS is running (version unreadable); keep it updated to 7.3.6 or newer',
        });
      } else {
        advisoryProcesses.push({
          name: proc.name,
          version,
          reason: `RivaTuner/RTSS ${version} meets the ${minRtssVersion}+ minimum`,
        });
      }
      continue;
    }

    if (norm === 'obs64' || norm === 'obs32') {
      conflictingProcesses.push({
        name: proc.name,
        version: proc.version ?? null,
        reason: 'OBS Studio Game Capture hooks DirectX 12 and can conflict on launch',
      });
      continue;
    }

    if (norm === 'specialk64' || norm === 'specialk' || norm === 'overwolf') {
      conflictingProcesses.push({
        name: proc.name,
        version: proc.version ?? null,
        reason: `${proc.name} injects a DirectX overlay hook that can conflict with frame pacing`,
      });
    }
  }

  const details = {
    hookFilesFound,
    conflictingProcesses,
    advisoryProcesses,
    processesUnread,
  };

  if (hookFilesFound.length > 0 || conflictingProcesses.length > 0) {
    const parts = [];
    if (hookFilesFound.length > 0) {
      const names = hookFilesFound.map((h) => h.file).join(', ');
      parts.push(`hook file(s) in working folder (${names})`);
    }
    if (conflictingProcesses.length > 0) {
      const names = conflictingProcesses.map((p) =>
        p.version ? `${p.name} ${p.version}` : p.name,
      );
      parts.push(`conflicting overlay process(es) (${names.join(', ')})`);
    }

    let fix;
    const hasFiles = hookFilesFound.length > 0;
    const hasOldRtss = conflictingProcesses.some((p) =>
      normalizeProcessName(p.name).startsWith('rtss'),
    );
    const hasObs = conflictingProcesses.some((p) =>
      normalizeProcessName(p.name).startsWith('obs'),
    );

    // The probe sees only that OBS is running, not its capture mode, so the only
    // advice that clears the warning is to close OBS.
    if (hasFiles && (hasOldRtss || hasObs || conflictingProcesses.length > 0)) {
      fix =
        'Move ReShade or hook DLL files out of the game folder and close or update conflicting overlays like old RTSS, and close OBS, before launching.';
    } else if (hasFiles) {
      fix =
        'Move the detected ReShade or proxy hook DLL files out of the game folder to a backup folder before launching.';
    } else if (hasOldRtss && hasObs) {
      fix =
        'Update RivaTuner (RTSS) to version 7.3.6 or newer and close OBS Studio before launching.';
    } else if (hasOldRtss) {
      fix =
        'Update RivaTuner Statistics Server (RTSS) to version 7.3.6 or newer, or close it while launching.';
    } else if (hasObs) {
      fix =
        'Close OBS Studio before launching, since this check flags OBS whenever it is running.';
    } else {
      fix = 'Close conflicting third-party overlay injectors before launching.';
    }

    return {
      id: 'hook-overlay-conflicts',
      name: 'Conflicting Hook & Overlay Detector',
      status: STATUS.FIX_NEEDED,
      summary: `Detected ${parts.join(' and ')}.`,
      fix,
      details,
    };
  }

  if (processesUnread) {
    return {
      id: 'hook-overlay-conflicts',
      name: 'Conflicting Hook & Overlay Detector',
      status: STATUS.FIX_NEEDED,
      summary: 'No hook DLLs in the working folder, but Windows could not read the running processes, so overlays were not checked.',
      fix: 'Run Setup Doctor again; if it keeps failing, close other heavy apps so the Windows probe can finish.',
      details,
    };
  }

  return {
    id: 'hook-overlay-conflicts',
    name: 'Conflicting Hook & Overlay Detector',
    status: STATUS.PASS,
    summary: 'No ReShade/proxy hook DLLs or conflicting D3D12 overlay processes detected.',
    fix: null,
    details,
  };
}

export function checkDisplayAndHags(probes, options = {}) {
  const dlssGRequested = Boolean(options.dlssGRequested);
  const maxScaling =
    options.maxComfortableScalingPercent ?? DEFAULT_THRESHOLDS.maxComfortableScalingPercent;

  const info = probes.getDisplayAndHags() || {};
  const hwSchMode = typeof info.hwSchMode === 'number' ? info.hwSchMode : null;
  const dpi = typeof info.dpi === 'number' && info.dpi > 0 ? info.dpi : null;
  const scalingPercent = dpi != null ? Math.round((dpi / 96) * 100) : null;

  const hagsState =
    hwSchMode === 2 ? 'enabled' : hwSchMode === 1 ? 'disabled' : 'unset';

  const details = {
    hwSchMode,
    hagsState,
    dlssGRequested,
    dpi,
    scalingPercent,
    osBuild: info.osBuild ?? null,
  };

  if (dlssGRequested && hagsState !== 'enabled') {
    const stateDesc =
      hagsState === 'disabled'
        ? 'Hardware-Accelerated GPU Scheduling (HAGS) is OFF (HwSchMode=1)'
        : 'Hardware-Accelerated GPU Scheduling (HAGS) is not confirmed ON in Windows registry';
    return {
      id: 'display-hags',
      name: 'Display Scaling & HAGS Readiness',
      status: STATUS.FIX_NEEDED,
      summary: `${stateDesc}, which blocks DLSS Frame Generation.`,
      fix: 'Turn on Hardware-accelerated GPU scheduling in Windows Settings > System > Display > Graphics > Default graphics settings, then restart your PC.',
      details,
    };
  }

  if (scalingPercent != null && scalingPercent > maxScaling) {
    return {
      id: 'display-hags',
      name: 'Display Scaling & HAGS Readiness',
      status: STATUS.FIX_NEEDED,
      summary: `Windows display scaling is ${scalingPercent}%, which can clip borderless game menus.`,
      fix: 'Lower Windows Display Scaling to 150% or less in Windows Settings > System > Display if menus or cursors misalign.',
      details,
    };
  }

  const scalingText = scalingPercent != null ? `Display scaling ${scalingPercent}%` : 'Display scaling normal';
  const hagsText =
    hagsState === 'enabled'
      ? 'HAGS enabled (DLSS Frame Gen ready)'
      : hagsState === 'disabled'
        ? 'HAGS off (turn on if you enable DLSS Frame Gen)'
        : 'HAGS using Windows default (confirm ON if you enable DLSS Frame Gen)';

  return {
    id: 'display-hags',
    name: 'Display Scaling & HAGS Readiness',
    status: STATUS.PASS,
    summary: `${scalingText}; ${hagsText}.`,
    fix: null,
    details,
  };
}

// The check probes only the shader cache folder. The save folder is not read
// here, so neither the name nor a summary claims anything about it.
const CACHE_CHECK_NAME = 'Shader Cache Folder Safety';
const SAVE_NOT_CHECKED = 'the save folder is not checked here.';

export function checkCacheAndSaveSafety(probes, options = {}) {
  const cacheDir = options.cacheDir || defaultCacheDir(options.env);
  if (!cacheDir) {
    // The Runtime itself stops here ("set LARP_CACHE_DIR and LARP_DATA_DIR").
    return {
      id: 'cache-save-safety',
      name: CACHE_CHECK_NAME,
      status: STATUS.BLOCKED,
      summary: 'The Runtime cannot find its shader cache: LARP_CACHE_DIR is not set and neither are LOCALAPPDATA, XDG_CACHE_HOME or HOME.',
      fix: 'Set LARP_CACHE_DIR (and LARP_DATA_DIR) to folders on a local SSD, or pass --cache-dir, then run Setup Doctor again.',
      details: { cacheDir: null, writable: false, freeGiB: null },
    };
  }
  const layout = shaderCacheLayout(cacheDir);
  const minBlockingGiB =
    options.minFreeDiskBlockingGiB ?? DEFAULT_THRESHOLDS.minFreeDiskBlockingGiB;
  const minRecommendedGiB =
    options.minFreeDiskRecommendedGiB ?? DEFAULT_THRESHOLDS.minFreeDiskRecommendedGiB;

  const isolation = classifyFolderIsolation(cacheDir);
  const probeResult = probes.checkFolderSafety(cacheDir) || {
    writable: false,
    freeBytes: null,
  };

  // Compared unrounded, so 1.97 GiB still blocks; shown to two decimals.
  const freeExactGiB =
    typeof probeResult.freeBytes === 'number' ? probeResult.freeBytes / GIB : null;
  const freeGiB = freeExactGiB == null ? null : roundTo(freeExactGiB, 2);

  const details = {
    cacheDir,
    shaderDir: layout.shaders,
    pipelineBlobDir: layout.pipelineBlobs,
    isolated: isolation.isolated,
    isolationReason: isolation.reason,
    writable: Boolean(probeResult.writable),
    freeGiB,
    minRecommendedGiB,
  };

  if (!probeResult.writable) {
    return {
      id: 'cache-save-safety',
      name: CACHE_CHECK_NAME,
      status: STATUS.BLOCKED,
      summary: 'Shader cache folder is not writable.',
      fix: 'Point the shader cache (LARP_CACHE_DIR) to a normal local folder you own on an SSD, outside Program Files and Windows.',
      details,
    };
  }

  if (freeExactGiB != null && freeExactGiB < minBlockingGiB) {
    return {
      id: 'cache-save-safety',
      name: CACHE_CHECK_NAME,
      status: STATUS.BLOCKED,
      summary: `Cache drive has only ${freeGiB} GiB free (minimum ${minBlockingGiB} GiB required).`,
      fix: `Free at least ${minRecommendedGiB} GiB of disk space on the cache drive or move the shader cache folder to another SSD.`,
      details,
    };
  }

  if (!isolation.isolated) {
    return {
      id: 'cache-save-safety',
      name: CACHE_CHECK_NAME,
      status: STATUS.FIX_NEEDED,
      summary: isolation.message,
      fix: 'Move your shader cache to a dedicated local folder outside OneDrive, Program Files, and drive roots.',
      details,
    };
  }

  if (freeExactGiB != null && freeExactGiB < minRecommendedGiB) {
    return {
      id: 'cache-save-safety',
      name: CACHE_CHECK_NAME,
      status: STATUS.FIX_NEEDED,
      summary: `Cache drive has ${freeGiB} GiB free (recommended ${minRecommendedGiB} GiB+ for shader caches).`,
      fix: `Free at least ${minRecommendedGiB} GiB of disk space on your cache drive so shader caches never truncate.`,
      details,
    };
  }

  if (freeGiB == null) {
    return {
      id: 'cache-save-safety',
      name: CACHE_CHECK_NAME,
      status: STATUS.FIX_NEEDED,
      summary: `Shader cache folder is writable and outside synced and system folders, but its free space could not be measured; ${SAVE_NOT_CHECKED}`,
      fix: `Check that the cache drive has at least ${minRecommendedGiB} GiB of free space before launching.`,
      details,
    };
  }

  return {
    id: 'cache-save-safety',
    name: CACHE_CHECK_NAME,
    status: STATUS.PASS,
    summary: `Shader cache folder is writable, outside synced and system folders, and has ${freeGiB} GiB free; ${SAVE_NOT_CHECKED}`,
    fix: null,
    details,
  };
}

export function checkGpuAndDriverAge(probes, options = {}) {
  const nowMs = typeof options.now === 'number' ? options.now : Date.now();
  const maxAgeDays = options.maxDriverAgeDays ?? DEFAULT_THRESHOLDS.maxDriverAgeDays;
  const criticalAgeDays =
    options.criticalDriverAgeDays ?? DEFAULT_THRESHOLDS.criticalDriverAgeDays;

  const adapterList = probes.getGpuAdapters();
  if (adapterList === null) {
    // The probe failed or timed out: that says nothing about the GPU or its driver.
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.FIX_NEEDED,
      summary: 'Windows could not read the graphics adapters (the probe failed or timed out), so the GPU and driver were not checked.',
      fix: 'Run Setup Doctor again; if it keeps failing, close other heavy apps so the Windows probe can finish.',
      details: { adapterCount: null, primaryAdapter: null, probeFailed: true },
    };
  }
  const adapters = adapterList || [];
  const primary = selectPrimaryGpu(adapters);

  if (!primary) {
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.BLOCKED,
      summary: 'No graphics adapter was reported by Windows.',
      fix: 'Install the latest graphics driver from NVIDIA, AMD, or Intel for your GPU and restart your PC.',
      details: { adapterCount: 0, primaryAdapter: null },
    };
  }

  const driverDate = parseDriverDate(primary.driverDate);
  const driverAgeDays =
    driverDate != null ? Math.max(0, Math.floor((nowMs - driverDate.getTime()) / MS_PER_DAY)) : null;
  const driverDateIso = driverDate ? driverDate.toISOString().slice(0, 10) : null;

  const primarySummary = {
    name: primary.name,
    driverVersion: primary.driverVersion ?? null,
    driverDate: driverDateIso,
    driverAgeDays,
    status: primary.status ?? null,
    isDiscrete: primary.isDiscrete,
    isBasic: primary.isBasic,
  };

  const details = {
    adapterCount: adapters.length,
    primaryAdapter: primarySummary,
    maxDriverAgeDays: maxAgeDays,
    criticalDriverAgeDays: criticalAgeDays,
  };

  if (primary.isBasic) {
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.BLOCKED,
      summary: `Only a basic display adapter (${primary.name}) is active instead of a hardware GPU driver.`,
      fix: 'Install the latest graphics driver from NVIDIA, AMD, or Intel for your GPU and restart your PC.',
      details,
    };
  }

  if (primary.status && String(primary.status).toUpperCase() !== 'OK') {
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.BLOCKED,
      summary: `GPU ${primary.name} reports unhealthy status (${primary.status}).`,
      fix: 'Reinstall your GPU driver using a clean install and restart your PC to restore graphics health.',
      details,
    };
  }

  if (driverAgeDays == null) {
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.FIX_NEEDED,
      summary: `Detected ${primary.name}, but driver release date could not be verified.`,
      fix: 'Open your GPU maker app and confirm your graphics driver was released within the last 6 months.',
      details,
    };
  }

  if (driverAgeDays > criticalAgeDays) {
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.BLOCKED,
      summary: `${primary.name} driver (${driverDateIso}) is ${driverAgeDays} days old, far past the safe DirectX 12 limit.`,
      fix: 'Update your graphics driver from NVIDIA, AMD, or Intel before launching to prevent shader compiler crashes.',
      details,
    };
  }

  if (driverAgeDays > maxAgeDays) {
    return {
      id: 'gpu-driver',
      name: 'GPU Adapter & Driver Age',
      status: STATUS.FIX_NEEDED,
      summary: `${primary.name} driver (${driverDateIso}) is ${driverAgeDays} days old (recommended under ${maxAgeDays} days).`,
      fix: 'Update your graphics driver from your GPU maker app to pick up current DirectX 12 shader fixes.',
      details,
    };
  }

  const versionPart = primary.driverVersion ? `driver ${primary.driverVersion}, ` : '';
  return {
    id: 'gpu-driver',
    name: 'GPU Adapter & Driver Age',
    status: STATUS.PASS,
    summary: `${primary.name} ready (${versionPart}${driverAgeDays} days old).`,
    fix: null,
    details,
  };
}

export function runSetupDoctor(options = {}) {
  const defaultProbes = createWindowsProbes();
  const probes = { ...defaultProbes, ...(options.probes || {}) };
  const nowMs = typeof options.now === 'number' ? options.now : Date.now();

  const checks = [
    checkVcppRedist(probes, options),
    checkDirectX12Runtime(probes, options),
    checkPagefileCommit(probes, options),
    checkHookOverlayConflicts(probes, options),
    checkDisplayAndHags(probes, options),
    checkCacheAndSaveSafety(probes, options),
    checkGpuAndDriverAge(probes, { ...options, now: nowMs }),
  ];

  const counts = {
    pass: checks.filter((c) => c.status === STATUS.PASS).length,
    fixNeeded: checks.filter((c) => c.status === STATUS.FIX_NEEDED).length,
    blocked: checks.filter((c) => c.status === STATUS.BLOCKED).length,
    total: checks.length,
  };

  let overallStatus = STATUS.PASS;
  if (counts.blocked > 0) overallStatus = STATUS.BLOCKED;
  else if (counts.fixNeeded > 0) overallStatus = STATUS.FIX_NEEDED;

  return {
    tool: TOOL_NAME,
    version: TOOL_VERSION,
    timestamp: new Date(nowMs).toISOString(),
    status: overallStatus,
    exitCode: EXIT_CODE[overallStatus],
    counts,
    checks,
  };
}

export function formatReportText(report) {
  const lines = [];
  const { status, counts, checks } = report;

  if (status === STATUS.PASS) {
    lines.push(`NoHitch Setup Doctor: PASS (${counts.pass}/${counts.total} ready)`);
  } else if (status === STATUS.BLOCKED) {
    lines.push(
      `NoHitch Setup Doctor: BLOCKED (${counts.blocked} blocker(s), ${counts.fixNeeded} fix(es))`,
    );
  } else {
    lines.push(
      `NoHitch Setup Doctor: FIX NEEDED (${counts.pass}/${counts.total} ready, ${counts.fixNeeded} fix(es))`,
    );
  }

  lines.push('');

  for (const check of checks) {
    lines.push(`[${check.status}] ${check.name} - ${check.summary}`);
  }

  const actionable = checks.filter((c) => c.status !== STATUS.PASS && c.fix);
  lines.push('');
  if (actionable.length === 0) {
    lines.push('Everything looks ready. You can launch now.');
  } else {
    lines.push('Action list:');
    actionable.forEach((check, idx) => {
      lines.push(`${idx + 1}. [${check.status}] ${check.fix}`);
    });
  }

  return lines.join('\n');
}

export function parseCliArgs(argv) {
  const args = {
    json: false,
    dlssGRequested: false,
    workingDir: undefined,
    cacheDir: undefined,
    system32Dir: undefined,
    help: false,
  };

  // A folder flag needs a value; another option after it (or nothing) is a usage
  // error, never a folder named "--json".
  const folderValue = (i, flag) => {
    const value = argv[i + 1];
    if (value === undefined || value === '' || value.startsWith('--') || value === '-h') {
      throw new Error(`Missing value for ${flag}`);
    }
    return value;
  };

  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (token === '--json') {
      args.json = true;
    } else if (token === '--dlss-g' || token === '--require-dlss-g') {
      args.dlssGRequested = true;
    } else if (token === '--work-dir') {
      args.workingDir = folderValue(i, token);
      i += 1;
    } else if (token === '--cache-dir') {
      args.cacheDir = folderValue(i, token);
      i += 1;
    } else if (token === '--system32') {
      args.system32Dir = folderValue(i, token);
      i += 1;
    } else if (token === '--help' || token === '-h') {
      args.help = true;
    }
  }

  return args;
}

// A usage error exits 3, apart from the three check verdicts (0, 1, 2).
export const USAGE_ERROR_EXIT_CODE = 3;

export function main(argv = process.argv.slice(2), io = { stdout: process.stdout, stderr: process.stderr }) {
  let parsed;
  try {
    parsed = parseCliArgs(argv);
  } catch (err) {
    (io.stderr ?? process.stderr).write(`Usage error: ${err.message}. Run with --help for options.\n`);
    return USAGE_ERROR_EXIT_CODE;
  }
  if (parsed.help) {
    io.stdout.write(
      [
        'NoHitch 1-Click Setup Doctor',
        'Usage: node setup-doctor.mjs [--json] [--dlss-g] [--work-dir <dir>] [--cache-dir <dir>] [--system32 <dir>]',
        '--cache-dir defaults to the Runtime shader cache: LARP_CACHE_DIR, else %LOCALAPPDATA%\\larp\\cache.',
        'Exit codes: 0 = PASS, 1 = FIX NEEDED, 2 = BLOCKED, 3 = usage error',
        '',
      ].join('\n'),
    );
    return 0;
  }

  const report = runSetupDoctor({
    dlssGRequested: parsed.dlssGRequested,
    workingDir: parsed.workingDir,
    cacheDir: parsed.cacheDir,
    system32Dir: parsed.system32Dir,
  });

  if (parsed.json) {
    io.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  } else {
    io.stdout.write(`${formatReportText(report)}\n`);
  }

  return report.exitCode;
}

const currentFile = path.resolve(fileURLToPath(import.meta.url));
const entryFile = process.argv[1] ? path.resolve(process.argv[1]) : '';
const isDirectRun =
  process.platform === 'win32'
    ? currentFile.toLowerCase() === entryFile.toLowerCase()
    : currentFile === entryFile;

if (isDirectRun) {
  process.exitCode = main(process.argv.slice(2));
}
