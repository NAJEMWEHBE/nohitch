#!/usr/bin/env node
/**
 * NoHitch Zero-Friction Preflight CLI
 * Clean-room open-source host readiness verifier (zero external dependencies).
 *
 * Evaluates 6 Airbus dark-cockpit Preflight Health checks:
 *   1. OS & Architecture (Windows 10 build 19041+ / Windows 11, x64)
 *   2. RAM & Commit Headroom (<16 GiB CHECK + Low-Commit profile, <8 GiB BLOCKED)
 *   3. CPU Logical Cores (>=6 PASS, 4..5 CHECK, <4 BLOCKED)
 *   4. Cache & Save Folder Isolation (non-nested, non-identical, both writable)
 *   5. Free Disk Space (>=5 GiB PASS, 2..5 GiB CHECK, <2 GiB BLOCKED)
 *   6. Shader Replacement Folder (optional --shaders <dir>: present; an empty folder passes, as none ship; no 0-byte .dxil/.hlsl)
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { DISK_BLOCK_GIB, DISK_WARN_GIB, resolveCacheDir, resolveDataDir } from './runtime-contract.mjs';

export const TOOL_NAME = 'nohitch-preflight';
export const TOOL_VERSION = '1.0.0';
export const GiB = 1024 ** 3;

const MIN_WINDOWS_BUILD = 19041;
const WIN11_BUILD = 22000;
const RAM_PASS_BYTES = 16 * GiB;
const RAM_BLOCK_BYTES = 8 * GiB;
const RAM_FREE_HEADROOM_WARN_BYTES = 2 * GiB;
const CPU_PASS_CORES = 6;
const CPU_BLOCK_CORES = 4;
const DISK_PASS_BYTES = DISK_WARN_GIB * GiB;
const DISK_BLOCK_BYTES = DISK_BLOCK_GIB * GiB;
// Only physical RAM is read (os.totalmem / os.freemem); the Windows commit limit
// and the commit already in use are not, so the name never claims commit headroom.
// Setup Doctor's pagefile-commit check reads the commit figures.
const RAM_CHECK_NAME = 'Physical RAM (commit not checked)';

function roundGiB(bytes) {
  return Math.round((bytes / GiB) * 100) / 100;
}

function findNearestExistingPath(targetPath) {
  let current = path.resolve(targetPath);
  while (true) {
    if (fs.existsSync(current)) {
      return current;
    }
    const parent = path.dirname(current);
    if (parent === current) {
      return null;
    }
    current = parent;
  }
}

export function defaultRealpath(targetPath) {
  const resolved = path.resolve(targetPath);
  try {
    return fs.realpathSync(resolved);
  } catch {
    const existing = findNearestExistingPath(resolved);
    if (!existing) {
      return resolved;
    }
    try {
      const realBase = fs.realpathSync(existing);
      const tail = path.relative(existing, resolved);
      return tail ? path.join(realBase, tail) : realBase;
    } catch {
      return resolved;
    }
  }
}

export function defaultCheckWritable(dirPath) {
  if (!dirPath || typeof dirPath !== 'string') {
    return { writable: false, reason: 'Directory path is empty.' };
  }

  const resolved = path.resolve(dirPath);
  let probeTarget = resolved;

  if (fs.existsSync(resolved)) {
    let stat;
    try {
      stat = fs.statSync(resolved);
    } catch (err) {
      return { writable: false, reason: err.message };
    }
    if (!stat.isDirectory()) {
      return { writable: false, reason: 'Target path exists and is not a directory.' };
    }
  } else {
    const ancestor = findNearestExistingPath(resolved);
    if (!ancestor) {
      return { writable: false, reason: 'No existing writable parent volume or directory found.' };
    }
    try {
      if (!fs.statSync(ancestor).isDirectory()) {
        return { writable: false, reason: 'Nearest existing ancestor is not a directory.' };
      }
    } catch (err) {
      return { writable: false, reason: err.message };
    }
    probeTarget = ancestor;
  }

  const uniqueName = `.nohitch-write-probe-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
  const probeFile = path.join(probeTarget, uniqueName);
  let fd;
  try {
    fd = fs.openSync(probeFile, 'wx');
    return { writable: true };
  } catch (err) {
    return { writable: false, reason: err.message };
  } finally {
    if (fd !== undefined) {
      try {
        fs.closeSync(fd);
      } catch {
        // Ignore close errors during cleanup
      }
    }
    try {
      if (fs.existsSync(probeFile)) {
        fs.unlinkSync(probeFile);
      }
    } catch {
      // Ignore unlink errors during cleanup
    }
  }
}

export function defaultStatFreeDiskBytes(targetPath) {
  const existing = findNearestExistingPath(targetPath || os.tmpdir());
  if (!existing) {
    throw new Error('Target volume does not exist.');
  }
  const stats = fs.statfsSync(existing);
  const availBlocks = stats.bavail !== undefined ? stats.bavail : stats.bfree;
  return Number(availBlocks) * Number(stats.bsize);
}

function normalizePathForCompare(rawPath, platform) {
  const pathApi = platform === 'win32' ? path.win32 : path.posix;
  const normalized = pathApi.resolve(rawPath);
  const sep = pathApi.sep;
  const trimmed =
    normalized.length > 1 && normalized.endsWith(sep) && !/^[A-Za-z]:\\$/.test(normalized)
      ? normalized.slice(0, -1)
      : normalized;
  return {
    comparable: platform === 'win32' ? trimmed.toLowerCase() : trimmed,
    sep,
  };
}

export function arePathsNestedOrEqual(cacheDir, saveDir, platform = process.platform, realpathFn = defaultRealpath) {
  const resolvedCache = realpathFn ? realpathFn(cacheDir) : cacheDir;
  const resolvedSave = realpathFn ? realpathFn(saveDir) : saveDir;

  const cacheNorm = normalizePathForCompare(resolvedCache, platform);
  const saveNorm = normalizePathForCompare(resolvedSave, platform);
  const sep = cacheNorm.sep;

  if (cacheNorm.comparable === saveNorm.comparable) {
    return { isolated: false, relation: 'identical' };
  }

  const cachePrefix = cacheNorm.comparable.endsWith(sep) ? cacheNorm.comparable : cacheNorm.comparable + sep;
  const savePrefix = saveNorm.comparable.endsWith(sep) ? saveNorm.comparable : saveNorm.comparable + sep;

  if (cacheNorm.comparable.startsWith(savePrefix)) {
    return { isolated: false, relation: 'cache_inside_save' };
  }
  if (saveNorm.comparable.startsWith(cachePrefix)) {
    return { isolated: false, relation: 'save_inside_cache' };
  }

  return { isolated: true, relation: 'isolated' };
}

export function checkOsArch(env) {
  const platform = env.platform;
  const arch = env.arch;
  const release = String(env.release ?? '');

  if (platform !== 'win32') {
    return {
      id: 'os_arch',
      name: 'OS & Architecture',
      status: 'BLOCKED',
      detail: `Unsupported OS platform "${platform}"; Windows 10 (build ${MIN_WINDOWS_BUILD}+) or Windows 11 x64 is required.`,
      recommendation: 'Run NoHitch on 64-bit Windows 10 (2004 / build 19041+) or Windows 11.',
      metrics: { platform, arch, release },
    };
  }

  if (arch !== 'x64') {
    return {
      id: 'os_arch',
      name: 'OS & Architecture',
      status: 'BLOCKED',
      detail: `Unsupported CPU architecture "${arch}"; x64 is required.`,
      recommendation: 'Use a 64-bit x64 Windows environment and x64 Node.js runtime.',
      metrics: { platform, arch, release },
    };
  }

  const parts = release.split('.').map((part) => Number.parseInt(part, 10));
  const [major, minor, build] = parts;

  if (parts.length < 3 || parts.slice(0, 3).some((n) => !Number.isFinite(n))) {
    return {
      id: 'os_arch',
      name: 'OS & Architecture',
      status: 'CHECK',
      detail: `Windows x64 detected, but OS release string "${release}" could not be parsed.`,
      recommendation: `Confirm Windows version is at least Windows 10 build ${MIN_WINDOWS_BUILD} or Windows 11.`,
      metrics: { platform, arch, release },
    };
  }

  const meetsMinimum =
    major > 10 || (major === 10 && (minor > 0 || build >= MIN_WINDOWS_BUILD));

  if (!meetsMinimum) {
    return {
      id: 'os_arch',
      name: 'OS & Architecture',
      status: 'BLOCKED',
      detail: `Windows build ${release} is below minimum required Windows 10 build ${MIN_WINDOWS_BUILD}.`,
      recommendation: `Update Windows to Windows 10 2004 (build ${MIN_WINDOWS_BUILD}) or Windows 11.`,
      metrics: { platform, arch, release, major, minor, build },
    };
  }

  const osLabel = major > 10 || build >= WIN11_BUILD ? 'Windows 11' : 'Windows 10';
  return {
    id: 'os_arch',
    name: 'OS & Architecture',
    status: 'PASS',
    detail: `${osLabel} x64 (build ${release})`,
    recommendation: null,
    metrics: { platform, arch, release, major, minor, build, osLabel },
  };
}

export function checkRamCommit(env) {
  const totalBytes = Number(env.totalMemBytes);
  const freeBytes = Number(env.freeMemBytes);

  if (!Number.isFinite(totalBytes) || totalBytes <= 0 || !Number.isFinite(freeBytes) || freeBytes < 0) {
    return {
      id: 'ram_commit',
      name: RAM_CHECK_NAME,
      status: 'BLOCKED',
      detail: 'Unable to read valid system memory figures.',
      recommendation: 'Verify host OS memory reporting.',
      metrics: { totalGiB: null, freeGiB: null, recommendedProfile: 'low-commit', commitChecked: false },
    };
  }

  const totalGiB = roundGiB(totalBytes);
  const freeGiB = roundGiB(freeBytes);

  if (totalBytes < RAM_BLOCK_BYTES) {
    return {
      id: 'ram_commit',
      name: RAM_CHECK_NAME,
      status: 'BLOCKED',
      detail: `${totalGiB} GiB total RAM (${freeGiB} GiB free) is below the 8 GiB hard minimum.`,
      recommendation: 'Upgrade system memory to at least 16 GiB (8 GiB absolute minimum).',
      metrics: { totalGiB, freeGiB, recommendedProfile: 'low-commit', commitChecked: false },
    };
  }

  if (totalBytes < RAM_PASS_BYTES) {
    return {
      id: 'ram_commit',
      name: RAM_CHECK_NAME,
      status: 'CHECK',
      detail: `${totalGiB} GiB total RAM (${freeGiB} GiB free) is under 16 GiB recommended capacity.`,
      recommendation: 'Enable the Low-Commit profile and close background browsers/editors before launch.',
      metrics: { totalGiB, freeGiB, recommendedProfile: 'low-commit', commitChecked: false },
    };
  }

  if (freeBytes < RAM_FREE_HEADROOM_WARN_BYTES) {
    return {
      id: 'ram_commit',
      name: RAM_CHECK_NAME,
      status: 'CHECK',
      detail: `${totalGiB} GiB total RAM, but only ${freeGiB} GiB currently free (< 2 GiB headroom).`,
      recommendation: 'Close memory-heavy background apps or use the Low-Commit profile to avoid commit stalls.',
      metrics: { totalGiB, freeGiB, recommendedProfile: 'low-commit', commitChecked: false },
    };
  }

  return {
    id: 'ram_commit',
    name: RAM_CHECK_NAME,
    status: 'PASS',
    detail: `${totalGiB} GiB total RAM, ${freeGiB} GiB free (profile: standard)`,
    recommendation: null,
    metrics: { totalGiB, freeGiB, recommendedProfile: 'standard', commitChecked: false },
  };
}

export function checkCpuCores(env) {
  const cores = Number(env.cpuCores);

  if (!Number.isFinite(cores) || cores < 1) {
    return {
      id: 'cpu_cores',
      name: 'CPU Logical Cores',
      status: 'BLOCKED',
      detail: 'Unable to determine logical CPU core count.',
      recommendation: 'Verify CPU hardware visibility in the host OS.',
      metrics: { logicalCores: null },
    };
  }

  if (cores < CPU_BLOCK_CORES) {
    return {
      id: 'cpu_cores',
      name: 'CPU Logical Cores',
      status: 'BLOCKED',
      detail: `${cores} logical core(s) detected; at least ${CPU_BLOCK_CORES} logical cores are required.`,
      recommendation: 'Use a CPU with at least 6 logical cores (4 minimum) to avoid pipeline compilation hitches.',
      metrics: { logicalCores: cores },
    };
  }

  if (cores < CPU_PASS_CORES) {
    return {
      id: 'cpu_cores',
      name: 'CPU Logical Cores',
      status: 'CHECK',
      detail: `${cores} logical cores detected (recommended: ${CPU_PASS_CORES}+).`,
      recommendation: 'Background shader compilation may compete with frame pacing; close other CPU-heavy apps.',
      metrics: { logicalCores: cores },
    };
  }

  return {
    id: 'cpu_cores',
    name: 'CPU Logical Cores',
    status: 'PASS',
    detail: `${cores} logical cores available`,
    recommendation: null,
    metrics: { logicalCores: cores },
  };
}

export function checkCacheSaveIsolation({ cacheDir, saveDir, platform, probes }) {
  if (!cacheDir || !saveDir) {
    return {
      id: 'cache_save_isolation',
      name: 'Cache & Save Isolation',
      status: 'BLOCKED',
      detail: 'The Runtime cache or save folder is unknown (no LARP_CACHE_DIR / LARP_DATA_DIR and no LOCALAPPDATA), so isolation is not verified.',
      recommendation: 'Provide separate writable --cache-dir and --save-dir paths.',
      metrics: { isolated: false, relation: 'missing_path', cacheWritable: false, saveWritable: false },
    };
  }

  const isolation = arePathsNestedOrEqual(cacheDir, saveDir, platform, probes.realpath);
  if (!isolation.isolated) {
    const reasonMap = {
      identical: 'cacheDir and saveDir point to the exact same directory',
      cache_inside_save: 'cacheDir is nested inside saveDir',
      save_inside_cache: 'saveDir is nested inside cacheDir',
    };
    return {
      id: 'cache_save_isolation',
      name: 'Cache & Save Isolation',
      status: 'BLOCKED',
      detail: `Unsafe folder layout: ${reasonMap[isolation.relation]}. Clearing derived shader cache could delete player saves.`,
      recommendation: 'Move cacheDir and saveDir into completely separate sibling directories (never nested).',
      metrics: { isolated: false, relation: isolation.relation, cacheWritable: null, saveWritable: null },
    };
  }

  const cacheWrite = probes.checkWritable(cacheDir);
  const saveWrite = probes.checkWritable(saveDir);

  if (!cacheWrite.writable || !saveWrite.writable) {
    const failures = [];
    if (!cacheWrite.writable) {
      failures.push(`cacheDir not writable (${cacheWrite.reason ?? 'access denied'})`);
    }
    if (!saveWrite.writable) {
      failures.push(`saveDir not writable (${saveWrite.reason ?? 'access denied'})`);
    }
    return {
      id: 'cache_save_isolation',
      name: 'Cache & Save Isolation',
      status: 'BLOCKED',
      detail: `Directories are isolated, but write verification failed: ${failures.join('; ')}.`,
      recommendation: 'Grant write permissions or choose user-writable cache and save directories.',
      metrics: {
        isolated: true,
        relation: 'isolated',
        cacheWritable: Boolean(cacheWrite.writable),
        saveWritable: Boolean(saveWrite.writable),
      },
    };
  }

  return {
    id: 'cache_save_isolation',
    name: 'Cache & Save Isolation',
    status: 'PASS',
    detail: 'Cache and save directories are strictly isolated and writable.',
    recommendation: null,
    metrics: { isolated: true, relation: 'isolated', cacheWritable: true, saveWritable: true },
  };
}

export function checkDiskSpace({ cacheDir, probes }) {
  if (!cacheDir) {
    return {
      id: 'disk_space',
      name: 'Free Disk Space',
      status: 'BLOCKED',
      detail: 'The Runtime cache folder is unknown, so its free space was not measured.',
      recommendation: 'Set LARP_CACHE_DIR or pass --cache-dir.',
      metrics: { freeGiB: null },
    };
  }
  let freeBytes;
  try {
    freeBytes = Number(probes.statFreeDiskBytes(cacheDir));
  } catch (err) {
    return {
      id: 'disk_space',
      name: 'Free Disk Space',
      status: 'BLOCKED',
      detail: `Failed to inspect free disk space on cache volume: ${err.message}`,
      recommendation: 'Verify that the target cache drive is mounted and accessible.',
      metrics: { freeGiB: null },
    };
  }

  if (!Number.isFinite(freeBytes) || freeBytes < 0) {
    return {
      id: 'disk_space',
      name: 'Free Disk Space',
      status: 'BLOCKED',
      detail: 'Disk space probe returned an invalid byte count.',
      recommendation: 'Verify target volume health and filesystem permissions.',
      metrics: { freeGiB: null },
    };
  }

  const freeGiB = roundGiB(freeBytes);

  if (freeBytes < DISK_BLOCK_BYTES) {
    return {
      id: 'disk_space',
      name: 'Free Disk Space',
      status: 'BLOCKED',
      detail: `${freeGiB} GiB free on cache volume is below the ${DISK_BLOCK_GIB} GiB minimum.`,
      recommendation: `Free at least ${DISK_WARN_GIB} GiB (${DISK_BLOCK_GIB} GiB hard minimum) before building derived shader caches.`,
      metrics: { freeGiB },
    };
  }

  if (freeBytes < DISK_PASS_BYTES) {
    return {
      id: 'disk_space',
      name: 'Free Disk Space',
      status: 'CHECK',
      detail: `${freeGiB} GiB free on cache volume (recommended: ${DISK_WARN_GIB}+ GiB).`,
      recommendation: 'Free additional disk space to prevent shader cache eviction or write failures.',
      metrics: { freeGiB },
    };
  }

  return {
    id: 'disk_space',
    name: 'Free Disk Space',
    status: 'PASS',
    detail: `${freeGiB} GiB free on target volume`,
    recommendation: null,
    metrics: { freeGiB },
  };
}

function scanShaderDirectory(rootDir) {
  let validDxilCount = 0;
  let validHlslCount = 0;
  let emptyShaderCount = 0;
  const visitedDirs = new Set();

  function walk(dirPath) {
    let real;
    try {
      real = fs.realpathSync(dirPath);
    } catch {
      real = dirPath;
    }
    if (visitedDirs.has(real)) {
      return;
    }
    visitedDirs.add(real);

    const entries = fs.readdirSync(dirPath, { withFileTypes: true });
    for (const entry of entries) {
      const fullPath = path.join(dirPath, entry.name);
      let isDir = entry.isDirectory();
      let isFile = entry.isFile();
      if (entry.isSymbolicLink()) {
        try {
          const targetStat = fs.statSync(fullPath);
          isDir = targetStat.isDirectory();
          isFile = targetStat.isFile();
        } catch {
          continue;
        }
      }
      if (isDir) {
        walk(fullPath);
      } else if (isFile) {
        const ext = path.extname(entry.name).toLowerCase();
        if (ext === '.dxil' || ext === '.hlsl') {
          const stat = fs.statSync(fullPath);
          if (stat.size > 0) {
            if (ext === '.dxil') {
              validDxilCount += 1;
            } else {
              validHlslCount += 1;
            }
          } else {
            emptyShaderCount += 1;
          }
        }
      }
    }
  }

  walk(rootDir);
  return { validDxilCount, validHlslCount, emptyShaderCount };
}

export function checkShaderReplacements({ shadersDir, probes }) {
  if (!shadersDir) {
    return {
      id: 'shader_replacements',
      name: 'Shader Replacements',
      status: 'SKIP',
      detail: 'Not requested (pass --shaders <dir> to verify replacement .dxil/.hlsl files).',
      recommendation: null,
      metrics: { configured: false, validDxilCount: 0, validHlslCount: 0, emptyShaderCount: 0 },
    };
  }

  const scanFn = probes.scanShaders ?? scanShaderDirectory;

  if (!probes.scanShaders) {
    if (!fs.existsSync(shadersDir)) {
      return {
        id: 'shader_replacements',
        name: 'Shader Replacements',
        status: 'BLOCKED',
        detail: 'Configured shader replacement directory does not exist.',
        recommendation: 'Verify the --shaders path points to an existing folder containing .dxil or .hlsl files.',
        metrics: { configured: true, exists: false, validDxilCount: 0, validHlslCount: 0, emptyShaderCount: 0 },
      };
    }

    let stat;
    try {
      stat = fs.statSync(shadersDir);
    } catch (err) {
      return {
        id: 'shader_replacements',
        name: 'Shader Replacements',
        status: 'BLOCKED',
        detail: `Cannot read shader replacement directory: ${err.message}`,
        recommendation: 'Check folder permissions for the --shaders path.',
        metrics: { configured: true, exists: false, validDxilCount: 0, validHlslCount: 0, emptyShaderCount: 0 },
      };
    }

    if (!stat.isDirectory()) {
      return {
        id: 'shader_replacements',
        name: 'Shader Replacements',
        status: 'BLOCKED',
        detail: 'Configured --shaders path is not a directory.',
        recommendation: 'Point --shaders to a directory containing replacement .dxil or .hlsl files.',
        metrics: { configured: true, exists: true, validDxilCount: 0, validHlslCount: 0, emptyShaderCount: 0 },
      };
    }
  }

  let counts;
  try {
    counts = scanFn(shadersDir);
  } catch (err) {
    return {
      id: 'shader_replacements',
      name: 'Shader Replacements',
      status: 'BLOCKED',
      detail: `Failed to scan shader replacement directory: ${err.message}`,
      recommendation: 'Verify directory integrity and read permissions.',
      metrics: { configured: true, exists: false, validDxilCount: 0, validHlslCount: 0, emptyShaderCount: 0 },
    };
  }

  const validTotal = counts.validDxilCount + counts.validHlslCount;
  if (validTotal === 0 && counts.emptyShaderCount === 0) {
    // How NoHitch ships today: the folder is there and empty.
    return {
      id: 'shader_replacements',
      name: 'Shader Replacements',
      status: 'PASS',
      detail: 'Folder present with no replacement shaders: none ship with this build, so every program runs as translated.',
      recommendation: null,
      metrics: { configured: true, exists: true, ...counts },
    };
  }
  if (validTotal === 0) {
    return {
      id: 'shader_replacements',
      name: 'Shader Replacements',
      status: 'BLOCKED',
      detail: `Found ${counts.emptyShaderCount} empty (0-byte) .dxil/.hlsl file(s) and no valid shaders.`,
      recommendation: 'Remove or rebuild the empty 0-byte shader files; a folder with no shader files is fine.',
      metrics: { configured: true, exists: true, ...counts },
    };
  }

  if (counts.emptyShaderCount > 0) {
    return {
      id: 'shader_replacements',
      name: 'Shader Replacements',
      status: 'CHECK',
      detail: `Found ${counts.validDxilCount} .dxil and ${counts.validHlslCount} .hlsl valid shader(s), plus ${counts.emptyShaderCount} empty 0-byte file(s).`,
      recommendation: 'Remove or rebuild empty 0-byte shader files to prevent replacement load failures.',
      metrics: { configured: true, exists: true, ...counts },
    };
  }

  return {
    id: 'shader_replacements',
    name: 'Shader Replacements',
    status: 'PASS',
    detail: `Verified ${counts.validDxilCount} .dxil and ${counts.validHlslCount} .hlsl non-empty shader file(s).`,
    recommendation: null,
    metrics: { configured: true, exists: true, ...counts },
  };
}

export function computeVerdict(checks) {
  if (checks.some((c) => c.status === 'BLOCKED')) {
    return 'BLOCKED';
  }
  if (checks.some((c) => c.status === 'CHECK')) {
    return 'CHECK';
  }
  return 'READY';
}

export function computeExitCode(verdict, strict = false) {
  if (verdict === 'BLOCKED') {
    return 1;
  }
  if (strict && verdict === 'CHECK') {
    return 1;
  }
  return 0;
}

export function evaluatePreflight(options = {}) {
  // Defaults are the Runtime's own folders (runtime-contract.mjs): the shader
  // cache root and the data root that holds every title's saves. When the
  // Runtime could not resolve them either, they stay null and the checks say so.
  const runtimeEnv = options.runtimeEnv ?? process.env;
  const cacheDir = options.cacheDir ?? resolveCacheDir(runtimeEnv);
  const saveDir = options.saveDir ?? resolveDataDir(runtimeEnv);
  const shadersDir = options.shadersDir ?? null;
  const strict = Boolean(options.strict);

  const env = {
    platform: process.platform,
    arch: process.arch,
    release: os.release(),
    totalMemBytes: os.totalmem(),
    freeMemBytes: os.freemem(),
    cpuCores: os.cpus().length,
    ...(options.env ?? {}),
  };

  const probes = {
    checkWritable: defaultCheckWritable,
    statFreeDiskBytes: defaultStatFreeDiskBytes,
    realpath: defaultRealpath,
    ...(options.probes ?? {}),
  };

  const checks = [
    checkOsArch(env),
    checkRamCommit(env),
    checkCpuCores(env),
    checkCacheSaveIsolation({ cacheDir, saveDir, platform: env.platform, probes }),
    checkDiskSpace({ cacheDir, probes }),
    checkShaderReplacements({ shadersDir, probes }),
  ];

  const verdict = computeVerdict(checks);
  const exitCode = computeExitCode(verdict, strict);
  const summary = {
    pass: checks.filter((c) => c.status === 'PASS').length,
    check: checks.filter((c) => c.status === 'CHECK').length,
    blocked: checks.filter((c) => c.status === 'BLOCKED').length,
    skip: checks.filter((c) => c.status === 'SKIP').length,
    total: checks.length,
  };

  return {
    tool: TOOL_NAME,
    version: TOOL_VERSION,
    verdict,
    strict,
    exitCode,
    summary,
    checks,
  };
}

export function formatPlainReport(report) {
  const lines = [
    `NoHitch Preflight Health — VERDICT: ${report.verdict}`,
    '------------------------------------------------------------',
  ];

  for (const check of report.checks) {
    const tag = `[${check.status}]`.padEnd(9, ' ');
    lines.push(`${tag} ${check.name}: ${check.detail}`);
    if (check.recommendation) {
      lines.push(`          -> ${check.recommendation}`);
    }
  }

  lines.push('------------------------------------------------------------');
  lines.push(
    `Summary: ${report.summary.pass} pass, ${report.summary.check} check, ${report.summary.blocked} blocked, ${report.summary.skip} skipped | exit ${report.exitCode}${report.strict ? ' (strict)' : ''}`
  );
  return lines.join('\n');
}

export function parseCliArgs(argv) {
  const parsed = {
    json: false,
    strict: false,
    help: false,
    cacheDir: null,
    saveDir: null,
    shadersDir: null,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--json') {
      parsed.json = true;
    } else if (arg === '--strict') {
      parsed.strict = true;
    } else if (arg === '--help' || arg === '-h') {
      parsed.help = true;
    } else if (
      arg.startsWith('--cache-dir=') ||
      arg.startsWith('--save-dir=') ||
      arg.startsWith('--shaders=')
    ) {
      const eqIdx = arg.indexOf('=');
      const flag = arg.slice(0, eqIdx);
      const value = arg.slice(eqIdx + 1);
      if (!value) {
        throw new Error(`Missing value for option ${flag}`);
      }
      if (flag === '--cache-dir') {
        parsed.cacheDir = value;
      } else if (flag === '--save-dir') {
        parsed.saveDir = value;
      } else {
        parsed.shadersDir = value;
      }
    } else if (arg === '--cache-dir' || arg === '--save-dir' || arg === '--shaders') {
      const value = argv[i + 1];
      // An option (or -h) after the flag is a missing value; --shaders=-h still names a folder -h.
      if (!value || value.startsWith('--') || value === '-h') {
        throw new Error(`Missing value for option ${arg}`);
      }
      i += 1;
      if (arg === '--cache-dir') {
        parsed.cacheDir = value;
      } else if (arg === '--save-dir') {
        parsed.saveDir = value;
      } else {
        parsed.shadersDir = value;
      }
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }

  return parsed;
}

const HELP_TEXT = [
  'Usage: node preflight-cli.mjs [options]',
  '',
  'Options:',
  '  --json              Output structured JSON instead of plain-English summary',
  '  --strict            Exit with code 1 on CHECK as well as BLOCKED',
  '  --cache-dir <dir>   Derived shader cache directory to verify',
  '                      (default: the Runtime cache, LARP_CACHE_DIR, else %LOCALAPPDATA%\\larp\\cache)',
  '  --save-dir <dir>    Save data directory to verify isolation against cache',
  '                      (default: the Runtime data folder, LARP_DATA_DIR, else %LOCALAPPDATA%\\larp\\data)',
  '  --shaders <dir>     Optional shader replacement directory (.dxil / .hlsl)',
  '  -h, --help          Show this help message',
].join('\n');

export function runCli(argv = process.argv.slice(2), io = { stdout: process.stdout, stderr: process.stderr }) {
  let options;
  try {
    options = parseCliArgs(argv);
  } catch (err) {
    io.stderr.write(`Error: ${err.message}\n${HELP_TEXT}\n`);
    return 2;
  }

  if (options.help) {
    io.stdout.write(`${HELP_TEXT}\n`);
    return 0;
  }

  const report = evaluatePreflight({
    cacheDir: options.cacheDir ?? undefined,
    saveDir: options.saveDir ?? undefined,
    shadersDir: options.shadersDir,
    strict: options.strict,
  });

  if (options.json) {
    io.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  } else {
    io.stdout.write(`${formatPlainReport(report)}\n`);
  }

  return report.exitCode;
}

function isDirectExecution() {
  if (!process.argv[1]) {
    return false;
  }
  try {
    const argvPath = defaultRealpath(process.argv[1]);
    const selfPath = defaultRealpath(fileURLToPath(import.meta.url));
    if (process.platform === 'win32') {
      return argvPath.toLowerCase() === selfPath.toLowerCase();
    }
    return argvPath === selfPath;
  } catch {
    return false;
  }
}

if (isDirectExecution()) {
  // exitCode, not exit(): a Windows console write can still be pending, and
  // process.exit() would cut the report short.
  process.exitCode = runCli();
}
